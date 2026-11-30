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
//! Since T10.8e sync runs while Earshot's screen is in front (D26; since T10.8va also in background
//! runs, below): [`SyncLifecycle`] starts the host's thread when the screen comes to the front
//! (Android's `onResume`) and sync is on and set up, and says gone and pauses it when the screen
//! leaves (`onPause`) or the app closes. Window focus is not read: it comes and goes with dialogs
//! and pickers, and a focus after an `onPause` could leave sync running behind a whole background
//! recording. Tauri drops only the first activity's first `onResume`, which the lifecycle covers by
//! starting with the screen in front; an activity recreated by a configuration change keeps its id,
//! so its `onResume` arrives. An activity created and never resumed (behind the lock screen) counts
//! as in front until its first `onPause`, so sync may run that long. Whether the screen is in front
//! is all it reads: a recording's foreground service keeps the process alive with no screen, and
//! the process alive is not a reason to sync. Every host call that takes its lifecycle lock (a join
//! or a removal holds it across requests) runs on the lifecycle's own thread, never on Android's
//! main thread, which only records what it heard. A hide is a pause ([`SyncHost::pause`]), not sync
//! turned off: gone is said once and nothing this phone asked is handed back. The two kind switches
//! ask a running thread for a tick now. What a tick brought reaches the screen as ids only
//! ([`SyncEvent`]), and a pulled meeting deletion sweeps the shared notes ([`sweep_shared_notes`]).
//!
//! Summaries (T10.9a, T10.10a, PLAN D19): the phone writes none with a model of its own. The
//! host's offload seam is set before the first start ([`PhoneSync::ask_computers`]): the
//! runtime's `offload::AskingHost`, which goes on with a meeting's run when a computer hands its
//! request back (the phone's writers, `phone_summaries::writers`, on a thread of its own under
//! the meeting's lease, stopped by the process's exit) and declines any request addressed to the
//! phone (`no_writer`). A meeting's cleanup asks through the same writers: its computers through
//! [`PhoneSync::computers_only`] (no writer built; each peer lookup bounded) and the one online
//! service. The names the other devices give themselves are kept in process
//! ([`PhoneSync::names`]): from the presence the sync thread reads, the Sync page's device list
//! and each lookup, so the meeting page's waiting banner names the computer with no request of
//! its own. Stop ([`stop_waiting`]) withdraws the request and asks a running thread for a tick; its
//! command is registered with the banner that calls it (T10.9b: the phone tour requires every
//! registered command to be reached by the UI).
//!
//! One exception, T10.8g (the owner, 2026-11-30): once a meeting's cleanup ends, one bounded
//! pass ([`PhoneSync::pass_after_cleanup`], the host's `pass_within`) sends what the meeting made, on
//! the cleanup's own thread, stopping when its tick ends or after [`AFTER_MEETING_LIMIT`] of time
//! awake, whichever comes first; what it did not send waits for the next time the screen is in
//! front. It is the cleanup's window, not a new one: no foreground service or wake lock is held
//! for it (the microphone's service ended with the recording, so the cleanup itself runs under
//! none), and leaving the screen does what it does to the cleanup: nothing stops either, and
//! Android may freeze or end the process with no screen, which stops both (a pass frozen past its
//! limit stops when it thaws). With the screen in front the running thread does the work instead
//! (asked for a tick now); with sync off or the phone not paired nothing runs. The wire is bounded
//! as well as the wait: every hop of a request, redirects included, is given at most the time
//! left, read again before each hop, so a request ends by the limit; nothing is sent once the
//! limit has come, and a page pulled after it is not applied. What the pass pulls reaches
//! [`PhoneSync::hear_changes`]'s listener as a thread's tick does. A Finish (T10.4m) runs no pass:
//! it is started from the meeting page, so the app is open and its sync thread does the work.
//!
//! Background runs (T10.8va, the owner, 2026-11-30, overriding T10.8e's "never as a standing
//! background job"): a WorkManager worker (T10.8vb) runs [`PhoneSync::pass_in_background`] about
//! every 15 minutes, one bounded pass of at most [`BACKGROUND_LIMIT`] through the same one call of
//! the host's pass as the pass after a meeting, in the process's shared state
//! (`crate::phone_shared`), so a process WorkManager started with no screen has one store and one
//! host too. It sends nothing while a meeting records or is cleaned up; with the screen's thread
//! running it leaves the work to it; the screen coming to the front takes a run over. The pass
//! after a meeting that finds a background run on its way waits for it within its own limit and
//! then passes once more itself. Since T10.8vc the background pass, unlike the pass after a
//! meeting, also runs summary offload's step after its tick, through the host's own call
//! (`SyncHost::pass_offloading_within`) and the offload host set above, so a computer's claim,
//! decline or hand-back moves the phone's summary on while Earshot is in the background; a
//! continuation it starts going online finds the background pass on its way, waits for it
//! (which pushed the rows) and passes once more before its first request.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use earshot_core::identity::DeviceId;
use earshot_runtime::Services;
use earshot_runtime::offload::{AskingHost, ComputersAndOnline, ComputersOnly};
use earshot_runtime::sync::{
    Heard, Join, PassOutcome, PresenceListener, SyncChanges, SyncHost, SyncProblem, SyncTiming,
    SyncVault, check_address,
};
use earshot_views::summary_order::{Named, StepContext, stop_copy};
use earshot_views::sync::{
    SyncDeviceView, SyncView, Wording, address_copy_in, command_copy_in, device_name_refusal,
    device_view, view_in,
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

/// How long a join waits for the lifecycle to have started sync before it answers (a judgement:
/// the start only spawns the thread).
pub const JOIN_START_WAIT: Duration = Duration::from_secs(5);

/// How long the pass after a meeting may take, at most, in time awake (T10.8g). A judgement: the
/// owner's "about 60 s" (2026-11-30), against T10.8a's computed 5 s best and about 25 s worst for
/// pushing a one-hour meeting.
pub const AFTER_MEETING_LIMIT: Duration = Duration::from_secs(60);

/// How long a background pass may take, at most, in time awake (T10.8va). A judgement: twice
/// the pass after a meeting, so a backlog of a few meetings (T10.8a: about 25 s worst for pushing
/// one hour) and a pull fit, and with the store's [`crate::OPEN_WAIT`] before it (180 s in all)
/// it stays well inside WorkManager's ten minutes for one run. What it does not send waits for
/// the next run (about 15 minutes) or the screen.
pub const BACKGROUND_LIMIT: Duration = Duration::from_secs(120);

/// How often the pass after a meeting looks whether a pass already on its way has ended.
const PASS_WAIT_LOOK: Duration = Duration::from_millis(20);

/// What a background pass tells its worker (T10.8va; the worker, T10.8vb, maps it to its result).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Background {
    /// Nothing more to do this run: the pass ended, the screen's thread or another pass does the
    /// work, or a meeting records or is cleaned up (the next run passes).
    Done,
    /// The store, the relay or the limit stopped it: run again later.
    Retry,
    /// Sync is off or the phone is not paired: the worker can stop asking.
    Off,
}

