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
//! - A start blocks on the person's answer to the microphone prompt and on the meeting's start
//!   (its rows and its file; its models load afterwards on the session's hold thread, T10.4o), so
//!   callers run it off the main thread. A second start while one starts, records or
//!   stops changes nothing and answers the current view: the recorder is asked at most once per
//!   start. A refused start answers fixed copy ([`start_error`], or the meeting's own refusal); a
//!   recording the capture ends by itself ends with fixed copy ([`capture_problem`]), never an
//!   error's text.
//! - Stop while starting ends the screen's recording at once ([`ScreenState::Ended`]) while the
//!   start waits for its plan or the prompt, even when the prompt never answers: the start still
//!   waiting is abandoned, and when it does answer its source is dropped, which stops the
//!   service's session. A start pressed while an abandoned one still waits takes it over instead
//!   of asking the recorder again. Once the recorder has answered, the meeting's start holds a
//!   live source: Stop then shows Stopping until that source is gone (the meeting is stopped at
//!   once and still finished, its recording kept and its cleanup run), and Record meanwhile
//!   answers the Stopping view.
//! - A meeting's start does store work only (its lease, rows and file; its models load on the
//!   session's hold thread), and it is watched on the awake clock for [`MEETING_START_LIMIT`]: past
//!   it the screen stops the microphone ([`MicSource`]) and ends with [`START_FAILED_COPY`] under a
//!   new generation, so neither Starting nor Stopping lasts for ever; the start, if it ever
//!   returns, owns nothing and its meeting is stopped at once and finished.
//! - A start that panics, or whose thread is lost ([`RecordControl::start_lost`]), leaves the
//!   screen idle, never stuck starting, and asks any recording it had begun to stop, so no idle
//!   screen sits over a live microphone.
//! - One ownership rule ([`Inner::owns`]: the screen is starting and the generation is the
//!   start's) is checked after every blocking call of a start (the plan, the recorder, the
//!   meeting's start): a start that lost the screen to Stop or to a newer start changes nothing
//!   on it. Each fresh start is a new generation; a takeover keeps its generation, and a refusal
//!   after a takeover ends the screen with its copy, so the caller that is waiting hears it. A
//!   Stop during the plan never asks for the microphone. Updates reach the screen only from the
//!   current recording, so a late update of an earlier meeting never changes a newer one.
//! - What the user must hear about a meeting outside its recording is the view's `note`, fixed
//!   copy: the recording's own while it records (an engine library replaced, else its live
//!   transcript held for an older meeting: [`screen_update`]), a cleanup's (left, failed, or its
//!   models never finished loading) only when nothing records; a cleanup's note stays until a
//!   view has shown it. While a cleanup runs the view says `finishing`, and the screen asks again
//!   every few seconds.
//! - Each meeting keeps its own live transcript lag ([`Backlogs`]); a cleanup reads the largest.
//! - Once a cleanup has ended and its note is left (the view no longer says `finishing` for it),
//!   the screen's [`AfterCleanup`] runs on the cleanup's thread (T10.8g: the app's one bounded
//!   sync pass), unless the cleanup was stopped by the app's exit.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use earshot_capture_android::{AndroidSource, CaptureError};
use earshot_core::capture::{AudioSource, CaptureSink, SourceStatus, TrackId};
use earshot_runtime::live::{
    HoldReason, LiveTranscriptState, ONNX_LIBRARY_NOTE, RuntimeEvent, RuntimeWarning,
};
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
/// The note while a meeting records after a speech library did not load and the processor's was
/// used instead (T10.4, the owner's words; the phone has only the processor's, so this is not
/// expected, and a new start of the app tries again).
pub const LIBRARY_FALLBACK_COPY: &str =
    "Earshot could not load one of its speech libraries. Close Earshot and open it again.";
/// The note when a meeting's cleanup stopped answering and was left (T10.4, the desktop's
/// T9.22): its work holds the meeting until Earshot starts again.
pub const CLEANUP_LEFT_COPY: &str = "The recording is saved, but finishing the transcript \
     stopped answering, so Earshot left this meeting unprocessed. Close Earshot and open it \
     again.";
/// The note when a meeting's speech models never finished loading (T10.4o: the session's hold
/// left the load at the end, `RuntimeWarning::LiveLoadStalled`): the recording is saved and the
/// meeting left unprocessed until Earshot starts again (the desktop's T9.22b copy, in the phone's
/// words).
pub const LOAD_STALLED_COPY: &str = "The recording is saved, but Earshot's speech models did not \
     finish loading, so Earshot left this meeting unprocessed. Close Earshot and open it again.";
