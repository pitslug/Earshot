//! Finishing a meeting against a fake finisher and thread seams: one cleanup per meeting, the
//! refusals, how each end reads on the page, and the fixed copy.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::*;
use crate::record_screen::{CLEANUP_FAILED_COPY, CLEANUP_LEFT_COPY, LIBRARY_FALLBACK_COPY};

/// Bounds a failing case only.
const GUARD: Duration = Duration::from_secs(600);

fn meeting(n: u8) -> EntityId {
    EntityId::from_bytes([n; 16])
}

/// A finisher whose cleanups end as each test says: `prepared` counts the preparations; each
/// cleanup reports that it started, then waits for its end on `ends`.
struct Fake {
    prepared: AtomicUsize,
    refuse: Option<PhoneError>,
    note: Option<&'static str>,
    started: Mutex<mpsc::Sender<EntityId>>,
    ends: Arc<Mutex<mpsc::Receiver<Option<CleanupEnd>>>>,
}

/// The test's side of a [`Fake`]: hears cleanups start and ends them (`None`: it panics).
struct Driver {
    started: mpsc::Receiver<EntityId>,
    ends: mpsc::Sender<Option<CleanupEnd>>,
}

fn fake(refuse: Option<PhoneError>) -> (Arc<Fake>, Driver) {
    fake_noting(refuse, None)
}

fn fake_noting(refuse: Option<PhoneError>, note: Option<&'static str>) -> (Arc<Fake>, Driver) {
    let (started_tx, started) = mpsc::channel();
    let (ends, ends_rx) = mpsc::channel();
    let fake = Arc::new(Fake {
        prepared: AtomicUsize::new(0),
        refuse,
        note,
        started: Mutex::new(started_tx),
        ends: Arc::new(Mutex::new(ends_rx)),
    });
    (fake, Driver { started, ends })
}

impl Finisher for Fake {
    fn prepare_finish(&self, meeting: EntityId) -> Result<Prepared, PhoneError> {
        self.prepared.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = &self.refuse {
            return Err(e.clone());
        }
        let started = self.started.lock().unwrap().clone();
        let ends = Arc::clone(&self.ends);
        Ok(Prepared {
            cleanup: Box::new(move || {
                started.send(meeting).unwrap();
                match ends.lock().unwrap().recv_timeout(GUARD).unwrap() {
                    Some(end) => end,
                    None => panic!("the cleanup panics"),
                }
            }),
            note: self.note,
        })
    }
}

fn no_thread(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    Err(std::io::Error::other("no thread"))
}