impl Background {
    /// The number the JNI entry answers with (`BackgroundSync.nativePass`).
    #[must_use]
    pub const fn code(self) -> i32 {
        match self {
            Self::Done => 0,
            Self::Retry => 1,
            Self::Off => 2,
        }
    }

    /// What `outcome`, a pass's, tells the worker.
    #[must_use]
    pub const fn of(outcome: PassOutcome) -> Self {
        match outcome {
            PassOutcome::Off => Self::Off,
            // The screen's thread, or the pass after a meeting, does the work; a thread started
            // during the pass took it over.
            PassOutcome::ThreadRunning
            | PassOutcome::AlreadyPassing
            | PassOutcome::TakenOver
            | PassOutcome::Done(Ok(())) => Self::Done,
            PassOutcome::Done(Err(_)) | PassOutcome::LimitReached | PassOutcome::NotStarted => {
                Self::Retry
            }
        }
    }
}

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
/// another device does not outlive it here (T10.5's rule). A share still being written loses its
/// file and says it could not be written; a share the share sheet already handed to another app
/// leaves that app with a missing file, and Earshot says nothing of it. Returns how many entries
/// went; a missing folder is none.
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
    /// In front (`onResume`, and at the app's start).
    Shown,
    /// Not in front (`onPause`), or the app is closing.
    Hidden,
}

