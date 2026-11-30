//! The recording screen against a fake capture and fake meetings (and once over the real
//! recorder with a fake plugin): the screen's states, what it reads from a meeting, and the fixed
//! copy of every refusal and note.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;

use earshot_capture_android::{DEFAULT_RATE, Registry};
use earshot_core::asr::MeetingTime;
use earshot_core::audio::{Sample, SampleRate};
use earshot_core::capture::{
    CaptureSession, DeviceTime, Discontinuity, EndOfStream, EndReason, TrackInfo,
};
use earshot_core::pipeline::Levels;
use earshot_runtime::live::RuntimeWarning;

use super::*;
use crate::recording::{Refusal, StartArgs, StopArgs};

/// Bounds a failing case only (a passing one never waits this long).
const GUARD: Duration = Duration::from_secs(600);

const ORIGIN: DeviceTime = DeviceTime::from_ticks(50_000_000);

fn rate() -> SampleRate {
    SampleRate::new(DEFAULT_RATE).unwrap()
}

/// `ms` of a tone at `amp`.
fn sine(ms: u64, amp: f32) -> Vec<f32> {
    let n = rate().frames_for(Duration::from_millis(ms));
    (0..n).map(|i| amp * (i as f32 * 0.05).sin()).collect()
}

enum Step {
    Frames(Vec<f32>),
    Fail(CaptureError),
}

#[derive(Default)]
struct SourceLog {
    steps: Mutex<VecDeque<Step>>,
    stops: AtomicUsize,
    dropped: AtomicBool,
    /// The next pump panics.
    panic: AtomicBool,
}

impl SourceLog {
    fn push(&self, ms: u64) {
        self.steps
            .lock()
            .unwrap()
            .push_back(Step::Frames(sine(ms, 0.1)));
    }
}

struct FakeSource {
    session: CaptureSession,
    log: Arc<SourceLog>,
    stopped: bool,
    failed: bool,
    ended: bool,
}

impl FakeSource {
    fn new(log: &Arc<SourceLog>) -> Self {
        Self {
            session: CaptureSession::new(ORIGIN, TrackInfo::new(rate()), None),
            log: Arc::clone(log),
            stopped: false,
            failed: false,
            ended: false,
        }
    }
}

impl AudioSource for FakeSource {
    type Error = CaptureError;

    fn session(&self) -> &CaptureSession {
        &self.session
    }

    fn pump(&mut self, sink: &mut dyn CaptureSink) -> Result<SourceStatus, CaptureError> {
        if self.ended {
            return Ok(SourceStatus::Ended);
        }
        assert!(
            !self.log.panic.load(Ordering::SeqCst),
            "a pump that panics (test)"
        );
        let mut delivered = false;
        loop {
            let step = self.log.steps.lock().unwrap().pop_front();
            match step {
                Some(Step::Frames(samples)) => {
                    sink.frames(TrackId::Mic, &samples, ORIGIN);
                    delivered = true;
                }
                Some(Step::Fail(e)) => {
                    self.failed = true;
                    return Err(e);
                }
                None => break,
            }
        }
        if self.stopped || self.failed {
            self.ended = true;
            sink.end(EndOfStream {
                at: ORIGIN,
                reason: if self.failed {
                    EndReason::Failed
                } else {
                    EndReason::Stopped
                },
            });
            return Ok(SourceStatus::Ended);
        }
        Ok(if delivered {
            SourceStatus::Delivered
        } else {
            SourceStatus::Idle
        })
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.log.stops.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for FakeSource {
    fn drop(&mut self) {
        self.log.dropped.store(true, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct FakeCapture {
    /// What each start answers, in order; a start past the end is refused `Failed`.
    answers: Mutex<VecDeque<Result<Arc<SourceLog>, StartError>>>,
    starts: AtomicUsize,
    /// Each start takes the next entry: `Some` waits for a message there before answering.
    gate: Mutex<VecDeque<Option<mpsc::Receiver<()>>>>,
    /// A start panics.
    panic: AtomicBool,
}

impl FakeCapture {
    fn answering(answers: Vec<Result<Arc<SourceLog>, StartError>>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            ..Self::default()
        }
    }
}

impl Capture for FakeCapture {
    type Source = FakeSource;

    fn start(&self) -> Result<FakeSource, StartError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        let gate = self.gate.lock().unwrap().pop_front().flatten();
        if let Some(gate) = gate {
            gate.recv_timeout(GUARD).unwrap();
        }
        assert!(
            !self.panic.load(Ordering::SeqCst),
            "a start that panics (test)"
        );
        let answer = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(StartError::Failed));
        answer.map(|log| FakeSource::new(&log))
    }
}

/// Counts the mic frames a fake meeting pumped.
struct Heard {
    frames: u64,
    end: Option<EndReason>,
}

impl CaptureSink for Heard {
    fn frames(&mut self, track: TrackId, frames: &[Sample], _: DeviceTime) {
        if track == TrackId::Mic {
            self.frames += frames.len() as u64;
        }
    }
    fn discontinuity(&mut self, _: TrackId, _: Discontinuity) {}
    fn end(&mut self, end: EndOfStream) {
        self.end = Some(end.reason);
    }
}

/// The level every fake reading reports.
const LEVEL: f32 = -20.0;

/// A meeting that pumps its source as a session does and says what the session would: a level
/// reading per pump with audio, speaking while it hears audio, and the end through
/// [`screen_update`] over its [`ProblemTap`].
struct FakeMeeting<S: AudioSource<Error = CaptureError>> {
    source: ProblemTap<S>,
    /// What the session says before its first pump (a hold's note, a held transcript).
    first: Vec<ScreenUpdate>,
    cleanup: Option<CleanupEnd>,
    cleanup_gate: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
    /// The session ends in an error instead of an outcome.
    session_error: bool,
    cleanups: Arc<AtomicUsize>,
}

impl<S: AudioSource<Error = CaptureError> + Send> Meeting for FakeMeeting<S> {
    fn run(
        mut self: Box<Self>,
        stop: &dyn Fn() -> bool,
        on: &mut dyn FnMut(ScreenUpdate),
    ) -> Finished {
        for update in std::mem::take(&mut self.first) {
            on(update);
        }
        let problem = self.source.problem();
        let mut heard = Heard {
            frames: 0,
            end: None,
        };
        let mut stopped = false;
        let rate = self.source.session().mic.rate;
        loop {
            if !stopped && stop() {
                self.source.stop();
                stopped = true;
            }
            let before = heard.frames;
            let status = self.source.pump(&mut heard);
            if heard.frames > before {
                on(ScreenUpdate::Level {
                    elapsed: rate.duration_of(usize::try_from(heard.frames).unwrap()),
                    dbfs: LEVEL,
                });
                on(ScreenUpdate::Speaking(true));
            }
            match status {
                Ok(SourceStatus::Ended) => break,
                Ok(SourceStatus::Idle) | Err(_) => std::thread::sleep(Duration::from_millis(1)),
                Ok(SourceStatus::Delivered) => {}
            }
        }
        if self.session_error {
            return Finished {
                problem: Some(RECORDING_NOT_FINISHED_COPY),
                cleanup: None,
            };
        }
        let saved = RuntimeEvent::RecordingSaved {
            reason: heard.end.unwrap(),
            problems: Vec::new(),
        };
        on(screen_update(&saved, problem.get()).unwrap());
        let end = self.cleanup;
        let cleanups = Arc::clone(&self.cleanups);
        let gate = Arc::clone(&self.cleanup_gate);
        Finished {
            problem: None,
            cleanup: end.map(|end| -> CleanupFn {
                Box::new(move || {
                    let gate = gate.lock().unwrap().take();
                    if let Some(gate) = gate {
                        gate.recv_timeout(GUARD).unwrap();
                    }
                    cleanups.fetch_add(1, Ordering::SeqCst);
                    end
                })
            }),
        }
    }
}

/// Meetings whose plans and starts answer as scripted.
struct FakeMeetings<S> {
    prepares: Mutex<VecDeque<Result<(), PhoneError>>>,
    prepared: AtomicUsize,
    starts: Mutex<VecDeque<Result<(), PhoneError>>>,
    /// When set, a start waits for a message here before answering.
    start_gate: Mutex<Option<mpsc::Receiver<()>>>,
    /// When set, a plan waits for a message here before answering.
    prepare_gate: Mutex<Option<mpsc::Receiver<()>>>,
    /// A plan panics (after its gate).
    prepare_panics: AtomicBool,
    /// A start panics (after its gate).
    start_panics: AtomicBool,
    /// When set, a cleanup waits for a message here before ending.
    cleanup_gate: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
    /// Starts asked of the meetings (counted before the gate).
    started: AtomicUsize,
    first: Vec<ScreenUpdate>,
    cleanup: Mutex<Option<CleanupEnd>>,
    session_error: AtomicBool,
    cleanups: Arc<AtomicUsize>,
    _source: std::marker::PhantomData<fn() -> S>,
}

impl<S> Default for FakeMeetings<S> {
    fn default() -> Self {
        Self {
            prepares: Mutex::default(),
            prepared: AtomicUsize::new(0),
            starts: Mutex::default(),
            start_gate: Mutex::default(),
            prepare_gate: Mutex::default(),
            prepare_panics: AtomicBool::new(false),
            start_panics: AtomicBool::new(false),
            cleanup_gate: Arc::default(),
            started: AtomicUsize::new(0),
            first: Vec::new(),
            cleanup: Mutex::new(Some(CleanupEnd::Done)),
            session_error: AtomicBool::new(false),
            cleanups: Arc::default(),
            _source: std::marker::PhantomData,
        }
    }
}

impl<S: AudioSource<Error = CaptureError> + Send + 'static> Meetings for FakeMeetings<S> {
    type Source = S;
    type Ready = ();

    fn prepare(&self) -> Result<(), PhoneError> {
        self.prepared.fetch_add(1, Ordering::SeqCst);
        let gate = self.prepare_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.recv_timeout(GUARD).unwrap();
        }
        assert!(
            !self.prepare_panics.load(Ordering::SeqCst),
            "a plan that panics (test)"
        );
        self.prepares.lock().unwrap().pop_front().unwrap_or(Ok(()))
    }

    fn start(&self, (): (), source: S) -> Result<Box<dyn Meeting>, PhoneError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let gate = self.start_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.recv_timeout(GUARD).unwrap();
        }
        assert!(
            !self.start_panics.load(Ordering::SeqCst),
            "a meeting start that panics (test)"
        );
        self.starts.lock().unwrap().pop_front().unwrap_or(Ok(()))?;
        Ok(Box::new(FakeMeeting {
            source: ProblemTap::new(source),
            first: self.first.clone(),
            cleanup: *self.cleanup.lock().unwrap(),
            cleanup_gate: Arc::clone(&self.cleanup_gate),
            session_error: self.session_error.load(Ordering::SeqCst),
            cleanups: Arc::clone(&self.cleanups),
        }))
    }
}

