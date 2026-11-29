//! The phone's recording screen (T10.4h, T10.4): Record plans an in-person meeting
//! ([`Meetings::prepare`]: its models, before the microphone is asked for), starts T10.3's
//! recorder ([`Capture`], the [`Recorder`] in the app) and starts the meeting on its source
//! ([`Meetings::start`]); a thread of its own runs the meeting to the end of its recording
//! ([`Meeting::run`]) and the screen asks what to show ([`RecordScreen::view`]) until Stop. The
//! meeting's cleanup then runs on a thread of its own. Compiled on every target, so `cargo test
//! -p earshot-android` covers it on the host with fakes; `phone_meeting.rs` (Android only) is the
//! production [`Meetings`].
//!
//! - No live words while recording (the owner, 2026-11-28): the screen shows the elapsed time,
//!   the mic level and voice activity, all read from the session's own events
//!   ([`screen_update`]: `Levels` and the mic's `VoiceActivity`, the desktop meeting screen's
//!   meter and indicator).
//! - A start blocks on the person's answer to the microphone prompt and on the meeting's model
//!   loads, so callers run it off the main thread. A second start while one starts, records or
//!   stops changes nothing and answers the current view: the recorder is asked at most once per
//!   start. A refused start answers fixed copy ([`start_error`], or the meeting's own refusal); a
//!   recording the capture ends by itself ends with fixed copy ([`capture_problem`]), never an
//!   error's text.
//! - Stop while starting ends the screen's recording at once ([`ScreenState::Ended`]), even when
//!   the prompt never answers: the start still waiting is abandoned, and when it does answer its
//!   source is dropped, which stops the service's session. A meeting that had already started
//!   when Stop came is stopped at once and still finished (its recording kept, its cleanup run),
//!   with the screen left ended. A start pressed while an abandoned one still waits takes it over
//!   instead of asking the recorder again.
//! - A start that panics, or whose thread is lost ([`RecordControl::start_lost`]), leaves the
//!   screen idle, never stuck starting, and asks any recording it had begun to stop, so no idle
//!   screen sits over a live microphone.
//! - Updates reach the screen only from the current recording (each start that asks the recorder
//!   is a new generation), so a late update of an earlier meeting never changes a newer one.
//! - What the user must hear about the meeting outside its recording (an engine library replaced,
//!   a cleanup left or failed) is the view's `note`, fixed copy.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use earshot_capture_android::{AndroidSource, CaptureError};
use earshot_core::capture::{AudioSource, CaptureSink, SourceStatus, TrackId};
use earshot_runtime::live::RuntimeEvent;
use serde::Serialize;

use crate::PhoneError;
use crate::recording::{Bridge, Recorder, StartError};

/// What both apps say to a start while a recording is going (`earshot-views`).
pub use earshot_views::ALREADY_RECORDING_COPY;
/// What the phone says when the person did not allow the microphone.
pub const MIC_PERMISSION_COPY: &str = "Earshot needs the microphone to record. Allow it for Earshot in the phone's settings, then \
     try again.";
/// What the phone says when Android did not allow the recording service.
pub const NOT_ALLOWED_COPY: &str =
    "Android did not let Earshot start recording. Keep Earshot open on the screen, then try again.";
/// What the phone says when a start failed for any other reason.
pub const START_FAILED_COPY: &str = "Earshot could not start recording. Try again.";
/// What the phone says when the microphone could not be opened.
pub const MIC_IN_USE_COPY: &str = "Earshot could not open the microphone. Another app may be \
     using it. Close that app, then try again.";
/// What the phone says when a recording stopped by itself for any other reason.
pub const CAPTURE_STOPPED_COPY: &str =
    "The recording stopped because Earshot could not use the microphone. Try again.";
/// What the phone says when a meeting's models are not all on the phone (T10.4).
pub const MODELS_MISSING_COPY: &str = "Earshot needs its speech models to record. Download them \
     in Settings, under Models, then try again.";
/// What the phone says when part of a recording could not be saved (T10.4).
pub const SAVE_PROBLEM_COPY: &str = "Earshot could not save all of this recording. Check that \
     the phone has free space.";
/// What the phone says when a meeting's session ended in an error (T10.4).
pub const RECORDING_NOT_FINISHED_COPY: &str = "Earshot could not finish this recording.";
/// The note while a meeting transcribes on the processor because a speech library did not load
/// (T10.4: the phone has only the processor's, so this is not expected).
pub const LIBRARY_FALLBACK_COPY: &str = "Earshot could not load one of its speech libraries, so \
     this meeting is transcribed on the processor.";