/// What the lifecycle's thread does when the screen changes (a seam: tests record the calls).
pub trait ScreenSteps: Send + Sync + 'static {
    /// The screen is in front: sync starts unless it runs. `still_shown` says whether that is
    /// still so after a wait (the store opening).
    fn shown(&self, still_shown: &dyn Fn() -> bool);
    /// The screen left: say gone (at most [`HIDDEN_GONE_WAIT`]) and pause.
    fn hidden(&self);
}

/// The store as a start finds it.
pub enum StoreReady {
    /// Open.
    Open(Services),
    /// Still opening (a long migration): asked again.
    StillOpening,
    /// Its open failed (and has not been started again yet): looked at again, since a later
    /// entry may start it again (T10.8va); the look waits for a change.
    Failed,
}

/// The host's steps: the only callers of its thread calls on the phone.
struct HostSteps {
    sync: Arc<SyncHost>,
    /// The store, waiting a short while for it (production: [`STORE_LOOK`] at a time).
    services: Box<dyn Fn() -> StoreReady + Send + Sync>,
}

/// How long a start waits for the store at a time before it looks at the screen again.
pub const STORE_LOOK: Duration = Duration::from_secs(5);

impl ScreenSteps for HostSteps {
    /// Waits for the store as long as the screen stays in front, so a store still opening when
    /// the screen came forward, or one whose failed open another entry starts again (T10.8va),
    /// still starts sync once it opens. A hide heard meanwhile is acted on
    /// within one [`STORE_LOOK`]. A hide that lands between the last `still_shown` and the start
    /// lets the new thread run until that hide's pause, which may let one tick go out.
    fn shown(&self, still_shown: &dyn Fn() -> bool) {
        if self.sync.running() {
            return;
        }
        loop {
            if !still_shown() {
                return;
            }
            match (self.services)() {
                StoreReady::Open(services) => {
                    if still_shown() {
                        self.sync.start_if_on(&services);
                    }
                    return;
                }
                // A failed open may be started again by a later entry (T10.8va).
                StoreReady::StillOpening | StoreReady::Failed => {}
            }
        }
    }

    fn hidden(&self) {
        self.sync.say_gone_within(HIDDEN_GONE_WAIT);
        self.sync.pause();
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
    known: Arc<Known>,
    /// Whether the background sync work is enqueued (T10.8vb): the process's own on the phone.
    work: Arc<crate::background_work::BackgroundWork>,
    /// How many times the pass after a meeting found a pass on its way and waited (tests' witness).
    #[cfg(test)]
    waited: std::sync::atomic::AtomicU64,
}

/// What the phone has heard its other devices say of themselves (T10.9a, the desktop's
/// `offload::COMPUTERS`): in process only, never stored.
#[derive(Debug, Default)]
struct Known(Mutex<BTreeMap<DeviceId, Named>>);

impl Known {
    /// Remembers `device`; whether its name is new or changed. A writer kind or model place is
    /// kept as heard (a device that stops offering loses them).
    fn remember(
        &self,
        device: DeviceId,
        name: Option<String>,
        writer: Option<earshot_runtime::offload::WriterKind>,
        place: Option<earshot_runtime::sync::ModelPlace>,
    ) -> bool {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let known = all.entry(device).or_default();
        let renamed = name.is_some() && known.name != name;
        if name.is_some() {
            known.name = name;
        }
        known.writer = writer;
        known.place = place;
        renamed
    }

    /// The devices of `heard` whose name was new or changed.
    fn hear(&self, heard: &[Heard]) -> Vec<DeviceId> {
        heard
            .iter()
            .filter(|h| self.remember(h.device, h.name.clone(), h.writer_kind, h.model_place))
            .map(|h| h.device)
            .collect()
    }