type Screen = RecordScreen<FakeCapture, FakeMeetings<MicSource<FakeSource>>>;

fn screen_with(capture: FakeCapture, meetings: FakeMeetings<MicSource<FakeSource>>) -> Screen {
    RecordScreen::with_spawn(Arc::new(capture), Arc::new(meetings), crate::spawn_named)
}

fn screen(capture: FakeCapture) -> Screen {
    screen_with(capture, FakeMeetings::default())
}

/// Ends a recording through Stop and waits for the screen to read Ended.
fn stop_and_end(s: &Screen) {
    s.stop();
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
}

#[test]
fn record_screen_starts_shows_the_meetings_readings_and_ends_on_stop() {
    let log = Arc::new(SourceLog::default());
    let s = screen(FakeCapture::answering(vec![Ok(Arc::clone(&log))]));
    assert_eq!(s.view().state, ScreenState::Idle);
    let started = s.start().unwrap();
    assert_eq!(started.state, ScreenState::Recording);
    assert_eq!((started.problem, started.note), (None, None));
    log.push(1_200);
    log.push(600);
    assert!(s.wait_until(GUARD, |v| v.speaking && v.elapsed_ms == 1_800));
    let v = s.view();
    assert_eq!(v.level_dbfs, Some(LEVEL));
    assert_eq!(v.state, ScreenState::Recording);

    let stopping = s.stop();
    assert_eq!(stopping.state, ScreenState::Stopping);
    // Ended, and its cleanup (which says nothing) done.
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended && !v.finishing));
    let ended = s.view();
    assert_eq!(
        ended,
        PhoneRecordingView {
            state: ScreenState::Ended,
            elapsed_ms: 1_800,
            level_dbfs: None,
            speaking: false,
            problem: None,
            note: None,
            note_id: None,
            note_recorded_ms: None,
            finishing: false,
        }
    );
    assert_eq!(log.stops.load(Ordering::SeqCst), 1);
    // A stop after the end changes nothing.
    assert_eq!(s.stop(), ended);
}

#[test]
fn record_screen_runs_the_meetings_cleanup_after_the_recording() {
    let log = Arc::new(SourceLog::default());
    let s = screen(FakeCapture::answering(vec![Ok(Arc::clone(&log))]));
    s.start().unwrap();
    stop_and_end(&s);
    let asked = std::time::Instant::now();
    while s.meetings.cleanups.load(Ordering::SeqCst) == 0 && asked.elapsed() < GUARD {
        std::thread::yield_now();
    }
    assert_eq!(s.meetings.cleanups.load(Ordering::SeqCst), 1);
    assert_eq!(
        s.view().note,
        None,
        "a cleanup that ran to its end says nothing"
    );
}

#[test]
fn record_screen_a_second_start_while_recording_answers_the_current_view() {
    let log = Arc::new(SourceLog::default());
    let capture = FakeCapture::answering(vec![Ok(Arc::clone(&log)), Ok(Arc::default())]);
    let s = screen(capture);
    s.start().unwrap();
    log.push(200);
    assert!(s.wait_until(GUARD, |v| v.elapsed_ms == 200));
    let again = s.start().unwrap();
    assert_eq!(again.state, ScreenState::Recording);
    assert_eq!(again.elapsed_ms, 200);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 1);
    assert_eq!(s.meetings.prepared.load(Ordering::SeqCst), 1);
    // While stopping too.
    s.stop();
    let while_stopping = s.start().unwrap();
    assert!(matches!(
        while_stopping.state,
        ScreenState::Stopping | ScreenState::Ended
    ));
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
    // After the end a start records again, from nothing.
    let next = s.start().unwrap();
    assert_eq!(next.state, ScreenState::Recording);
    assert_eq!(next.elapsed_ms, 0);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 2);
    stop_and_end(&s);
}

#[test]
fn record_screen_a_refused_start_is_fixed_copy_and_leaves_the_screen_idle() {
    let cases = [
        (
            StartError::PermissionDenied,
            "microphone_permission",
            MIC_PERMISSION_COPY,
            false,
        ),
        (
            StartError::NotAllowed,
            "not_allowed",
            NOT_ALLOWED_COPY,
            true,
        ),
        (StartError::Busy, "busy", ALREADY_RECORDING_COPY, true),
        (StartError::Failed, "internal", START_FAILED_COPY, false),
    ];
    for (refusal, kind, copy, retryable) in cases {
        let s = screen(FakeCapture::answering(vec![Err(refusal)]));
        let e = s.start().unwrap_err();
        assert_eq!(e, PhoneError::new(kind, copy, retryable), "{refusal:?}");
        assert_eq!(s.view().state, ScreenState::Idle);
        assert_eq!(start_error(refusal), e);
    }
    // A start that panics is a failed start.
    let capture = FakeCapture::default();
    capture.panic.store(true, Ordering::SeqCst);
    let s = screen(capture);
    assert_eq!(
        s.start().unwrap_err(),
        PhoneError::new("internal", START_FAILED_COPY, false)
    );
    assert_eq!(s.view().state, ScreenState::Idle);
}

#[test]
fn record_screen_missing_models_are_refused_before_the_microphone_is_asked_for() {
    let log = Arc::new(SourceLog::default());
    let meetings = FakeMeetings::default();
    meetings
        .prepares
        .lock()
        .unwrap()
        .push_back(Err(models_missing()));
    let s = screen_with(FakeCapture::answering(vec![Ok(Arc::clone(&log))]), meetings);
    let e = s.start().unwrap_err();
    assert_eq!(
        e,
        PhoneError::new("models_missing", MODELS_MISSING_COPY, false)
    );
    assert!(MODELS_MISSING_COPY.contains("Settings, under Models"));
    assert_eq!(s.view().state, ScreenState::Idle);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 0, "no prompt");
    // The next start plans again.
    s.start().unwrap();
    assert_eq!(s.meetings.prepared.load(Ordering::SeqCst), 2);
    stop_and_end(&s);
}

#[test]
fn record_screen_a_refused_meeting_start_drops_the_source_and_leaves_the_screen_idle() {
    let log = Arc::new(SourceLog::default());
    let meetings = FakeMeetings::default();
    let refusal = PhoneError::new("internal", START_FAILED_COPY, false);
    meetings
        .starts
        .lock()
        .unwrap()
        .push_back(Err(refusal.clone()));
    let s = screen_with(FakeCapture::answering(vec![Ok(Arc::clone(&log))]), meetings);
    assert_eq!(s.start().unwrap_err(), refusal);
    assert_eq!(s.view().state, ScreenState::Idle);
    assert!(log.dropped.load(Ordering::SeqCst), "the service is stopped");
}

#[test]
fn record_screen_a_capture_failure_ends_the_recording_with_fixed_copy() {
    let cases = [
        (CaptureError::RecorderUnavailable, MIC_IN_USE_COPY),
        (CaptureError::ForegroundRefused, NOT_ALLOWED_COPY),
        (CaptureError::ServiceBusy, ALREADY_RECORDING_COPY),
        (CaptureError::ReadFailed, CAPTURE_STOPPED_COPY),
        (CaptureError::ServiceEnded, CAPTURE_STOPPED_COPY),
        (CaptureError::NoAudio, CAPTURE_STOPPED_COPY),
        (CaptureError::Unknown(77), CAPTURE_STOPPED_COPY),
    ];
    for (failure, copy) in cases {
        assert_eq!(capture_problem(failure), copy);
        let log = Arc::new(SourceLog::default());
        let s = screen(FakeCapture::answering(vec![Ok(Arc::clone(&log))]));
        s.start().unwrap();
        log.push(100);
        log.steps.lock().unwrap().push_back(Step::Fail(failure));
        assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
        let v = s.view();
        assert_eq!(v.problem.as_deref(), Some(copy), "{failure:?}");
        assert_eq!(v.elapsed_ms, 100);
        assert_eq!(v.level_dbfs, None);
        // The source ended itself: no stop was sent for it.
        assert_eq!(log.stops.load(Ordering::SeqCst), 0);
        // The next start clears the problem.
        let log2 = Arc::new(SourceLog::default());
        s.capture
            .answers
            .lock()
            .unwrap()
            .push_back(Ok(Arc::clone(&log2)));
        assert_eq!(s.start().unwrap().problem, None);
        stop_and_end(&s);
    }
}

#[test]
fn record_screen_a_session_that_ends_in_an_error_says_so() {
    let log = Arc::new(SourceLog::default());
    let meetings = FakeMeetings::default();
    meetings.session_error.store(true, Ordering::SeqCst);
    let s = screen_with(FakeCapture::answering(vec![Ok(Arc::clone(&log))]), meetings);
    s.start().unwrap();
    stop_and_end(&s);
    assert_eq!(
        s.view().problem.as_deref(),
        Some(RECORDING_NOT_FINISHED_COPY)
    );
}

/// A screen whose recorder's start waits for `open` (a prompt the person has not answered).
fn waiting_start(log: &Arc<SourceLog>) -> (Arc<Screen>, mpsc::Sender<()>) {
    let capture = FakeCapture::answering(vec![Ok(Arc::clone(log))]);
    let (open, gate) = mpsc::channel();
    capture.gate.lock().unwrap().push_back(Some(gate));
    (Arc::new(screen(capture)), open)
}

#[test]
fn record_screen_stop_while_starting_ends_at_once_and_drops_the_late_source() {
    let log = Arc::new(SourceLog::default());
    let (s, open) = waiting_start(&log);
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    // The recorder was asked: it waits for the person.
    until(|| s.capture.starts.load(Ordering::SeqCst) == 1);
    // A second start while the first waits for the person starts nothing.
    assert_eq!(s.start().unwrap().state, ScreenState::Starting);
    // Stop ends the screen's recording now, whatever the prompt does.
    let stopped = s.stop();
    assert_eq!(stopped.state, ScreenState::Ended);
    assert_eq!(stopped.problem, None);
    // The prompt answers late: its source is dropped (which stops the service's session) and
    // the screen stays ended; no meeting starts.
    open.send(()).unwrap();
    assert_eq!(starter.join().unwrap().unwrap().state, ScreenState::Ended);
    assert!(log.dropped.load(Ordering::SeqCst));
    assert_eq!(s.view().state, ScreenState::Ended);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 1);
    assert_eq!(s.meetings.cleanups.load(Ordering::SeqCst), 0);
}

