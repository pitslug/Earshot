use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use super::*;

/// How long a test waits for a download thread (bounds only a failing case).
const GUARD: Duration = Duration::from_secs(30);

/// What the fake download does next.
enum Step {
    /// Reports these bytes done.
    Progress(u64),
    /// Ends with this answer.
    End(Result<(), PhoneError>),
    /// Panics.
    Panic,
}

/// Model files that list three models and download only as the test says.
struct FakeFiles {
    entries: Mutex<Vec<ModelEntry>>,
    steps: Mutex<Receiver<Step>>,
    calls: Mutex<Vec<String>>,
    on_main: std::thread::ThreadId,
}

fn entry(name: &str, installed: Installed, held: u64, removable: bool) -> ModelEntry {
    ModelEntry {
        name: name.into(),
        title: format!("Title of {name}"),
        size: 1000,
        installed,
        held,
        removable,
    }
}

fn fake() -> (Arc<FakeFiles>, Sender<Step>) {
    let (tx, rx) = channel();
    let files = Arc::new(FakeFiles {
        entries: Mutex::new(vec![
            entry("helpers", Installed::No, 0, false),
            entry("big", Installed::Partly, 100, true),
            entry("small", Installed::Yes, 1000, true),
        ]),
        steps: Mutex::new(rx),
        calls: Mutex::new(Vec::new()),
        on_main: std::thread::current().id(),
    });
    (files, tx)
}

impl ModelFiles for FakeFiles {
    fn list(&self) -> Result<Vec<ModelEntry>, PhoneError> {
        Ok(self.entries.lock().unwrap().clone())
    }

    fn download(
        &self,
        name: &str,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), PhoneError> {
        // Never on the thread that asked (the main thread in the app).
        assert_ne!(std::thread::current().id(), self.on_main);
        self.calls.lock().unwrap().push(format!("download {name}"));
        let steps = self.steps.lock().unwrap();
        loop {
            let step = steps.recv_timeout(Duration::from_millis(20));
            if cancel.is_cancelled() {
                return Err(PhoneError::new("cancelled", "stopped", true));
            }
            match step {
                Ok(Step::Progress(n)) => progress(n, 1000),
                Ok(Step::End(answer)) => {
                    if answer.is_ok() {
                        let mut entries = self.entries.lock().unwrap();
                        let e = entries.iter_mut().find(|e| e.name == name).unwrap();
                        e.installed = Installed::Yes;
                        e.held = e.size;
                    }
                    return answer;
                }
                Ok(Step::Panic) => panic!("the download panicked"),
                Err(_) => {}
            }
        }
    }

    fn remove(&self, name: &str) -> Result<(), PhoneError> {
        self.calls.lock().unwrap().push(format!("remove {name}"));
        let mut entries = self.entries.lock().unwrap();
        let e = entries.iter_mut().find(|e| e.name == name).unwrap();
        e.installed = Installed::No;
        e.held = 0;
        Ok(())
    }
}

fn spawn_ok(name: &'static str, body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(body)
        .map(drop)
}

fn spawn_fails(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    Err(std::io::Error::other("no threads left"))
}

fn item<'a>(v: &'a PhoneModelsView, name: &str) -> &'a PhoneModelItem {
    v.models.iter().find(|m| m.name == name).unwrap()
}

#[test]
fn models_dir_is_the_data_folders_models_folder() {
    let data = Path::new("/data/user/0/io.github.pitslug.earshot");
    assert_eq!(models_dir(data), data.join("models"));
    assert_eq!(models_dir(data), DataDir::new(data).models_dir());
}

#[test]
fn models_view_lists_the_files_in_order_with_nothing_running() {
    let (files, _tx) = fake();
    let jobs = ModelJobs::new(files, spawn_ok);
    let v = jobs.view().unwrap();
    assert_eq!(
        v.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        ["helpers", "big", "small"]
    );
    let big = item(&v, "big");
    assert_eq!(
        (big.installed, big.held, big.downloading, big.removable),
        (Installed::Partly, 100, false, true)
    );
    assert_eq!(big.problem, None);
}

#[test]
fn models_download_runs_off_the_asking_thread_and_shows_its_progress() {
    let (files, tx) = fake();
    let jobs = ModelJobs::new(Arc::clone(&files) as Arc<dyn ModelFiles>, spawn_ok);
    let v = jobs.start("big").unwrap();
    // It starts from the bytes held, and Remove is not offered while it runs.
    let big = item(&v, "big");
    assert!(big.downloading);
    assert_eq!(big.held, 100);
    assert!(!big.removable);
    tx.send(Step::Progress(400)).unwrap();
    assert!(jobs.wait_for(GUARD, |v| item(v, "big").held == 400));
    // A second Download while it runs starts nothing more.
    jobs.start("big").unwrap();
    tx.send(Step::End(Ok(()))).unwrap();
    assert!(jobs.wait_for(GUARD, |v| !item(v, "big").downloading));
    let big = item(&jobs.view().unwrap(), "big").clone();
    assert_eq!((big.installed, big.held), (Installed::Yes, 1000));
    assert_eq!(*files.calls.lock().unwrap(), ["download big"]);
}

