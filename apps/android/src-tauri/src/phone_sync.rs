//! Pairing and the phone's Sync screen (T10.8d, PLAN D26): the phone joins a vault that one of
//! the person's computers set up, with that computer's pairing code; it lists the vault's
//! devices, switches voiceprint and Dictionary sync, and removes itself. Setting up the first
//! device stays on the desktop.
//!
//! The phone's second network user (the model downloader in `android_models.rs` is the first):
//! every request here goes through the runtime's one sync client, whose `earshot-net` allowlist
//! is exactly the relay address the person typed or paired with, `https://` only (`http://`
//! only to a loopback address, which tests use), by the desktop's own address rule
//! (`earshot_runtime::sync::check_address`). `network_scan` pins this file as the only one that
//! names the sync entry points.
//!
//! The commands go through the runtime functions the desktop's Sync page uses
//! (`SyncHost::join_unless_set_up`, the desktop's join with a pairing code behind a set-up check
//! taken under the host's lifecycle lock; `SyncHost::remove_this_device` and `list_devices`;
//! `set_sync_voiceprints`; `set_sync_dictionary`, which runs `vocabulary::syncing_turned_on_tx`),
//! under the desktop's command names and result types, with the phone's words
//! ([`Wording::Phone`]). The vault key and token go only to the vault (Android Keystore on the
//! phone, `earshot-keystore-android`); no answer carries them or the pairing code, which is held
//! in a [`TypedCode`] from the moment the command receives it and wiped whenever it is dropped,
//! whatever happens.
//!
//! Since T10.8e sync runs while Earshot's screen is in front, never as a standing background job
//! (D26): [`SyncLifecycle`] starts the host's thread when the screen comes to the front (Android's
//! `onResume`, or the window gaining focus, which a newly made activity gives where Tauri drops
//! its first `onResume`) and sync is on and set up, and says gone and stops it when the screen
//! leaves (`onPause`) or the app closes. Whether the screen is in front is all it reads: a
//! recording's foreground service keeps the process alive with no screen, and the process alive
//! is not a reason to sync. Every host call that takes its lifecycle lock (a join or a removal
//! holds it across requests) runs on the lifecycle's own thread, never on Android's main thread,
//! which only records what it heard. The two kind switches ask a running thread for a tick now.
//! What a tick brought reaches the screen as ids only ([`SyncEvent`]), and a pulled meeting
//! deletion sweeps the shared notes ([`sweep_shared_notes`]). No summary offload (T10.9).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use earshot_runtime::Services;
use earshot_runtime::sync::{
    Join, SyncChanges, SyncHost, SyncProblem, SyncTiming, SyncVault, check_address,
};
use earshot_views::sync::{
    SyncDeviceView, SyncView, Wording, address_copy_in, command_copy_in, device_view, view_in,
};
use serde::Serialize;
use zeroize::Zeroize;

use crate::PhoneError;

/// How long leaving the screen waits for the gone presence, at most (a judgement, the desktop's
/// sleep wait: Android may freeze a process with no screen a few seconds after it leaves).
pub const HIDDEN_GONE_WAIT: Duration = Duration::from_millis(1500);

/// How long closing the app waits on Android's main thread for the lifecycle's thread to have
/// said gone, at most ([`HIDDEN_GONE_WAIT`] and a margin).
pub const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// The name of the lifecycle's thread.
pub const LIFECYCLE_THREAD: &str = "earshot-sync-screen";

/// The event the screen hears what a tick brought by (the desktop's `sync-event`).
pub const SYNC_EVENT: &str = "sync-event";

/// What sync brought to this phone, as the screen hears it: the desktop's `SyncEvent` (its
/// fields and their meaning, pinned against the shared bindings by key name), ids only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncEvent {
    /// Meeting ids.
    pub meetings: Vec<String>,
    /// A person changed: the open meeting is read again even when it is not named.
    pub people: bool,
}

/// The screen's event for what a tick changed: ids only.
#[must_use]
pub fn sync_event(changes: &SyncChanges) -> SyncEvent {
    SyncEvent {
        meetings: changes.meetings.iter().map(ToString::to_string).collect(),
        people: changes.people,
    }
}

/// Deletes every entry of `dir` (the shared notes folder, `cacheDir/shared-notes`): each share's
/// subfolder whole, since their names carry no meeting id, so a note of a meeting deleted on
/// another device does not outlive it here (T10.5's rule). A share in progress loses its file
/// and says it could not be written. Returns how many entries went; a missing folder is none.
pub fn sweep_shared_notes(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut gone = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let removed = if entry.file_type().is_ok_and(|t| t.is_dir()) {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if removed.is_ok() {
            gone += 1;
        }
    }
    gone
}

