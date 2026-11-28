//! The recording screen against a fake capture (and once over the real recorder with a fake
//! plugin): the meter's readings, the screen's states, and the fixed copy of every refusal.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use earshot_capture_android::{DEFAULT_RATE, Registry};
use earshot_core::capture::{CaptureSession, EndReason, TrackInfo};

use super::*;
use crate::recording::{Refusal, StartArgs, StopArgs};

/// Bounds a failing case only (a passing one never waits this long).
const GUARD: Duration = Duration::from_secs(600);

const ORIGIN: DeviceTime = DeviceTime::from_ticks(50_000_000);

fn rate() -> SampleRate {
    SampleRate::new(DEFAULT_RATE).unwrap()
}

/// `ms` of a 440 Hz sine of amplitude `amp` at 48 kHz, starting at sample `from`.
fn sine(ms: u64, amp: f32, from: u64) -> Vec<f32> {
    let n = ms * 48;
    (from..from + n)
        .map(|i| amp * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
        .collect()
}

/// The device time of 48 kHz frame `frame` of the session.
fn at(frame: u64) -> DeviceTime {
    ORIGIN.after_frames(frame, rate())
}

/// Feeds `ms` of `amp` sine to `meter` in 20 ms chunks from frame `from`; the frame after.
fn feed(meter: &mut MicMeter, ms: u64, amp: f32, from: u64) -> u64 {
    let mut frame = from;
    for _ in 0..ms / 20 {
        let chunk = sine(20, amp, frame);
        meter.frames(TrackId::Mic, &chunk, at(frame));
        frame += chunk.len() as u64;
    }
    frame
}

#[test]
fn record_screen_meter_reads_the_level_and_voice_activity_of_the_mic() {
    let mut meter = MicMeter::new(ORIGIN, rate()).unwrap();
    assert_eq!(meter.reading(), Reading::default());
    // Quiet first, so the energy VAD's floor is the room's.
    let mut frame = feed(&mut meter, 1_200, 1e-4, 0);
    let quiet = meter.reading();
    assert!(!quiet.speaking);
    assert!(quiet.level_dbfs.unwrap() < -70.0, "{quiet:?}");
    // A loud tone: the level of a sine of amplitude 0.5 (-9 dBFS RMS), and voice activity on.
    frame = feed(&mut meter, 1_000, 0.5, frame);
    let loud = meter.reading();
    assert!(loud.speaking, "{loud:?}");
    assert!((loud.level_dbfs.unwrap() - -9.03).abs() < 0.5, "{loud:?}");
    // A pause longer than the release (500 ms) switches it off.
    frame = feed(&mut meter, 1_000, 1e-4, frame);
    assert!(!meter.reading().speaking);
    // The audio heard: 3.2 s from the origin.
    assert_eq!(frame, 48 * 3_200);
    assert_eq!(meter.reading().elapsed, Duration::from_millis(3_200));
}

#[test]
fn record_screen_meter_counts_elapsed_time_from_the_origin_across_a_gap() {
    let mut meter = MicMeter::new(ORIGIN, rate()).unwrap();
    meter.frames(TrackId::Mic, &sine(20, 0.1, 0), at(0));
    // A chunk two seconds later (frames lost between): the time is where the audio is.
    meter.frames(TrackId::Mic, &sine(20, 0.1, 0), at(48 * 2_000));
    assert_eq!(meter.reading().elapsed, Duration::from_millis(2_020));
    // A chunk stamped earlier never moves it back; a reference track is not the mic.
    meter.frames(TrackId::Mic, &sine(20, 0.1, 0), at(0));
    meter.frames(TrackId::Reference, &sine(20, 0.1, 0), at(48 * 9_000));
    assert_eq!(meter.reading().elapsed, Duration::from_millis(2_020));
}

#[test]
fn record_screen_meter_switches_voice_activity_off_at_the_end() {
    let mut meter = MicMeter::new(ORIGIN, rate()).unwrap();
    let frame = feed(&mut meter, 1_200, 1e-4, 0);
    let frame = feed(&mut meter, 600, 0.5, frame);
    assert!(meter.reading().speaking);
    meter.end(EndOfStream {
        at: at(frame),
        reason: EndReason::Stopped,
    });
    assert!(!meter.reading().speaking);
}

// ---- the screen ----

enum Step {
    Frames(Vec<f32>, DeviceTime),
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
                Some(Step::Frames(samples, ts)) => {
                    sink.frames(TrackId::Mic, &samples, ts);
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
    /// When set, a start waits for a message here before answering.
    gate: Mutex<Option<mpsc::Receiver<()>>>,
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
        let gate = self.gate.lock().unwrap().take();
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

fn quick() -> Pause {
    Arc::new(|| std::thread::sleep(Duration::from_millis(1)))
}

fn screen(capture: FakeCapture) -> RecordScreen<FakeCapture> {
    RecordScreen::with_seams(Arc::new(capture), crate::spawn_named, quick())
}

fn push_sine(log: &SourceLog, ms: u64, amp: f32, from: u64) -> u64 {
    let mut frame = from;
    let mut steps = log.steps.lock().unwrap();
    for _ in 0..ms / 20 {
        steps.push_back(Step::Frames(sine(20, amp, frame), at(frame)));
        frame += 48 * 20;
    }
    frame
}

#[test]
fn record_screen_starts_shows_the_meter_and_ends_on_stop() {
    let log = Arc::new(SourceLog::default());
    let s = screen(FakeCapture::answering(vec![Ok(Arc::clone(&log))]));
    assert_eq!(s.view().state, ScreenState::Idle);
    let started = s.start().unwrap();
    assert_eq!(started.state, ScreenState::Recording);
    assert_eq!(started.problem, None);
    let frame = push_sine(&log, 1_200, 1e-4, 0);
    push_sine(&log, 600, 0.5, frame);
    assert!(s.wait_until(GUARD, |v| v.speaking && v.elapsed_ms == 1_800));
    let v = s.view();
    assert!((v.level_dbfs.unwrap() - -9.03).abs() < 0.5, "{v:?}");
    assert_eq!(v.state, ScreenState::Recording);

    let stopping = s.stop();
    assert_eq!(stopping.state, ScreenState::Stopping);
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
    let ended = s.view();
    assert_eq!(
        ended,
        PhoneRecordingView {
            state: ScreenState::Ended,
            elapsed_ms: 1_800,
            level_dbfs: None,
            speaking: false,
            problem: None,
        }
    );
    assert_eq!(log.stops.load(Ordering::SeqCst), 1);
    // A stop after the end changes nothing.
    assert_eq!(s.stop(), ended);
}

#[test]
fn record_screen_a_second_start_while_recording_answers_the_current_view() {
    let log = Arc::new(SourceLog::default());
    let capture = FakeCapture::answering(vec![Ok(Arc::clone(&log)), Ok(Arc::default())]);
    let s = screen(capture);
    s.start().unwrap();
    push_sine(&log, 200, 0.1, 0);
    assert!(s.wait_until(GUARD, |v| v.elapsed_ms == 200));
    let again = s.start().unwrap();
    assert_eq!(again.state, ScreenState::Recording);
    assert_eq!(again.elapsed_ms, 200);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 1);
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
    s.stop();
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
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
        push_sine(&log, 100, 0.1, 0);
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
        s.stop();
        assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
    }
}

/// A screen whose recorder's start waits for `open` (a prompt the person has not answered).
fn waiting_start(log: &Arc<SourceLog>) -> (Arc<RecordScreen<FakeCapture>>, mpsc::Sender<()>) {
    let capture = FakeCapture::answering(vec![Ok(Arc::clone(log))]);
    let (open, gate) = mpsc::channel();
    *capture.gate.lock().unwrap() = Some(gate);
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
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Starting));
    // A second start while the first waits for the person starts nothing.
    assert_eq!(s.start().unwrap().state, ScreenState::Starting);
    // Stop ends the screen's recording now, whatever the prompt does.
    let stopped = s.stop();
    assert_eq!(stopped.state, ScreenState::Ended);
    assert_eq!(stopped.problem, None);
    assert_eq!(s.view().state, ScreenState::Ended);
    // The prompt answers late: its source is dropped (which stops the service's session) and
    // the screen stays ended.
    open.send(()).unwrap();
    assert_eq!(starter.join().unwrap().unwrap().state, ScreenState::Ended);
    assert!(log.dropped.load(Ordering::SeqCst));
    assert_eq!(s.view().state, ScreenState::Ended);
    assert_eq!(s.capture.starts.load(Ordering::SeqCst), 1);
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
    s.stop();
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
    assert_eq!(log.stops.load(Ordering::SeqCst), 1);
}