#[test]
fn record_screen_stop_while_the_meeting_starts_stops_until_its_source_is_gone() {
    // T10.4 (the third review): once the recorder answered, the meeting's start holds a live
    // source. Stop shows Stopping, Record meanwhile answers that view without asking the
    // recorder, and the screen ends when the stopped meeting's source is gone.
    let log = Arc::new(SourceLog::default());
    let meetings = FakeMeetings::default();
    let (open, gate) = mpsc::channel();
    *meetings.start_gate.lock().unwrap() = Some(gate);
    let s = Arc::new(screen_with(
        FakeCapture::answering(vec![Ok(Arc::clone(&log)), Ok(Arc::default())]),
        meetings,
    ));
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
    assert_eq!(s.stop().state, ScreenState::Stopping);
    // Record in the window: the Stopping view, and the recorder is not asked.
    assert_eq!(s.start().unwrap().state, ScreenState::Stopping);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 1);
    assert!(
        !log.dropped.load(Ordering::SeqCst),
        "the source is still alive"
    );
    open.send(()).unwrap();
    assert_eq!(
        starter.join().unwrap().unwrap().state,
        ScreenState::Stopping
    );
    // The meeting is stopped at once and finished: the screen ends once its source is gone.
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
    until(|| s.meetings.cleanups.load(Ordering::SeqCst) == 1);
    assert_eq!(log.stops.load(Ordering::SeqCst), 1);
    assert!(log.dropped.load(Ordering::SeqCst));
    // Now Record asks the recorder again.
    assert_eq!(s.start().unwrap().state, ScreenState::Recording);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 2);
    stop_and_end(&s);
}

#[test]
fn record_screen_a_meeting_start_refused_after_stop_ends_the_stopping_screen() {
    // Stopped while its meeting started, and the meeting refused: nothing is left to stop.
    let log = Arc::new(SourceLog::default());
    let meetings = FakeMeetings::default();
    let (open, gate) = mpsc::channel();
    *meetings.start_gate.lock().unwrap() = Some(gate);
    meetings
        .starts
        .lock()
        .unwrap()
        .push_back(Err(start_error(StartError::Failed)));
    let s = Arc::new(screen_with(
        FakeCapture::answering(vec![Ok(Arc::clone(&log))]),
        meetings,
    ));
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
    assert_eq!(s.stop().state, ScreenState::Stopping);
    open.send(()).unwrap();
    assert!(starter.join().unwrap().is_err());
    assert_eq!(s.view().state, ScreenState::Ended);
    assert!(log.dropped.load(Ordering::SeqCst));
}

#[test]
fn record_screen_record_again_while_an_abandoned_start_waits_takes_it_over() {
    let log = Arc::new(SourceLog::default());
    let (s, open) = waiting_start(&log);
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Starting));
    // The screen reads Starting before the starter thread reaches the recorder: wait (bounded)
    // until the recorder was asked, or the count below races the thread under load.
    let asked = std::time::Instant::now();
    while s.capture.starts.load(Ordering::SeqCst) == 0 && asked.elapsed() < GUARD {
        std::thread::yield_now();
    }
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 1);
    assert_eq!(s.stop().state, ScreenState::Ended);
    // Record again while the prompt still waits: the screen is starting again, and the recorder
    // is not asked a second time.
    assert_eq!(s.start().unwrap().state, ScreenState::Starting);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 1);
    open.send(()).unwrap();
    assert_eq!(
        starter.join().unwrap().unwrap().state,
        ScreenState::Recording
    );
    assert!(!log.dropped.load(Ordering::SeqCst));
    stop_and_end(&s);
    assert_eq!(log.stops.load(Ordering::SeqCst), 1);
}

fn panicking_thread(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    panic!("a thread start that panics (test)")
}

#[test]
fn record_screen_a_start_that_panics_after_the_recorder_answered_leaves_the_screen_idle() {
    let log = Arc::new(SourceLog::default());
    let s = RecordScreen::with_spawn(
        Arc::new(FakeCapture::answering(vec![Ok(Arc::clone(&log))])),
        Arc::new(FakeMeetings::default()),
        panicking_thread,
    );
    assert_eq!(
        s.start().unwrap_err(),
        PhoneError::new("internal", START_FAILED_COPY, false)
    );
    assert_eq!(s.view().state, ScreenState::Idle);
    assert!(log.dropped.load(Ordering::SeqCst));
    // Nothing is left pending: the next start asks the recorder again.
    s.capture
        .answers
        .lock()
        .unwrap()
        .push_back(Err(StartError::Busy));
    assert!(s.start().is_err());
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 2);
}

#[test]
fn record_screen_a_lost_start_leaves_the_screen_idle() {
    let log = Arc::new(SourceLog::default());
    let (s, open) = waiting_start(&log);
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    // The recorder was asked (it waits for the person).
    let asked = std::time::Instant::now();
    while s.capture.starts.load(Ordering::SeqCst) == 0 && asked.elapsed() < GUARD {
        std::thread::yield_now();
    }
    // The caller's thread was lost (lib.rs hears a JoinError): the screen is idle at once.
    let lost = s.shared.lock().generation;
    s.start_lost(lost);
    assert_eq!(s.view().state, ScreenState::Idle);
    open.send(()).unwrap();
    starter.join().unwrap().unwrap();
    assert_eq!(s.view().state, ScreenState::Idle);
    assert!(log.dropped.load(Ordering::SeqCst));
}

/// The recording thread held back until a test runs it (one test uses it at a time).
static HELD: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

fn hold_thread(name: &'static str, body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    if name == "earshot-record-screen" {
        *HELD.lock().unwrap() = Some(body);
        Ok(())
    } else {
        crate::spawn_named(name, body)
    }
}

#[test]
fn record_screen_a_lost_start_whose_thread_runs_late_stops_the_recording_at_once() {
    // T10.4h's edge: the start answered Recording, its caller was lost before the thread ran.
    let log = Arc::new(SourceLog::default());
    let s = RecordScreen::with_spawn(
        Arc::new(FakeCapture::answering(vec![Ok(Arc::clone(&log))])),
        Arc::new(FakeMeetings::default()),
        hold_thread,
    );
    assert_eq!(s.start().unwrap().state, ScreenState::Recording);
    let lost = s.shared.lock().generation;
    s.start_lost(lost);
    assert_eq!(s.view().state, ScreenState::Idle);
    // The thread runs now: it stops the recording before anything else, under the idle screen.
    let body = HELD.lock().unwrap().take().unwrap();
    log.push(500);
    body();
    assert_eq!(log.stops.load(Ordering::SeqCst), 1);
    let v = s.view();
    assert_eq!(v.state, ScreenState::Idle);
    assert_eq!(v.elapsed_ms, 0, "nothing of it reached the idle screen");
}

#[test]
fn record_screen_updates_of_an_earlier_recording_never_change_a_newer_one() {
    let s = screen(FakeCapture::default());
    let first = {
        let mut i = s.shared.lock();
        i.generation = 1;
        i.state = ScreenState::Recording;
        i.generation
    };
    s.shared.lock().generation = 2;
    s.shared.apply(
        first,
        ScreenUpdate::Level {
            elapsed: Duration::from_secs(9),
            dbfs: -3.0,
        },
    );
    s.shared
        .apply(first, ScreenUpdate::Saved(Some(MIC_IN_USE_COPY)));
    let v = s.view();
    assert_eq!(
        (v.state, v.elapsed_ms, v.problem),
        (ScreenState::Recording, 0, None)
    );
    // The current one's do.
    s.shared.apply(
        2,
        ScreenUpdate::Level {
            elapsed: Duration::from_secs(9),
            dbfs: -3.0,
        },
    );
    assert_eq!(s.view().elapsed_ms, 9_000);
}

fn no_thread(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    Err(std::io::Error::other("no thread (test)"))
}

#[test]
fn record_screen_a_recording_thread_that_cannot_start_drops_the_meeting_and_refuses() {
    let log = Arc::new(SourceLog::default());
    let s = RecordScreen::with_spawn(
        Arc::new(FakeCapture::answering(vec![Ok(Arc::clone(&log))])),
        Arc::new(FakeMeetings::default()),
        no_thread,
    );
    assert_eq!(
        s.start().unwrap_err(),
        PhoneError::new("internal", START_FAILED_COPY, false)
    );
    assert_eq!(s.view().state, ScreenState::Idle);
    // Dropping the meeting drops its source, which stops the service's session.
    assert!(log.dropped.load(Ordering::SeqCst));
}

#[test]
fn record_screen_a_recording_thread_that_panics_ends_the_recording() {
    let log = Arc::new(SourceLog::default());
    let s = screen(FakeCapture::answering(vec![Ok(Arc::clone(&log))]));
    s.start().unwrap();
    log.panic.store(true, Ordering::SeqCst);
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
    assert_eq!(s.view().problem.as_deref(), Some(CAPTURE_STOPPED_COPY));
    assert!(log.dropped.load(Ordering::SeqCst));
}

#[test]
fn record_screen_shows_the_meetings_note_while_it_records() {
    // T10.4o: the note comes from the session while it records (its hold loads the models after
    // the start), and stays on the ended screen as the last recording's own.
    let log = Arc::new(SourceLog::default());
    let meetings = FakeMeetings {
        first: vec![ScreenUpdate::Note(LIBRARY_FALLBACK_COPY)],
        ..FakeMeetings::default()
    };
    let s = screen_with(FakeCapture::answering(vec![Ok(Arc::clone(&log))]), meetings);
    s.start().unwrap();
    assert!(s.wait_until(GUARD, |v| v.note.as_deref() == Some(LIBRARY_FALLBACK_COPY)));
    stop_and_end(&s);
    assert_eq!(s.view().note.as_deref(), Some(LIBRARY_FALLBACK_COPY));
    // The next start clears it until its own session says it again.
    s.capture
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(Arc::default()));
    assert_eq!(s.start().unwrap().note, None);
    assert!(s.wait_until(GUARD, |v| v.note.as_deref() == Some(LIBRARY_FALLBACK_COPY)));
    stop_and_end(&s);
}

#[test]
fn record_screen_shows_a_held_transcript_only_while_it_records_and_below_its_own_note() {
    // T10.4o: the live transcript held for an older meeting is the recording's note while it
    // records; a library note wins over it; neither a later "no longer held" nor the end leaves
    // it on screen.
    let started = |first: Vec<ScreenUpdate>| {
        let meetings = FakeMeetings {
            first,
            ..FakeMeetings::default()
        };
        let log = Arc::new(SourceLog::default());
        let s = screen_with(FakeCapture::answering(vec![Ok(Arc::clone(&log))]), meetings);
        s.start().unwrap();
        log.push(100);
        // Levels follow the session's first updates: after one, every first update is in.
        assert!(s.wait_until(GUARD, |v| v.elapsed_ms > 0));
        s
    };
    let held = started(vec![ScreenUpdate::Held(Some(HELD_PREVIOUS_COPY))]);
    assert_eq!(held.view().note.as_deref(), Some(HELD_PREVIOUS_COPY));
    stop_and_end(&held);
    assert_eq!(held.view().note, None, "not after the recording");
    let both = started(vec![
        ScreenUpdate::Held(Some(HELD_PREVIOUS_COPY)),
        ScreenUpdate::Note(LIBRARY_FALLBACK_COPY),
    ]);
    assert_eq!(both.view().note.as_deref(), Some(LIBRARY_FALLBACK_COPY));
    stop_and_end(&both);
    let gone = started(vec![
        ScreenUpdate::Held(Some(HELD_PREVIOUS_COPY)),
        ScreenUpdate::Held(None),
    ]);
    assert_eq!(gone.view().note, None);
    stop_and_end(&gone);
}