/// The note while a meeting records and its live transcript waits for an older meeting's
/// processing (T10.4o, the desktop's banner for a held transcript).
pub const HELD_PREVIOUS_COPY: &str =
    "Audio is recording. Earshot is still finishing your previous meeting.";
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

/// Why a meeting could not start, in the phone's words: its models not all on the phone
/// ([`models_missing`]), else a failed start.
#[must_use]
pub fn meeting_refusal(e: &earshot_runtime::RuntimeError) -> PhoneError {
    if e.is_missing_models() {
        models_missing()
    } else {
        start_error(StartError::Failed)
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
    /// A step stopped answering and was left, or the meeting's live catch-up had stalled.
    Left,
    /// The meeting's speech models never finished loading, so it was left before any step.
    LoadStalled,
    /// It ran to its end, but a speech library did not load and the processor's was used.
    LibraryReplaced,
    /// The final pass could not start, panicked or failed.
    Failed,
}

/// `end`, with a replaced speech library left unsaid when the meeting already said it
/// (`library_said`: its recording's own note, or a finish's note, was [`LIBRARY_FALLBACK_COPY`]):
/// the library is said once per meeting.
#[must_use]
pub fn once_said(end: CleanupEnd, library_said: bool) -> CleanupEnd {
    match end {
        CleanupEnd::LibraryReplaced if library_said => CleanupEnd::Done,
        other => other,
    }
}

/// The note a cleanup's end leaves on the screen ([`CleanupEnd`]); `None` when there is nothing
/// to tell.
#[must_use]
pub fn cleanup_note(end: CleanupEnd) -> Option<&'static str> {
    match end {
        CleanupEnd::Done | CleanupEnd::Stopped => None,
        CleanupEnd::Left => Some(CLEANUP_LEFT_COPY),
        CleanupEnd::LoadStalled => Some(LOAD_STALLED_COPY),
        CleanupEnd::LibraryReplaced => Some(LIBRARY_FALLBACK_COPY),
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
    /// The recording's own note (fixed copy): an engine library replaced.
    Note(&'static str),
    /// The live transcript waits (fixed copy of why), or no longer does (`None`).
    Held(Option<&'static str>),
    /// The recording is saved (the end of recording; the live work may still finish), with why
    /// it ended by itself, if it did.
    Saved(Option<&'static str>),
}

/// The screen's reading of a session event: `Levels` (the mic before any canceller, which the
/// room does not have), the mic's `VoiceActivity`, the hold's library note (a `HostNote` keyed
/// `ONNX_LIBRARY_NOTE`: [`LIBRARY_FALLBACK_COPY`]), the live transcript held or no longer held
/// (`LiveTranscript`), and `RecordingSaved`. A model load the hold left at the end
/// (`LiveLoadStalled`) comes after the recording ended: the cleanup's note says it
/// ([`CleanupEnd::LoadStalled`]). `capture` is the last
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
        RuntimeEvent::Warning(RuntimeWarning::HostNote { key, .. }) if key == ONNX_LIBRARY_NOTE => {
            Some(ScreenUpdate::Note(LIBRARY_FALLBACK_COPY))
        }
        RuntimeEvent::LiveTranscript(state) => Some(ScreenUpdate::Held(match state {
            LiveTranscriptState::Held(HoldReason::PreviousMeeting) => Some(HELD_PREVIOUS_COPY),
            // Held for the CUDA start (`cuda::hold_onnx`), which only the desktop takes: the
            // phone never holds for it, and has nothing to say if it ever did.
            LiveTranscriptState::Held(HoldReason::Starting)
            | LiveTranscriptState::CatchingUp
            | LiveTranscriptState::UpToDate
            | LiveTranscriptState::Stopped => None,
        })),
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

/// What runs on a cleanup's thread once the cleanup has ended (T10.8g; module docs).
pub type AfterCleanup = std::sync::Arc<dyn Fn() + Send + Sync>;

/// How a meeting's run ended.
pub struct Finished {
    /// Why the recording could not be finished (fixed copy): the session ended in an error.
    pub problem: Option<&'static str>,
    /// The cleanup, when the session ended with an outcome.
    pub cleanup: Option<CleanupFn>,
}

/// A started meeting, as the screen runs it (production: `phone_meeting.rs`). What it has to say
/// while it records (a note, a held transcript) reaches the screen through `run`'s updates.
pub trait Meeting: Send {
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

    /// Starts the meeting on `source`: returns once its recording has begun (its models load
    /// afterwards, on the session's hold thread).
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
    /// Why the last recording ended by itself, or why a start taken over was refused (fixed
    /// copy); `None` otherwise.
    pub problem: Option<String>,
    /// Something to know about a meeting outside its recording (fixed copy): while a meeting
    /// starts or records, its own (a speech library replaced, else its live transcript held);
    /// otherwise the newest note a meeting's cleanup left (left, failed or its models never
    /// loaded), else the last recording's own library note. `None` otherwise.
    pub note: Option<String>,
    /// The cleanup note's id, which the Record screen acknowledges once it has drawn it
    /// ([`RecordScreen::note_seen`]); `None` for no note or the recording's own.
    pub note_id: Option<u64>,
    /// When the cleanup note's meeting started (Unix ms), shown beside the note so it never reads
    /// as another meeting's; `None` for no note, the recording's own, or an unreadable clock.
    pub note_recorded_ms: Option<u64>,
    /// A meeting's work runs now: from its thread's start through its live transcript's end and
    /// its cleanup, so it already holds when the recording ends (the screen asks again every few
    /// seconds while nothing records, so a cleanup's note shows).
    pub finishing: bool,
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

/// A note a meeting's cleanup left, its meeting's start, and whether the Record screen has drawn
/// it.
#[derive(Debug)]
struct CleanupNote {
    id: u64,
    text: &'static str,
    recorded_ms: Option<u64>,
    seen: bool,
}

/// Where the current generation's start is, as Record sees it. `taken_over`: Record took the
/// start over after a Stop, so its caller has already answered and a later failure is shown in
/// the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    /// No start of this generation runs (or it has settled).
    None,
    /// The start waits for its plan or the recorder: Record takes it over.
    Waiting { taken_over: bool },
    /// The recorder answered: the start goes on alone (no takeover).
    Answered { taken_over: bool },
}

impl Pending {
    fn taken_over(self) -> bool {
        matches!(
            self,
            Self::Waiting { taken_over: true } | Self::Answered { taken_over: true }
        )
    }
}

#[derive(Debug)]
struct Inner {
    state: ScreenState,
    reading: Reading,
    problem: Option<String>,
    /// The current recording's own note (fixed copy).
    live_note: Option<&'static str>,
    /// Why the current recording's live transcript waits (fixed copy), shown only while it
    /// records (not while it stops) and only without its own note.
    held: Option<&'static str>,
    /// Notes meetings' cleanups left, oldest first; a fresh Record drops only the ones the Record
    /// screen acknowledged.
    cleanup_notes: Vec<CleanupNote>,
    /// The next cleanup note's id.
    next_note: u64,
    /// When the current recording's start was claimed (Unix ms).
    started_ms: Option<u64>,
    /// How many meetings' work runs now (their thread, then their cleanup).
    finishing: usize,
    /// Stop was pressed for the current recording.
    stop: bool,
    /// The current generation's start ([`Pending`]).
    pending: Pending,
    /// The current recording's thread has run (it owns the meeting and the end).
    running: bool,
    /// The current recording's generation: only its start and its updates change the screen.
    generation: u64,
}

impl Inner {
    fn view(&self) -> PhoneRecordingView {
        let recording = matches!(
            self.state,
            ScreenState::Starting | ScreenState::Recording | ScreenState::Stopping
        );
        let cleanup = if recording {
            None
        } else {
            self.cleanup_notes.last()
        };
        let (note, note_id, note_recorded_ms) = match cleanup {
            Some(n) => (Some(n.text), Some(n.id), n.recorded_ms),
            None => (
                self.live_note
                    .or_else(|| self.held.filter(|_| self.state == ScreenState::Recording)),
                None,
                None,
            ),
        };
        PhoneRecordingView {
            state: self.state,
            elapsed_ms: u64::try_from(self.reading.elapsed.as_millis()).unwrap_or(u64::MAX),
            level_dbfs: self.reading.level_dbfs,
            speaking: self.reading.speaking,
            problem: self.problem.clone(),
            note: note.map(str::to_owned),
            note_id,
            note_recorded_ms,
            finishing: self.finishing > 0,
        }
    }

    /// The ownership rule of a start: the screen is starting and the generation is `generation`'s.
    /// Every check after a blocking call in a start uses it.
    fn owns(&self, generation: u64) -> bool {
        self.generation == generation && self.state == ScreenState::Starting
    }

    /// Whether `generation`'s recording is the one on screen and still running.
    fn live(&self, generation: u64) -> bool {
        self.generation == generation
            && matches!(self.state, ScreenState::Recording | ScreenState::Stopping)
    }

    /// `generation`'s call to the recorder has answered: it is no longer pending, when the
    /// generation is still the screen's (a newer start owns its own).
    fn answered(&mut self, generation: u64) {
        if self.generation == generation
            && let Pending::Waiting { taken_over } = self.pending
        {
            self.pending = Pending::Answered { taken_over };
        }
    }

    /// The one settling of a start of `generation` that ends without settling the screen itself
    /// (it panicked, or its thread was lost): it is no longer pending whatever the screen shows
    /// (after a Stop too, so the next Record starts afresh), and a screen still that start's
    /// (starting, or recording or stopping with no thread run: its meeting went with it) is idle
    /// again under a new generation, so anything of it answering late owns nothing and stops
    /// what it began. Another generation, or 0 (a start that claimed nothing), is left alone.
    fn settle_lost(&mut self, generation: u64) {
        if generation == 0 || self.generation != generation {
            return;
        }
        let taken_over = self.pending.taken_over();
        self.pending = Pending::None;
        let orphan =
            matches!(self.state, ScreenState::Recording | ScreenState::Stopping) && !self.running;
        if self.state == ScreenState::Starting || orphan {
            if taken_over && self.state == ScreenState::Starting {
                // The caller waiting is the takeover's, which already answered: it hears the
                // failure from the screen.
                end(self, Some(START_FAILED_COPY.to_owned()));
            } else {
                self.state = ScreenState::Idle;
            }
            self.stop = true;
            self.generation += 1;
        }
    }
}

/// One start's claim on the screen, owned by the start for its whole life: dropped without
/// being settled (a panic unwinding, a refusal path that forgot), it settles the screen through
/// [`Inner::settle_lost`], so no separate repair is needed.
struct OwnedStart {
    shared: Arc<Shared>,
    generation: u64,
    settled: bool,
}

impl OwnedStart {
    /// The start settled the screen itself; `answer` is what its caller hears.
    fn settle<T>(mut self, answer: T) -> T {
        self.settled = true;
        answer
    }
}

impl Drop for OwnedStart {
    fn drop(&mut self) {
        if !self.settled {
            let generation = self.generation;
            self.shared.update(|i| i.settle_lost(generation));
        }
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
                ScreenUpdate::Note(note) => i.live_note = Some(note),
                ScreenUpdate::Held(why) => i.held = why,
                ScreenUpdate::Saved(problem) => end(i, problem.map(str::to_owned)),
            }
        });
    }
}

/// How the screen's threads are started (a seam: tests make it fail), as `lib.rs`'s `Spawn`.
pub type Spawn = fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// How long a meeting's start may take before the screen leaves it (T10.4o review): the start does
/// store work only (a lease, the FLAC writer, the rows), so a judgement well above any of those on
/// a phone, on the awake clock.
pub const MEETING_START_LIMIT: Duration = Duration::from_secs(30);

/// How often the start's watch looks again.
pub const START_WATCH_POLL: Duration = Duration::from_millis(250);

/// The watch of a meeting's start: the clock, the limit and how often it looks (a seam).
#[derive(Clone, Debug)]
pub struct StartWatch {
    /// Time awake.
    pub awake: earshot_proc::AwakeClock,
    /// How long the start may take.
    pub limit: Duration,
    /// How often the watch looks.
    pub poll: Duration,
    /// Told when the watch has seen the limit pass and is about to decide, and when it has
    /// decided (tests).
    #[cfg(test)]
    hook: Option<WatchHook>,
}

impl Default for StartWatch {
    fn default() -> Self {
        Self {
            awake: earshot_proc::AwakeClock::system(),
            limit: MEETING_START_LIMIT,
            poll: START_WATCH_POLL,
            #[cfg(test)]
            hook: None,
        }
    }
}

/// Where the start's watch is (tests).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchStep {
    /// The limit passed; the watch decides next.
    Deciding,
    /// The watch decided (and stopped the microphone, or not).
    Decided,
}