/// Whether any of `meetings` reads deleted here (a pulled meeting tombstone).
fn any_deleted(services: &Services, meetings: &[earshot_core::identity::EntityId]) -> bool {
    let store = services.store();
    meetings
        .iter()
        .any(|m| store.meeting_reads_deleted(*m).unwrap_or(false))
}

/// Whether Earshot's screen is in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// In front (`onResume`, or the window gained focus).
    Shown,
    /// Not in front (`onPause`), or the app is closing.
    Hidden,
}

/// What the lifecycle's thread does when the screen changes (a seam: tests record the calls).
pub trait ScreenSteps: Send + Sync + 'static {
    /// The screen is in front: sync starts unless it runs. `still_shown` says whether that is
    /// still so after a wait (the store opening).
    fn shown(&self, still_shown: &dyn Fn() -> bool);
    /// The screen left: say gone (at most [`HIDDEN_GONE_WAIT`]) and stop.
    fn hidden(&self);
}

/// The host's steps: the only callers of its thread calls on the phone.
struct HostSteps {
    sync: Arc<SyncHost>,
    services: Box<dyn Fn() -> Option<Services> + Send + Sync>,
}

impl ScreenSteps for HostSteps {
    fn shown(&self, still_shown: &dyn Fn() -> bool) {
        if self.sync.running() {
            return;
        }
        let Some(services) = (self.services)() else {
            return;
        };
        if still_shown() {
            self.sync.start_if_on(&services);
        }
    }

    fn hidden(&self) {
        self.sync.say_gone_within(HIDDEN_GONE_WAIT);
        self.sync.stop_soon();
    }
}

struct LifeState {
    screen: Screen,
    /// Changes heard so far.
    asked: u64,
    /// Changes the thread has acted on.
    done: u64,
    /// Whether the thread runs.
    worker: bool,
    /// The lifecycle was dropped: the thread ends.
    ended: bool,
}

struct Life {
    state: Mutex<LifeState>,
    changed: Condvar,
    steps: Arc<dyn ScreenSteps>,
    spawn: crate::Spawn,
}

impl Life {
    fn lock(&self) -> std::sync::MutexGuard<'_, LifeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Starts and stops sync with the screen (module docs). The screen's events only record what
/// was heard and wake the lifecycle's one thread, which acts on the latest: a quick hide and show
/// never leave two threads, and the last thing heard is what holds.
pub struct SyncLifecycle(Arc<Life>);

impl SyncLifecycle {
    /// A lifecycle over `steps`, its thread started by `spawn`. The screen starts in front (the
    /// app opens on its screen and Tauri drops that first `onResume`), so sync starts once
    /// `steps` can.
    #[must_use]
    pub fn new(steps: Arc<dyn ScreenSteps>, spawn: crate::Spawn) -> Self {
        let life = Arc::new(Life {
            state: Mutex::new(LifeState {
                screen: Screen::Shown,
                asked: 0,
                done: 0,
                worker: false,
                ended: false,
            }),
            changed: Condvar::new(),
            steps,
            spawn,
        });
        let lifecycle = Self(life);
        lifecycle.set(Screen::Shown);
        lifecycle
    }

    /// The screen is now `screen`. Never waits: safe on Android's main thread.
    pub fn set(&self, screen: Screen) {
        let life = &self.0;
        let mut s = life.lock();
        s.screen = screen;
        s.asked += 1;
        if !s.worker {
            let worker = Arc::clone(life);
            s.worker = (life.spawn)(LIFECYCLE_THREAD, Box::new(move || work(&worker))).is_ok();
        }
        drop(s);
        life.changed.notify_all();
    }

    /// Acts on the screen as it is again (after a join: sync starts if the screen is in front).
    pub fn again(&self) {
        let screen = self.0.lock().screen;
        self.set(screen);
    }

    /// The app is closing: the screen is hidden, and this waits at most `wait` for the thread to
    /// have said gone. Returns whether it did.
    pub fn close(&self, wait: Duration) -> bool {
        self.set(Screen::Hidden);
        self.settled(wait)
    }