#[test]
fn record_screen_a_left_or_failed_cleanup_leaves_its_note() {
    assert_eq!(cleanup_note(CleanupEnd::Done), None);
    assert_eq!(cleanup_note(CleanupEnd::Stopped), None);
    assert_eq!(cleanup_note(CleanupEnd::Left), Some(CLEANUP_LEFT_COPY));
    assert_eq!(cleanup_note(CleanupEnd::Failed), Some(CLEANUP_FAILED_COPY));
    assert_eq!(
        cleanup_note(CleanupEnd::LibraryReplaced),
        Some(LIBRARY_FALLBACK_COPY)
    );
    assert_eq!(
        cleanup_note(CleanupEnd::LoadStalled),
        Some(LOAD_STALLED_COPY)
    );
    for (end, note) in [
        (CleanupEnd::Left, CLEANUP_LEFT_COPY),
        (CleanupEnd::Failed, CLEANUP_FAILED_COPY),
        (CleanupEnd::LoadStalled, LOAD_STALLED_COPY),
    ] {
        let log = Arc::new(SourceLog::default());
        let meetings = FakeMeetings::default();
        *meetings.cleanup.lock().unwrap() = Some(end);
        let s = screen_with(FakeCapture::answering(vec![Ok(Arc::clone(&log))]), meetings);
        s.start().unwrap();
        s.stop();
        assert!(
            s.wait_until(GUARD, |v| v.note.as_deref() == Some(note)),
            "{end:?}"
        );
        assert_eq!(s.view().state, ScreenState::Ended);
    }
}

fn no_cleanup_thread(name: &'static str, body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    if name == "earshot-meeting-cleanup" {
        Err(std::io::Error::other("no thread (test)"))
    } else {
        crate::spawn_named(name, body)
    }
}

#[test]
fn record_screen_a_cleanup_whose_thread_cannot_start_is_a_failed_one() {
    let log = Arc::new(SourceLog::default());
    let s = RecordScreen::with_spawn(
        Arc::new(FakeCapture::answering(vec![Ok(Arc::clone(&log))])),
        Arc::new(FakeMeetings::default()),
        no_cleanup_thread,
    );
    s.start().unwrap();
    s.stop();
    assert!(s.wait_until(GUARD, |v| v.note.as_deref() == Some(CLEANUP_FAILED_COPY)));
    assert_eq!(s.meetings.cleanups.load(Ordering::SeqCst), 0);
}

// ---- the session's events ----

fn levels(end_ms: u64, mic: f32) -> RuntimeEvent {
    RuntimeEvent::Levels(Levels {
        end: MeetingTime::from_millis(end_ms),
        mic_dbfs: mic,
        cleaned_dbfs: mic - 1.0,
        reference_dbfs: None,
    })
}

#[test]
fn record_screen_reads_levels_and_the_mics_voice_activity_from_the_session() {
    assert_eq!(
        screen_update(&levels(61_250, -23.5), None),
        Some(ScreenUpdate::Level {
            elapsed: Duration::from_millis(61_250),
            dbfs: -23.5
        })
    );
    let voice = |track, speaking| RuntimeEvent::VoiceActivity {
        track,
        speaking,
        at: MeetingTime::from_millis(10),
    };
    assert_eq!(
        screen_update(&voice(TrackId::Mic, true), None),
        Some(ScreenUpdate::Speaking(true))
    );
    assert_eq!(
        screen_update(&voice(TrackId::Mic, false), None),
        Some(ScreenUpdate::Speaking(false))
    );
    assert_eq!(screen_update(&voice(TrackId::Reference, true), None), None);
    // Nothing of the transcript reaches the screen.
    let lag = RuntimeEvent::TranscriptLag {
        track: TrackId::Mic,
        behind: Duration::from_secs(1),
    };
    assert_eq!(screen_update(&lag, None), None);
}

#[test]
fn record_screen_reads_the_holds_notes_and_the_held_transcript_from_the_session() {
    use earshot_runtime::live::{HoldReason, LiveTranscriptState, ONNX_LIBRARY_NOTE};
    let note = |key: &str| {
        RuntimeEvent::Warning(RuntimeWarning::HostNote {
            key: key.to_owned(),
            message: "invented text the phone never shows".to_owned(),
        })
    };
    assert_eq!(
        screen_update(&note(ONNX_LIBRARY_NOTE), None),
        Some(ScreenUpdate::Note(LIBRARY_FALLBACK_COPY))
    );
    assert_eq!(screen_update(&note("another-key"), None), None);
    let state = |s| RuntimeEvent::LiveTranscript(s);
    assert_eq!(
        screen_update(
            &state(LiveTranscriptState::Held(HoldReason::PreviousMeeting)),
            None
        ),
        Some(ScreenUpdate::Held(Some(HELD_PREVIOUS_COPY)))
    );
    assert_eq!(
        screen_update(
            &state(LiveTranscriptState::Held(HoldReason::Starting)),
            None
        ),
        Some(ScreenUpdate::Held(None)),
        "the CUDA start is the desktop's: nothing to say on the phone"
    );
    for s in [
        LiveTranscriptState::CatchingUp,
        LiveTranscriptState::UpToDate,
        LiveTranscriptState::Stopped,
    ] {
        assert_eq!(
            screen_update(&state(s), None),
            Some(ScreenUpdate::Held(None)),
            "{s:?}"
        );
    }
    // A load left at the end comes after the recording ended: the cleanup's note says it.
    assert_eq!(
        screen_update(
            &RuntimeEvent::Warning(RuntimeWarning::LiveLoadStalled),
            None
        ),
        None
    );
}

#[test]
fn record_screen_reads_the_end_of_the_recording_with_its_problem() {
    let saved = |reason, problems| RuntimeEvent::RecordingSaved { reason, problems };
    assert_eq!(
        screen_update(&saved(EndReason::Stopped, Vec::new()), None),
        Some(ScreenUpdate::Saved(None))
    );
    assert_eq!(
        screen_update(
            &saved(EndReason::Failed, Vec::new()),
            Some(CaptureError::RecorderUnavailable)
        ),
        Some(ScreenUpdate::Saved(Some(MIC_IN_USE_COPY)))
    );
    assert_eq!(
        screen_update(&saved(EndReason::Failed, Vec::new()), None),
        Some(ScreenUpdate::Saved(Some(CAPTURE_STOPPED_COPY)))
    );
    assert_eq!(
        screen_update(
            &saved(EndReason::Stopped, vec![RuntimeWarning::LiveLoadStalled]),
            None
        ),
        Some(ScreenUpdate::Saved(Some(SAVE_PROBLEM_COPY)))
    );
}

#[test]
fn record_screen_problem_tap_keeps_the_last_capture_error() {
    let log = Arc::new(SourceLog::default());
    let mut tap = ProblemTap::new(FakeSource::new(&log));
    let problem = tap.problem();
    let mut heard = Heard {
        frames: 0,
        end: None,
    };
    log.push(20);
    assert_eq!(tap.pump(&mut heard).unwrap(), SourceStatus::Delivered);
    assert_eq!(problem.get(), None);
    log.steps
        .lock()
        .unwrap()
        .push_back(Step::Fail(CaptureError::NoAudio));
    assert!(tap.pump(&mut heard).is_err());
    assert_eq!(problem.get(), Some(CaptureError::NoAudio));
    tap.stop();
    assert_eq!(log.stops.load(Ordering::SeqCst), 1);
    assert_eq!(heard.frames, 960);
}

// ---- over the real recorder ----

/// A plugin that grants everything and records the sessions it is asked to start and stop.
#[derive(Default, Clone)]
struct Plugin(Arc<Mutex<Vec<String>>>);

impl Bridge for Plugin {
    fn ensure_permissions(&self) -> Result<(), Refusal> {
        self.0.lock().unwrap().push("permissions".into());
        Ok(())
    }

    fn start(&self, args: StartArgs) -> Result<(), Refusal> {
        self.0
            .lock()
            .unwrap()
            .push(format!("start {}", args.session));
        Ok(())
    }

    fn stop(&self, args: StopArgs, done: Box<dyn FnOnce() + Send>) {
        self.0
            .lock()
            .unwrap()
            .push(format!("stop {}", args.session));
        done();
    }
}

#[test]
fn record_screen_over_the_recorder_records_the_services_audio_and_stops_its_session() {
    let registry = Registry::new();
    let plugin = Plugin::default();
    let recorder = Recorder::new(plugin.clone(), registry.clone(), Arc::new(|| Some(ORIGIN)));
    let s = RecordScreen::with_spawn(
        Arc::new(recorder),
        Arc::new(FakeMeetings::<MicSource<AndroidSource>>::default()),
        crate::spawn_named,
    );
    assert_eq!(s.start().unwrap().state, ScreenState::Recording);
    let session = match plugin.0.lock().unwrap().as_slice() {
        [p, start] if p == "permissions" => start.strip_prefix("start ").unwrap().parse().unwrap(),
        other => panic!("{other:?}"),
    };
    let producer = registry
        .producer(earshot_capture_android::SessionId::from_raw(session))
        .unwrap();
    // 300 ms of PCM16, stamped at the origin, as the service sends it.
    let pcm: Vec<i16> = sine(300, 0.25)
        .iter()
        .map(|&x| earshot_core::audio::f32_to_i16(x))
        .collect();
    let nanos = i64::try_from(ORIGIN.ticks() * 100).unwrap();
    assert!(producer.chunk(&pcm, nanos, None));
    assert!(s.wait_until(GUARD, |v| v.elapsed_ms == 300 && v.level_dbfs.is_some()));
    s.stop();
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
    assert_eq!(s.view().problem, None);
    assert_eq!(
        plugin.0.lock().unwrap().last().unwrap(),
        &format!("stop {session}")
    );
}

// ---- the view's shape ----