/// A test's hook on the start's watch.
#[cfg(test)]
#[derive(Clone)]
struct WatchHook(Arc<dyn Fn(WatchStep) + Send + Sync>);

#[cfg(test)]
impl std::fmt::Debug for WatchHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WatchHook")
    }
}

/// Tells the start's watch the meeting's start returned (or unwound), when dropped.
struct StartReturned(Arc<std::sync::atomic::AtomicBool>);

impl Drop for StartReturned {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// The recorder's source as a meeting's start receives it: the source behind a lock, so the
/// screen can stop the microphone while a start that never returns still holds it.
pub struct MicSource<S> {
    session: earshot_core::capture::CaptureSession,
    inner: Arc<Mutex<S>>,
}

impl<S: AudioSource> MicSource<S> {
    /// `source`, and the handle that stops it from outside.
    fn new(source: S) -> (Self, MicStop<S>) {
        let session = source.session().clone();
        let inner = Arc::new(Mutex::new(source));
        let stop = MicStop(Arc::downgrade(&inner));
        (Self { session, inner }, stop)
    }
}

impl<S: AudioSource> AudioSource for MicSource<S> {
    type Error = S::Error;

    fn session(&self) -> &earshot_core::capture::CaptureSession {
        &self.session
    }

    fn pump(&mut self, sink: &mut dyn CaptureSink) -> Result<SourceStatus, S::Error> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pump(sink)
    }