    /// Waits at most `wait` until the thread has acted on everything heard; whether it has.
    pub fn settled(&self, wait: Duration) -> bool {
        let life = &self.0;
        let deadline = Instant::now() + wait;
        let mut s = life.lock();
        let target = s.asked;
        while s.done < target {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !s.worker {
                return false;
            }
            s = life
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    /// The screen as last heard.
    #[must_use]
    pub fn screen(&self) -> Screen {
        self.0.lock().screen
    }
}

impl Drop for SyncLifecycle {
    fn drop(&mut self) {
        self.0.lock().ended = true;
        self.0.changed.notify_all();
    }
}

/// The lifecycle's thread: acts on the latest screen until the lifecycle is dropped.
fn work(life: &Arc<Life>) {
    loop {
        let (screen, ticket) = {
            let mut s = life.lock();
            while s.done == s.asked && !s.ended {
                s = life.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
            if s.ended {
                return;
            }
            (s.screen, s.asked)
        };
        let acted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match screen {
            Screen::Shown => life.steps.shown(&|| life.lock().screen == Screen::Shown),
            Screen::Hidden => life.steps.hidden(),
        }));
        if acted.is_err() {
            eprintln!("earshot-android: a sync screen step panicked");
        }
        life.lock().done = ticket;
        life.changed.notify_all();
    }
}

/// The error kind of a sync problem (the desktop's `sync_settings::SYNC_ERROR_KIND`).
pub const SYNC_ERROR_KIND: &str = "sync";

/// The error kind of an address the rule refuses (the desktop's `IpcError::invalid`).
pub const INVALID_KIND: &str = "invalid_setting";

/// The error kind of a join on a phone that is paired.
pub const ALREADY_PAIRED_KIND: &str = "already_paired";

/// What a join on a phone that is paired is told (`phone.already_paired` in
/// `fixtures/ui/sync_copy_cases.json`).
pub const ALREADY_PAIRED_COPY: &str =
    "This phone is already paired. Remove it from sync first, then join again.";

/// What a sync command answers on a build without the phone's vault (off Android).
pub const SYNC_NOT_HERE_COPY: &str = "Sync works only on the phone.";

/// A pairing code as typed: wiped whenever it is dropped, on every path (the command's early
/// refusals included). `Debug` shows nothing of it.
pub struct TypedCode(String);

impl TypedCode {
    /// Holds `code`.
    #[must_use]
    pub fn new(code: String) -> Self {
        Self(code)
    }
}

impl Drop for TypedCode {
    fn drop(&mut self) {
        self.0.zeroize();
        #[cfg(test)]
        WIPES.with(|w| w.set(w.get() + 1));
    }
}

impl std::fmt::Debug for TypedCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TypedCode(..)")
    }
}