#[test]
fn record_screen_view_serialises_as_the_shared_table_says() {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/ui/phone_recording_view_cases.json"
    ))
    .unwrap();
    let views = [
        PhoneRecordingView {
            state: ScreenState::Idle,
            elapsed_ms: 0,
            level_dbfs: None,
            speaking: false,
            problem: None,
            note: None,
            note_id: None,
            note_recorded_ms: None,
            finishing: false,
        },
        PhoneRecordingView {
            state: ScreenState::Recording,
            elapsed_ms: 61_250,
            level_dbfs: Some(-23.5),
            speaking: true,
            problem: None,
            note: Some(LIBRARY_FALLBACK_COPY.into()),
            note_id: None,
            note_recorded_ms: None,
            finishing: false,
        },
        PhoneRecordingView {
            state: ScreenState::Ended,
            elapsed_ms: 4_000,
            level_dbfs: None,
            speaking: false,
            problem: Some(MIC_IN_USE_COPY.into()),
            note: Some(CLEANUP_LEFT_COPY.into()),
            note_id: Some(3),
            note_recorded_ms: Some(1_768_435_200_000),
            finishing: true,
        },
    ];
    let cases = table["cases"].as_array().unwrap();
    assert_eq!(cases.len(), views.len());
    for (view, case) in views.iter().zip(cases) {
        assert_eq!(&serde_json::to_value(view).unwrap(), case);
    }
    // Every state's word, as the UI reads them.
    let states: Vec<String> = [
        ScreenState::Idle,
        ScreenState::Starting,
        ScreenState::Recording,
        ScreenState::Stopping,
        ScreenState::Ended,
    ]
    .iter()
    .map(|s| {
        serde_json::to_value(s)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    })
    .collect();
    let words: Vec<String> = table["states"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(states, words);
}

// ---- the review of T10.4 ----

/// Waits (bounded) until `done` holds.
fn until(done: impl Fn() -> bool) {
    let asked = std::time::Instant::now();
    while !done() && asked.elapsed() < GUARD {
        std::thread::yield_now();
    }
    assert!(done(), "never happened");
}

#[test]
fn record_screen_a_start_that_lost_the_screen_never_claims_a_newer_starts_state() {
    // Record 1 held in its meeting's start, its command's thread lost (the screen settles idle),
    // Record 2 claimed afresh and held at the recorder; then 1's meeting start returns, and later
    // its command reports the loss again. Neither may take Record 2's screen.
    let (first, second) = (
        Arc::new(SourceLog::default()),
        Arc::new(SourceLog::default()),
    );
    let capture = FakeCapture::answering(vec![Ok(Arc::clone(&first)), Ok(Arc::clone(&second))]);
    let (open_second, second_gate) = mpsc::channel();
    capture.gate.lock().unwrap().push_back(None);
    capture.gate.lock().unwrap().push_back(Some(second_gate));
    let meetings = FakeMeetings::default();
    let (open_meeting, meeting_gate) = mpsc::channel();
    *meetings.start_gate.lock().unwrap() = Some(meeting_gate);
    let s = Arc::new(screen_with(capture, meetings));
    let claimed = Arc::new(AtomicU64::new(0));
    let starter = {
        let (s, claimed) = (Arc::clone(&s), Arc::clone(&claimed));
        std::thread::spawn(move || s.start_claiming(&claimed))
    };
    until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
    let lost = claimed.load(Ordering::SeqCst);
    s.start_lost(lost);
    assert_eq!(s.view().state, ScreenState::Idle);
    let restarter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.capture.starts.load(Ordering::SeqCst) == 2);
    assert_eq!(s.view().state, ScreenState::Starting);
    // 1's meeting start returns: it is stopped and finished, the screen untouched.
    open_meeting.send(()).unwrap();
    assert_eq!(
        starter.join().unwrap().unwrap().state,
        ScreenState::Starting
    );
    until(|| s.meetings.cleanups.load(Ordering::SeqCst) == 1);
    assert_eq!(
        first.stops.load(Ordering::SeqCst),
        1,
        "the first meeting stopped"
    );
    assert_eq!(
        s.view().state,
        ScreenState::Starting,
        "still the newer start's"
    );
    // The lost command's report arrives late: it names 1, not 2.
    s.start_lost(lost);
    assert_eq!(
        s.view().state,
        ScreenState::Starting,
        "still the newer start's"
    );
    // The newer start goes on and records.
    open_second.send(()).unwrap();
    assert_eq!(
        restarter.join().unwrap().unwrap().state,
        ScreenState::Recording
    );
    second.push(300);
    assert!(s.wait_until(GUARD, |v| v.elapsed_ms == 300));
    stop_and_end(&s);
    assert_eq!(second.stops.load(Ordering::SeqCst), 1);
}

#[test]
fn record_screen_a_lost_start_answering_late_never_claims_a_newer_starts_state() {
    // The second route: a start whose thread is lost while its recorder waits; Record starts
    // afresh (its recorder held too), and the lost start's late answer, coming while the newer
    // start is still starting, owns nothing. The fake recorder hands out its answers in the order
    // the starts answer.
    let (late, newer) = (
        Arc::new(SourceLog::default()),
        Arc::new(SourceLog::default()),
    );
    let capture = FakeCapture::answering(vec![Ok(Arc::clone(&late)), Ok(Arc::clone(&newer))]);
    let (open_first, first_gate) = mpsc::channel();
    let (open_second, second_gate) = mpsc::channel();
    capture.gate.lock().unwrap().push_back(Some(first_gate));
    capture.gate.lock().unwrap().push_back(Some(second_gate));
    let s = Arc::new(screen(capture));
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.capture.starts.load(Ordering::SeqCst) == 1);
    let lost = s.shared.lock().generation;
    s.start_lost(lost);
    assert_eq!(s.view().state, ScreenState::Idle);
    // Record asks the recorder afresh (no takeover of the lost start).
    let restarter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.capture.starts.load(Ordering::SeqCst) == 2);
    assert_eq!(s.view().state, ScreenState::Starting);
    open_first.send(()).unwrap();
    starter.join().unwrap().unwrap();
    assert!(
        late.dropped.load(Ordering::SeqCst),
        "the late source is dropped"
    );
    assert_eq!(
        s.view().state,
        ScreenState::Starting,
        "still the newer start's"
    );
    open_second.send(()).unwrap();
    assert_eq!(
        restarter.join().unwrap().unwrap().state,
        ScreenState::Recording
    );
    newer.push(200);
    assert!(s.wait_until(GUARD, |v| v.elapsed_ms == 200));
    stop_and_end(&s);
}

#[test]
fn record_screen_stop_during_the_plan_never_asks_for_the_microphone() {
    let meetings = FakeMeetings::default();
    let (open, gate) = mpsc::channel();
    *meetings.prepare_gate.lock().unwrap() = Some(gate);
    let s = Arc::new(screen_with(
        FakeCapture::answering(vec![Ok(Arc::default())]),
        meetings,
    ));
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.meetings.prepared.load(Ordering::SeqCst) == 1);
    assert_eq!(s.stop().state, ScreenState::Ended);
    open.send(()).unwrap();
    assert_eq!(starter.join().unwrap().unwrap().state, ScreenState::Ended);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 0, "no prompt");
    // Nothing is left pending: the next Record plans afresh.
    s.start().unwrap();
    assert_eq!(s.meetings.prepared.load(Ordering::SeqCst), 2);
    stop_and_end(&s);
}

#[test]
fn record_screen_a_refusal_after_a_takeover_reaches_the_screen_with_its_copy() {
    let capture = FakeCapture::answering(vec![Err(StartError::Busy)]);
    let (open, gate) = mpsc::channel();
    capture.gate.lock().unwrap().push_back(Some(gate));
    let s = Arc::new(screen(capture));
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.capture.starts.load(Ordering::SeqCst) == 1);
    s.stop();
    // Record takes the waiting start over; its caller answers now.
    assert_eq!(s.start().unwrap().state, ScreenState::Starting);
    open.send(()).unwrap();
    assert!(starter.join().unwrap().is_err());
    // The refusal is the screen's now, in its copy.
    let v = s.view();
    assert_eq!(v.state, ScreenState::Ended);
    assert_eq!(v.problem.as_deref(), Some(ALREADY_RECORDING_COPY));
}

#[test]
fn record_screen_a_cleanups_note_waits_for_nothing_recording_and_is_kept_until_shown() {
    let (first, second) = (
        Arc::new(SourceLog::default()),
        Arc::new(SourceLog::default()),
    );
    let meetings = FakeMeetings::default();
    *meetings.cleanup.lock().unwrap() = Some(CleanupEnd::Left);
    let (release, gate) = mpsc::channel();
    *meetings.cleanup_gate.lock().unwrap() = Some(gate);
    let s = screen_with(
        FakeCapture::answering(vec![Ok(Arc::clone(&first)), Ok(Arc::clone(&second))]),
        meetings,
    );
    s.start().unwrap();
    stop_and_end(&s);
    // The meeting's work runs on (its cleanup held): the view says so from the moment it reads
    // Ended, so the screen goes on asking every few seconds.
    assert!(s.view().finishing);
    // A new meeting records meanwhile; the first one's cleanup ends while it records.
    s.start().unwrap();
    release.send(()).unwrap();
    until(|| s.meetings.cleanups.load(Ordering::SeqCst) == 1);
    until(|| !s.shared.lock().cleanup_notes.is_empty());
    let v = s.view();
    assert_eq!(v.state, ScreenState::Recording);
    assert_eq!(v.note, None, "never over another meeting's recording");
    // Once nothing records it shows; once the Record screen drew it, a fresh Record drops it.
    stop_and_end(&s);
    let shown = s.view();
    assert_eq!(shown.note.as_deref(), Some(CLEANUP_LEFT_COPY));
    s.note_seen(shown.note_id.unwrap());
    s.capture
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(Arc::default()));
    assert_eq!(s.start().unwrap().note, None);
    stop_and_end(&s);
}

#[test]
fn record_screen_an_unread_cleanup_note_survives_the_next_record() {
    let meetings = FakeMeetings::default();
    *meetings.cleanup.lock().unwrap() = Some(CleanupEnd::Failed);
    let (release, gate) = mpsc::channel();
    *meetings.cleanup_gate.lock().unwrap() = Some(gate);
    let s = screen_with(
        FakeCapture::answering(vec![Ok(Arc::default()), Ok(Arc::default())]),
        meetings,
    );
    s.start().unwrap();
    s.stop();
    // The note arrives unread and Record comes before any view shows it.
    release.send(()).unwrap();
    until(|| s.meetings.cleanups.load(Ordering::SeqCst) == 1);
    until(|| !s.shared.lock().cleanup_notes.is_empty());
    assert_eq!(s.start().unwrap().note, None);
    stop_and_end(&s);
    assert_eq!(s.view().note.as_deref(), Some(CLEANUP_FAILED_COPY));
}