    fn stop(&mut self) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stop();
    }
}

/// Stops a [`MicSource`] from the start's watch. It holds the source weakly: a start that drops
/// its source (a refusal) still stops the service at once.
struct MicStop<S>(std::sync::Weak<Mutex<S>>);

impl<S: AudioSource> MicStop<S> {
    fn stop(&self) {
        if let Some(source) = self.0.upgrade() {
            source.lock().unwrap_or_else(PoisonError::into_inner).stop();
        }
    }
}

/// Reads the wall clock (Unix ms; a seam: tests pass a fixed time).
pub type WallClock = fn() -> Option<u64>;

/// The production [`WallClock`].
#[must_use]
pub fn system_ms() -> Option<u64> {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    u64::try_from(since.as_millis()).ok()
}

/// The recording screen over a [`Capture`] and [`Meetings`] (module docs).
pub struct RecordScreen<C: Capture, M: Meetings<Source = MicSource<C::Source>>> {
    capture: Arc<C>,
    meetings: Arc<M>,
    shared: Arc<Shared>,
    spawn: Spawn,
    clock: WallClock,
    watch: StartWatch,
    after: Option<AfterCleanup>,
}

impl<C: Capture, M: Meetings<Source = MicSource<C::Source>>> RecordScreen<C, M> {
    /// A screen starting `capture` and `meetings`, its threads named threads.
    pub fn new(capture: Arc<C>, meetings: Arc<M>) -> Self {
        Self::with_spawn(capture, meetings, crate::spawn_named)
    }