/// The note when a meeting's cleanup stopped answering and was left (T10.4, the desktop's
/// T9.22): its work holds the meeting until Earshot starts again.
pub const CLEANUP_LEFT_COPY: &str = "The recording is saved, but finishing the transcript \
     stopped answering, so Earshot left this meeting unprocessed. Close Earshot and open it \
     again.";
/// The note when a meeting's cleanup could not run or failed (T10.4).
pub const CLEANUP_FAILED_COPY: &str = "The recording is saved, but Earshot could not finish the \
     transcript or find the speakers.";

/// A refused start in the phone's words.
#[must_use]
pub fn start_error(e: StartError) -> PhoneError {
    match e {
        StartError::PermissionDenied => {
            PhoneError::new("microphone_permission", MIC_PERMISSION_COPY, false)
        }
        StartError::NotAllowed => PhoneError::new("not_allowed", NOT_ALLOWED_COPY, true),
        StartError::Busy => PhoneError::new("busy", ALREADY_RECORDING_COPY, true),
        StartError::Failed => PhoneError::new("internal", START_FAILED_COPY, false),
    }
}

/// A meeting whose models are not all on the phone, in the phone's words.
#[must_use]
pub fn models_missing() -> PhoneError {
    PhoneError::new("models_missing", MODELS_MISSING_COPY, false)
}

/// Why a recording ended by itself, in the phone's words.
#[must_use]
pub fn capture_problem(e: CaptureError) -> &'static str {
    match e {
        CaptureError::RecorderUnavailable => MIC_IN_USE_COPY,
        CaptureError::ForegroundRefused => NOT_ALLOWED_COPY,
        CaptureError::ServiceBusy => ALREADY_RECORDING_COPY,
        CaptureError::ReadFailed
        | CaptureError::ServiceEnded
        | CaptureError::NoAudio
        | CaptureError::Unknown(_) => CAPTURE_STOPPED_COPY,
    }
}

/// How a meeting's cleanup ended, as the screen tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupEnd {
    /// It ran to its end (a dropped re-transcription included: the live words stand).
    Done,
    /// It was stopped (the app closing): nothing to tell.
    Stopped,
    /// A step stopped answering and was left, or the meeting's live work had stalled.
    Left,
    /// The final pass could not start, panicked or failed.
    Failed,
}

/// The note a cleanup's end leaves on the screen ([`CleanupEnd`]); `None` when there is nothing
/// to tell.
#[must_use]
pub fn cleanup_note(end: CleanupEnd) -> Option<&'static str> {
    match end {
        CleanupEnd::Done | CleanupEnd::Stopped => None,
        CleanupEnd::Left => Some(CLEANUP_LEFT_COPY),
        CleanupEnd::Failed => Some(CLEANUP_FAILED_COPY),
    }
}

/// What the screen hears from a running meeting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScreenUpdate {
    /// A level reading: the mic's level (dBFS) over the meter interval ending at `elapsed`.
    Level {
        /// The audio heard.
        elapsed: Duration,
        /// The mic's level.
        dbfs: f32,
    },
    /// The voice-activity indicator changed.
    Speaking(bool),
    /// The recording is saved (the end of recording; the live work may still finish), with why
    /// it ended by itself, if it did.
    Saved(Option<&'static str>),
}

/// The screen's reading of a session event: `Levels` (the mic before any canceller, which the
/// room does not have), the mic's `VoiceActivity`, and `RecordingSaved`. `capture` is the last
/// error the capture reported ([`ProblemTap`]): a recording that ended in a failure says it in
/// [`capture_problem`]'s words, else [`CAPTURE_STOPPED_COPY`]; a saved recording missing a part
/// says [`SAVE_PROBLEM_COPY`].
#[must_use]
pub fn screen_update(event: &RuntimeEvent, capture: Option<CaptureError>) -> Option<ScreenUpdate> {
    use earshot_core::capture::EndReason;
    match event {
        RuntimeEvent::Levels(levels) => Some(ScreenUpdate::Level {
            elapsed: Duration::from_millis(levels.end.as_millis()),
            dbfs: levels.mic_dbfs,
        }),
        RuntimeEvent::VoiceActivity {
            track: TrackId::Mic,
            speaking,
            ..
        } => Some(ScreenUpdate::Speaking(*speaking)),
        RuntimeEvent::RecordingSaved { reason, problems } => {
            let problem = match (reason, capture) {
                (_, Some(e)) => Some(capture_problem(e)),
                (EndReason::Failed, None) => Some(CAPTURE_STOPPED_COPY),
                _ if !problems.is_empty() => Some(SAVE_PROBLEM_COPY),
                _ => None,
            };
            Some(ScreenUpdate::Saved(problem))
        }
        _ => None,
    }
}