#[test]
fn record_screen_backlogs_are_each_meetings_own() {
    let backlogs = Arc::new(Backlogs::default());
    assert_eq!(backlogs.largest(), Duration::ZERO);
    let older = backlogs.track();
    let newer = backlogs.track();
    older.set(Duration::from_secs(3));
    newer.set(Duration::from_secs(8));
    assert_eq!(backlogs.largest(), Duration::from_secs(8));
    // The newer meeting's lag stands whatever the older one does.
    older.set(Duration::ZERO);
    drop(older);
    assert_eq!(backlogs.largest(), Duration::from_secs(8));
    newer.set(Duration::from_secs(1));
    assert_eq!(backlogs.largest(), Duration::from_secs(1));
    drop(newer);
    assert_eq!(backlogs.largest(), Duration::ZERO);
}

#[test]
fn record_screen_a_meeting_that_cannot_start_says_why_in_fixed_copy() {
    use earshot_runtime::RuntimeError;
    let missing = [
        RuntimeError::UnknownModel("an-invented-model".into()),
        RuntimeError::ModelMissing {
            path: "nowhere".into(),
            fetch_set: None,
        },
    ];
    for e in &missing {
        assert_eq!(meeting_refusal(e), models_missing(), "{e:?}");
    }
    assert_eq!(
        meeting_refusal(&RuntimeError::Internal("an invented failure")),
        start_error(StartError::Failed)
    );
}

#[test]
fn record_screen_copy_is_the_owners_words() {
    // Each line verbatim (the owner, 2026-11-29: accepted, the speech-library line replaced).
    let pinned = [
        (
            MODELS_MISSING_COPY,
            "Earshot needs its speech models to record. Download them in Settings, under Models, then try again.",
        ),
        (
            SAVE_PROBLEM_COPY,
            "Earshot could not save all of this recording. Check that the phone has free space.",
        ),
        (
            RECORDING_NOT_FINISHED_COPY,
            "Earshot could not finish this recording.",
        ),
        (
            LIBRARY_FALLBACK_COPY,
            "Earshot could not load one of its speech libraries. Close Earshot and open it again.",
        ),
        (
            CLEANUP_LEFT_COPY,
            "The recording is saved, but finishing the transcript stopped answering, so Earshot left this meeting unprocessed. Close Earshot and open it again.",
        ),
        (
            CLEANUP_FAILED_COPY,
            "The recording is saved, but Earshot could not finish the transcript or find the speakers.",
        ),
    ];
    for (copy, words) in pinned {
        assert_eq!(copy, words);
    }
}

// ---- the second review of T10.4 ----

#[test]
fn record_screen_a_start_that_panics_after_stop_leaves_nothing_pending() {
    // The reviewer's sequence: Record, the plan held, Stop, the plan panics, Record again: the
    // second Record really starts (never a Starting with nothing running).
    let meetings = FakeMeetings::default();
    let (open, gate) = mpsc::channel();
    *meetings.prepare_gate.lock().unwrap() = Some(gate);
    meetings.prepare_panics.store(true, Ordering::SeqCst);
    let log = Arc::new(SourceLog::default());
    let s = Arc::new(screen_with(
        FakeCapture::answering(vec![Ok(Arc::clone(&log))]),
        meetings,
    ));
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.meetings.prepared.load(Ordering::SeqCst) == 1);
    assert_eq!(s.stop().state, ScreenState::Ended);
    open.send(()).unwrap();
    assert_eq!(
        starter.join().unwrap().unwrap_err(),
        start_error(StartError::Failed)
    );
    assert_eq!(s.view().state, ScreenState::Ended);
    // Record again starts afresh: it plans and asks the recorder.
    s.meetings.prepare_panics.store(false, Ordering::SeqCst);
    assert_eq!(s.start().unwrap().state, ScreenState::Recording);
    assert_eq!(s.meetings.prepared.load(Ordering::SeqCst), 2);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 1);
    stop_and_end(&s);
}

#[test]
fn record_screen_an_older_starts_panic_never_abandons_a_newer_start() {
    // Record 1 held in its meeting's start, its command's thread lost (the screen settles idle),
    // Record 2 claimed afresh and held at the recorder; then 1 panics starting its recording
    // thread (its claim settles on the unwind). Record 2 goes on and records.
    let (first, second) = (
        Arc::new(SourceLog::default()),
        Arc::new(SourceLog::default()),
    );
    let capture = FakeCapture::answering(vec![Ok(Arc::clone(&first)), Ok(Arc::clone(&second))]);
    let (open_second, second_gate) = mpsc::channel();
    capture.gate.lock().unwrap().push_back(None);
    capture.gate.lock().unwrap().push_back(Some(second_gate));
    let meetings = FakeMeetings::default();
    let (open_meeting, meeting_gate) = mpsc::channel();
    *meetings.start_gate.lock().unwrap() = Some(meeting_gate);
    let s = Arc::new(RecordScreen::with_spawn(
        Arc::new(capture),
        Arc::new(meetings),
        first_recording_thread_panics,
    ));
    let claimed = Arc::new(AtomicU64::new(0));
    let starter = {
        let (s, claimed) = (Arc::clone(&s), Arc::clone(&claimed));
        std::thread::spawn(move || s.start_claiming(&claimed))
    };
    until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
    s.start_lost(claimed.load(Ordering::SeqCst));
    let restarter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.capture.starts.load(Ordering::SeqCst) == 2);
    open_meeting.send(()).unwrap();
    assert!(starter.join().unwrap().is_err(), "1 panicked");
    assert!(
        first.dropped.load(Ordering::SeqCst),
        "1's source went with it"
    );
    assert_eq!(s.view().state, ScreenState::Starting, "2 is untouched");
    open_second.send(()).unwrap();
    assert_eq!(
        restarter.join().unwrap().unwrap().state,
        ScreenState::Recording
    );
    second.push(200);
    assert!(s.wait_until(GUARD, |v| v.elapsed_ms == 200));
    stop_and_end(&s);
}

/// The first recording thread's start panics; every other thread starts (one test uses it).
static RECORDING_THREADS: AtomicUsize = AtomicUsize::new(0);

fn first_recording_thread_panics(
    name: &'static str,
    body: Box<dyn FnOnce() + Send>,
) -> std::io::Result<()> {
    if name == "earshot-record-screen" && RECORDING_THREADS.fetch_add(1, Ordering::SeqCst) == 0 {
        panic!("a thread start that panics (test)");
    }
    crate::spawn_named(name, body)
}

#[test]
fn record_screen_a_lost_start_names_its_generation_and_touches_no_other() {
    let s = screen(FakeCapture::answering(vec![Ok(Arc::default())]));
    let claimed = AtomicU64::new(0);
    s.start_claiming(&claimed).unwrap();
    let mine = claimed.load(Ordering::SeqCst);
    assert_ne!(mine, 0, "the generation claimed is told");
    // A start that claimed nothing, or an older one, changes nothing.
    s.start_lost(0);
    s.start_lost(mine - 1);
    assert_eq!(s.view().state, ScreenState::Recording);
    stop_and_end(&s);
    // A second start while one records claims nothing.
    let again = AtomicU64::new(0);
    s.capture
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(Arc::default()));
    s.start_claiming(&again).unwrap();
    let busy = AtomicU64::new(0);
    s.start_claiming(&busy).unwrap();
    assert_eq!(busy.load(Ordering::SeqCst), 0);
    stop_and_end(&s);
}

/// The fixed time a test screen stamps its recordings with.
const RECORDED_MS: u64 = 1_768_435_200_000;

fn fixed_clock() -> Option<u64> {
    Some(RECORDED_MS)
}

#[test]
fn record_screen_a_cleanup_note_is_seen_only_when_the_record_screen_says_so_and_names_its_meeting()
{
    let meetings = FakeMeetings::default();
    *meetings.cleanup.lock().unwrap() = Some(CleanupEnd::Left);
    let s = RecordScreen::with_seams(
        Arc::new(FakeCapture::answering(vec![
            Ok(Arc::default()),
            Ok(Arc::default()),
            Ok(Arc::default()),
        ])),
        Arc::new(meetings),
        crate::spawn_named,
        fixed_clock,
    );
    s.start().unwrap();
    s.stop();
    until(|| !s.shared.lock().cleanup_notes.is_empty());
    let v = s.view();
    assert_eq!(
        v.note.as_deref(),
        Some(CLEANUP_LEFT_COPY),
        "the owner's words"
    );
    assert_eq!(
        v.note_recorded_ms,
        Some(RECORDED_MS),
        "its own meeting's start"
    );
    let id = v.note_id.unwrap();
    // Polls from any tab draw nothing: many views later, a fresh Record keeps the note.
    for _ in 0..5 {
        let _ = s.view();
    }
    // The later meetings' cleanups leave nothing.
    *s.meetings.cleanup.lock().unwrap() = None;
    s.start().unwrap();
    assert_eq!(s.view().note, None, "not over a recording");
    stop_and_end(&s);
    assert_eq!(s.view().note_id, Some(id), "still there, unseen");
    // The Record screen drew it: the next Record drops it.
    s.note_seen(id);
    s.start().unwrap();
    stop_and_end(&s);
    let v = s.view();
    assert_eq!((v.note, v.note_id, v.note_recorded_ms), (None, None, None));
}

// ---- the third review of T10.4 ----

/// The recording thread held back until a test runs it (this test's own slot).
static HELD_STOPPING: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

fn hold_stopping_thread(name: &'static str, body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    if name == "earshot-record-screen" {
        *HELD_STOPPING.lock().unwrap() = Some(body);
        Ok(())
    } else {
        crate::spawn_named(name, body)
    }
}

#[test]
fn record_screen_a_lost_start_stopped_before_its_thread_ran_is_idle_and_stops_the_recording() {
    // The orphan rule covers Stopping: Stop between the Recording transition and a thread that
    // never runs (or runs late) still leaves an idle screen and a stopped recording.
    let log = Arc::new(SourceLog::default());
    let s = RecordScreen::with_spawn(
        Arc::new(FakeCapture::answering(vec![Ok(Arc::clone(&log))])),
        Arc::new(FakeMeetings::default()),
        hold_stopping_thread,
    );
    assert_eq!(s.start().unwrap().state, ScreenState::Recording);
    assert_eq!(s.stop().state, ScreenState::Stopping);
    let lost = s.shared.lock().generation;
    s.start_lost(lost);
    assert_eq!(s.view().state, ScreenState::Idle);
    let body = HELD_STOPPING.lock().unwrap().take().unwrap();
    log.push(500);
    body();
    assert_eq!(log.stops.load(Ordering::SeqCst), 1);
    let v = s.view();
    assert_eq!((v.state, v.elapsed_ms), (ScreenState::Idle, 0));
    // Nothing is left pending: Record starts afresh.
    s.capture
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(Arc::default()));
    assert_eq!(s.start().unwrap().state, ScreenState::Recording);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 2);
}