    /// A screen whose threads are started by `spawn`.
    pub fn with_spawn(capture: Arc<C>, meetings: Arc<M>, spawn: Spawn) -> Self {
        Self::with_seams(capture, meetings, spawn, system_ms)
    }

    /// A screen whose threads are started by `spawn` and whose recordings are stamped by `clock`.
    pub fn with_seams(capture: Arc<C>, meetings: Arc<M>, spawn: Spawn, clock: WallClock) -> Self {
        Self {
            capture,
            meetings,
            shared: Arc::new(Shared {
                inner: Mutex::new(Inner {
                    state: ScreenState::Idle,
                    reading: Reading::default(),
                    problem: None,
                    live_note: None,
                    held: None,
                    cleanup_notes: Vec::new(),
                    next_note: 0,
                    started_ms: None,
                    finishing: 0,
                    stop: false,
                    pending: Pending::None,
                    running: false,
                    generation: 0,
                }),
                changed: Condvar::new(),
            }),
            spawn,
            clock,
            watch: StartWatch::default(),
            after: None,
        }
    }

    /// The same screen running `after` once each meeting's cleanup has ended (module docs).
    #[must_use]
    pub fn with_after_cleanup(mut self, after: AfterCleanup) -> Self {
        self.after = Some(after);
        self
    }

    /// The same screen watching its meetings' starts with `watch`.
    #[must_use]
    pub fn with_start_watch(mut self, watch: StartWatch) -> Self {
        self.watch = watch;
        self
    }

    /// Watches `generation`'s meeting start: past the limit with no return, the microphone is
    /// stopped through `mic` and the screen leaves the start (ends with [`START_FAILED_COPY`]
    /// under a new generation, its stop requested), so neither Starting nor Stopping lasts for
    /// ever. A watch that cannot start leaves no bound.
    fn watch_start(&self, generation: u64, mic: MicStop<C::Source>) -> StartReturned {
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (shared, watch, seen) = (
            Arc::clone(&self.shared),
            self.watch.clone(),
            Arc::clone(&done),
        );
        let body = Box::new(move || {
            let begun = watch.awake.now();
            loop {
                if seen.load(Ordering::Acquire) {
                    return;
                }
                if watch.awake.since(begun) >= watch.limit {
                    #[cfg(test)]
                    if let Some(hook) = &watch.hook {
                        (hook.0)(WatchStep::Deciding);
                    }
                    // Decided under the screen's lock: only a start that still owns the screen
                    // is left (a start that returned meanwhile owns its meeting and its mic).
                    let mut left = false;
                    shared.update(|i| {
                        let waiting =
                            matches!(i.state, ScreenState::Starting | ScreenState::Stopping);
                        if i.generation == generation && waiting && !i.running {
                            end(i, Some(START_FAILED_COPY.to_owned()));
                            i.stop = true;
                            i.pending = Pending::None;
                            i.generation += 1;
                            left = true;
                        }
                    });
                    if left {
                        // The start still holds the source: the microphone stops here.
                        mic.stop();
                    }
                    #[cfg(test)]
                    if let Some(hook) = &watch.hook {
                        (hook.0)(WatchStep::Decided);
                    }
                    return;
                }
                std::thread::sleep(watch.poll);
            }
        });
        let _ = (self.spawn)("earshot-start-watch", body);
        StartReturned(done)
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
        self.start_claiming(&AtomicU64::new(0))
    }