/// Waits until `jobs` reads `meeting` as not finishing.
fn settled(jobs: &FinishJobs, meeting: EntityId) -> PhoneFinishView {
    let until = std::time::Instant::now() + GUARD;
    loop {
        let view = jobs.view(meeting);
        if !view.finishing {
            return view;
        }
        assert!(std::time::Instant::now() < until, "the finish never ended");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn jobs() -> (FinishJobs, Arc<Cleaning>) {
    let cleaning = Arc::new(Cleaning::default());
    (
        FinishJobs::new(Arc::clone(&cleaning), crate::spawn_named),
        cleaning,
    )
}

#[test]
fn finish_runs_the_prepared_cleanup_on_its_own_thread_and_reads_finishing_until_it_ends() {
    let (jobs, _) = jobs();
    let (fake, driver) = fake(None);
    let m = meeting(1);
    let answer = jobs.start(&*fake, m).unwrap();
    assert_eq!(
        answer,
        PhoneFinishView {
            finishing: true,
            problem: None,
            note: None
        }
    );
    assert_eq!(driver.started.recv_timeout(GUARD).unwrap(), m);
    assert!(jobs.view(m).finishing, "still running");
    assert!(!jobs.view(meeting(2)).finishing, "only that meeting");
    driver.ends.send(Some(CleanupEnd::Done)).unwrap();
    assert_eq!(
        settled(&jobs, m),
        PhoneFinishView {
            finishing: false,
            problem: None,
            note: None
        }
    );
    assert_eq!(fake.prepared.load(Ordering::SeqCst), 1);
}

#[test]
fn finish_ends_read_as_the_cleanup_notes() {
    for (end, problem) in [
        (Some(CleanupEnd::Done), None),
        (Some(CleanupEnd::Stopped), None),
        (Some(CleanupEnd::Left), Some(CLEANUP_LEFT_COPY)),
        (Some(CleanupEnd::Failed), Some(CLEANUP_FAILED_COPY)),
        // A panicking cleanup is a failed one.
        (None, Some(CLEANUP_FAILED_COPY)),
    ] {
        let (jobs, _) = jobs();
        let (fake, driver) = fake(None);
        let m = meeting(3);
        jobs.start(&*fake, m).unwrap();
        driver.started.recv_timeout(GUARD).unwrap();
        driver.ends.send(end).unwrap();
        assert_eq!(settled(&jobs, m).problem.as_deref(), problem, "{end:?}");
    }
}

#[test]
fn finish_refusal_answers_the_press_and_runs_nothing() {
    let (jobs, cleaning) = jobs();
    let refusal = not_needed();
    let (fake, driver) = fake(Some(refusal.clone()));
    let m = meeting(4);
    assert_eq!(jobs.start(&*fake, m), Err(refusal));
    assert!(!cleaning.holds(m), "the claim ends with the refusal");
    assert!(driver.started.try_recv().is_err(), "nothing ran");
    assert_eq!(
        jobs.view(m),
        PhoneFinishView {
            finishing: false,
            problem: None,
            note: None
        }
    );
    // A later press prepares again.
    assert!(jobs.start(&*fake, m).is_err());
    assert_eq!(fake.prepared.load(Ordering::SeqCst), 2);
}

#[test]
fn finish_of_a_meeting_a_cleanup_runs_on_prepares_nothing_and_reads_finishing() {
    let (jobs, cleaning) = jobs();
    let (fake, driver) = fake(None);
    let m = meeting(5);
    jobs.start(&*fake, m).unwrap();
    driver.started.recv_timeout(GUARD).unwrap();
    assert!(jobs.start(&*fake, m).unwrap().finishing);
    assert_eq!(fake.prepared.load(Ordering::SeqCst), 1, "a second press");
    driver.ends.send(Some(CleanupEnd::Done)).unwrap();
    settled(&jobs, m);
    // The cleanup after a recording claims its meeting too: a finish then starts nothing.
    let recording = cleaning.claim(m, Phase::Cleaning).unwrap();
    assert!(jobs.start(&*fake, m).unwrap().finishing);
    assert_eq!(fake.prepared.load(Ordering::SeqCst), 1);
    assert!(
        cleaning.claim(m, Phase::Cleaning).is_none(),
        "one claim per meeting"
    );
    drop(recording);
    assert!(!jobs.view(m).finishing);
}

#[test]
fn finish_reads_a_recording_meeting_as_not_finishing_until_its_recording_ends() {
    let (jobs, cleaning) = jobs();
    let (fake, _driver) = fake(None);
    let m = meeting(9);
    let claim = cleaning.claim(m, Phase::Recording).unwrap();
    assert_eq!(cleaning.phase(m), Some(Phase::Recording));
    assert!(
        !jobs.view(m).finishing,
        "a meeting that records is not finishing"
    );
    // Nothing finishes a meeting that records.
    assert!(!jobs.start(&*fake, m).unwrap().finishing);
    assert_eq!(fake.prepared.load(Ordering::SeqCst), 0);
    claim.recording_ended();
    assert_eq!(cleaning.phase(m), Some(Phase::Cleaning));
    assert!(jobs.view(m).finishing, "its cleanup runs now");
    assert!(!jobs.view(meeting(10)).finishing, "only that meeting");
    drop(claim);
    assert_eq!(cleaning.phase(m), None);
    assert!(!jobs.view(m).finishing);
}

#[test]
fn finish_note_shows_while_it_runs_and_after() {
    let (jobs, _) = jobs();
    let (noting, driver) = fake_noting(None, Some(LIBRARY_FALLBACK_COPY));
    let m = meeting(11);
    assert_eq!(
        jobs.start(&*noting, m).unwrap().note.as_deref(),
        Some(LIBRARY_FALLBACK_COPY)
    );
    driver.started.recv_timeout(GUARD).unwrap();
    driver.ends.send(Some(CleanupEnd::Done)).unwrap();
    assert_eq!(
        settled(&jobs, m).note.as_deref(),
        Some(LIBRARY_FALLBACK_COPY)
    );
    // A finish with no note forgets the last one's.
    let (quiet, driver) = fake(None);
    jobs.start(&*quiet, m).unwrap();
    driver.started.recv_timeout(GUARD).unwrap();
    assert_eq!(jobs.view(m).note, None);
    driver.ends.send(Some(CleanupEnd::Done)).unwrap();
    settled(&jobs, m);
}

#[test]
fn finish_whose_thread_cannot_start_is_a_failed_finish_and_runs_nothing() {
    let cleaning = Arc::new(Cleaning::default());
    let jobs = FinishJobs::new(Arc::clone(&cleaning), no_thread);
    let (fake, driver) = fake(None);
    let m = meeting(6);
    assert_eq!(
        jobs.start(&*fake, m).unwrap(),
        PhoneFinishView {
            finishing: false,
            problem: Some(CLEANUP_FAILED_COPY.into()),
            note: None
        }
    );
    assert!(!cleaning.holds(m));
    assert!(driver.started.try_recv().is_err());
}

#[test]
fn finish_started_again_forgets_the_last_ones_problem() {
    let (jobs, _) = jobs();
    let (fake, driver) = fake(None);
    let m = meeting(7);
    jobs.start(&*fake, m).unwrap();
    driver.started.recv_timeout(GUARD).unwrap();
    driver.ends.send(Some(CleanupEnd::Failed)).unwrap();
    assert!(settled(&jobs, m).problem.is_some());
    assert_eq!(
        jobs.start(&*fake, m).unwrap(),
        PhoneFinishView {
            finishing: true,
            problem: None,
            note: None
        }
    );
    driver.started.recv_timeout(GUARD).unwrap();
    driver.ends.send(Some(CleanupEnd::Done)).unwrap();
    assert_eq!(settled(&jobs, m).problem, None);
}

#[test]
fn finish_refusals_are_fixed_copy() {
    let missing = finish_refusal(&RuntimeError::UnknownModel("invented".into()));
    assert_eq!(
        missing,
        PhoneError::new("models_missing", FINISH_MODELS_MISSING_COPY, false)
    );
    let gone = finish_refusal(&RuntimeError::Edit(
        earshot_runtime::edit::EditError::MeetingNotFound(meeting(8)),
    ));
    assert_eq!(gone.kind, earshot_views::MEETING_NOT_FOUND_KIND);
    assert_eq!(gone.message, earshot_views::MEETING_NOT_FOUND_COPY);
    let busy = finish_refusal(&RuntimeError::MeetingBusy(meeting(8)));
    assert_eq!(
        busy,
        PhoneError::new("internal", FINISH_FAILED_COPY, true),
        "a busy meeting may finish later"
    );
    let other = finish_refusal(&RuntimeError::Internal("invented words"));
    assert_eq!(
        other,
        PhoneError::new("internal", FINISH_FAILED_COPY, false)
    );
    assert_eq!(
        not_needed(),
        PhoneError::new("not_unfinished", FINISH_NOT_NEEDED_COPY, false)
    );
    assert_eq!(
        not_in_person(),
        PhoneError::new("not_in_person", FINISH_NOT_IN_PERSON_COPY, false)
    );
    assert_eq!(
        no_audio(),
        PhoneError::new("no_audio", FINISH_NO_AUDIO_COPY, false)
    );
    assert_eq!(
        recorded_model_missing(),
        PhoneError::new("models_missing", FINISH_RECORDED_MODEL_MISSING_COPY, false)
    );
    for copy in [
        FINISH_NOT_IN_PERSON_COPY,
        FINISH_NO_AUDIO_COPY,
        FINISH_RECORDED_MODEL_MISSING_COPY,
        FINISH_NOT_NEEDED_COPY,
        FINISH_MODELS_MISSING_COPY,
        FINISH_FAILED_COPY,
        FINISH_NOT_HERE_COPY,
    ] {
        assert!(!copy.contains('\u{2014}') && !copy.contains("  "), "{copy}");
    }
}

#[test]
fn finish_view_shape_is_the_shared_fixture() {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/ui/phone_finish_view_cases.json"
    ))
    .unwrap();
    let cases = table["cases"].as_array().unwrap();
    let views = [
        PhoneFinishView {
            finishing: false,
            problem: None,
            note: None,
        },
        PhoneFinishView {
            finishing: true,
            problem: None,
            note: None,
        },
        PhoneFinishView {
            finishing: false,
            problem: Some(CLEANUP_FAILED_COPY.into()),
            note: None,
        },
        PhoneFinishView {
            finishing: true,
            problem: None,
            note: Some(LIBRARY_FALLBACK_COPY.into()),
        },
    ];
    assert_eq!(cases.len(), views.len());
    for (case, view) in cases.iter().zip(views) {
        assert_eq!(&serde_json::to_value(&view).unwrap(), case);
    }
}

#[test]
fn finish_says_a_replaced_library_once() {
    // T10.4o re-review: the finish's own note already says the library was replaced, so the
    // cleanup's end does not say it again; without that note the cleanup's end says it.
    for (note, problem) in [
        (Some(LIBRARY_FALLBACK_COPY), None),
        (None, Some(LIBRARY_FALLBACK_COPY.to_owned())),
    ] {
        let (jobs, _) = jobs();
        let (fake, driver) = fake_noting(None, note);
        let m = meeting(7);
        jobs.start(&*fake, m).unwrap();
        assert_eq!(driver.started.recv_timeout(GUARD).unwrap(), m);
        driver.ends.send(Some(CleanupEnd::LibraryReplaced)).unwrap();
        let view = settled(&jobs, m);
        assert_eq!(view.problem, problem, "note: {note:?}");
        assert_eq!(view.note.as_deref(), note);
    }
}