#[test]
fn record_screen_note_seen_marks_only_the_note_drawn() {
    // Two notes; the screen draws the newer one and says so: the older one, never drawn, stays.
    let meetings = FakeMeetings::default();
    *meetings.cleanup.lock().unwrap() = Some(CleanupEnd::Failed);
    let s = screen_with(
        FakeCapture::answering(vec![
            Ok(Arc::default()),
            Ok(Arc::default()),
            Ok(Arc::default()),
        ]),
        meetings,
    );
    s.start().unwrap();
    s.stop();
    until(|| s.shared.lock().cleanup_notes.len() == 1);
    *s.meetings.cleanup.lock().unwrap() = Some(CleanupEnd::Left);
    s.start().unwrap();
    s.stop();
    until(|| s.shared.lock().cleanup_notes.len() == 2);
    let v = s.view();
    assert_eq!(
        v.note.as_deref(),
        Some(CLEANUP_LEFT_COPY),
        "the newer is drawn"
    );
    s.note_seen(v.note_id.unwrap());
    *s.meetings.cleanup.lock().unwrap() = None;
    s.start().unwrap();
    stop_and_end(&s);
    // The older note, never drawn, is still there; the drawn one is gone.
    let v = s.view();
    assert_eq!(v.note.as_deref(), Some(CLEANUP_FAILED_COPY));
    assert_eq!(s.shared.lock().cleanup_notes.len(), 1);
}

/// A clock that moves on by a second at each read (one test uses it).
static TICKS: AtomicU64 = AtomicU64::new(1_000_000);

fn ticking_clock() -> Option<u64> {
    Some(TICKS.fetch_add(1_000, Ordering::SeqCst))
}

#[test]
fn record_screen_a_meeting_that_lost_the_screen_names_its_own_press_never_a_later_one() {
    // Record 1 held in its meeting's start, its command's thread lost, Record 2 claimed afresh:
    // meeting 1 is still finished, and its cleanup's note carries meeting 1's press time, not
    // Record 2's.
    let (first, second) = (
        Arc::new(SourceLog::default()),
        Arc::new(SourceLog::default()),
    );
    let capture = FakeCapture::answering(vec![Ok(Arc::clone(&first)), Ok(Arc::clone(&second))]);
    let (open_second, second_gate) = mpsc::channel();
    capture.gate.lock().unwrap().push_back(None);
    capture.gate.lock().unwrap().push_back(Some(second_gate));
    let meetings = FakeMeetings::default();
    *meetings.cleanup.lock().unwrap() = Some(CleanupEnd::Left);
    let (open_meeting, meeting_gate) = mpsc::channel();
    *meetings.start_gate.lock().unwrap() = Some(meeting_gate);
    let s = Arc::new(RecordScreen::with_seams(
        Arc::new(capture),
        Arc::new(meetings),
        crate::spawn_named,
        ticking_clock,
    ));
    let claimed = Arc::new(AtomicU64::new(0));
    let starter = {
        let (s, claimed) = (Arc::clone(&s), Arc::clone(&claimed));
        std::thread::spawn(move || s.start_claiming(&claimed))
    };
    until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
    let first_press = s.shared.lock().started_ms.unwrap();
    s.start_lost(claimed.load(Ordering::SeqCst));
    let restarter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.capture.starts.load(Ordering::SeqCst) == 2);
    let second_press = s.shared.lock().started_ms.unwrap();
    assert_ne!(first_press, second_press);
    open_meeting.send(()).unwrap();
    starter.join().unwrap().unwrap();
    until(|| !s.shared.lock().cleanup_notes.is_empty());
    let recorded = s.shared.lock().cleanup_notes[0].recorded_ms;
    assert_eq!(recorded, Some(first_press), "meeting 1's own press");
    // Meeting 2's cleanup leaves nothing.
    *s.meetings.cleanup.lock().unwrap() = None;
    open_second.send(()).unwrap();
    restarter.join().unwrap().unwrap();
    stop_and_end(&s);
}

// ---- the final review of T10.4 ----

/// A screen whose meeting start waits at `gate`, its recorder answering `log`.
fn meeting_start_held(log: &Arc<SourceLog>, spawn: Spawn) -> (Arc<Screen>, mpsc::Sender<()>) {
    let meetings = FakeMeetings::default();
    let (open, gate) = mpsc::channel();
    *meetings.start_gate.lock().unwrap() = Some(gate);
    let s = RecordScreen::with_spawn(
        Arc::new(FakeCapture::answering(vec![Ok(Arc::clone(log))])),
        Arc::new(meetings),
        spawn,
    );
    (Arc::new(s), open)
}

fn no_recording_thread(name: &'static str, body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    if name == "earshot-record-screen" {
        Err(std::io::Error::other("no thread (test)"))
    } else {
        crate::spawn_named(name, body)
    }
}

#[test]
fn record_screen_stopped_while_its_meeting_starts_then_no_recording_thread_ends_the_screen() {
    let log = Arc::new(SourceLog::default());
    let (s, open) = meeting_start_held(&log, no_recording_thread);
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
    assert_eq!(s.stop().state, ScreenState::Stopping);
    open.send(()).unwrap();
    assert!(starter.join().unwrap().is_err());
    assert_eq!(
        s.view().state,
        ScreenState::Ended,
        "never Stopping for ever"
    );
    assert!(
        log.dropped.load(Ordering::SeqCst),
        "the meeting went with the body"
    );
}

#[test]
fn record_screen_stopped_while_its_meeting_starts_then_a_panic_leaves_the_screen_idle() {
    let log = Arc::new(SourceLog::default());
    let (s, open) = meeting_start_held(&log, crate::spawn_named);
    s.meetings.start_panics.store(true, Ordering::SeqCst);
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
    assert_eq!(s.stop().state, ScreenState::Stopping);
    open.send(()).unwrap();
    assert!(starter.join().unwrap().is_err());
    // The start's own claim settled it on the unwind: idle, and Record starts afresh.
    assert_eq!(s.view().state, ScreenState::Idle);
    assert!(log.dropped.load(Ordering::SeqCst));
    s.meetings.start_panics.store(false, Ordering::SeqCst);
    s.capture
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(Arc::default()));
    assert_eq!(s.start().unwrap().state, ScreenState::Recording);
    stop_and_end(&s);
}

#[test]
fn record_screen_the_model_load_stop_and_its_copy_are_gone() {
    // T10.4o (4): the screen no longer stops a recording whose models are slow to load (the
    // hold loads them after the recording began; a load that never returns is left at the end
    // and said by the cleanup's note). Names written split so this file does not hold them.
    // Shipped code only (T10.8k): the copy matters where a user can meet it.
    let source = crate::shipped_scan::shipped(include_str!("../record_screen.rs"));
    let glue = crate::shipped_scan::shipped(include_str!("../phone_meeting.rs"));
    // The short start watch (T10.4o review) bounds the start's store work, never a model load.
    assert_eq!(
        gone_copy(&source),
        0,
        "the stop's copy is still in record_screen.rs"
    );
    assert_eq!(
        gone_copy(&glue),
        0,
        "the stop's copy is still in phone_meeting.rs"
    );
}

/// The names and copy of the model-load stop, written split so this file does not hold them.
const GONE_COPY: [&str; 3] = [
    concat!("START_LEFT_", "COPY"),
    concat!("so the recording was ", "stopped"),
    concat!("models did not finish loading, so the ", "recording"),
];

/// How many times `text` holds any of [`GONE_COPY`].
fn gone_copy(text: &str) -> usize {
    GONE_COPY.iter().map(|g| text.matches(g).count()).sum()
}

/// The gone-copy scan, through its own matcher on what it reads, sees the copy placed after each
/// kind of test-only item, once (T10.8k).
#[test]
fn record_screen_gone_copy_scan_finds_shipped_code_after_test_items() {
    let line = format!("let c = {};", GONE_COPY[0]);
    for planted in crate::source_scan::after_test_items(&line) {
        assert_eq!(
            gone_copy(&crate::shipped_scan::shipped(&planted)),
            1,
            "{planted}"
        );
    }
}

/// Bounds a failing case of the start watch tests only (a passing one never waits this long).
const LEAVE_GUARD: Duration = Duration::from_secs(60);

/// A screen whose meeting start never returns until `open` sends, watched on `hand`'s clock.
fn never_returning_start(
    log: &Arc<SourceLog>,
    hand: &earshot_proc::HandClock,
) -> (Arc<Screen>, mpsc::Sender<()>) {
    let (s, open) = meeting_start_held(log, crate::spawn_named);
    let s = Arc::new(
        Arc::try_unwrap(s)
            .ok()
            .unwrap()
            .with_start_watch(StartWatch {
                awake: hand.awake(),
                limit: MEETING_START_LIMIT,
                poll: Duration::from_millis(1),
                hook: None,
            }),
    );
    (s, open)
}

#[test]
fn record_screen_a_meeting_start_that_never_returns_stops_the_mic_and_is_left_after_the_limit() {
    // T10.4o review: neither Starting nor Stopping lasts for ever while a meeting's start (its
    // store work) never returns; the microphone is stopped when the start is left.
    for press_stop in [false, true] {
        let log = Arc::new(SourceLog::default());
        let hand = earshot_proc::HandClock::default();
        let (s, open) = never_returning_start(&log, &hand);
        let starter = {
            let s = Arc::clone(&s);
            std::thread::spawn(move || s.start())
        };
        until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
        let waiting = if press_stop {
            assert_eq!(s.stop().state, ScreenState::Stopping);
            ScreenState::Stopping
        } else {
            ScreenState::Starting
        };
        // Time asleep is not time starting: the screen still waits.
        hand.sleep(MEETING_START_LIMIT * 2);
        hand.read_twice_more();
        assert_eq!(s.view().state, waiting, "stop pressed: {press_stop}");
        // Awake just short of the limit: still waiting, the microphone still on.
        hand.advance(MEETING_START_LIMIT - Duration::from_secs(1));
        hand.read_twice_more();
        assert_eq!(s.view().state, waiting, "stop pressed: {press_stop}");
        assert_eq!(log.stops.load(Ordering::SeqCst), 0);
        // Past it: the start is left with fixed copy and the microphone stopped.
        hand.advance(Duration::from_secs(1));
        assert!(
            s.wait_until(LEAVE_GUARD, |v| v.state == ScreenState::Ended),
            "stop pressed: {press_stop}"
        );
        assert_eq!(s.view().problem.as_deref(), Some(START_FAILED_COPY));
        until(|| log.stops.load(Ordering::SeqCst) == 1);
        // The left start returns at last: its meeting is stopped and finished, changing nothing.
        open.send(()).unwrap();
        starter.join().unwrap().unwrap();
        assert_eq!(s.view().state, ScreenState::Ended);
    }
}

