//! The phone's process-wide state (T10.8va): the store slot (its open and start-up recovery),
//! the sync host and the meeting cleanup claims, made once per process by whoever comes first.
//!
//! Tauri's setup (`run()`) runs only once the first Activity is created. WorkManager (T10.8vb)
//! can start the process with no Activity to run a background sync pass, where no setup runs, so
//! its JNI entry (`background_jni`, Android only) needs the same state. Both go through one
//! [`SharedCell`], [`SHARED`]: two stores would mean two clocks and two tick locks on one
//! database, and two sync hosts two clients ticking beside each other. Whichever entry comes
//! second takes what the first made: the screen's setup then adds only what belongs to a screen
//! ([`attach_screen`]: the web view's listener, the screen lifecycle, the start-up damage scan
//! and the recovery of summary asks); a background run adds nothing.
//!
//! Made here, by either entry: the slot, opened on a thread of its own with recovery first
//! (`crate::opener`, T10.4m); the sync host over the phone's vault with its change listener
//! (which tells the web view only once a screen has given it one: [`Shared::emit`]), its damage
//! listener and its offload host (T10.9a, T10.10a: it asks computers, or writes with the one
//! online service, through the process's summary writers [`Shared::writers`], every run stopped
//! by the process's exit [`Shared::stop`]); and the cleanup
//! claims a recording and its cleanup hold, so a background run in a process with a screen sees
//! them ([`crate::phone_sync::PhoneSync::pass_in_background`]).
//!
//! What the first entry could not settle, a later one does: an open that failed is started
//! again by the next entry, the screen's or the next background run's
//! ([`Shared::reopen_if_failed`]), so one failed open never leaves the process on the data folder
//! error; the shared notes folder a background run was not given is named by the screen from
//! Tauri's own cache folder ([`Shared::fill_shared_notes`]); and a screen whose data folder
//! differs from the one already open says so in the log (fixed words), the store staying the one
//! open.
//!
//! Not made by a background run: the recovery of summary asks (`crate::start_ask_recovery`). It
//! is offload work (asking computers, each lookup on the wire, or since T10.10a a summary written
//! with the one online service) on a thread of its own, started once per process: a screen
//! opened later in the same process runs it from its setup. The background pass runs the offload
//! step itself (T10.8vc): claims, hand-backs and their continuations move while the app is in the
//! background, the continuations on threads of their own that Android may freeze once the
//! worker's run ends and that go on when it thaws, within their own bounds.
//!
//! The data folder a background run is given is Android's `Context.dataDir`, which is what
//! Tauri's `app_data_dir()` resolves to on Android (no identifier is joined to it in Tauri 2.12:
//! `PathResolver::app_data_dir` with no override is `PathPlugin.getDataDir`, `activity.dataDir`),
//! so both entries open the same store; pinned against Tauri's own source by
//! `shared_background_data_folder_is_tauris_app_data_dir`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use earshot_core::asr::CancelToken;
use earshot_runtime::offload::ComputersAndOnline;

use crate::finish_meeting::Cleaning;
use crate::phone_sync::{Background, PhoneSync, SyncEvent};
use crate::{Opener, Spawn, StoreSlot};

/// What the web view hears of a sync tick (set by the screen's setup).
pub type Emit = Arc<dyn Fn(&SyncEvent) + Send + Sync>;

/// What makes an open of the store, each time one is started (the first, and again after a
/// failed one).
pub type OpenWith = Arc<dyn Fn() -> Opener + Send + Sync>;