#[test]
fn models_download_stopped_keeps_no_problem_and_can_start_again() {
    let (files, tx) = fake();
    let jobs = ModelJobs::new(Arc::clone(&files) as Arc<dyn ModelFiles>, spawn_ok);
    jobs.start("big").unwrap();
    tx.send(Step::Progress(300)).unwrap();
    assert!(jobs.wait_for(GUARD, |v| item(v, "big").held == 300));
    jobs.stop("big").unwrap();
    assert!(jobs.wait_for(GUARD, |v| !item(v, "big").downloading));
    let big = item(&jobs.view().unwrap(), "big").clone();
    assert_eq!(big.problem, None);
    // The fake keeps its `.part` as it was: the page reads the files again.
    assert_eq!(big.held, 100);
    jobs.start("big").unwrap();
    tx.send(Step::End(Ok(()))).unwrap();
    assert!(jobs.wait_for(GUARD, |v| item(v, "big").installed == Installed::Yes));
    // Stop when nothing downloads does nothing.
    jobs.stop("small").unwrap();
}

#[test]
fn models_download_failure_shows_its_copy_until_the_next_try() {
    let (files, tx) = fake();
    let jobs = ModelJobs::new(files, spawn_ok);
    jobs.start("big").unwrap();
    tx.send(Step::End(Err(PhoneError::new(
        "download_failed",
        "The download stopped because of a network problem.",
        true,
    ))))
    .unwrap();
    assert!(jobs.wait_for(GUARD, |v| item(v, "big").problem.is_some()));
    let big = item(&jobs.view().unwrap(), "big").clone();
    assert_eq!(
        big.problem.as_deref(),
        Some("The download stopped because of a network problem.")
    );
    assert!(!big.downloading);
    // A new try clears it.
    let v = jobs.start("big").unwrap();
    assert_eq!(item(&v, "big").problem, None);
    tx.send(Step::End(Ok(()))).unwrap();
    assert!(jobs.wait_for(GUARD, |v| !item(v, "big").downloading));
    assert_eq!(item(&jobs.view().unwrap(), "big").problem, None);
}

#[test]
fn models_download_that_panics_is_a_failure_in_fixed_copy() {
    let (files, tx) = fake();
    let jobs = ModelJobs::new(files, spawn_ok);
    jobs.start("big").unwrap();
    tx.send(Step::Panic).unwrap();
    assert!(jobs.wait_for(GUARD, |v| item(v, "big").problem.is_some()));
    assert_eq!(
        item(&jobs.view().unwrap(), "big").problem.as_deref(),
        Some(DOWNLOAD_STOPPED_COPY)
    );
}

#[test]
fn models_download_thread_that_cannot_start_is_refused_and_leaves_nothing_running() {
    let (files, _tx) = fake();
    let jobs = ModelJobs::new(Arc::clone(&files) as Arc<dyn ModelFiles>, spawn_fails);
    let e = jobs.start("big").unwrap_err();
    assert_eq!(e.kind, "internal");
    assert_eq!(e.message, DOWNLOAD_STOPPED_COPY);
    assert!(!item(&jobs.view().unwrap(), "big").downloading);
    assert!(files.calls.lock().unwrap().is_empty());
}

#[test]
fn models_download_of_a_model_not_listed_is_refused_before_anything_starts() {
    let (files, _tx) = fake();
    let jobs = ModelJobs::new(Arc::clone(&files) as Arc<dyn ModelFiles>, spawn_ok);
    let e = jobs.start("small.en").unwrap_err();
    assert_eq!(e.kind, "unknown_model");
    assert_eq!(e.message, NOT_OFFERED_COPY);
    assert!(files.calls.lock().unwrap().is_empty());
}

#[test]
fn models_removal_is_refused_while_the_model_downloads() {
    let (files, tx) = fake();
    let jobs = ModelJobs::new(Arc::clone(&files) as Arc<dyn ModelFiles>, spawn_ok);
    jobs.start("big").unwrap();
    let e = jobs.remove("big").unwrap_err();
    assert_eq!(e.kind, "busy");
    assert_eq!(e.message, REMOVE_WHILE_DOWNLOADING_COPY);
    assert!(e.retryable);
    jobs.stop("big").unwrap();
    assert!(jobs.wait_for(GUARD, |v| !item(v, "big").downloading));
    drop(tx);
    let v = jobs.remove("big").unwrap();
    assert_eq!(item(&v, "big").installed, Installed::No);
    assert_eq!(*files.calls.lock().unwrap(), ["download big", "remove big"]);
}

#[test]
fn models_view_serialises_the_shape_the_ui_reads() {
    // The shape both suites pin (`fixtures/ui/phone_models_view_cases.json`).
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/ui/phone_models_view_cases.json");
    let cases: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let view = PhoneModelsView {
        models: vec![
            PhoneModelItem {
                name: "speech-helpers".into(),
                title: "Speech helpers".into(),
                size: 38_883_346,
                installed: Installed::Yes,
                held: 38_883_346,
                removable: false,
                downloading: false,
                problem: None,
            },
            PhoneModelItem {
                name: "parakeet-tdt-110m".into(),
                title: "Parakeet 110M".into(),
                size: 478_000_000,
                installed: Installed::Partly,
                held: 1_000_000,
                removable: false,
                downloading: true,
                problem: None,
            },
            PhoneModelItem {
                name: "base.en".into(),
                title: "Whisper base.en".into(),
                size: 147_964_211,
                installed: Installed::No,
                held: 0,
                removable: false,
                downloading: false,
                problem: Some("The download stopped because of a network problem. Try again: it carries on from where it stopped.".into()),
            },
        ],
    };
    assert_eq!(serde_json::to_value(&view).unwrap(), cases["views"][0]);
    // Every installed word the UI knows, and no other.
    let words: Vec<serde_json::Value> = [Installed::Yes, Installed::Partly, Installed::No]
        .iter()
        .map(|i| serde_json::to_value(i).unwrap())
        .collect();
    assert_eq!(serde_json::Value::Array(words), cases["installed"]);
}
