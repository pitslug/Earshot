//! The phone's recording screen (T10.4h): Record starts T10.3's recorder ([`Capture`], the
//! [`Recorder`] in the app), a thread of its own pumps the source and reads the mic level and
//! voice activity from the captured PCM ([`MicMeter`]), and the screen asks for them
//! ([`RecordScreen::view`]) until Stop. Compiled on every target, so `cargo test -p
//! earshot-android` covers it on the host with a fake capture.
//!
//! Nothing is stored and no meeting row is made: the audio is read for the meter and dropped
//! (T10.4 turns this into a real meeting).
//!
//! - The level is the desktop's `Levels::mic_dbfs`: core's meter ([`pipeline::energy`],
//!   [`pipeline::dbfs`]) over each [`meter_interval`] of the mic at the pipeline rate.
//! - Voice activity is the runtime's [`VoiceTracker`] with [`VoiceActivityConfig`]'s defaults,
//!   the desktop meeting screen's indicator (core `EnergyVad`, no transcription), fed the mic
//!   resampled to the pipeline rate with core's [`Resampler`].
//! - The elapsed time is the audio heard: the end of the last delivered frames, from the
//!   session's origin.
//! - A start blocks on the person's answer to the microphone prompt, so callers run it off the
//!   main thread. A second start while one starts, records or stops changes nothing and answers
//!   the current view. A refused start answers fixed copy ([`start_error`]); a recording the
//!   capture ends by itself ends with fixed copy ([`capture_problem`]), never an error's text.
//! - Stop while starting ends the screen's recording at once ([`ScreenState::Ended`]), even when
//!   the prompt never answers: the start still waiting is abandoned, and when it does answer its
//!   source is dropped, which stops the service's session. A start pressed while an abandoned
//!   one still waits takes it over instead of asking the recorder again.
//! - A start that panics, or whose thread is lost ([`RecordControl::start_lost`]), leaves the
//!   screen idle, never stuck starting.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use earshot_capture_android::{AndroidSource, CaptureError};
use earshot_core::asr::MeetingTime;
use earshot_core::audio::{PIPELINE_RATE, Resampler, Sample, SampleRate};
use earshot_core::capture::{
    AudioSource, CaptureSink, DeviceTime, Discontinuity, EndOfStream, SourceStatus, TrackId,
};
use earshot_core::pipeline::{self, PipelineConfig};
use earshot_runtime::live::{VoiceActivityConfig, VoiceTracker};
use serde::Serialize;

use crate::PhoneError;
use crate::recording::{Bridge, Recorder, StartError};

/// How often the pump thread takes what the service queued (a judgement: the service reads
/// 20 ms chunks and the screen asks a few times a second).
pub const PUMP_INTERVAL: Duration = Duration::from_millis(50);

/// The span of one level reading: the desktop's meter interval
/// ([`PipelineConfig::meter_interval`] by default).
#[must_use]
pub fn meter_interval() -> Duration {
    PipelineConfig::default().meter_interval
}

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

/// Where the screen's recording is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenState {
    /// Nothing has been recorded since the app started.
    Idle,
    /// A start is waiting for the person or the service.
    Starting,
    /// The mic is being read.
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
    /// The mic's level over the last [`meter_interval`] (dBFS); `None` before the first reading
    /// and once the recording has ended.
    pub level_dbfs: Option<f32>,
    /// Whether the voice-activity indicator is on.
    pub speaking: bool,
    /// Why the last recording ended by itself (fixed copy); `None` otherwise.
    pub problem: Option<String>,
}

/// What the meter has read so far.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reading {
    /// The audio heard (from the session's origin to the end of the last frames).
    pub elapsed: Duration,
    /// The last level reading (dBFS).
    pub level_dbfs: Option<f32>,
    /// The voice-activity indicator.
    pub speaking: bool,
}

/// Reads the mic level and voice activity from a session's mic frames (module docs).
pub struct MicMeter {
    origin: DeviceTime,
    rate: SampleRate,
    resampler: Resampler,
    voice: VoiceTracker,
    /// Pipeline-rate samples resampled so far (the voice tracker's frame index).
    next: u64,
    out: Vec<Sample>,
    window_energy: f64,
    window_n: u64,
    window_len: u64,
    reading: Reading,
}