/// The process-wide state (module docs).
pub struct Shared {
    /// The store, opened on its own thread with recovery first.
    pub(crate) slot: Arc<StoreSlot>,
    /// The sync host: `None` on a build without the phone's vault (off Android).
    pub(crate) sync: Option<Arc<PhoneSync>>,
    /// The meetings that start, record or are cleaned up now.
    pub(crate) cleaning: Arc<Cleaning>,
    /// The process's exit (T10.10a): its token is cancelled by the screen's `exiting`, which
    /// stops start-up recovery, every continuation and the push before an online summary; a
    /// background run after the exit renews it ([`ExitStop`], T10.8vc).
    pub(crate) stop: Arc<ExitStop>,
    /// The phone's summary writers (T10.10a, `phone_summaries::writers`): what the offload host,
    /// the meetings' cleanups and start-up recovery ask with. `None` without a sync host.
    pub(crate) writers: Option<ComputersAndOnline>,
    /// Who in the web view hears a tick: none until a screen's setup gives one.
    emit: Arc<Mutex<Option<Emit>>>,
    /// The folder a pulled meeting deletion sweeps: none until an entry knew it.
    notes: Arc<Mutex<Option<PathBuf>>>,
    /// The data folder the store opens, when known.
    data: Option<PathBuf>,
    /// Starts an open of the store.
    open: OpenWith,
    /// Starts the open's thread.
    spawn: Spawn,
}

impl Shared {
    /// Makes the state: the sync host's listeners and offload host set before anything can start
    /// it, then the store's open (made by `open`, on a thread `spawn` starts) of `data`.
    /// `shared_notes` is the folder a pulled meeting deletion sweeps.
    pub(crate) fn new(
        open: OpenWith,
        data: Option<PathBuf>,
        sync: Option<Arc<PhoneSync>>,
        shared_notes: Option<PathBuf>,
        spawn: Spawn,
    ) -> Self {
        let slot = Arc::new(StoreSlot::default());
        let stop = ExitStop::new();
        let emit: Arc<Mutex<Option<Emit>>> = Arc::default();
        let notes = Arc::new(Mutex::new(shared_notes));
        if let Some(sync) = &sync {
            let heard = Arc::clone(&emit);
            let folder = Arc::clone(&notes);
            let open_slot = Arc::clone(&slot);
            sync.hear_changes(
                Arc::new(move |e: &SyncEvent| {
                    let emit = heard.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    if let Some(emit) = emit {
                        emit(e);
                    }
                }),
                Arc::new(move || {
                    folder
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                }),
                Arc::new(move || open_slot.services(Duration::ZERO).ok()),
            );
            // What a tick says of damaged rows, and the end of a Repair (T10.8e2b).
            sync.hear_damage(crate::damage_listener(Arc::clone(&slot)));
        }
        // The phone's summary writers (T10.10a): its computers, or the one online service
        // after the bounded push, every run stopped by the process's exit.
        let writers = sync.as_ref().map(|sync| {
            crate::phone_summaries::writers(
                sync.computers_only(),
                crate::phone_summaries::phone_keys(),
                Some(crate::phone_summaries::push_first(sync, stop.source())),
            )
        });
        if let (Some(sync), Some(writers)) = (&sync, &writers) {
            // Summaries (T10.9a): the phone writes none with a model of its own; it goes on with
            // a run a computer handed back and declines anything asked of it.
            let open_slot = Arc::clone(&slot);
            sync.ask_computers(
                Arc::new(move || open_slot.services(Duration::ZERO).ok()),
                writers.clone(),
                spawn,
                stop.source(),
            );
        }
        // Every open, the first and any again after a failed one, then decides the background work
        // on a thread of its own (the slot is filled without waiting for it).
        let open = refreshing(open, sync.clone());
        crate::start_opening_with(&slot, open(), spawn);
        Self {
            slot,
            sync,
            cleaning: Arc::new(Cleaning::default()),
            stop,
            writers,
            emit,
            notes,
            data,
            open,
            spawn,
        }
    }

    /// The web view's listener of sync ticks, from now on (the screen's setup).
    pub(crate) fn emit(&self, emit: Emit) {
        *self.emit.lock().unwrap_or_else(PoisonError::into_inner) = Some(emit);
    }

    /// Opens the store again when its last open failed; whether it started one. An open on its
    /// way, or one that worked, is left alone, and only one caller restarts a failed one.
    pub(crate) fn reopen_if_failed(&self) -> bool {
        if !self.slot.take_failed() {
            return false;
        }
        crate::start_opening_with(&self.slot, (self.open)(), self.spawn);
        true
    }