/// An [`AudioSource`] that keeps the last error its source reported, for [`screen_update`]: the
/// session reports a capture error only as text.
pub struct ProblemTap<S> {
    source: S,
    last: Arc<Mutex<Option<CaptureError>>>,
}

impl<S> ProblemTap<S> {
    /// `source`, its errors kept.
    pub fn new(source: S) -> Self {
        Self {
            source,
            last: Arc::new(Mutex::new(None)),
        }
    }

    /// Reads the last error reported (shared with the tap).
    #[must_use]
    pub fn problem(&self) -> LastProblem {
        LastProblem(Arc::clone(&self.last))
    }
}

/// The last error a [`ProblemTap`] heard.
#[derive(Clone)]
pub struct LastProblem(Arc<Mutex<Option<CaptureError>>>);

impl LastProblem {
    /// The last error, if any.
    #[must_use]
    pub fn get(&self) -> Option<CaptureError> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<S: AudioSource<Error = CaptureError>> AudioSource for ProblemTap<S> {
    type Error = CaptureError;

    fn session(&self) -> &earshot_core::capture::CaptureSession {
        self.source.session()
    }

    fn pump(&mut self, sink: &mut dyn CaptureSink) -> Result<SourceStatus, CaptureError> {
        let pumped = self.source.pump(sink);
        if let Err(e) = &pumped {
            *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(*e);
        }
        pumped
    }

    fn stop(&mut self) {
        self.source.stop();
    }
}

/// The recorder, as the screen starts it (a seam: tests pass a fake).
pub trait Capture: Send + Sync + 'static {
    /// The source a start returns.
    type Source: AudioSource<Error = CaptureError> + Send + 'static;

    /// Starts recording; blocks until the person and the service answered.
    ///
    /// # Errors
    /// Why it did not start.
    fn start(&self) -> Result<Self::Source, StartError>;
}

impl<B: Bridge> Capture for Recorder<B> {
    type Source = AndroidSource;

    fn start(&self) -> Result<AndroidSource, StartError> {
        Recorder::start(self)
    }
}

/// The work after a meeting's recording, run on a thread of its own; how it ended.
pub type CleanupFn = Box<dyn FnOnce() -> CleanupEnd + Send>;

/// How a meeting's run ended.
pub struct Finished {
    /// Why the recording could not be finished (fixed copy): the session ended in an error.
    pub problem: Option<&'static str>,
    /// The cleanup, when the session ended with an outcome.
    pub cleanup: Option<CleanupFn>,
}

/// A started meeting, as the screen runs it (production: `phone_meeting.rs`).
pub trait Meeting: Send {
    /// A note to show while it records (fixed copy), e.g. an engine library replaced.
    fn note(&self) -> Option<&'static str>;

    /// Runs the session until it ends, asking `stop` before each event and stopping once it says
    /// so, and telling `on` what the screen shows; then hands over its cleanup.
    fn run(self: Box<Self>, stop: &dyn Fn() -> bool, on: &mut dyn FnMut(ScreenUpdate)) -> Finished;
}

/// In-person meetings, as the screen plans and starts them (a seam: tests pass a fake).
pub trait Meetings: Send + Sync + 'static {
    /// The capture's source a meeting records from.
    type Source: Send + 'static;
    /// A planned meeting (its models chosen and held).
    type Ready: Send + 'static;

    /// Plans a meeting starting now; quick enough to run before the microphone prompt.
    ///
    /// # Errors
    /// Fixed copy: models missing ([`models_missing`]), the store not open, anything else.
    fn prepare(&self) -> Result<Self::Ready, PhoneError>;

    /// Starts the meeting on `source` (it loads the meeting's models).
    ///
    /// # Errors
    /// Fixed copy; `source` is dropped, which stops the service's session.
    fn start(
        &self,
        ready: Self::Ready,
        source: Self::Source,
    ) -> Result<Box<dyn Meeting>, PhoneError>;
}