impl MicMeter {
    /// A meter for a mono mic at `rate` whose frame 0 is `origin`; `None` when the rate cannot
    /// be resampled.
    #[must_use]
    pub fn new(origin: DeviceTime, rate: SampleRate) -> Option<Self> {
        let resampler = Resampler::new(rate, PIPELINE_RATE).ok()?;
        let voice = VoiceTracker::new(&VoiceActivityConfig::default()).ok()?;
        let window_len = (PIPELINE_RATE.frames_for(meter_interval()) as u64).max(1);
        Some(Self {
            origin,
            rate,
            resampler,
            voice,
            next: 0,
            out: Vec::new(),
            window_energy: 0.0,
            window_n: 0,
            window_len,
            reading: Reading::default(),
        })
    }

    /// What has been read so far.
    #[must_use]
    pub fn reading(&self) -> Reading {
        self.reading
    }
}

impl CaptureSink for MicMeter {
    fn frames(&mut self, track: TrackId, frames: &[Sample], device_ts: DeviceTime) {
        if track != TrackId::Mic || frames.is_empty() {
            return;
        }
        let end = device_ts.after_frames(frames.len() as u64, self.rate);
        if let Some(heard) = end.checked_duration_since(self.origin) {
            self.reading.elapsed = self.reading.elapsed.max(heard);
        }
        self.out.clear();
        self.resampler.process(frames, &mut self.out);
        // Whole windows of the meter, as core's pipeline cuts them.
        let mut rest: &[Sample] = &self.out;
        while !rest.is_empty() {
            let room = usize::try_from(self.window_len - self.window_n).unwrap_or(usize::MAX);
            let (piece, tail) = rest.split_at(room.min(rest.len()));
            self.window_energy += pipeline::energy(piece);
            self.window_n += piece.len() as u64;
            if self.window_n == self.window_len {
                self.reading.level_dbfs = Some(pipeline::dbfs(self.window_energy, self.window_n));
                self.window_energy = 0.0;
                self.window_n = 0;
            }
            rest = tail;
        }
        if let Some(&(speaking, _)) = self.voice.push(self.next, &self.out).last() {
            self.reading.speaking = speaking;
        }
        self.next += self.out.len() as u64;
    }

    fn discontinuity(&mut self, _track: TrackId, _discontinuity: Discontinuity) {}

    fn end(&mut self, _end: EndOfStream) {
        let at = MeetingTime::from_pipeline_frames(self.next);
        if self.voice.finish(at).is_some() {
            self.reading.speaking = false;
        }
    }
}

#[derive(Debug)]
struct Inner {
    state: ScreenState,
    reading: Reading,
    problem: Option<&'static str>,
    /// Stop was pressed for the current recording.
    stop: bool,
    /// A call to the recorder's start has not returned yet (the screen may have given it up).
    start_pending: bool,
    /// The current recording's pump thread has run (it owns the source and the end).
    pumping: bool,
}

impl Inner {
    fn view(&self) -> PhoneRecordingView {
        PhoneRecordingView {
            state: self.state,
            elapsed_ms: u64::try_from(self.reading.elapsed.as_millis()).unwrap_or(u64::MAX),
            level_dbfs: self.reading.level_dbfs,
            speaking: self.reading.speaking,
            problem: self.problem.map(str::to_owned),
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
}

/// How the pump thread is started (a seam: tests make it fail), as `lib.rs`'s `Spawn`.
pub type Spawn = fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// What the pump thread does between pumps (a seam: tests wait less).
pub type Pause = Arc<dyn Fn() + Send + Sync>;

/// The recording screen over a [`Capture`] (module docs).
pub struct RecordScreen<C: Capture> {
    capture: Arc<C>,
    shared: Arc<Shared>,
    spawn: Spawn,
    pause: Pause,
}

impl<C: Capture> RecordScreen<C> {
    /// A screen starting `capture`, its pump thread a named thread pausing [`PUMP_INTERVAL`].
    pub fn new(capture: Arc<C>) -> Self {
        Self::with_seams(
            capture,
            crate::spawn_named,
            Arc::new(|| std::thread::sleep(PUMP_INTERVAL)),
        )
    }

    /// A screen with its thread started by `spawn` and pausing with `pause`.
    pub fn with_seams(capture: Arc<C>, spawn: Spawn, pause: Pause) -> Self {
        Self {
            capture,
            shared: Arc::new(Shared {
                inner: Mutex::new(Inner {
                    state: ScreenState::Idle,
                    reading: Reading::default(),
                    problem: None,
                    stop: false,
                    start_pending: false,
                    pumping: false,
                }),
                changed: Condvar::new(),
            }),
            spawn,
            pause,
        }
    }

    /// What the screen shows now.
    #[must_use]
    pub fn view(&self) -> PhoneRecordingView {
        self.shared.lock().view()
    }

    /// Starts recording (module docs); blocks while the person answers the prompt.
    ///
    /// # Errors
    /// The refusal in fixed copy ([`start_error`]); the screen is idle again.
    pub fn start(&self) -> Result<PhoneRecordingView, PhoneError> {
        {
            let mut inner = self.shared.lock();
            match inner.state {
                ScreenState::Starting | ScreenState::Recording | ScreenState::Stopping => {
                    return Ok(inner.view());
                }
                ScreenState::Idle | ScreenState::Ended => {
                    inner.state = ScreenState::Starting;
                    inner.reading = Reading::default();
                    inner.problem = None;
                    inner.stop = false;
                    inner.pumping = false;
                    if inner.start_pending {
                        // An abandoned start still waits for the person: it is this one now.
                        let view = inner.view();
                        drop(inner);
                        self.shared.changed.notify_all();
                        return Ok(view);
                    }
                    inner.start_pending = true;
                }
            }
        }
        self.shared.changed.notify_all();
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.begin()));
        started.unwrap_or_else(|_| {
            // Anything that panicked was dropped while unwinding, the source included.
            self.start_lost();
            Err(start_error(StartError::Failed))
        })
    }