fn panicking_thread(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    panic!("a thread start that panics (test)")
}

#[test]
fn record_screen_a_start_that_panics_after_the_recorder_answered_leaves_the_screen_idle() {
    let log = Arc::new(SourceLog::default());
    let s = RecordScreen::with_seams(
        Arc::new(FakeCapture::answering(vec![Ok(Arc::clone(&log))])),
        panicking_thread,
        quick(),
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
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Starting));
    // The caller's thread was lost (lib.rs hears a JoinError): the screen is idle at once.
    s.start_lost();
    assert_eq!(s.view().state, ScreenState::Idle);
    open.send(()).unwrap();
    starter.join().unwrap().unwrap();
    assert_eq!(s.view().state, ScreenState::Idle);
    assert!(log.dropped.load(Ordering::SeqCst));
}

#[test]
fn record_screen_level_is_cores_meter_over_whole_windows() {
    // The same samples through core's meter functions and through the screen's windows.
    let mut meter = MicMeter::new(ORIGIN, rate()).unwrap();
    let frame = feed(&mut meter, 400, 0.3, 0);
    let window = PIPELINE_RATE.frames_for(meter_interval());
    assert_eq!(window, 1_600);
    let mut resampler = Resampler::new(rate(), PIPELINE_RATE).unwrap();
    let mut out = Vec::new();
    let mut from = 0;
    while from < frame {
        resampler.process(&sine(20, 0.3, from), &mut out);
        from += 48 * 20;
    }
    let last = out.len() / window * window;
    let expected = pipeline::dbfs(pipeline::energy(&out[last - window..last]), window as u64);
    // Only the order of the f64 sum differs (the window spans chunks).
    let got = meter.reading().level_dbfs.unwrap();
    assert!((got - expected).abs() < 1e-4, "{got} {expected}");
}