    /// [`Self::start`], telling `claimed` the generation it claimed (or took over) as soon as it
    /// has one, so a caller whose thread is lost can say which start was lost
    /// ([`Self::start_lost`]). `claimed` stays 0 for a start that claimed nothing.
    ///
    /// # Errors
    /// As [`Self::start`].
    pub fn start_claiming(&self, claimed: &AtomicU64) -> Result<PhoneRecordingView, PhoneError> {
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
                    inner.live_note = None;
                    inner.held = None;
                    inner.cleanup_notes.retain(|n| !n.seen);
                    inner.started_ms = (self.clock)();
                    inner.stop = false;
                    inner.running = false;
                    if let Pending::Waiting { .. } = inner.pending {
                        // An abandoned start of this generation still waits: it is this one now,
                        // its generation kept, and its caller has already answered.
                        inner.pending = Pending::Waiting { taken_over: true };
                        claimed.store(inner.generation, Ordering::Release);
                        let view = inner.view();
                        drop(inner);
                        self.shared.changed.notify_all();
                        return Ok(view);
                    }
                    inner.pending = Pending::Waiting { taken_over: false };
                    inner.generation += 1;
                    claimed.store(inner.generation, Ordering::Release);
                    (inner.generation, inner.started_ms)
                }
            }
        };
        let (generation, claimed_ms) = generation;
        self.shared.changed.notify_all();
        let owned = OwnedStart {
            shared: Arc::clone(&self.shared),
            generation,
            settled: false,
        };
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.begin(owned, claimed_ms)
        }));
        // A panic dropped the start's claim while unwinding (settling the screen) and, with
        // everything else it held, its source.
        started.unwrap_or_else(|_| Err(start_error(StartError::Failed)))
    }

    /// A refused start of `generation`: when the screen is still that start's, it is idle again,
    /// or, when Record took the start over (its caller already answered), it ends with the
    /// refusal's copy so the current caller hears it.
    fn refused(&self, owned: OwnedStart, e: PhoneError) -> Result<PhoneRecordingView, PhoneError> {
        let generation = owned.generation;
        self.shared.update(|i| {
            let taken_over = i.pending.taken_over();
            if i.generation == generation {
                i.pending = Pending::None;
            }
            if i.owns(generation) {
                if taken_over {
                    end(i, Some(e.message.clone()));
                } else {
                    i.state = ScreenState::Idle;
                }
            } else if i.live(generation) && !i.running {
                // Stopped while its meeting started, and the meeting never started: its source
                // is gone with the refusal.
                end(i, None);
            }
        });
        owned.settle(Err(e))
    }

    /// Whether `generation`'s start still owns the screen, deciding it under one lock: a start
    /// that does not, or whose call to the recorder has `answered`, is no longer pending, so
    /// Record can never take over a start that is giving up. The view of a start that lost the
    /// screen is `Some`.
    fn still_owned(&self, generation: u64, answered: bool) -> Option<PhoneRecordingView> {
        let view = {
            let mut i = self.shared.lock();
            let owned = i.owns(generation);
            if answered || !owned {
                i.answered(generation);
            }
            (!owned).then(|| i.view())
        };
        self.shared.changed.notify_all();
        view
    }

    /// The start after the screen claimed it: plans the meeting, asks the recorder, starts the
    /// meeting, then starts its thread. After each blocking call it goes on only while it owns
    /// the screen ([`Inner::owns`]).
    fn begin(
        &self,
        owned: OwnedStart,
        claimed_ms: Option<u64>,
    ) -> Result<PhoneRecordingView, PhoneError> {
        let generation = owned.generation;
        let ready = match self.meetings.prepare() {
            Ok(ready) => ready,
            Err(e) => return self.refused(owned, e),
        };
        if let Some(view) = self.still_owned(generation, false) {
            // Stop came during the plan: the microphone is never asked for.
            drop(ready);
            return owned.settle(Ok(view));
        }
        let capture = Arc::clone(&self.capture);
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| capture.start()))
            .unwrap_or(Err(StartError::Failed));
        if let Some(view) = self.still_owned(generation, true) {
            // The source (if any) is dropped, stopping its session.
            drop(started);
            return owned.settle(Ok(view));
        }
        let source = match started {
            Ok(source) => source,
            Err(e) => return self.refused(owned, start_error(e)),
        };
        let (source, mic) = MicSource::new(source);
        let returned = self.watch_start(generation, mic);
        let meeting = self.meetings.start(ready, source);
        drop(returned);
        let meeting = match meeting {
            Ok(meeting) => meeting,
            Err(e) => return self.refused(owned, e),
        };
        let (view, forced, recorded_ms) = {
            let mut i = self.shared.lock();
            let mine = i.owns(generation);
            if mine {
                i.state = ScreenState::Recording;
            }
            // The meeting's start: the last press of this generation (a takeover's included, and
            // after a Stop too), else the one this start claimed with, never a later press's.
            let recorded_ms = if i.generation == generation {
                i.started_ms
            } else {
                claimed_ms
            };
            // A meeting that lost the screen while it started is stopped at once and still
            // finished (its recording kept, its cleanup run), changing nothing on screen.
            (i.view(), !mine, recorded_ms)
        };
        self.shared.changed.notify_all();
        let shared = Arc::clone(&self.shared);
        let spawn = self.spawn;
        let after = self.after.clone();
        let body = Box::new(move || {
            shared.update(|i| {
                i.finishing += 1;
                if i.generation == generation {
                    i.running = true;
                }
            });
            let stop = || {
                let i = shared.lock();
                forced || i.generation != generation || i.stop
            };
            let worker = Arc::clone(&shared);
            // Whether this meeting said a replaced library while it recorded.
            let mut library_said = false;
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                meeting.run(&stop, &mut |u| {
                    library_said |= u == ScreenUpdate::Note(LIBRARY_FALLBACK_COPY);
                    worker.apply(generation, u);
                })
            }));
            let finished = ran.unwrap_or(Finished {
                // The meeting was dropped while unwinding, which stopped the service.
                problem: Some(CAPTURE_STOPPED_COPY),
                cleanup: None,
            });
            // A session that ended without saying its recording was saved ends here.
            shared.update(|i| {
                if i.live(generation) {
                    end(i, finished.problem.map(str::to_owned));
                }
            });
            match finished.cleanup {
                // The meeting's count passes to its cleanup.
                Some(cleanup) => {
                    let cleanup: CleanupFn = Box::new(move || once_said(cleanup(), library_said));
                    run_cleanup(&shared, spawn, cleanup, recorded_ms, after);
                }
                None => shared.update(|i| i.finishing -= 1),
            }
        });
        if (self.spawn)("earshot-record-screen", body).is_err() {
            // The body, and with it the meeting, was dropped unrun: its session stops itself. A
            // screen stopping for it ends; one recording it is idle again.
            self.shared.update(|i| {
                if i.generation == generation {
                    match i.state {
                        ScreenState::Recording => i.state = ScreenState::Idle,
                        ScreenState::Stopping => end(i, None),
                        _ => {}
                    }
                }
            });
            return owned.settle(Err(start_error(StartError::Failed)));
        }
        owned.settle(Ok(view))
    }

    /// The start of `generation` was lost where its own claim could not settle the screen (the
    /// command's thread lost before or after the start ran): the same settling a dropped claim
    /// does ([`Inner::settle_lost`]).
    pub fn start_lost(&self, generation: u64) {
        self.shared.update(|i| i.settle_lost(generation));
    }

    /// The Record screen has drawn the cleanup note `id`: that note, and only it, counts as seen,
    /// so the next Record drops it. Nothing else marks a note seen (a poll from another tab draws
    /// nothing, and an older note the screen has not drawn stays).
    pub fn note_seen(&self, id: u64) {
        self.shared.update(|i| {
            for n in &mut i.cleanup_notes {
                if n.id == id {
                    n.seen = true;
                }
            }
        });
    }

    /// Stop: the recording ends once what was captured is saved. Changes nothing when nothing
    /// is recording.
    pub fn stop(&self) -> PhoneRecordingView {
        let view = {
            let mut inner = self.shared.lock();
            match inner.state {
                // The meeting's start holds a live source (the recorder answered): the screen
                // stops until that source is gone, when the stopped meeting ends.
                ScreenState::Starting if matches!(inner.pending, Pending::Answered { .. }) => {
                    inner.stop = true;
                    inner.state = ScreenState::Stopping;
                }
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

/// Runs a meeting's cleanup on a thread of its own, its end left as a note; a cleanup whose thread
/// cannot start is a failed one. The meeting's count in the view's `finishing` ends with it. Then
/// `after` runs on the same thread (a panic in it caught), unless the app's exit stopped the
/// cleanup or its thread could not start.
fn run_cleanup(
    shared: &Arc<Shared>,
    spawn: Spawn,
    cleanup: CleanupFn,
    recorded_ms: Option<u64>,
    after: Option<AfterCleanup>,
) {
    let note = move |i: &mut Inner, end: CleanupEnd| {
        if let Some(text) = cleanup_note(end) {
            let id = i.next_note;
            i.next_note += 1;
            i.cleanup_notes.push(CleanupNote {
                id,
                text,
                recorded_ms,
                seen: false,
            });
        }
    };
    let worker = Arc::clone(shared);
    let body = Box::new(move || {
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(cleanup))
            .unwrap_or(CleanupEnd::Failed);
        worker.update(|i| {
            i.finishing -= 1;
            note(i, end);
        });
        if end != CleanupEnd::Stopped
            && let Some(after) = after
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| after())).is_err()
        {
            eprintln!("earshot-android: the step after a cleanup panicked");
        }
    });
    if spawn("earshot-meeting-cleanup", body).is_err() {
        shared.update(|i| {
            i.finishing -= 1;
            note(i, CleanupEnd::Failed);
        });
    }
}

