//! The phone's models page (T10.4g, PLAN D26): what the phone needs, with sizes, downloads,
//! progress, removal and refusals as fixed copy.
//!
//! The rules of what is offered, the downloads and the words live in
//! `earshot_runtime::phone_models` (the engines are on only on Android, so this crate reaches
//! them through [`ModelFiles`]; `android_models` is the real one). Here: the folder
//! ([`models_dir`]), and [`ModelJobs`], which runs each download on a thread of its own (never
//! Android's main thread), keeps its progress for the page to read, lets it be stopped (the
//! `.part` is kept, so Download carries on from there) and refuses a removal while it runs.
//!
//! Progress reaches the page by polling [`ModelJobs::view`]: the bytes reported are already
//! thinned by the desktop's throttle (`earshot_runtime::download::ProgressThrottle`, inside
//! every download).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use earshot_core::asr::CancelToken;
use earshot_store::DataDir;
use serde::Serialize;

use crate::PhoneError;

/// The phone's models folder for the app data folder `data_dir` (the store's root, Tauri's
/// `app_data_dir`): the data folder's `models` (`earshot_store::DataDir::models_dir`, which the
/// store creates at start). The one rule for where the phone's models are; downloads land here
/// and meetings (T10.4) read them from here.
#[must_use]
pub fn models_dir(data_dir: &Path) -> PathBuf {
    DataDir::new(data_dir).models_dir()
}

/// A model's files on the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Installed {
    /// Every file is there.
    Yes,
    /// Some bytes are held (a stopped or cut download).
    Partly,
    /// Nothing is held.
    No,
}

/// One model as the files see it ([`ModelFiles::list`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEntry {
    /// The manifest id: what the commands take, never shown.
    pub name: String,
    /// The name the user sees.
    pub title: String,
    /// The download size in bytes.
    pub size: u64,
    /// Its files on the phone.
    pub installed: Installed,
    /// Bytes held towards the download.
    pub held: u64,
    /// Whether Remove may be offered.
    pub removable: bool,
}

/// The phone's model files: `earshot_runtime::phone_models` on Android (`android_models`), fakes
/// in tests. Every error is the phone's fixed copy; kind `cancelled` is a stopped download.
pub trait ModelFiles: Send + Sync {
    /// What the phone offers, in order, with its state.
    ///
    /// # Errors
    /// Fixed copy.
    fn list(&self) -> Result<Vec<ModelEntry>, PhoneError>;

    /// Downloads `name`, blocking until it ends; `progress(done, total)` over the whole model.
    ///
    /// # Errors
    /// Fixed copy; kind `cancelled` after `cancel`.
    fn download(
        &self,
        name: &str,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), PhoneError>;

    /// Removes `name`'s files.
    ///
    /// # Errors
    /// Fixed copy.
    fn remove(&self, name: &str) -> Result<(), PhoneError>;

    /// Puts back what a crash left aside in the models folder (`host::recover_extractions`), as
    /// the desktop does at start. [`ModelJobs`] runs it once, before the first list, download or
    /// removal.
    fn recover(&self);
}

/// One model on the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneModelItem {
    /// What the commands take (never shown).
    pub name: String,
    /// The name the user sees.
    pub title: String,
    /// The download size in bytes.
    pub size: u64,
    /// Its files on the phone.
    pub installed: Installed,
    /// Bytes held: while it downloads, the bytes the download has reported.
    pub held: u64,
    /// Whether Remove may be offered (never while it downloads).
    pub removable: bool,
    /// Whether it is downloading now.
    pub downloading: bool,
    /// Why its last download failed (fixed copy), until it is downloaded or removed.
    pub problem: Option<String>,
}

/// The phone's models page (shape pinned by `fixtures/ui/phone_models_view_cases.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneModelsView {
    /// What the phone offers, in order.
    pub models: Vec<PhoneModelItem>,
    /// The bytes still to download for every model not yet downloaded ([`to_download`]).
    pub to_download: u64,
}

/// The bytes still to download over `models`: each model's size less what it holds, for every
/// model not downloaded.
#[must_use]
pub fn to_download(models: &[PhoneModelItem]) -> u64 {
    models
        .iter()
        .filter(|m| m.installed != Installed::Yes)
        .map(|m| m.size.saturating_sub(m.held))
        .sum()
}