#[cfg(test)]
thread_local! {
    /// How many codes were wiped on this thread (tests).
    pub static WIPES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The phone's sync host over its vault, and the lifecycle that runs it with the screen.
pub struct PhoneSync {
    host: Arc<SyncHost>,
    life: OnceLock<SyncLifecycle>,
}

impl PhoneSync {
    /// A host over `vault` (Android Keystore on the phone, a fake in tests).
    #[must_use]
    pub fn new(vault: Arc<dyn SyncVault>) -> Self {
        Self::with_timing(vault, SyncTiming::default())
    }

    /// A host with other thread timings (tests).
    #[must_use]
    pub fn with_timing(vault: Arc<dyn SyncVault>, timing: SyncTiming) -> Self {
        Self {
            host: Arc::new(SyncHost::with_timing(vault, timing)),
            life: OnceLock::new(),
        }
    }

    /// The host over the phone's Android Keystore vault.
    #[cfg(target_os = "android")]
    #[must_use]
    pub fn on_phone() -> Self {
        Self::new(Arc::new(earshot_keystore_android::android::keystore_vault()))
    }

    /// Whether the host's sync thread runs.
    #[must_use]
    pub fn running(&self) -> bool {
        self.host.running()
    }

    /// Who hears what each tick brought, set before the first start: `emit` gets the screen's
    /// event, and a tick that pulled a meeting deletion sweeps `shared_notes` on a thread of its
    /// own (the store read and the deletes stay off the sync thread). `services` is the store
    /// once open.
    pub fn hear_changes(
        &self,
        emit: Arc<dyn Fn(&SyncEvent) + Send + Sync>,
        shared_notes: Option<PathBuf>,
        services: Arc<dyn Fn() -> Option<Services> + Send + Sync>,
    ) {
        self.host
            .set_change_listener(Arc::new(move |changes: &SyncChanges| {
                emit(&sync_event(changes));
                let Some(dir) = shared_notes.clone() else {
                    return;
                };
                if changes.meetings.is_empty() {
                    return;
                }
                let meetings = changes.meetings.clone();
                let services = Arc::clone(&services);
                let _ = std::thread::Builder::new()
                    .name("earshot-shared-sweep".into())
                    .spawn(move || {
                        if services().is_some_and(|s| any_deleted(&s, &meetings)) {
                            sweep_shared_notes(&dir);
                        }
                    });
            }));
    }

    /// Starts the lifecycle (once; later calls change nothing): sync runs with the screen from
    /// now on, the store taken from `services` when it is needed, the thread started by `spawn`.
    pub fn run_with_screen(
        &self,
        services: Box<dyn Fn() -> Option<Services> + Send + Sync>,
        spawn: crate::Spawn,
    ) {
        let steps = Arc::new(HostSteps {
            sync: Arc::clone(&self.host),
            services,
        });
        let _ = self.life.get_or_init(|| SyncLifecycle::new(steps, spawn));
    }

    /// The screen is now `screen` (Android's main thread; never waits).
    pub fn screen(&self, screen: Screen) {
        if let Some(life) = self.life.get() {
            life.set(screen);
        }
    }

    /// The app is closing: says gone, waiting at most `wait`.
    pub fn close(&self, wait: Duration) {
        if let Some(life) = self.life.get() {
            let _ = life.close(wait);
        }
    }

    /// The lifecycle, once started (tests).
    #[must_use]
    pub fn lifecycle(&self) -> Option<&SyncLifecycle> {
        self.life.get()
    }

    /// After a kind switch: a running thread ticks now, so the change goes out at once.
    fn tick_soon(&self) {
        self.host.nudge();
    }
}

fn sync_error(problem: SyncProblem) -> PhoneError {
    PhoneError::new(
        SYNC_ERROR_KIND,
        command_copy_in(problem, Wording::Phone),
        false,
    )
}

/// The Sync screen's view now.
///
/// # Errors
/// Fixed copy for a store or vault failure.
pub fn view(services: &Services, sync: &PhoneSync) -> Result<SyncView, PhoneError> {
    view_in(services, &sync.host, Wording::Phone).map_err(sync_error)
}

/// The vault's devices, from the relay.
///
/// # Errors
/// Fixed copy of the problem.
pub fn devices(services: &Services, sync: &PhoneSync) -> Result<Vec<SyncDeviceView>, PhoneError> {
    Ok(sync
        .host
        .list_devices(services)
        .map_err(sync_error)?
        .into_iter()
        .map(device_view)
        .collect())
}

/// Joins the vault of the relay at `address` with a pairing code shown on another device. The
/// code is wiped when `code` is dropped, here at the latest.
///
/// # Errors
/// Kind [`INVALID_KIND`] for an address the rule refuses, [`ALREADY_PAIRED_KIND`] on a phone
/// that is paired (nothing is sent either way); fixed copy of the problem.
pub fn join(
    services: &Services,
    sync: &PhoneSync,
    address: &str,
    code: TypedCode,
) -> Result<SyncView, PhoneError> {
    check_address(address)
        .map_err(|r| PhoneError::new(INVALID_KIND, address_copy_in(r, Wording::Phone), false))?;
    let joined = sync.host.join_unless_set_up(services, address, &code.0);
    drop(code);
    match joined.map_err(sync_error)? {
        Join::Joined => {
            // Sync starts now when the screen is in front (it is: the person just joined).
            if let Some(life) = sync.life.get() {
                life.again();
            }
            view(services, sync)
        }
        Join::AlreadySetUp => Err(PhoneError::new(
            ALREADY_PAIRED_KIND,
            ALREADY_PAIRED_COPY,
            false,
        )),
    }
}

/// Turns voiceprint sync on or off (off by default: biometric).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn set_voiceprints(
    services: &Services,
    sync: &PhoneSync,
    on: bool,
) -> Result<SyncView, PhoneError> {
    earshot_runtime::sync::set_sync_voiceprints(services, on).map_err(sync_error)?;
    sync.tick_soon();
    view(services, sync)
}

/// Turns Dictionary sync on or off (on by default; on makes rows for the words here).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn set_dictionary(
    services: &Services,
    sync: &PhoneSync,
    on: bool,
) -> Result<SyncView, PhoneError> {
    earshot_runtime::sync::set_sync_dictionary(services, on).map_err(sync_error)?;
    sync.tick_soon();
    view(services, sync)
}

/// Removes this phone from sync: the relay first, then the key, the token and the address.
/// Meetings stay. A removal that fails starts a sync thread again only when one was running (the
/// host's rule), so it never starts one with the screen away.
///
/// # Errors
/// Fixed copy of the problem; nothing is deleted when the relay cannot be told.
pub fn remove(services: &Services, sync: &PhoneSync) -> Result<SyncView, PhoneError> {
    sync.host.remove_this_device(services).map_err(sync_error)?;
    view(services, sync)
}

#[cfg(test)]
#[path = "phone_sync_tests.rs"]
mod tests;
