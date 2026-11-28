//! Starting and stopping a recording through the microphone foreground service (T10.3): the
//! order of the steps and the session every start and stop names. Compiled on every target so
//! its rules are tested on the host; `recorder.rs` (Android only) is the [`Bridge`] over the
//! Kotlin plugin `RecorderPlugin`.
//!
//! A start:
//! 1. waits (at most [`STOP_WAIT`]) until every stop sent earlier has reached the plugin, so an
//!    old session's stop can never be queued behind the new session's start;
//! 2. asks for the microphone ([`Bridge::ensure_permissions`]: the person answers the system's
//!    prompts, which may take minutes);
//! 3. only then reads the clock for the session's origin and begins the session, so a first
//!    recording does not open with the time the prompt took as silence;
//! 4. starts the service with the session's id.
//!
//! The source's stop sends a stop naming its own session: the service ignores a stop for any
//! other session, so a late stop of one recording can never end the next.
//!
//! The recording screen ([`crate::record_screen`], T10.4h) starts it and reads the audio for its
//! meter only; T10.4 makes real meetings from it.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use earshot_capture_android::{AndroidSource, DEFAULT_RATE, Registry};
use earshot_core::audio::SampleRate;
use earshot_core::capture::DeviceTime;
use serde::Serialize;

/// The Tauri plugin's name.
pub const PLUGIN_NAME: &str = "recorder";
/// The Kotlin package and class of the plugin (`RecorderPlugin.kt`).
pub const PLUGIN_PACKAGE: &str = "io.github.pitslug.earshot";
/// See [`PLUGIN_PACKAGE`].
pub const PLUGIN_CLASS: &str = "RecorderPlugin";

/// The plugin's commands (method names of `RecorderPlugin.kt`).
pub const ENSURE_PERMISSIONS: &str = "ensurePermissions";
/// See [`ENSURE_PERMISSIONS`].
pub const START_RECORDING: &str = "startRecording";
/// See [`ENSURE_PERMISSIONS`].
pub const STOP_RECORDING: &str = "stopRecording";

/// The plugin's rejection codes (`RecorderPlugin.kt`'s companion constants).
pub const PERMISSION_DENIED: &str = "permission_denied";
/// See [`PERMISSION_DENIED`].
pub const NOT_ALLOWED: &str = "not_allowed";
/// See [`PERMISSION_DENIED`].
pub const BUSY: &str = "busy";
/// See [`PERMISSION_DENIED`].
pub const INVALID_ARGS: &str = "invalid_args";

/// How long a start waits for earlier stops to reach the plugin (a judgement: a stop is one
/// main-thread message). Past it the start goes on, and a service still recording the old
/// session refuses the new one loudly (`busy`, or `FAIL_BUSY` from the service). A stop whose
/// answer never comes is given up after this long and counted ([`Recorder::stops_given_up`]),
/// so it delays at most one start.
pub const STOP_WAIT: Duration = Duration::from_secs(5);

/// What the service is started with (`RecorderPlugin.kt`'s `StartArgs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartArgs {
    /// The session's id.
    pub session: i64,
    /// The rate to record at (Hz).
    pub sample_rate: u32,
}

/// What a stop names (`RecorderPlugin.kt`'s `StopArgs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopArgs {
    /// The session to stop; the service ignores a stop for any other.
    pub session: i64,
}

/// Why the plugin refused a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// [`PERMISSION_DENIED`].
    PermissionDenied,
    /// [`NOT_ALLOWED`].
    NotAllowed,
    /// [`BUSY`].
    Busy,
    /// Anything else (an unknown code, no plugin, a bridge failure).
    Failed,
}

impl Refusal {
    /// The refusal a plugin rejection `code` stands for.
    #[must_use]
    pub fn from_code(code: Option<&str>) -> Self {
        match code {
            Some(PERMISSION_DENIED) => Self::PermissionDenied,
            Some(NOT_ALLOWED) => Self::NotAllowed,
            Some(BUSY) => Self::Busy,
            _ => Self::Failed,
        }
    }
}

/// The plugin, as the start and stop steps reach it.
pub trait Bridge: Send + Sync + 'static {
    /// Asks the person for the microphone (and notifications) when not granted; blocks until
    /// they answer.
    ///
    /// # Errors
    /// [`Refusal::PermissionDenied`] without the microphone.
    fn ensure_permissions(&self) -> Result<(), Refusal>;

    /// Starts the service for a session; blocks until the plugin answers.
    ///
    /// # Errors
    /// The plugin's refusal.
    fn start(&self, args: StartArgs) -> Result<(), Refusal>;

    /// Sends a stop without waiting for it; `done` runs once the plugin has it (or sending it
    /// failed).
    fn stop(&self, args: StopArgs, done: Box<dyn FnOnce() + Send>);
}

/// Why a recording did not start; the recording screen says it in fixed copy
/// ([`crate::record_screen::start_error`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    /// Another recording is still active.
    Busy,
    /// The person did not grant the microphone.
    PermissionDenied,
    /// Android did not allow the foreground service (the app was not in the foreground).
    NotAllowed,
    /// The clock could not be read, or the plugin failed otherwise.
    Failed,
}

impl From<Refusal> for StartError {
    fn from(r: Refusal) -> Self {
        match r {
            Refusal::PermissionDenied => Self::PermissionDenied,
            Refusal::NotAllowed => Self::NotAllowed,
            Refusal::Busy => Self::Busy,
            Refusal::Failed => Self::Failed,
        }
    }
}

/// Readings of the clock the stop wait judges time by (a seam: tests pass a hand clock).
type StopClock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Stops sent and not yet answered.
struct Stops {
    state: Mutex<StopsState>,
    changed: Condvar,
    clock: StopClock,
}