/// What a models command answers on a build without the phone's files.
pub const MODELS_NOT_HERE_COPY: &str = "Models are downloaded only on the phone.";

/// Remove while the model downloads.
pub const REMOVE_WHILE_DOWNLOADING_COPY: &str =
    "This model is downloading. Stop the download first, then remove it.";

/// A download whose thread could not start or stopped unexpectedly.
pub const DOWNLOAD_STOPPED_COPY: &str = "The download stopped unexpectedly. Try again.";

/// A model this page does not list.
pub const NOT_OFFERED_COPY: &str = "That model is not offered on the phone.";

/// Download pressed while a stopped download of the same model is still winding down.
pub const STILL_STOPPING_COPY: &str = "This download is still stopping. Try again in a moment.";

/// A job of one model.
enum Job {
    /// Downloading: its cancel token and the bytes it reported.
    Running { cancel: CancelToken, done: u64 },
    /// The last download failed with this copy.
    Failed(String),
}

/// How a download's thread is started (a seam: tests make it fail), as `crate::Spawn`.
pub type Spawn = fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// The phone's downloads (module docs).
pub struct ModelJobs {
    files: Arc<dyn ModelFiles>,
    spawn: Spawn,
    jobs: Mutex<BTreeMap<String, Job>>,
    changed: Condvar,
    recovered: std::sync::Once,
}

impl ModelJobs {
    /// Downloads over `files`, each on a thread `spawn` starts.
    #[must_use]
    pub fn new(files: Arc<dyn ModelFiles>, spawn: Spawn) -> Arc<Self> {
        Arc::new(Self {
            files,
            spawn,
            jobs: Mutex::new(BTreeMap::new()),
            changed: Condvar::new(),
            recovered: std::sync::Once::new(),
        })
    }