    /// The start after the screen claimed it: asks the recorder, then starts the pump thread.
    fn begin(&self) -> Result<PhoneRecordingView, PhoneError> {
        let capture = Arc::clone(&self.capture);
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| capture.start()))
            .unwrap_or(Err(StartError::Failed));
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
        let source = match started {
            Ok(source) => source,
            Err(e) => {
                inner.state = ScreenState::Idle;
                drop(inner);
                self.shared.changed.notify_all();
                return Err(start_error(e));
            }
        };
        let Some(meter) = MicMeter::new(source.session().origin, source.session().mic.rate) else {
            inner.state = ScreenState::Idle;
            drop(inner);
            // Dropping the source stops the service's session.
            drop(source);
            self.shared.changed.notify_all();
            return Err(start_error(StartError::Failed));
        };
        inner.state = ScreenState::Recording;
        let view = inner.view();
        drop(inner);
        self.shared.changed.notify_all();
        let shared = Arc::clone(&self.shared);
        let pause = Arc::clone(&self.pause);
        let body = Box::new(move || {
            shared.update(|i| i.pumping = true);
            let worker = Arc::clone(&shared);
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                pump(source, meter, &worker, &*pause)
            }));
            if ran.is_err() {
                // The source was dropped while unwinding, which stopped the service.
                shared.update(|i| end(i, Some(CAPTURE_STOPPED_COPY)));
            }
        });
        if (self.spawn)("earshot-record-screen", body).is_err() {
            // The body, and with it the source, was dropped unrun: the service is stopped.
            self.shared.update(|i| i.state = ScreenState::Idle);
            return Err(start_error(StartError::Failed));
        }
        Ok(view)
    }

    /// A start whose caller never heard how it ended (it panicked, or the thread running it was
    /// lost): a screen still starting, or recording with no pump thread run (its source went
    /// with the panic), is idle again, so the next Record starts afresh.
    pub fn start_lost(&self) {
        self.shared.update(|i| {
            i.start_pending = false;
            let orphan = i.state == ScreenState::Recording && !i.pumping;
            if i.state == ScreenState::Starting || orphan {
                i.state = ScreenState::Idle;
            }
        });
    }

    /// Stop: the recording ends once what was captured is read. Changes nothing when nothing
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

impl<C: Capture> RecordControl for RecordScreen<C> {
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

/// The pump thread: reads the source into the meter until it ends, stopping it once Stop was
/// pressed.
fn pump<S: AudioSource<Error = CaptureError>>(
    mut source: S,
    mut meter: MicMeter,
    shared: &Shared,
    pause: &(dyn Fn() + Send + Sync),
) {
    let mut stopped = false;
    let mut problem = None;
    loop {
        if !stopped && shared.lock().stop {
            source.stop();
            stopped = true;
        }
        let status = source.pump(&mut meter);
        let reading = meter.reading();
        match status {
            Ok(SourceStatus::Ended) => break,
            Ok(status) => {
                shared.update(|i| i.reading = reading);
                if status == SourceStatus::Idle {
                    pause();
                }
            }
            // Reported once, before the failed end: the next pump ends.
            Err(e) => problem = Some(capture_problem(e)),
        }
    }
    let reading = meter.reading();
    shared.update(|i| {
        i.reading = reading;
        end(i, problem);
    });
}

#[cfg(test)]
mod tests;