impl Default for Stops {
    fn default() -> Self {
        Self::with_clock(Arc::new(Instant::now))
    }
}

#[derive(Debug, Default)]
struct StopsState {
    /// Stops sent and not yet answered, by id, with when each was sent.
    pending: BTreeMap<u64, Instant>,
    next: u64,
    /// Stops whose answer never came within the wait: no later start waits for them.
    given_up: usize,
    /// Told when a start begins to wait (tests only: the witness that the wait ran).
    #[cfg(test)]
    watch: Option<std::sync::mpsc::Sender<&'static str>>,
}

/// Answers one stop when dropped: whether the bridge runs the `done` it was given or drops it
/// unrun, the stop stops counting.
struct Answer {
    stops: Arc<Stops>,
    id: u64,
}

impl Drop for Answer {
    fn drop(&mut self) {
        self.stops.answered(self.id);
    }
}

impl Stops {
    fn with_clock(clock: StopClock) -> Self {
        Self {
            state: Mutex::new(StopsState::default()),
            changed: Condvar::new(),
            clock,
        }
    }

    fn lock(&self) -> MutexGuard<'_, StopsState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A stop is being sent; the guard answers it.
    fn sent(self: &Arc<Self>) -> Answer {
        let mut s = self.lock();
        let id = s.next;
        s.next += 1;
        s.pending.insert(id, (self.clock)());
        Answer {
            stops: Arc::clone(self),
            id,
        }
    }

    fn answered(&self, id: u64) {
        self.lock().pending.remove(&id);
        self.changed.notify_all();
    }

    /// Waits at most `bound` until no stop is pending; whether every stop was answered (none
    /// given up). A stop sent more than `bound` before the wait, or still pending when the wait
    /// ends, is given up ([`Recorder::stops_given_up`]), so a stop that never answers delays
    /// one start at most.
    fn wait(&self, bound: Duration) -> bool {
        let entered = (self.clock)();
        let deadline = entered + bound;
        let mut s = self.lock();
        #[cfg(test)]
        if let Some(watch) = &s.watch {
            let _ = watch.send("waiting");
        }
        // A stop sent longer ago than `bound` has had its chance: given up now.
        let before = s.pending.len();
        s.pending
            .retain(|_, sent| entered.duration_since(*sent) < bound);
        let aged = before - s.pending.len();
        s.given_up += aged;
        loop {
            if s.pending.is_empty() {
                return aged == 0;
            }
            let left = deadline.saturating_duration_since((self.clock)());
            if left.is_zero() {
                // The timed give-up: whatever is still pending when the wait ends.
                s.given_up += s.pending.len();
                s.pending.clear();
                return false;
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Reads the monotonic clock (`earshot_capture_android::android::monotonic_now` on the phone).
pub type Clock = Arc<dyn Fn() -> Option<DeviceTime> + Send + Sync>;

/// Starts recordings over a [`Bridge`] (module docs).
pub struct Recorder<B: Bridge> {
    bridge: Arc<B>,
    registry: Registry,
    clock: Clock,
    stops: Arc<Stops>,
    stop_wait: Duration,
}

impl<B: Bridge> Recorder<B> {
    /// A recorder over `bridge`, beginning sessions in `registry` with origins from `clock`.
    pub fn new(bridge: B, registry: Registry, clock: Clock) -> Self {
        Self {
            bridge: Arc::new(bridge),
            registry,
            clock,
            stops: Arc::new(Stops::default()),
            stop_wait: STOP_WAIT,
        }
    }

    /// The same recorder waiting at most `wait` for earlier stops ([`STOP_WAIT`] by default).
    #[must_use]
    pub fn with_stop_wait(mut self, wait: Duration) -> Self {
        self.stop_wait = wait;
        self
    }

    /// Starts recording (module docs). Blocks until the plugin answers, the person's answer to
    /// a prompt included, so never call it on the main thread. The returned source's stop (or
    /// drop) stops the service's recording of this session and no other.
    ///
    /// # Errors
    /// [`StartError`]; no session stays begun on any error.
    pub fn start(&self) -> Result<AndroidSource, StartError> {
        self.stops.wait(self.stop_wait);
        self.bridge.ensure_permissions()?;
        let rate = SampleRate::new(DEFAULT_RATE).ok_or(StartError::Failed)?;
        let origin = (self.clock)().ok_or(StartError::Failed)?;
        let (source, id) = self
            .registry
            .begin(rate, origin)
            .map_err(|_| StartError::Busy)?;
        let bridge = Arc::clone(&self.bridge);
        let stops = Arc::clone(&self.stops);
        let source = source.with_stopper(move || {
            let answer = stops.sent();
            bridge.stop(
                StopArgs { session: id.raw() },
                Box::new(move || drop(answer)),
            );
        });
        match self.bridge.start(StartArgs {
            session: id.raw(),
            sample_rate: DEFAULT_RATE,
        }) {
            Ok(()) => {
                // The start is confirmed: no audio within FIRST_AUDIO_DEADLINE is a failure.
                let mut source = source;
                source.arm_first_audio();
                Ok(source)
            }
            Err(refusal) => {
                // Dropping the source ends the session and sends a stop naming this session
                // only: the service ignores it unless this start did reach it after all.
                drop(source);
                Err(refusal.into())
            }
        }
    }

    /// How many stops were given up because their answer never came in time.
    #[must_use]
    pub fn stops_given_up(&self) -> usize {
        self.stops.lock().given_up
    }

    /// Tells `watch` "waiting" whenever a start begins to wait for earlier stops (tests).
    #[cfg(test)]
    fn watch_waits(&self, watch: std::sync::mpsc::Sender<&'static str>) {
        self.stops.lock().watch = Some(watch);
    }
}
#[cfg(test)]
mod tests;