    /// The folder a pulled meeting deletion sweeps, as known now (tests).
    #[cfg(test)]
    pub(crate) fn shared_notes(&self) -> Option<PathBuf> {
        self.notes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Names the shared notes folder when no entry knew it (a background run given no cache
    /// folder); a folder already known is kept.
    pub(crate) fn fill_shared_notes(&self, folder: PathBuf) {
        self.notes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(folder);
    }

    /// Whether `data`, the screen's data folder, differs from the one this state opens (both
    /// known).
    pub(crate) fn data_differs(&self, data: Option<&Path>) -> bool {
        matches!((self.data.as_deref(), data), (Some(mine), Some(theirs)) if mine != theirs)
    }
}

/// The process's exit token (T10.10a), one per process: start-up recovery, every continuation the
/// offload host starts and the push before an online summary each take the token in force when
/// they start ([`Self::token`], [`Self::source`]), and the screen's exit cancels it
/// ([`Self::exit`]), which stops all of them.
///
/// The one reset (T10.8vc): Android may keep the process after the screen exited, and WorkManager
/// then runs background passes in it, whose offload steps hand runs back to continue. A cancelled
/// token would stop each of those before it began, so a background run renews a cancelled token
/// before its pass ([`Self::renew_after_exit`]): what the exit stopped stays stopped (each run
/// kept its own clone), and only the runs started from then on take the new token, which the
/// next exit cancels in turn. Nothing else renews it: a screen run in the same process after an
/// exit keeps the cancelled one, as before.
pub(crate) struct ExitStop(Mutex<CancelToken>);

impl ExitStop {
    /// The process's one exit token, not cancelled.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(CancelToken::new())))
    }

    fn held(&self) -> std::sync::MutexGuard<'_, CancelToken> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The token in force now.
    pub(crate) fn token(&self) -> CancelToken {
        self.held().clone()
    }

    /// The token in force whenever it is asked, for the runs that start later.
    pub(crate) fn source(self: &Arc<Self>) -> earshot_runtime::offload::StopSource {
        let stop = Arc::clone(self);
        Arc::new(move || stop.token())
    }

    /// The app is closing: the token in force is cancelled.
    pub(crate) fn exit(&self) {
        self.held().cancel();
    }

    /// A background run is about to pass: a token cancelled by an earlier exit is replaced by a
    /// new one. Whether it replaced one.
    pub(crate) fn renew_after_exit(&self) -> bool {
        let mut held = self.held();
        if !held.is_cancelled() {
            return false;
        }
        *held = CancelToken::new();
        true
    }
}

/// Opens made by `open`, each followed, once the store opened, by a decision of the background
/// sync work (T10.8vb, `crate::background_work`), which runs on a thread of its own: the open
/// hands its store to the slot without waiting for the Keystore or a JNI call. A failed open
/// starts no decision.
fn refreshing(open: OpenWith, sync: Option<Arc<PhoneSync>>) -> OpenWith {
    Arc::new(move || -> Opener {
        let inner = open();
        let sync = sync.clone();
        Box::new(move || {
            let services = inner()?;
            if let Some(sync) = &sync {
                let _ = sync.refresh_background(&services);
            }
            Ok(services)
        })
    })
}
/// Holds the one [`Shared`] of a process.
pub struct SharedCell(OnceLock<Shared>);

impl SharedCell {
    /// Empty: nothing made yet.
    #[must_use]
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }

    /// The state, made by `make` only if nothing made it before (`make` then never runs).
    pub fn get_or_init(&self, make: impl FnOnce() -> Shared) -> &Shared {
        self.0.get_or_init(make)
    }
}

impl Default for SharedCell {
    fn default() -> Self {
        Self::new()
    }
}

/// The process's state (module docs).
pub static SHARED: SharedCell = SharedCell::new();