    fn names(&self) -> BTreeMap<DeviceId, Named> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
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
        let host = Arc::new(SyncHost::with_timing(vault, timing));
        let known = Arc::new(Known::default());
        // The names the other devices give themselves, whenever the thread reads presence for its
        // own work, heard before any start.
        host.set_presence_listener(Self::listener_of(&known));
        Self {
            host,
            life: OnceLock::new(),
            known,
            work: Arc::default(),
            #[cfg(test)]
            waited: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn listener_of(known: &Arc<Known>) -> PresenceListener {
        let known = Arc::clone(known);
        Arc::new(move |heard: &[Heard]| known.hear(heard))
    }

    /// The names this phone has heard its other devices give themselves (module docs).
    #[must_use]
    pub fn names(&self) -> BTreeMap<DeviceId, Named> {
        self.known.names()
    }

    /// The computer steps of the phone's writers (T10.9a; T10.10a wraps them with the online
    /// service in `phone_summaries::writers`): no writer built, each peer lookup bounded, what
    /// each lookup hears kept in [`Self::names`].
    #[must_use]
    pub fn computers_only(&self) -> ComputersOnly {
        ComputersOnly::new(self.host.vault(), Some(Self::listener_of(&self.known)))
    }

    /// Makes the phone an offload host that writes for no other device (T10.9a, module docs),
    /// before the first start: a hand-back goes on with `writers` (the phone's, T10.10a:
    /// `phone_summaries::writers`) on a thread `spawn` starts, over the store `services` gives
    /// once open, each cancelled by `stop` (the app's exit); a request addressed to the phone is
    /// declined.
    pub fn ask_computers(
        &self,
        services: Arc<dyn Fn() -> Option<Services> + Send + Sync>,
        writers: ComputersAndOnline,
        spawn: earshot_runtime::offload::Spawn,
        stop: earshot_core::asr::CancelToken,
    ) {
        let host = AskingHost::new(services, writers, spawn).stopped_by(stop);
        self.host.set_offload_host(Arc::new(host));
    }

    /// The host over the phone's Android Keystore vault.
    #[cfg(target_os = "android")]
    #[must_use]
    pub fn on_phone() -> Self {
        let mut sync = Self::new(Arc::new(earshot_keystore_android::android::keystore_vault()));
        sync.work = Arc::clone(crate::background_work::process());
        sync
    }

    /// Whether the host's sync thread runs.
    #[must_use]
    pub fn running(&self) -> bool {
        self.host.running()
    }

    /// Who hears what each tick brought, set before the first start: `emit` gets the screen's
    /// event, and a tick that pulled a meeting deletion sweeps the folder `shared_notes` names
    /// at that tick (T10.8va: a screen may name it after a background run made the host) on a
    /// thread of its own (the store read and the deletes stay off the sync thread). `services`
    /// is the store once open.
    pub fn hear_changes(
        &self,
        emit: Arc<dyn Fn(&SyncEvent) + Send + Sync>,
        shared_notes: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
        services: Arc<dyn Fn() -> Option<Services> + Send + Sync>,
    ) {
        self.host
            .set_change_listener(Arc::new(move |changes: &SyncChanges| {
                emit(&sync_event(changes));
                let Some(dir) = shared_notes() else {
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

    /// Who hears what each tick says of damaged rows here and the end of a Repair (T10.8e2b),
    /// set before the first start, as the desktop does: threads started from now on tell it.
    pub fn hear_damage(&self, listener: earshot_runtime::sync::DamageListener) {
        self.host.set_damage_listener(listener);
    }

    /// Details' view of damaged items over this phone's sync (T10.8e2b,
    /// `earshot_views::damage::details`).
    ///
    /// # Errors
    /// The shared [`DamageError`](earshot_views::damage::DamageError); the caller words it.
    pub fn damage_details<E: From<earshot_views::damage::DamageState> + 'static>(
        &self,
        scans: &earshot_views::damage::Scans<E>,
    ) -> Result<earshot_views::damage::DamagedView, earshot_views::damage::DamageError> {
        earshot_views::damage::details(scans, &self.host)
    }

    /// Starts a Repair from sync (T10.8e2b, `earshot_views::damage::repair`) and asks a running
    /// sync thread for a tick now; it never starts one, because only the screen lifecycle does.
    ///
    /// # Errors
    /// The shared [`DamageError`](earshot_views::damage::DamageError); the caller words it.
    pub fn start_repair<E: From<earshot_views::damage::DamageState> + 'static>(
        &self,
        scans: &earshot_views::damage::Scans<E>,
    ) -> Result<(), earshot_views::damage::DamageError> {
        earshot_views::damage::repair(scans, &self.host, |_| self.tick_soon())
    }

    /// Starts the lifecycle (once; later calls change nothing): sync runs with the screen from
    /// now on, the store taken from `services` when it is needed, the thread started by `spawn`.
    pub fn run_with_screen(
        &self,
        services: Box<dyn Fn() -> StoreReady + Send + Sync>,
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

    /// A meeting's cleanup has ended (T10.8g, module docs): one bounded pass, waited for on the
    /// calling thread (the cleanup's) for at most [`AFTER_MEETING_LIMIT`] of time awake.
    pub fn pass_after_cleanup(&self, services: &Services) -> PassOutcome {
        self.pass_after_cleanup_on(services, &earshot_proc::AwakeClock::system())
    }

    /// [`Self::pass_after_cleanup`] on `clock` (tests move a hand clock).
    ///
    /// A pass already on its way (a background run, T10.8va) would otherwise make this one send
    /// nothing: it waits for that pass to end, within the same [`AFTER_MEETING_LIMIT`] of time
    /// awake, then passes once more itself with the time left. A pass still on its way when the
    /// limit comes leaves this one answering [`PassOutcome::AlreadyPassing`].
    pub fn pass_after_cleanup_on(
        &self,
        services: &Services,
        clock: &earshot_proc::AwakeClock,
    ) -> PassOutcome {
        let begun = clock.now();
        let first = self.pass(services, AFTER_MEETING_LIMIT, clock);
        if first != PassOutcome::AlreadyPassing {
            return first;
        }
        #[cfg(test)]
        self.waited
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        loop {
            let left = AFTER_MEETING_LIMIT.saturating_sub(clock.since(begun));
            if left.is_zero() {
                return PassOutcome::AlreadyPassing;
            }
            if !self.host.passing() {
                return self.pass(services, left, clock);
            }
            std::thread::sleep(PASS_WAIT_LOOK.min(left));
        }
    }

    /// One bounded pass of the host's: the phone's one call of it. No offload step: the pass
    /// after a meeting follows the cleanup's own ask, and the push before an online summary
    /// runs inside a summary run.
    fn pass(
        &self,
        services: &Services,
        limit: Duration,
        clock: &earshot_proc::AwakeClock,
    ) -> PassOutcome {
        self.host.pass_within(services, limit, clock)
    }

    /// One bounded pass of the host's with summary offload's step after its tick (T10.8vc): the
    /// phone's one call of it, the background run's.
    fn pass_offloading(
        &self,
        services: &Services,
        limit: Duration,
        clock: &earshot_proc::AwakeClock,
    ) -> PassOutcome {
        self.host.pass_offloading_within(services, limit, clock)
    }

    /// A background run (T10.8va, the worker's): one bounded pass of at most
    /// [`BACKGROUND_LIMIT`] of time awake, with the offload step after its tick (T10.8vc: claims,
    /// hand-backs and their continuations, through the host `Self::ask_computers` set), unless a
    /// meeting records or is cleaned up now
    /// (`cleaning` holds a claim), when it does nothing and says [`Background::Done`]: the
    /// recording and its cleanup are never competed with, and the cleanup's own pass sends what
    /// the meeting made. A claim made after the look does not stop the pass; that meeting's pass
    /// after its cleanup waits for this one ([`Self::pass_after_cleanup`]). The screen coming to
    /// the front during the pass takes it over (its thread's start tells the pass to stop).
    pub fn pass_in_background(
        &self,
        services: &Services,
        cleaning: &crate::finish_meeting::Cleaning,
    ) -> Background {
        self.pass_in_background_on(services, cleaning, &earshot_proc::AwakeClock::system())
    }

    /// [`Self::pass_in_background`] on `clock` (tests move a hand clock).
    pub fn pass_in_background_on(
        &self,
        services: &Services,
        cleaning: &crate::finish_meeting::Cleaning,
        clock: &earshot_proc::AwakeClock,
    ) -> Background {
        if cleaning.any() {
            return Background::Done;
        }
        let outcome = self.pass_offloading(services, BACKGROUND_LIMIT, clock);
        // The host answers Off also when the store or the vault could not be read (a Keystore
        // not ready, or failing for a moment): the worker would then stop asking on a paired
        // phone. Off stands only on a positive reading; anything else is run again later.
        if outcome == PassOutcome::Off && !self.positively_off(services) {
            return Background::Retry;
        }
        Background::of(outcome)
    }

    /// Whether sync reads off, or this phone reads as not paired (the vault read, and absent);
    /// false when either could not be read.
    fn positively_off(&self, services: &Services) -> bool {
        self.background_wanted(services) == Some(false)
    }

    /// Whether this phone is paired with sync on, so background sync should be enqueued
    /// (T10.8vb): `Some(false)` when sync reads off or the phone reads as not paired, `Some(true)`
    /// when both read as on, `None` when either could not be read.
    pub fn background_wanted(&self, services: &Services) -> Option<bool> {
        wanted_of(&self.host, services)
    }

    /// A state change (`crate::background_work`): on a thread of its own (the caller never waits),
    /// schedules or cancels the background sync work as this phone's state then reads, and once
    /// more after `background_work::RETRY_WAIT` when the reading fails. The thread, when it
    /// started (tests join it).
    pub fn refresh_background(&self, services: &Services) -> Option<std::thread::JoinHandle<()>> {
        let host = Arc::clone(&self.host);
        let services = services.clone();
        self.work.refresh_soon(
            Arc::new(move || wanted_of(&host, &services)),
            crate::background_work::RETRY_WAIT,
        )
    }
    /// The decisions this host's refreshes go through (tests attach a fake seam).
    #[must_use]
    pub fn background_work(&self) -> &Arc<crate::background_work::BackgroundWork> {
        &self.work
    }

    /// How many times the pass after a meeting waited for a pass on its way (tests).
    #[cfg(test)]
    pub fn waited_for_pass(&self) -> u64 {
        self.waited.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the pass after a meeting is still on its way (tests).
    #[must_use]
    pub fn passing(&self) -> bool {
        self.host.passing()
    }

    /// After a local change that goes out through the outbox (a kind switch, a withdrawn
    /// request): a running thread ticks soon, so it goes out at once. A tick sends no presence.
    fn tick_soon(&self) {
        self.host.nudge();
    }
}

pub(crate) fn sync_error(problem: SyncProblem) -> PhoneError {
    PhoneError::new(
        SYNC_ERROR_KIND,
        command_copy_in(problem, Wording::Phone),
        false,
    )
}

/// [`PhoneSync::background_wanted`] over `host`'s vault.
fn wanted_of(host: &SyncHost, services: &Services) -> Option<bool> {
    let settings = {
        let db = services.store();
        earshot_runtime::sync::sync_settings(&db)
    };
    match settings {
        Ok(s) if !s.on => Some(false),
        Ok(_) => host.vault().has().ok(),
        Err(_) => None,
    }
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
    let listed = sync.host.list_devices(services).map_err(sync_error)?;
    // What each says of itself names it on the meeting page too (T10.9a).
    for d in listed.iter().filter(|d| !d.this_device) {
        sync.known
            .remember(d.device, d.name.clone(), d.writer_kind, d.model_place);
    }
    Ok(listed.into_iter().map(device_view).collect())
}

/// The waiting banner's Stop (T10.9a, the desktop's `stop_waiting_summary`): withdraws this
/// phone's request and ends the run waiting on it (`summary_order::run::stop_waiting`), then asks
/// a running sync thread for a tick, so the withdrawal goes out at once. `None` when it stopped;
/// else the desktop's fixed copy saying why nothing was stopped.
///
/// # Errors
/// An unknown id or deleted meeting, a busy meeting; fixed copy of a store failure.
pub fn stop_waiting(
    services: &Services,
    sync: &PhoneSync,
    meeting: &str,
) -> Result<Option<String>, PhoneError> {
    use earshot_runtime::summary_order::run::StopAnswer;
    let meeting = crate::parse_id(meeting)?;
    let answer =
        earshot_runtime::summary_order::run::stop_waiting(services, meeting).map_err(|e| {
            crate::speaker_error(
                earshot_views::ViewError::Runtime(e),
                crate::CHANGE_FAILED_COPY,
            )
        })?;
    if matches!(
        answer,
        StopAnswer::Stopped { .. } | StopAnswer::AlreadyWritten { .. }
    ) {
        sync.tick_soon();
    }
    Ok(stop_copy(
        answer,
        &StepContext::read(services, sync.names()),
    ))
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
            // The background work goes on at once (T10.8vb).
            sync.refresh_background(services);
            // Sync starts now when the screen is in front (it is: the person just joined), and the
            // view is read once the lifecycle has acted, so it says whether sync runs (off the
            // main thread: a command's own thread; at most JOIN_START_WAIT).
            if let Some(life) = sync.life.get() {
                life.again();
                let _ = life.settled(JOIN_START_WAIT);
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

/// Sets this phone's name as its other devices show it (T10.8q, the desktop's
/// `sync_settings::set_device_name`): the shared length rule, then the runtime's own setting
/// (empty goes back to the phone's own name, `PHONE_NAME`). The name reaches the other devices
/// with the next presence beat (within `PRESENCE_EVERY` while sync runs); no tick is asked for,
/// because a tick sends no presence and a rename puts nothing in the outbox.
///
/// A stored name answers success even when the read after it fails (the batch 31 rule): the view
/// read before the write, carrying the stored name.
///
/// # Errors
/// Kind [`INVALID_KIND`] with the shared copy for a name over the limit, or fixed copy of a store
/// or vault failure before the write; nothing is stored either way.
pub fn set_device_name(
    services: &Services,
    sync: &PhoneSync,
    name: &str,
) -> Result<SyncView, PhoneError> {
    set_device_name_reading(services, name, || view(services, sync))
}

/// [`set_device_name`] with the view read by `read` (a test seam: the read after the write can
/// fail on its own).
fn set_device_name_reading(
    services: &Services,
    name: &str,
    read: impl Fn() -> Result<SyncView, PhoneError>,
) -> Result<SyncView, PhoneError> {
    if let Some(refused) = device_name_refusal(name) {
        return Err(PhoneError::new(INVALID_KIND, refused, false));
    }
    let before = read()?;
    earshot_runtime::sync::set_device_name(services, name).map_err(sync_error)?;
    Ok(read().unwrap_or_else(|_| SyncView {
        // What `sync_settings` reads back for the name just stored.
        device_name: earshot_runtime::sync::clean_name(name)
            .unwrap_or_else(earshot_runtime::sync::computer_name),
        ..before
    }))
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
/// Meetings stay. The host says gone before it stops the thread (T10.8 lane review) and never
/// starts it again: when the removal fails the screen lifecycle acts on the screen again, so sync
/// starts only from its own thread, only with the screen in front, and a hide heard during the
/// removal leaves nothing running and nobody shown online.
///
/// # Errors
/// Fixed copy of the problem; nothing is deleted when the relay cannot be told.
pub fn remove(services: &Services, sync: &PhoneSync) -> Result<SyncView, PhoneError> {
    let removed = sync.host.remove_this_device_no_restart(services);
    // The background work stops with sync, and stays when the removal failed (T10.8vb).
    sync.refresh_background(services);
    if removed.is_err()
        && let Some(life) = sync.life.get()
    {
        life.again();
    }
    removed.map_err(sync_error)?;
    view(services, sync)
}

#[cfg(test)]
#[path = "phone_sync_tests.rs"]
mod tests;