#[test]
fn record_screen_held_note_shows_only_while_recording() {
    let shared = RecordScreen::with_spawn(
        Arc::new(FakeCapture::answering(Vec::new())),
        Arc::new(FakeMeetings::<MicSource<FakeSource>>::default()),
        crate::spawn_named,
    )
    .shared;
    let note_in = |state| {
        let mut i = shared.lock();
        i.state = state;
        i.held = Some(HELD_PREVIOUS_COPY);
        i.view().note
    };
    assert_eq!(
        note_in(ScreenState::Recording).as_deref(),
        Some(HELD_PREVIOUS_COPY)
    );
    for state in [
        ScreenState::Starting,
        ScreenState::Stopping,
        ScreenState::Ended,
        ScreenState::Idle,
    ] {
        assert_eq!(note_in(state), None, "{state:?}");
    }
}

#[test]
fn record_screen_load_and_held_copy_is_pinned() {
    // New with T10.4o; the held lines are the desktop's banner, the stalled line is the
    // desktop's T9.22b note in the phone's words (awaiting the owner's word).
    assert_eq!(MEETING_START_LIMIT, Duration::from_secs(30));
    let pinned = [
        (
            LOAD_STALLED_COPY,
            "The recording is saved, but Earshot's speech models did not finish loading, so Earshot left this meeting unprocessed. Close Earshot and open it again.",
        ),
        (
            HELD_PREVIOUS_COPY,
            "Audio is recording. Earshot is still finishing your previous meeting.",
        ),
    ];
    for (copy, words) in pinned {
        assert_eq!(copy, words);
    }
}

#[test]
fn record_screen_a_takeover_then_a_stop_carries_the_takeovers_press() {
    // Record 1 held at the recorder, Stop, Record again (the takeover, a later press), the
    // meeting's start held, Stop again: the meeting's note carries the takeover's press.
    let log = Arc::new(SourceLog::default());
    let capture = FakeCapture::answering(vec![Ok(Arc::clone(&log))]);
    let (open_capture, capture_gate) = mpsc::channel();
    capture.gate.lock().unwrap().push_back(Some(capture_gate));
    let meetings = FakeMeetings::default();
    *meetings.cleanup.lock().unwrap() = Some(CleanupEnd::Left);
    let (open_meeting, meeting_gate) = mpsc::channel();
    *meetings.start_gate.lock().unwrap() = Some(meeting_gate);
    let s = Arc::new(RecordScreen::with_seams(
        Arc::new(capture),
        Arc::new(meetings),
        crate::spawn_named,
        takeover_clock,
    ));
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.capture.starts.load(Ordering::SeqCst) == 1);
    let first_press = s.shared.lock().started_ms.unwrap();
    assert_eq!(s.stop().state, ScreenState::Ended);
    assert_eq!(
        s.start().unwrap().state,
        ScreenState::Starting,
        "the takeover"
    );
    let takeover_press = s.shared.lock().started_ms.unwrap();
    assert_ne!(first_press, takeover_press);
    open_capture.send(()).unwrap();
    until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
    assert_eq!(s.stop().state, ScreenState::Stopping);
    open_meeting.send(()).unwrap();
    starter.join().unwrap().unwrap();
    until(|| !s.shared.lock().cleanup_notes.is_empty());
    let recorded = s.shared.lock().cleanup_notes[0].recorded_ms;
    assert_eq!(recorded, Some(takeover_press), "the takeover's press");
}

/// A second clock that moves on at each read (one test uses it).
static TAKEOVER_TICKS: AtomicU64 = AtomicU64::new(5_000_000);

fn takeover_clock() -> Option<u64> {
    Some(TAKEOVER_TICKS.fetch_add(1_000, Ordering::SeqCst))
}

#[test]
fn record_screen_a_start_that_returns_as_the_watch_decides_keeps_its_mic() {
    // T10.4o re-review: the watch decides under the screen's lock and stops the microphone only
    // when it left the start; a start that returned between the watch's look at the clock and
    // its decision owns its meeting and its microphone.
    let log = Arc::new(SourceLog::default());
    let hand = earshot_proc::HandClock::default();
    let (deciding_tx, deciding) = mpsc::channel::<()>();
    let (go, go_rx) = mpsc::channel::<()>();
    let (decided_tx, decided) = mpsc::channel::<()>();
    let hooks = Mutex::new((deciding_tx, go_rx, decided_tx));
    let hook = WatchHook(Arc::new(move |step| {
        let hooks = hooks.lock().unwrap();
        match step {
            WatchStep::Deciding => {
                hooks.0.send(()).unwrap();
                hooks.1.recv_timeout(GUARD).unwrap();
            }
            WatchStep::Decided => hooks.2.send(()).unwrap(),
        }
    }));
    let (s, open) = meeting_start_held(&log, crate::spawn_named);
    let s = Arc::new(
        Arc::try_unwrap(s)
            .ok()
            .unwrap()
            .with_start_watch(StartWatch {
                awake: hand.awake(),
                limit: MEETING_START_LIMIT,
                poll: Duration::from_millis(1),
                hook: Some(hook),
            }),
    );
    let starter = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || s.start())
    };
    until(|| s.meetings.started.load(Ordering::SeqCst) == 1);
    hand.read_twice_more();
    hand.advance(MEETING_START_LIMIT);
    deciding.recv_timeout(GUARD).unwrap();
    // The start returns while the watch is about to decide.
    open.send(()).unwrap();
    assert_eq!(
        starter.join().unwrap().unwrap().state,
        ScreenState::Recording
    );
    go.send(()).unwrap();
    decided.recv_timeout(GUARD).unwrap();
    assert_eq!(
        log.stops.load(Ordering::SeqCst),
        0,
        "the meeting keeps its mic"
    );
    assert_eq!(s.view().state, ScreenState::Recording);
    assert_eq!(s.view().problem, None);
    stop_and_end(&s);
    assert_eq!(log.stops.load(Ordering::SeqCst), 1);
}

#[test]
fn record_screen_says_a_replaced_library_once_per_meeting() {
    // T10.4o re-review: a meeting whose recording said the library was replaced leaves no
    // cleanup note saying it again; one that did not, does.
    assert_eq!(
        once_said(CleanupEnd::LibraryReplaced, true),
        CleanupEnd::Done
    );
    assert_eq!(
        once_said(CleanupEnd::LibraryReplaced, false),
        CleanupEnd::LibraryReplaced
    );
    assert_eq!(once_said(CleanupEnd::Failed, true), CleanupEnd::Failed);
    for said in [true, false] {
        let log = Arc::new(SourceLog::default());
        let meetings = FakeMeetings {
            first: if said {
                vec![ScreenUpdate::Note(LIBRARY_FALLBACK_COPY)]
            } else {
                Vec::new()
            },
            ..FakeMeetings::default()
        };
        *meetings.cleanup.lock().unwrap() = Some(CleanupEnd::LibraryReplaced);
        let s = screen_with(FakeCapture::answering(vec![Ok(Arc::clone(&log))]), meetings);
        s.start().unwrap();
        log.push(100);
        assert!(s.wait_until(GUARD, |v| v.elapsed_ms > 0));
        s.stop();
        assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended && !v.finishing));
        assert_eq!(s.meetings.cleanups.load(Ordering::SeqCst), 1);
        let v = s.view();
        assert_eq!(
            v.note.as_deref(),
            Some(LIBRARY_FALLBACK_COPY),
            "said: {said}"
        );
        assert_eq!(
            v.note_id.is_some(),
            !said,
            "a cleanup note only when the recording did not say it"
        );
    }
}

// ---- T10.8g: the step after a cleanup ----

fn inline_thread(_: &'static str, body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    body();
    Ok(())
}

/// The step after a cleanup runs on the cleanup's thread once its end is on the screen (the view
/// no longer says `finishing`), whatever the end but the app's exit; a panic in it is caught.
#[test]
fn record_screen_runs_the_step_after_a_cleanup_once_it_has_ended_but_not_after_an_exit() {
    let s = screen(FakeCapture::answering(Vec::new()));
    for (end, runs) in [
        (CleanupEnd::Done, 1),
        (CleanupEnd::Failed, 1),
        (CleanupEnd::Left, 1),
        (CleanupEnd::LoadStalled, 1),
        (CleanupEnd::LibraryReplaced, 1),
        (CleanupEnd::Stopped, 0),
    ] {
        s.shared.update(|i| i.finishing += 1);
        let ran = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&ran);
        let shared = Arc::clone(&s.shared);
        let after: AfterCleanup = Arc::new(move || {
            assert_eq!(
                shared.lock().finishing,
                0,
                "the cleanup's end is on the screen"
            );
            seen.fetch_add(1, Ordering::SeqCst);
        });
        run_cleanup(
            &s.shared,
            inline_thread,
            Box::new(move || end),
            None,
            Some(after),
        );
        assert_eq!(ran.load(Ordering::SeqCst), runs, "{end:?}");
        assert_eq!(s.shared.lock().finishing, 0);
    }
    // A step that panics leaves the screen as it was.
    s.shared.update(|i| i.finishing += 1);
    let panics: AfterCleanup = Arc::new(|| panic!("a step after a cleanup that panics (test)"));
    run_cleanup(
        &s.shared,
        inline_thread,
        Box::new(|| CleanupEnd::Done),
        None,
        Some(panics),
    );
    assert_eq!(s.view().state, ScreenState::Idle);
    // A cleanup whose thread cannot start runs no step.
    s.shared.update(|i| i.finishing += 1);
    let ran = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&ran);
    run_cleanup(
        &s.shared,
        no_thread,
        Box::new(|| CleanupEnd::Done),
        None,
        Some(Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        })),
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert_eq!(s.shared.lock().finishing, 0);
}

/// A recording's cleanup runs the screen's step once, after the meeting.
#[test]
fn record_screen_a_meetings_cleanup_runs_the_step_after_it_once() {
    let log = Arc::new(SourceLog::default());
    let ran = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&ran);
    let s = screen(FakeCapture::answering(vec![Ok(Arc::clone(&log))])).with_after_cleanup(
        Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }),
    );
    s.start().unwrap();
    assert_eq!(ran.load(Ordering::SeqCst), 0, "nothing while it records");
    s.stop();
    let deadline = std::time::Instant::now() + GUARD;
    while ran.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "the step never ran");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(s.meetings.cleanups.load(Ordering::SeqCst), 1);
    assert_eq!(ran.load(Ordering::SeqCst), 1);
}