/// The recording screen as the app's commands reach it, whatever its capture.
pub trait RecordControl: Send + Sync + 'static {
    /// [`RecordScreen::start_claiming`].
    ///
    /// # Errors
    /// The refusal in fixed copy.
    fn start(&self, claimed: &AtomicU64) -> Result<PhoneRecordingView, PhoneError>;
    /// [`RecordScreen::stop`].
    fn stop(&self) -> PhoneRecordingView;
    /// [`RecordScreen::view`].
    fn view(&self) -> PhoneRecordingView;
    /// [`RecordScreen::start_lost`].
    fn start_lost(&self, generation: u64);
    /// [`RecordScreen::note_seen`].
    fn note_seen(&self, id: u64);
}

impl<C: Capture, M: Meetings<Source = MicSource<C::Source>>> RecordControl for RecordScreen<C, M> {
    fn start(&self, claimed: &AtomicU64) -> Result<PhoneRecordingView, PhoneError> {
        RecordScreen::start_claiming(self, claimed)
    }

    fn stop(&self) -> PhoneRecordingView {
        RecordScreen::stop(self)
    }

    fn view(&self) -> PhoneRecordingView {
        RecordScreen::view(self)
    }

    fn start_lost(&self, generation: u64) {
        RecordScreen::start_lost(self, generation);
    }