fn no_thread(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    Err(std::io::Error::other("no thread (test)"))
}

#[test]
fn record_screen_a_pump_thread_that_cannot_start_drops_the_source_and_refuses() {
    let log = Arc::new(SourceLog::default());
    let s = RecordScreen::with_seams(
        Arc::new(FakeCapture::answering(vec![Ok(Arc::clone(&log))])),
        no_thread,
        quick(),
    );
    assert_eq!(
        s.start().unwrap_err(),
        PhoneError::new("internal", START_FAILED_COPY, false)
    );
    assert_eq!(s.view().state, ScreenState::Idle);
    // Dropping the source is what stops the service's session.
    assert!(log.dropped.load(Ordering::SeqCst));
}

#[test]
fn record_screen_a_pump_thread_that_panics_ends_the_recording() {
    let log = Arc::new(SourceLog::default());
    let s = screen(FakeCapture::answering(vec![Ok(Arc::clone(&log))]));
    s.start().unwrap();
    log.panic.store(true, Ordering::SeqCst);
    assert!(s.wait_until(GUARD, |v| v.state == ScreenState::Ended));
    assert_eq!(s.view().problem.as_deref(), Some(CAPTURE_STOPPED_COPY));
    assert!(log.dropped.load(Ordering::SeqCst));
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
fn record_screen_over_the_recorder_reads_the_services_audio_and_stops_its_session() {
    let registry = Registry::new();
    let plugin = Plugin::default();
    let recorder = Recorder::new(plugin.clone(), registry.clone(), Arc::new(|| Some(ORIGIN)));
    let s = RecordScreen::with_seams(Arc::new(recorder), crate::spawn_named, quick());
    assert_eq!(s.start().unwrap().state, ScreenState::Recording);
    let session = match plugin.0.lock().unwrap().as_slice() {
        [p, start] if p == "permissions" => start.strip_prefix("start ").unwrap().parse().unwrap(),
        other => panic!("{other:?}"),
    };
    let producer = registry
        .producer(earshot_capture_android::SessionId::from_raw(session))
        .unwrap();
    // 300 ms of PCM16, stamped at the origin, as the service sends it (the resampler holds back
    // its start-up delay, so the first 100 ms level reading needs more than 100 ms in).
    let pcm: Vec<i16> = sine(300, 0.25, 0)
        .iter()
        .map(|&x| earshot_core::audio::f32_to_i16(x))
        .collect();
    let nanos = i64::try_from(ORIGIN.ticks() * 100).unwrap();
    assert!(producer.chunk(&pcm, nanos, Some(at(48 * 1_000))));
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
        },
        PhoneRecordingView {
            state: ScreenState::Recording,
            elapsed_ms: 61_250,
            level_dbfs: Some(-23.5),
            speaking: true,
            problem: None,
        },
        PhoneRecordingView {
            state: ScreenState::Ended,
            elapsed_ms: 4_000,
            level_dbfs: None,
            speaking: false,
            problem: Some(MIC_IN_USE_COPY.into()),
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