/// The state as the phone makes it: the store in `data` (the data folder error when it is not
/// known), recovery first, the sync host over the Android Keystore vault (none off Android), the
/// shared notes under `cache`.
pub(crate) fn production(data: Option<&Path>, cache: Option<&Path>) -> Shared {
    #[cfg(target_os = "android")]
    let sync = Some(Arc::new(PhoneSync::on_phone()));
    #[cfg(not(target_os = "android"))]
    let sync = None;
    let root = data.map(Path::to_path_buf);
    let open_root = root.clone();
    Shared::new(
        Arc::new(move || {
            let root = open_root
                .clone()
                .ok_or_else(|| crate::data_folder_error(None));
            crate::opener(root, crate::RECOVER)
        }),
        root,
        sync,
        notes_under(cache),
        crate::spawn_named,
    )
}

/// The shared notes folder under the cache folder `cache`.
fn notes_under(cache: Option<&Path>) -> Option<PathBuf> {
    cache.map(|c| c.join(crate::vault_folder::SHARED_NOTES_DIR))
}

/// The data folder a background run opens, from Android's `Context.dataDir`: the same folder
/// (module docs).
#[must_use]
pub fn app_data_dir_of(data_dir: &Path) -> PathBuf {
    data_dir.to_path_buf()
}

/// What only a screen adds (module docs), on threads `spawn` starts: an open that failed is
/// started again; the shared notes folder is named from the screen's `cache` when no earlier
/// entry knew it; a data folder other than the screen's `data` is reported; then the web view's
/// listener of sync ticks, the screen lifecycle (sync while the screen is in front, once the
/// store opened), the start-up damage scan and the recovery of summary asks.
pub(crate) fn attach_screen(
    shared: &Shared,
    data: Option<&Path>,
    cache: Option<&Path>,
    emit: Emit,
    spawn: Spawn,
) {
    shared.reopen_if_failed();
    if let Some(folder) = notes_under(cache) {
        shared.fill_shared_notes(folder);
    }
    if shared.data_differs(data) {
        eprintln!("earshot-android: the store open is not in the app's data folder");
    }
    shared.emit(emit);
    if let Some(sync) = &shared.sync {
        let open = Arc::clone(&shared.slot);
        sync.run_with_screen(Box::new(move || crate::store_ready(&open)), spawn);
    }
    crate::start_damage_scan(&shared.slot, spawn);
    if let Some(writers) = &shared.writers {
        // Summary asks a cleanup did not reach (T10.9a), once the store has opened, stopped by
        // the process's exit (T10.10a).
        crate::start_ask_recovery(&shared.slot, writers.clone(), shared.stop.token(), spawn);
    }
}

/// One background run over `shared`: an open that failed is started again, the exit token is
/// renewed if a screen's exit cancelled it ([`ExitStop::renew_after_exit`]: the pass's offload
/// step may hand runs back to continue), then it waits at most `wait` for the store and runs one
/// bounded pass with the offload step ([`PhoneSync::pass_in_background`]). Off when this build
/// has no sync; run again later when the store did not open in time or could not be opened.
pub(crate) fn background_pass(shared: &Shared, wait: Duration) -> Background {
    let Some(sync) = &shared.sync else {
        return Background::Off;
    };
    shared.reopen_if_failed();
    shared.stop.renew_after_exit();
    match shared.slot.services(wait) {
        Ok(services) => sync.pass_in_background(&services, &shared.cleaning),
        Err(_) => Background::Retry,
    }
}

/// A background run in this process (the worker's JNI entry): the process's state, made from
/// `data` and `cache` if no screen made it, then [`background_pass`] waiting at most
/// [`crate::OPEN_WAIT`] for the store.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn run_in_background(data: &Path, cache: Option<&Path>) -> Background {
    let shared = SHARED.get_or_init(|| production(Some(&app_data_dir_of(data)), cache));
    background_pass(shared, crate::OPEN_WAIT)
}

// Tests: `phone_shared_tests.rs`, over the pairing tests' helpers (`phone_sync_tests.rs`).