    fn note_seen(&self, id: u64) {
        RecordScreen::note_seen(self, id);
    }
}

/// The recording has ended: no level, not speaking, the elapsed time kept.
fn end(inner: &mut Inner, problem: Option<String>) {
    inner.state = ScreenState::Ended;
    inner.reading.level_dbfs = None;
    inner.reading.speaking = false;
    inner.held = None;
    inner.problem = problem;
    inner.stop = false;
}

/// The live transcript lag of every meeting recording now (T10.4): each meeting keeps its own
/// ([`Backlogs::track`]), and a cleanup reads the largest, so an older meeting's end never zeroes
/// a newer one's lag.
#[derive(Debug, Default)]
pub struct Backlogs {
    lags: Mutex<std::collections::BTreeMap<u64, Duration>>,
    next: AtomicU64,
}

impl Backlogs {
    /// A meeting's own entry, zero until it says otherwise; dropping it removes it.
    pub fn track(self: &Arc<Self>) -> BacklogSlot {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.lags
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, Duration::ZERO);
        BacklogSlot {
            backlogs: Arc::clone(self),
            id,
        }
    }

    /// The largest lag of any meeting recording now (zero when none records).
    #[must_use]
    pub fn largest(&self) -> Duration {
        self.lags
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .copied()
            .max()
            .unwrap_or_default()
    }
}

/// One meeting's entry in [`Backlogs`].
#[derive(Debug)]
pub struct BacklogSlot {
    backlogs: Arc<Backlogs>,
    id: u64,
}

impl BacklogSlot {
    /// This meeting's live transcript lag now.
    pub fn set(&self, lag: Duration) {
        if let Some(entry) = self
            .backlogs
            .lags
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&self.id)
        {
            *entry = lag;
        }
    }
}

impl Drop for BacklogSlot {
    fn drop(&mut self) {
        self.backlogs
            .lags
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

#[cfg(test)]
mod tests;