    /// Recovers the models folder once ([`ModelFiles::recover`]); every other step waits for it.
    /// The app calls it at start on a thread of its own, before any download. A recovery that
    /// panics is caught, so the `Once` is never poisoned: it counts as done (a later download
    /// recovers its own archive's folder anyway, `Catalogue::download`), with fixed words logged.
    pub fn prepare(&self) {
        self.recovered.call_once(|| {
            let files = &self.files;
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| files.recover())).is_err() {
                eprintln!("earshot-android: the models folder could not be checked at start");
            }
        });
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Job>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The page: the files' list with each running download's progress and each failure.
    ///
    /// # Errors
    /// The files' copy when the list cannot be read.
    pub fn view(&self) -> Result<PhoneModelsView, PhoneError> {
        self.prepare();
        let entries = self.files.list()?;
        let jobs = self.lock();
        let models = entries
            .into_iter()
            .map(|e| {
                let (downloading, held, problem) = match jobs.get(&e.name) {
                    Some(Job::Running { done, .. }) => (true, (*done).min(e.size), None),
                    Some(Job::Failed(why)) => (false, e.held, Some(why.clone())),
                    None => (false, e.held, None),
                };
                PhoneModelItem {
                    removable: e.removable && !downloading,
                    name: e.name,
                    title: e.title,
                    size: e.size,
                    installed: e.installed,
                    held,
                    downloading,
                    problem,
                }
            })
            .collect::<Vec<_>>();
        Ok(PhoneModelsView {
            to_download: to_download(&models),
            models,
        })
    }

    /// Starts downloading `name` on a thread of its own (nothing when it already downloads)
    /// and answers the page.
    ///
    /// # Errors
    /// `unknown_model` for a model the page does not list; `busy` while a stopped download of it
    /// is still winding down ([`STILL_STOPPING_COPY`]); `internal` when the thread cannot start;
    /// the files' copy when the list cannot be read.
    pub fn start(self: &Arc<Self>, name: &str) -> Result<PhoneModelsView, PhoneError> {
        self.prepare();
        let listed = self.files.list()?;
        let Some(entry) = listed.iter().find(|e| e.name == name) else {
            return Err(PhoneError::new("unknown_model", NOT_OFFERED_COPY, false));
        };
        {
            let mut jobs = self.lock();
            if let Some(Job::Running { cancel, .. }) = jobs.get(name)
                && cancel.is_cancelled()
            {
                return Err(PhoneError::new("busy", STILL_STOPPING_COPY, true));
            }
            if !matches!(jobs.get(name), Some(Job::Running { .. })) {
                let cancel = CancelToken::new();
                jobs.insert(
                    name.to_owned(),
                    Job::Running {
                        cancel: cancel.clone(),
                        done: entry.held,
                    },
                );
                let me = Arc::clone(self);
                let model = name.to_owned();
                let body = Box::new(move || me.run(&model, &cancel));
                if (self.spawn)("earshot-model-download", body).is_err() {
                    jobs.remove(name);
                    return Err(PhoneError::new("internal", DOWNLOAD_STOPPED_COPY, true));
                }
            }
        }
        self.changed.notify_all();
        self.view()
    }

    /// The download thread's body: the files' download, then its end recorded exactly once (a
    /// panic is a failure in fixed copy).
    fn run(&self, name: &str, cancel: &CancelToken) {
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.files.download(name, cancel, &mut |done, _total| {
                if let Some(Job::Running { done: held, .. }) = self.lock().get_mut(name) {
                    *held = done;
                }
                self.changed.notify_all();
            })
        }))
        .unwrap_or_else(|_| Err(PhoneError::new("internal", DOWNLOAD_STOPPED_COPY, true)));
        {
            let mut jobs = self.lock();
            match ended {
                Ok(()) => {
                    jobs.remove(name);
                }
                Err(e) if e.kind == "cancelled" => {
                    jobs.remove(name);
                }
                Err(e) => {
                    jobs.insert(name.to_owned(), Job::Failed(e.message));
                }
            }
        }
        self.changed.notify_all();
    }

    /// Stops `name`'s download (its `.part` is kept) and answers the page; nothing when it is
    /// not downloading. The page shows it stopped once its thread has ended.
    ///
    /// # Errors
    /// The files' copy when the list cannot be read.
    pub fn stop(&self, name: &str) -> Result<PhoneModelsView, PhoneError> {
        if let Some(Job::Running { cancel, .. }) = self.lock().get(name) {
            cancel.cancel();
        }
        self.view()
    }

    /// Removes `name`'s files and answers the page; refused while it downloads. The downloading
    /// check and the files' removal (which reads the models a meeting holds,
    /// `host::models_in_use`, then removes) run under the jobs' lock, so neither a download nor
    /// anything run through [`Self::without_removal`] can come between them.
    ///
    /// # Errors
    /// `busy` while it downloads; the files' copy.
    pub fn remove(&self, name: &str) -> Result<PhoneModelsView, PhoneError> {
        self.prepare();
        {
            let mut jobs = self.lock();
            if matches!(jobs.get(name), Some(Job::Running { .. })) {
                return Err(PhoneError::new("busy", REMOVE_WHILE_DOWNLOADING_COPY, true));
            }
            self.files.remove(name)?;
            jobs.remove(name);
        }
        self.changed.notify_all();
        self.view()
    }

    /// Runs `step` with no removal in progress or able to start: the seam through which a phone
    /// meeting (T10.4) takes its models (`host::use_model`), so a removal's in-use check and the
    /// removal itself never straddle a meeting's start. `step` runs under the jobs' lock, which
    /// is not reentrant: it must not call any `ModelJobs` method (it would deadlock), and it must
    /// be quick (every download's progress waits for it).
    pub fn without_removal<T>(&self, step: impl FnOnce() -> T) -> T {
        let _held = self.lock();
        step()
    }

    /// Waits at most `limit` until `done` holds for the page (tests): whether it did.
    #[cfg(test)]
    pub(crate) fn wait_for(
        &self,
        limit: std::time::Duration,
        done: impl Fn(&PhoneModelsView) -> bool,
    ) -> bool {
        let deadline = std::time::Instant::now() + limit;
        let mut jobs = self.lock();
        loop {
            drop(jobs);
            if self.view().is_ok_and(|v| done(&v)) {
                return true;
            }
            jobs = self.lock();
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            jobs = self
                .changed
                .wait_timeout(jobs, left.min(std::time::Duration::from_millis(50)))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
#[path = "models_tests.rs"]
mod tests;