/// Where the screen's recording is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenState {
    /// Nothing has been recorded since the app started.
    Idle,
    /// A start is waiting for the person, the service or the meeting's models.
    Starting,
    /// The meeting records.
    Recording,
    /// Stop was pressed; the end is on its way.
    Stopping,
    /// The last recording ended (by Stop, or by itself with a `problem`).
    Ended,
}

/// What the recording screen shows (pinned by `fixtures/ui/phone_recording_view_cases.json`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PhoneRecordingView {
    /// Where the recording is.
    pub state: ScreenState,
    /// The audio heard so far (ms).
    pub elapsed_ms: u64,
    /// The mic's last level reading (dBFS); `None` before the first reading and once the
    /// recording has ended.
    pub level_dbfs: Option<f32>,
    /// Whether the voice-activity indicator is on.
    pub speaking: bool,
    /// Why the last recording ended by itself (fixed copy); `None` otherwise.
    pub problem: Option<String>,
    /// Something to know about a meeting outside its recording (fixed copy): a speech library
    /// replaced, or a meeting's cleanup left or failed. `None` otherwise.
    pub note: Option<String>,
}

/// What the screen has read so far.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reading {
    /// The audio heard.
    pub elapsed: Duration,
    /// The last level reading (dBFS).
    pub level_dbfs: Option<f32>,
    /// The voice-activity indicator.
    pub speaking: bool,
}

#[derive(Debug)]
struct Inner {
    state: ScreenState,
    reading: Reading,
    problem: Option<&'static str>,
    note: Option<&'static str>,
    /// Stop was pressed for the current recording (or its start was lost).
    stop: bool,
    /// A call to the recorder's start has not returned yet (the screen may have given it up).
    start_pending: bool,
    /// The current recording's thread has run (it owns the meeting and the end).
    running: bool,
    /// The current recording's generation: only its updates change the view.
    generation: u64,
}

impl Inner {
    fn view(&self) -> PhoneRecordingView {
        PhoneRecordingView {
            state: self.state,
            elapsed_ms: u64::try_from(self.reading.elapsed.as_millis()).unwrap_or(u64::MAX),
            level_dbfs: self.reading.level_dbfs,
            speaking: self.reading.speaking,
            problem: self.problem.map(str::to_owned),
            note: self.note.map(str::to_owned),
        }
    }

    /// Whether `generation`'s recording is the one on screen and still running.
    fn live(&self, generation: u64) -> bool {
        self.generation == generation
            && matches!(self.state, ScreenState::Recording | ScreenState::Stopping)
    }
}

#[derive(Debug)]
struct Shared {
    inner: Mutex<Inner>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, f: impl FnOnce(&mut Inner)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }

    /// Applies a running meeting's update when it is still the one on screen.
    fn apply(&self, generation: u64, update: ScreenUpdate) {
        self.update(|i| {
            if !i.live(generation) {
                return;
            }
            match update {
                ScreenUpdate::Level { elapsed, dbfs } => {
                    i.reading.elapsed = i.reading.elapsed.max(elapsed);
                    i.reading.level_dbfs = Some(dbfs);
                }
                ScreenUpdate::Speaking(on) => i.reading.speaking = on,
                ScreenUpdate::Saved(problem) => end(i, problem),
            }
        });
    }
}

/// How the screen's threads are started (a seam: tests make it fail), as `lib.rs`'s `Spawn`.
pub type Spawn = fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// The recording screen over a [`Capture`] and [`Meetings`] (module docs).
pub struct RecordScreen<C: Capture, M: Meetings<Source = C::Source>> {
    capture: Arc<C>,
    meetings: Arc<M>,
    shared: Arc<Shared>,
    spawn: Spawn,
}

impl<C: Capture, M: Meetings<Source = C::Source>> RecordScreen<C, M> {
    /// A screen starting `capture` and `meetings`, its threads named threads.
    pub fn new(capture: Arc<C>, meetings: Arc<M>) -> Self {
        Self::with_spawn(capture, meetings, crate::spawn_named)
    }

