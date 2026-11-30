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
//! listener and its offload host (T10.9a: it writes nothing and asks computers); and the cleanup
//! claims a recording and its cleanup hold, so a background run in a process with a screen sees
//! them ([`crate::phone_sync::PhoneSync::pass_in_background`]).
//!
//! Not made by a background run: the recovery of summary asks (`crate::start_ask_recovery`). It
//! is offload work (asking computers, each lookup on the wire), which the background pass takes up
//! only in T10.8vc, and it would run on a thread of its own past the worker's run, which Android
//! may freeze as soon as the run ends. It still runs once per process: a screen opened later in
//! the same process runs it from its setup.
//!
//! The data folder a background run is given is Android's `Context.dataDir`, which is what
//! Tauri's `app_data_dir()` resolves to on Android (no identifier is joined to it in Tauri 2.12:
//! `PathResolver::app_data_dir` with no override is `PathPlugin.getDataDir`, `activity.dataDir`),
//! so both entries open the same store; pinned against Tauri's own source by
//! `shared_background_data_folder_is_tauris_app_data_dir`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::finish_meeting::Cleaning;
use crate::phone_sync::{Background, PhoneSync, SyncEvent};
use crate::{Opener, PhoneError, Spawn, StoreSlot};

/// What the web view hears of a sync tick (set by the screen's setup).
pub type Emit = Arc<dyn Fn(&SyncEvent) + Send + Sync>;

/// The process-wide state (module docs).
pub struct Shared {
    /// The store, opened on its own thread with recovery first.
    pub(crate) slot: Arc<StoreSlot>,
    /// The sync host: `None` on a build without the phone's vault (off Android).
    pub(crate) sync: Option<Arc<PhoneSync>>,
    /// The meetings that record or are cleaned up now.
    pub(crate) cleaning: Arc<Cleaning>,
    /// Who in the web view hears a tick: none until a screen's setup gives one.
    emit: Arc<Mutex<Option<Emit>>>,
}

impl Shared {
    /// Makes the state: the sync host's listeners and offload host set before anything can start
    /// it, then the store's open (with `open`, on a thread `spawn` starts). `shared_notes` is the
    /// folder a pulled meeting deletion sweeps.
    pub(crate) fn new(
        open: Opener,
        sync: Option<Arc<PhoneSync>>,
        shared_notes: Option<PathBuf>,
        spawn: Spawn,
    ) -> Self {
        let slot = Arc::new(StoreSlot::default());
        let emit: Arc<Mutex<Option<Emit>>> = Arc::default();
        if let Some(sync) = &sync {
            let heard = Arc::clone(&emit);
            let open_slot = Arc::clone(&slot);
            sync.hear_changes(
                Arc::new(move |e: &SyncEvent| {
                    let emit = heard.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    if let Some(emit) = emit {
                        emit(e);
                    }
                }),
                shared_notes,
                Arc::new(move || open_slot.services(Duration::ZERO).ok()),
            );
            // What a tick says of damaged rows, and the end of a Repair (T10.8e2b).
            sync.hear_damage(crate::damage_listener(Arc::clone(&slot)));
            // Summaries (T10.9a): the phone writes none; it goes on with a run a computer handed
            // back and declines anything asked of it.
            let open_slot = Arc::clone(&slot);
            sync.ask_computers(
                Arc::new(move || open_slot.services(Duration::ZERO).ok()),
                spawn,
            );
        }
        crate::start_opening_with(&slot, open, spawn);
        Self {
            slot,
            sync,
            cleaning: Arc::default(),
            emit,
        }
    }

    /// The web view's listener of sync ticks, from now on (the screen's setup).
    pub(crate) fn emit(&self, emit: Emit) {
        *self.emit.lock().unwrap_or_else(PoisonError::into_inner) = Some(emit);
    }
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

/// The state as the phone makes it: the store in `data`, recovery first, the sync host over
/// the Android Keystore vault (none off Android), the shared notes under `cache`.
pub(crate) fn production(data: Result<PathBuf, PhoneError>, cache: Option<&Path>) -> Shared {
    #[cfg(target_os = "android")]
    let sync = Some(Arc::new(PhoneSync::on_phone()));
    #[cfg(not(target_os = "android"))]
    let sync = None;
    Shared::new(
        crate::opener(data, crate::RECOVER),
        sync,
        cache.map(|c| c.join(crate::vault_folder::SHARED_NOTES_DIR)),
        crate::spawn_named,
    )
}

/// The data folder a background run opens, from Android's `Context.dataDir`: the same folder
/// (module docs).
#[must_use]
pub fn app_data_dir_of(data_dir: &Path) -> PathBuf {
    data_dir.to_path_buf()
}

/// What only a screen adds (module docs), on threads `spawn` starts: the web view's listener of
/// sync ticks, the screen lifecycle (sync while the screen is in front, once the store opened),
/// the start-up damage scan and the recovery of summary asks.
pub(crate) fn attach_screen(shared: &Shared, emit: Emit, spawn: Spawn) {
    shared.emit(emit);
    if let Some(sync) = &shared.sync {
        let open = Arc::clone(&shared.slot);
        sync.run_with_screen(Box::new(move || crate::store_ready(&open)), spawn);
    }
    crate::start_damage_scan(&shared.slot, spawn);
    if let Some(sync) = &shared.sync {
        // Summary asks a cleanup did not reach (T10.9a), once the store has opened.
        crate::start_ask_recovery(&shared.slot, sync.computers_only(), spawn);
    }
}

/// One background run over `shared`: waits at most `wait` for the store, then one bounded pass
/// ([`PhoneSync::pass_in_background`]). Off when this build has no sync; run again later when the
/// store did not open in time or could not be opened.
pub(crate) fn background_pass(shared: &Shared, wait: Duration) -> Background {
    let Some(sync) = &shared.sync else {
        return Background::Off;
    };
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
    let shared = SHARED.get_or_init(|| production(Ok(app_data_dir_of(data)), cache));
    background_pass(shared, crate::OPEN_WAIT)
}

// Tests: `phone_shared_tests.rs`, over the pairing tests' helpers (`phone_sync_tests.rs`).