    /// A screen whose threads are started by `spawn`.
    pub fn with_spawn(capture: Arc<C>, meetings: Arc<M>, spawn: Spawn) -> Self {
        Self {
            capture,
            meetings,
            shared: Arc::new(Shared {
                inner: Mutex::new(Inner {
                    state: ScreenState::Idle,
                    reading: Reading::default(),
                    problem: None,
                    note: None,
                    stop: false,
                    start_pending: false,
                    running: false,
                    generation: 0,
                }),
                changed: Condvar::new(),
            }),
            spawn,
        }
    }

    /// What the screen shows now.
    #[must_use]
    pub fn view(&self) -> PhoneRecordingView {
        self.shared.lock().view()
    }

    /// Starts recording (module docs); blocks while the person answers the prompt and the
    /// meeting's models load.
    ///
    /// # Errors
    /// The refusal in fixed copy; the screen is idle again.
    pub fn start(&self) -> Result<PhoneRecordingView, PhoneError> {
        let generation = {
            let mut inner = self.shared.lock();
            match inner.state {
                ScreenState::Starting | ScreenState::Recording | ScreenState::Stopping => {
                    return Ok(inner.view());
                }
                ScreenState::Idle | ScreenState::Ended => {
                    inner.state = ScreenState::Starting;
                    inner.reading = Reading::default();
                    inner.problem = None;
                    inner.note = None;
                    inner.stop = false;
                    inner.running = false;
                    if inner.start_pending {
                        // An abandoned start still waits for the person: it is this one now.
                        let view = inner.view();
                        drop(inner);
                        self.shared.changed.notify_all();
                        return Ok(view);
                    }
                    inner.start_pending = true;
                    inner.generation += 1;
                    inner.generation
                }
            }
        };
        self.shared.changed.notify_all();
        let started =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.begin(generation)));
        started.unwrap_or_else(|_| {
            // Anything that panicked was dropped while unwinding, the source included.
            self.start_lost();
            Err(start_error(StartError::Failed))
        })
    }

    /// Back to idle after a refused start of `generation`, answering `e`.
    fn refused(&self, e: PhoneError) -> Result<PhoneRecordingView, PhoneError> {
        self.shared.update(|i| {
            i.start_pending = false;
            if i.state == ScreenState::Starting {
                i.state = ScreenState::Idle;
            }
        });
        Err(e)
    }

    /// The start after the screen claimed it: plans the meeting, asks the recorder, starts the
    /// meeting, then starts its thread.
    fn begin(&self, generation: u64) -> Result<PhoneRecordingView, PhoneError> {
        let ready = match self.meetings.prepare() {
            Ok(ready) => ready,
            Err(e) => return self.refused(e),
        };
        let capture = Arc::clone(&self.capture);
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| capture.start()))
            .unwrap_or(Err(StartError::Failed));
        {
            let mut inner = self.shared.lock();
            inner.start_pending = false;
            if inner.state != ScreenState::Starting {
                // Stop came first: the source (if any) is dropped below, stopping its session.
                let view = inner.view();
                drop(inner);
                drop(started);
                self.shared.changed.notify_all();
                return Ok(view);
            }
        }
        let source = match started {
            Ok(source) => source,
            Err(e) => return self.refused(start_error(e)),
        };
        let meeting = match self.meetings.start(ready, source) {
            Ok(meeting) => meeting,
            Err(e) => return self.refused(e),
        };
        let note = meeting.note();
        let view = {
            let mut inner = self.shared.lock();
            if inner.state == ScreenState::Starting {
                inner.state = ScreenState::Recording;
                inner.note = note;
            } else {
                // Stop came while the meeting started: it is stopped at once and still finished.
                inner.stop = true;
            }
            inner.view()
        };
        self.shared.changed.notify_all();
        let shared = Arc::clone(&self.shared);
        let spawn = self.spawn;
        let body = Box::new(move || {
            shared.update(|i| {
                if i.generation == generation {
                    i.running = true;
                }
            });
            let stop = || {
                let i = shared.lock();
                i.generation != generation || i.stop
            };
            let worker = Arc::clone(&shared);
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                meeting.run(&stop, &mut |u| worker.apply(generation, u))
            }));
            let finished = ran.unwrap_or(Finished {
                // The meeting was dropped while unwinding, which stopped the service.
                problem: Some(CAPTURE_STOPPED_COPY),
                cleanup: None,
            });
            // A session that ended without saying its recording was saved ends here.
            shared.update(|i| {
                if i.live(generation) {
                    end(i, finished.problem);
                }
            });
            if let Some(cleanup) = finished.cleanup {
                run_cleanup(&shared, spawn, cleanup);
            }
        });
        if (self.spawn)("earshot-record-screen", body).is_err() {
            // The body, and with it the meeting, was dropped unrun: its session stops itself.
            self.shared.update(|i| {
                if i.generation == generation
                    && matches!(i.state, ScreenState::Recording | ScreenState::Stopping)
                {
                    i.state = ScreenState::Idle;
                }
            });
            return Err(start_error(StartError::Failed));
        }
        Ok(view)
    }

    /// A start whose caller never heard how it ended (it panicked, or the thread running it was
    /// lost): a screen still starting, or recording with no thread run, is idle again, so the
    /// next Record starts afresh, and any recording that start had begun is asked to stop, so a
    /// thread that runs it late never records under an idle screen.
    pub fn start_lost(&self) {
        self.shared.update(|i| {
            i.start_pending = false;
            let orphan = i.state == ScreenState::Recording && !i.running;
            if i.state == ScreenState::Starting || orphan {
                i.state = ScreenState::Idle;
                i.stop = true;
            }
        });
    }

    /// Stop: the recording ends once what was captured is saved. Changes nothing when nothing
    /// is recording.
    pub fn stop(&self) -> PhoneRecordingView {
        let view = {
            let mut inner = self.shared.lock();
            match inner.state {
                // The start still waiting is given up; its source is dropped when it answers.
                ScreenState::Starting => end(&mut inner, None),
                ScreenState::Recording => {
                    inner.stop = true;
                    inner.state = ScreenState::Stopping;
                }
                ScreenState::Idle | ScreenState::Stopping | ScreenState::Ended => {}
            }
            inner.view()
        };
        self.shared.changed.notify_all();
        view
    }

    /// Waits at most `limit` until the view satisfies `done`; whether it did (tests).
    #[cfg(test)]
    fn wait_until(&self, limit: Duration, done: impl Fn(&PhoneRecordingView) -> bool) -> bool {
        let deadline = std::time::Instant::now() + limit;
        let mut inner = self.shared.lock();
        loop {
            if done(&inner.view()) {
                return true;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            inner = self
                .shared
                .changed
                .wait_timeout(inner, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Runs a meeting's cleanup on a thread of its own, its end told as the screen's note; a cleanup
/// whose thread cannot start is a failed one.
fn run_cleanup(shared: &Arc<Shared>, spawn: Spawn, cleanup: CleanupFn) {
    let worker = Arc::clone(shared);
    let body = Box::new(move || {
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(cleanup))
            .unwrap_or(CleanupEnd::Failed);
        if let Some(note) = cleanup_note(end) {
            worker.update(|i| i.note = Some(note));
        }
    });
    if spawn("earshot-meeting-cleanup", body).is_err() {
        shared.update(|i| i.note = cleanup_note(CleanupEnd::Failed));
    }
}

/// The recording screen as the app's commands reach it, whatever its capture.
pub trait RecordControl: Send + Sync + 'static {
    /// [`RecordScreen::start`].
    ///
    /// # Errors
    /// The refusal in fixed copy.
    fn start(&self) -> Result<PhoneRecordingView, PhoneError>;
    /// [`RecordScreen::stop`].
    fn stop(&self) -> PhoneRecordingView;
    /// [`RecordScreen::view`].
    fn view(&self) -> PhoneRecordingView;
    /// [`RecordScreen::start_lost`].
    fn start_lost(&self);
}

impl<C: Capture, M: Meetings<Source = C::Source>> RecordControl for RecordScreen<C, M> {
    fn start(&self) -> Result<PhoneRecordingView, PhoneError> {
        RecordScreen::start(self)
    }

    fn stop(&self) -> PhoneRecordingView {
        RecordScreen::stop(self)
    }

    fn view(&self) -> PhoneRecordingView {
        RecordScreen::view(self)
    }

    fn start_lost(&self) {
        RecordScreen::start_lost(self);
    }
}

/// The recording has ended: no level, not speaking, the elapsed time kept.
fn end(inner: &mut Inner, problem: Option<&'static str>) {
    inner.state = ScreenState::Ended;
    inner.reading.level_dbfs = None;
    inner.reading.speaking = false;
    inner.problem = problem;
    inner.stop = false;
}

#[cfg(test)]
mod tests;
