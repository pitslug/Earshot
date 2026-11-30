//! Tests of the in-person meeting driver (T10.4j). Every name contains `in_person`. Recordings
//! are replays; the cleanup's work and readings are fakes; every wait is bounded.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use earshot_core::asr::{AsrError, BackendKind, CancelToken, FakeTranscriber};
use earshot_core::audio::{MonoBuffer, PIPELINE_RATE};
use earshot_core::capture::{
    CaptureSession, CaptureSink, DeviceTime, Discontinuity, EndOfStream, EndReason, ReplayBuilder,
    ReplaySource, SourceStatus, TrackId,
};
use earshot_core::identity::EntityId;
use earshot_core::model::{AudioFileRepo, ClockDomain, MeetingRepo};
use earshot_proc::HandClock;

use super::*;
use crate::in_person::DropReason;
use crate::live::RuntimeWarning;
use crate::meeting_queue::{MeetingQueue, TicketEnd};
use crate::model_check::{LADDERS, Scope};
use crate::testutil::{TempDir, services};

/// How long a test waits for something it expects (a bound for a failing test only).
const WAIT: Duration = Duration::from_secs(60);

/// The CPU's English ladder, best first.
fn cpu_english() -> Vec<&'static str> {
    LADDERS
        .iter()
        .find(|l| l.backend == BackendKind::Cpu && l.scope == Scope::English)
        .expect("the CPU has an English ladder")
        .models
        .to_vec()
}

fn plan_over(ladder: &[&str], thermal: ThermalState, power: PowerSupply) -> InPersonPlan {
    plan_in_person(
        ModelChoice {
            model: ladder[0].to_owned(),
            backend: None,
        },
        TranscriptionSource::Setting,
        ladder,
        vec![Accelerator::Cpu],
        (thermal, power),
        8,
    )
}

fn plan_on(thermal: ThermalState, power: PowerSupply) -> InPersonPlan {
    plan_over(&cpu_english(), thermal, power)
}

#[test]
fn in_person_plan_cool_on_mains_keeps_the_chosen_model_and_skips_the_retranscription() {
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    assert_eq!(plan.live.model, cpu_english()[0]);
    assert_eq!(
        plan.live.threads.get(),
        4,
        "the one-track budget on 8 cores"
    );
    assert_eq!(
        plan.retranscription,
        Retranscription::Skipped(NoRetranscription::SameModel)
    );
}

#[test]
fn in_person_plan_hot_steps_down_and_retranscribes_with_the_chosen_model() {
    let ladder = cpu_english();
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    assert_eq!(plan.live.model, ladder[1], "one rung down");
    assert_eq!(
        plan.live.threads.get(),
        2,
        "the two-track budget on 8 cores"
    );
    assert_eq!(
        plan.retranscription,
        Retranscription::With(ladder[0].to_owned())
    );
}

#[test]
fn in_person_plan_on_battery_keeps_the_model_on_fewer_threads_and_skips() {
    let plan = plan_on(ThermalState::Cool, PowerSupply::Battery);
    assert_eq!(plan.live.model, cpu_english()[0]);
    assert_eq!(plan.live.threads.get(), 2);
    assert_eq!(
        plan.retranscription,
        Retranscription::Skipped(NoRetranscription::SameModel),
        "no step down: nothing to re-transcribe"
    );
}

/// Readings a test sets; each thermal read is counted (the driver reads it on every look).
struct Fixed {
    thermal: Mutex<ThermalState>,
    backlog: Mutex<Duration>,
    reads: AtomicUsize,
}

impl Fixed {
    fn cool() -> Arc<Self> {
        Arc::new(Self {
            thermal: Mutex::new(ThermalState::Cool),
            backlog: Mutex::new(Duration::ZERO),
            reads: AtomicUsize::new(0),
        })
    }

    fn set(&self, t: ThermalState) {
        *self.thermal.lock().unwrap() = t;
    }

    fn set_backlog(&self, b: Duration) {
        *self.backlog.lock().unwrap() = b;
    }

    /// Waits until the driver has looked `n` more times.
    fn looked(&self, n: usize) {
        let from = self.reads.load(Ordering::SeqCst);
        let until = std::time::Instant::now() + WAIT;
        while self.reads.load(Ordering::SeqCst) < from + n {
            assert!(
                std::time::Instant::now() < until,
                "the driver stopped looking"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Readings for Fixed {
    fn thermal(&self) -> ThermalState {
        self.reads.fetch_add(1, Ordering::SeqCst);
        *self.thermal.lock().unwrap()
    }

    fn power(&self) -> PowerSupply {
        PowerSupply::Mains
    }

    fn live_backlog(&self) -> Duration {
        *self.backlog.lock().unwrap()
    }
}

#[test]
fn in_person_plan_for_a_meeting_without_its_models_is_a_models_refusal() {
    let dir = TempDir::new("in-person-no-models");
    let (svc, _) = services(&dir);
    let models = ModelDir::new(dir.0.join("models"));
    let e = plan_for_meeting(&svc, &models, &*Fixed::cool()).unwrap_err();
    assert!(is_models_refusal(&e), "{e:?}");
    assert!(!is_models_refusal(&RuntimeError::Internal("other")));
}

#[test]
fn in_person_device_readings_pass_the_hosts_backlog_through() {
    struct Hot;
    impl ThermalSource for Hot {
        fn state(&self) -> ThermalState {
            ThermalState::Hot
        }
    }
    struct Battery;
    impl PowerSource for Battery {
        fn supply(&self) -> PowerSupply {
            PowerSupply::Battery
        }
    }
    let readings = DeviceReadings::new(Hot, Battery, Box::new(|| Duration::from_secs(7)));
    assert_eq!(readings.thermal(), ThermalState::Hot);
    assert_eq!(readings.power(), PowerSupply::Battery);
    assert_eq!(readings.live_backlog(), Duration::from_secs(7));
}

/// A loader that records the threads it was made with, every whisper model it was asked to load
/// (it loads nothing), and every time a factory asked it for Parakeet's threads.
struct Recording {
    threads: Option<NonZeroUsize>,
    seen: Seen,
}

/// What a [`Recording`] loader saw, in order.
type Seen = Arc<Mutex<Vec<Asked>>>;

/// One thing a [`Recording`] loader was asked.
#[derive(Debug, Clone, PartialEq)]
enum Asked {
    /// A whisper load: the loader's threads and the model.
    Whisper(Option<NonZeroUsize>, PathBuf),
    /// The live threads (Parakeet's), answered with the loader's threads.
    LiveThreads(Option<NonZeroUsize>),
}

/// A models folder holding stand-in files of `names`.
fn stand_in_models(dir: &TempDir, names: &[&str]) -> ModelDir {
    for name in names {
        for rel in crate::backends::asr_model(name).unwrap().files() {
            let path = dir.0.join("models").join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"stand-in").unwrap();
        }
    }
    ModelDir::new(dir.0.join("models"))
}

/// Runs `plan`'s production factory over a [`Recording`] loader once; what it was asked.
fn asked_of(dir: &TempDir, models: &ModelDir, plan: &InPersonPlan) -> Vec<Asked> {
    let (svc, _) = services(dir);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let mut factory = live_factory_for_on(
        move |threads| Recording {
            threads,
            seen: record,
        },
        &svc,
        models,
        plan,
    );
    assert!(factory(TrackId::Mic, EntityId::from_bytes([3; 16])).is_err());
    seen.lock().unwrap().clone()
}

impl WhisperLoader for Recording {
    type Transcriber = FakeTranscriber;

    fn load_verified(
        &self,
        model: &std::path::Path,
        _expected: BackendKind,
    ) -> Result<FakeTranscriber, AsrError> {
        self.seen
            .lock()
            .unwrap()
            .push(Asked::Whisper(self.threads, model.to_path_buf()));
        Err(AsrError::Config("recorded only".into()))
    }

    fn live_threads(&self) -> Option<NonZeroUsize> {
        self.seen
            .lock()
            .unwrap()
            .push(Asked::LiveThreads(self.threads));
        self.threads
    }
}

#[test]
fn in_person_live_factory_loads_the_live_whisper_model_with_the_plans_threads() {
    // Through the production function's own seam: the threads the loader was made with and the
    // model it loads.
    let dir = TempDir::new("in-person-factory");
    let ladder = ["small.en", "base.en"];
    let models = stand_in_models(&dir, &ladder);
    let plan = plan_over(&ladder, ThermalState::Hot, PowerSupply::Mains);
    assert_eq!(
        (plan.live.model.as_str(), plan.live.threads.get()),
        ("base.en", 2)
    );
    let asked = asked_of(&dir, &models, &plan);
    let live_file = crate::backends::asr_model("base.en").unwrap().files()[0].clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let Asked::Whisper(threads, path) = &asked[0] else {
        panic!("a whisper load: {asked:?}")
    };
    assert_eq!(*threads, Some(plan.live.threads), "the plan's threads");
    assert!(
        path.ends_with(&live_file),
        "the live model, not the chosen one: {path:?}"
    );
}

#[test]
fn in_person_live_factory_gives_parakeet_the_plans_threads_from_the_same_loader() {
    // The phone's live model is Parakeet on most rungs: the factory takes Parakeet's threads from
    // the one loader made with the plan's threads (`WhisperLoader::live_threads`), before its
    // load (which then fails on the stand-in files).
    let dir = TempDir::new("in-person-factory-parakeet");
    let ladder = ["parakeet-ctc-110m"];
    let models = stand_in_models(&dir, &ladder);
    let plan = plan_over(&ladder, ThermalState::Cool, PowerSupply::Battery);
    assert_eq!(plan.live.threads.get(), 2);
    let asked = asked_of(&dir, &models, &plan);
    assert!(
        asked.contains(&Asked::LiveThreads(Some(plan.live.threads))),
        "Parakeet's threads came from the loader made with the plan's: {asked:?}"
    );
    assert!(
        !asked.iter().any(|a| matches!(a, Asked::Whisper(..))),
        "no whisper load for a Parakeet model: {asked:?}"
    );
}

#[test]
fn in_person_evidence_loader_gives_the_rules_threads_or_the_two_track_budget() {
    let three = NonZeroUsize::new(3).unwrap();
    let given = host::evidence_loader(Some(three));
    assert_eq!((given.threads, given.live_tracks), (Some(three), None));
    assert_eq!(given.live_threads(), Some(three), "Parakeet's too");
    let budget = host::evidence_loader(None);
    let two_track = crate::backends::EvidenceLoader::for_live(2);
    assert_eq!(
        (budget.threads, budget.live_tracks),
        (two_track.threads, two_track.live_tracks)
    );
    assert_eq!(budget.live_threads(), None);
}

#[test]
fn in_person_live_parakeet_threads_follow_the_hosts_rule_when_given() {
    let three = NonZeroUsize::new(3);
    assert_eq!(
        crate::backends::live_parakeet_threads(three, BackendKind::Cpu, 16),
        3
    );
    assert_eq!(
        crate::backends::live_parakeet_threads(None, BackendKind::Cpu, 16),
        crate::backends::live_whisper_threads(BackendKind::Cpu, 16, 2).get(),
        "the two-track budget without a rule"
    );
}

#[test]
fn in_person_start_meeting_records_before_onnx_runtime_loads_and_its_failure_costs_nothing() {
    // T10.4o (was: ONNX Runtime loads before anything records): ONNX Runtime loads on the hold
    // thread after the recording started, so a library that cannot load is the live work's
    // failed load, never a refused start.
    let dir = TempDir::new("in-person-onnx");
    let (svc, _) = services(&dir);
    let models = ModelDir::new(dir.0.join("models"));
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let queue = MeetingQueue::new();
    let ticket = Arc::new(queue.enter());
    let session = start_meeting(room(1.0), &svc, &models, &plan, replay_config(), &ticket).unwrap();
    let mut warnings = Vec::new();
    let outcome = run_session(session, &|| false, &mut |e| {
        if let RuntimeEvent::Warning(w) = e {
            warnings.push(w.clone());
        }
    })
    .unwrap();
    assert_eq!(svc.store().meetings().unwrap().len(), 1, "it recorded");
    assert_eq!(outcome.audio_files.len(), 1, "the room is saved");
    assert!(
        warnings
            .iter()
            .any(|w| matches!(w, RuntimeWarning::LiveLoadFailed { .. })),
        "the live load failed on the hold thread: {warnings:?}"
    );
}

#[test]
fn in_person_android_library_is_asked_for_only_on_android_and_refused_unregistered() {
    let onnx = crate::backends::AndroidOnnx::new();
    assert!(matches!(
        crate::backends::android_library_for(true, &onnx),
        Err(RuntimeError::Unavailable(_))
    ));
    assert!(matches!(
        crate::backends::android_library_for(false, &onnx),
        Ok(None)
    ));
    let first = std::path::Path::new("first-lib-dir");
    assert!(onnx.register(first));
    assert!(!onnx.register(std::path::Path::new("second-lib-dir")));
    let expected = earshot_onnx::android_library(first);
    assert!(matches!(
        crate::backends::android_library_for(true, &onnx),
        Ok(Some(p)) if p == expected
    ));
}

/// A mic-only recording of `seconds` of tone.
fn room(seconds: f32) -> ReplaySource {
    let n = (seconds * 16_000.0) as usize;
    let tone = (0..n).map(|i| 0.2 * (i as f32 * 0.07).sin()).collect();
    ReplayBuilder::new(
        DeviceTime::from_ticks(5_000_000),
        MonoBuffer::new(PIPELINE_RATE, tone),
    )
    .build()
    .unwrap()
}

fn replay_config() -> LiveConfig {
    LiveConfig {
        clock_domain: ClockDomain::Replay,
        idle_wait: Duration::from_millis(1),
        ..LiveConfig::default()
    }
}

/// An in-person meeting recorded through the driver, without live transcription.
fn recorded_in_room(svc: &Services, plan: &InPersonPlan) -> LiveOutcome {
    let session = start_in_person(room(2.0), svc, plan, replay_config(), &|_| None).unwrap();
    run_session(session, &|| false, &mut |_| {}).unwrap()
}

#[test]
fn in_person_start_records_the_room_and_runs_the_loop_to_ended() {
    let dir = TempDir::new("in-person-start");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let asked = Mutex::new(Vec::new());
    let factory = |p: &InPersonPlan| {
        asked.lock().unwrap().push(p.live.model.clone());
        None
    };
    let session = start_in_person(room(2.0), &svc, &plan, replay_config(), &factory).unwrap();
    let mut ended = 0;
    let outcome = run_session(session, &|| false, &mut |e| {
        ended += usize::from(matches!(e, RuntimeEvent::Ended(_)));
    })
    .unwrap();
    assert_eq!(asked.lock().unwrap().len(), 1, "the factory is asked once");
    assert_eq!(ended, 1, "the loop ran to Ended");
    let tracks: Vec<TrackId> = outcome.tracks.iter().map(|(t, _)| *t).collect();
    assert_eq!(tracks, [TrackId::Mic], "the room: the microphone only");
}

#[test]
fn in_person_start_refuses_a_source_with_a_reference_track() {
    let dir = TempDir::new("in-person-call");
    let (svc, _) = services(&dir);
    let n = 16_000;
    let call = ReplayBuilder::new(
        DeviceTime::from_ticks(5_000_000),
        MonoBuffer::new(PIPELINE_RATE, vec![0.0; n]),
    )
    .reference(MonoBuffer::new(PIPELINE_RATE, vec![0.0; n]))
    .build()
    .unwrap();
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let refused = start_in_person(call, &svc, &plan, replay_config(), &|_| None);
    assert!(matches!(refused, Err(RuntimeError::Internal(_))));
}

#[test]
fn in_person_session_stop_is_requested_once_asked() {
    let dir = TempDir::new("in-person-stop");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    // A long replay that only a stop ends early.
    let session = start_in_person(room(600.0), &svc, &plan, replay_config(), &|_| None).unwrap();
    let asked = AtomicUsize::new(0);
    let outcome = run_session(
        session,
        &|| asked.fetch_add(1, Ordering::SeqCst) >= 1,
        &mut |_| {},
    )
    .unwrap();
    assert!(
        outcome.end.as_millis() < 600_000,
        "stopped before the replay ran out"
    );
}

/// A finished step's outcome.
fn done(post: HostPost) -> HostOutcome {
    HostOutcome {
        post: Ok(post),
        ..HostOutcome::not_started(RuntimeError::Internal("unused"))
    }
}

fn run_done(post: HostPost) -> RunResult {
    RunResult {
        host: done(post),
        summary_stale: false,
    }
}

fn cancelled() -> HostPost {
    HostPost::Cancelled {
        speaker_windows_deleted: Ok(0),
    }
}

/// Work that records the order of steps: the final pass finishes; each re-transcription run is
/// `run(n, token)`.
fn work(
    log: &Arc<Mutex<Vec<String>>>,
    run: impl Fn(usize, &CancelToken) -> RunResult + Send + Sync + 'static,
) -> CleanupWork {
    let speakers_log = Arc::clone(log);
    let runs_log = Arc::clone(log);
    let run = Arc::new(run);
    let n = Arc::new(AtomicUsize::new(0));
    CleanupWork {
        speakers: Box::new(move |_, _, _, _| {
            speakers_log.lock().unwrap().push("speakers".into());
            done(HostPost::NothingToProcess)
        }),
        retranscribe: Box::new(move || -> RunWork {
            let (log, run, k) = (
                Arc::clone(&runs_log),
                Arc::clone(&run),
                n.fetch_add(1, Ordering::SeqCst),
            );
            Box::new(move |_, _, cancel, _| {
                log.lock().unwrap().push(format!("retranscribe {k}"));
                run(k, cancel)
            })
        }),
        fallbacks: Arc::default(),
        ask: None,
    }
}

fn clocks() -> CleanupClocks {
    CleanupClocks {
        poll: Duration::from_millis(5),
        ..CleanupClocks::default()
    }
}

/// Polls `cancel` until it is cancelled (a run that answers its cancel).
fn until_cancelled(cancel: &CancelToken) -> RunResult {
    while !cancel.is_cancelled() {
        std::thread::sleep(Duration::from_millis(1));
    }
    run_done(cancelled())
}

/// The cleanup on its own ticket of `queue` with a stop token nobody cancels, on this thread.
fn cleanup_now(
    svc: &Services,
    outcome: &LiveOutcome,
    plan: &InPersonPlan,
    work: CleanupWork,
    readings: &dyn Readings,
    clocks: &CleanupClocks,
) -> CleanupReport {
    let queue = MeetingQueue::new();
    cleanup(
        svc,
        outcome,
        plan,
        work,
        &CleanupContext {
            readings,
            clocks,
            ticket: &queue.enter(),
            stop: &CancelToken::new(),
        },
    )
}

/// Runs `cleanup` on a thread of its own; its report arrives on the receiver.
fn in_background(
    cleanup: impl FnOnce() -> CleanupReport + Send + 'static,
) -> mpsc::Receiver<CleanupReport> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(cleanup());
    });
    rx
}

#[test]
fn in_person_cleanup_runs_speakers_and_skips_the_retranscription_for_the_same_model() {
    let dir = TempDir::new("in-person-same-model");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let report = cleanup_now(
        &svc,
        &outcome,
        &plan,
        work(&log, |_, _| panic!("no re-transcription")),
        &*Fixed::cool(),
        &clocks(),
    );
    assert_eq!(*log.lock().unwrap(), ["speakers"]);
    assert_eq!(report.skipped, Some(NoRetranscription::SameModel));
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::Complete {
            retranscribed: false
        })
    );
    assert_eq!(report.runs, 0);
    assert!(report.speakers.is_some());
    assert!(report.retranscription.is_none());
}

#[test]
fn in_person_cleanup_runs_speakers_first_then_the_retranscription_after_a_step_down() {
    let dir = TempDir::new("in-person-step-down");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    // Cool again by the end of the meeting: capacity to spare.
    let report = cleanup_now(
        &svc,
        &outcome,
        &plan,
        work(&log, |_, _| RunResult {
            host: HostOutcome {
                missing_tracks: vec![TrackId::Mic],
                ..done(HostPost::NothingToProcess)
            },
            summary_stale: true,
        }),
        &*Fixed::cool(),
        &clocks(),
    );
    assert_eq!(*log.lock().unwrap(), ["speakers", "retranscribe 0"]);
    assert_eq!(report.skipped, None);
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::Complete {
            retranscribed: true
        })
    );
    let run = report.retranscription.expect("the run's result is kept");
    assert!(run.summary_stale, "the summary is out of date");
    assert_eq!(run.host.missing_tracks, [TrackId::Mic]);
}

#[test]
fn in_person_cleanup_carries_a_failed_runs_error() {
    let dir = TempDir::new("in-person-run-error");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let meeting = outcome.meeting;
    let report = cleanup_now(
        &svc,
        &outcome,
        &plan,
        work(&log, move |_, _| RunResult {
            host: HostOutcome::not_started(RuntimeError::MeetingBusy(meeting)),
            summary_stale: false,
        }),
        &*Fixed::cool(),
        &clocks(),
    );
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::LiveWordsStand(DropReason::Failed))
    );
    let run = report.retranscription.expect("the run's error is kept");
    assert!(
        matches!(run.host.post, Err(RuntimeError::MeetingBusy(m)) if m == meeting),
        "{:?}",
        run.host.post
    );
}

/// Run 0 waits for its cancel and says when it returned; later runs finish at once and say they
/// started.
fn cancel_then_finish(
    log: &Arc<Mutex<Vec<String>>>,
) -> (CleanupWork, mpsc::Receiver<usize>, mpsc::Receiver<()>) {
    let (started_tx, started) = mpsc::channel::<usize>();
    let (returned_tx, returned) = mpsc::channel::<()>();
    let (started_tx, returned_tx) = (Mutex::new(started_tx), Mutex::new(returned_tx));
    let w = work(log, move |k, cancel| {
        started_tx.lock().unwrap().send(k).unwrap();
        if k == 0 {
            let r = until_cancelled(cancel);
            returned_tx.lock().unwrap().send(()).unwrap();
            r
        } else {
            run_done(HostPost::NothingToProcess)
        }
    });
    (w, started, returned)
}

#[test]
fn in_person_cleanup_cancels_a_run_when_capacity_is_lost_and_runs_again_when_it_returns() {
    let dir = TempDir::new("in-person-capacity");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let readings = Fixed::cool();
    let log = Arc::new(Mutex::new(Vec::new()));
    let (w, started, returned) = cancel_then_finish(&log);
    let (svc2, r2) = (svc.clone(), Arc::clone(&readings));
    let driver = in_background(move || cleanup_now(&svc2, &outcome, &plan, w, &*r2, &clocks()));
    assert_eq!(started.recv_timeout(WAIT).expect("the run starts"), 0);
    // Hot: the run is cancelled and waited for, and no other starts while hot.
    readings.set(ThermalState::Hot);
    returned
        .recv_timeout(WAIT)
        .expect("run 0 returns on its cancel");
    readings.looked(10);
    assert!(started.try_recv().is_err(), "no run while hot");
    readings.set(ThermalState::Cool);
    assert_eq!(
        started
            .recv_timeout(WAIT)
            .expect("a new run once cool again"),
        1
    );
    let report = driver.recv_timeout(WAIT).expect("the cleanup ends");
    assert_eq!(report.runs, 2);
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::Complete {
            retranscribed: true
        })
    );
}

#[test]
fn in_person_cleanup_cancels_a_run_while_a_live_meeting_falls_behind() {
    let dir = TempDir::new("in-person-backlog");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let readings = Fixed::cool();
    let log = Arc::new(Mutex::new(Vec::new()));
    let (w, started, returned) = cancel_then_finish(&log);
    let (svc2, r2) = (svc.clone(), Arc::clone(&readings));
    let driver = in_background(move || cleanup_now(&svc2, &outcome, &plan, w, &*r2, &clocks()));
    assert_eq!(started.recv_timeout(WAIT).expect("the run starts"), 0);
    // The next meeting's live transcription is 5 s behind: no spare capacity.
    readings.set_backlog(crate::live::CAUGHT_UP_BACKLOG);
    returned
        .recv_timeout(WAIT)
        .expect("run 0 returns on its cancel");
    readings.looked(10);
    assert!(started.try_recv().is_err(), "no run while behind");
    readings.set_backlog(Duration::ZERO);
    assert_eq!(started.recv_timeout(WAIT).expect("caught up again"), 1);
    let report = driver.recv_timeout(WAIT).expect("the cleanup ends");
    assert_eq!(report.runs, 2);
}

#[test]
fn in_person_cleanup_drops_a_running_retranscription_at_the_deadline() {
    let dir = TempDir::new("in-person-deadline");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let wall = HandClock::default();
    let log = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started) = mpsc::channel::<()>();
    let started_tx = Mutex::new(started_tx);
    let w = work(&log, move |_, cancel| {
        started_tx.lock().unwrap().send(()).unwrap();
        until_cancelled(cancel)
    });
    let clocks = CleanupClocks {
        deadline: DeadlineClock::from_clock(wall.wall()),
        ..clocks()
    };
    let driver =
        in_background(move || cleanup_now(&svc, &outcome, &plan, w, &*Fixed::cool(), &clocks));
    started.recv_timeout(WAIT).expect("the run starts");
    // The phone slept through the rest of the half hour.
    wall.sleep(crate::in_person::CLEANUP_DEADLINE);
    let report = driver.recv_timeout(WAIT).expect("the cleanup ends");
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::LiveWordsStand(DropReason::Deadline))
    );
    assert_eq!(report.runs, 1);
}

#[test]
fn in_person_cleanup_leaves_a_meeting_whose_live_work_stalled() {
    let dir = TempDir::new("in-person-stalled");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let mut outcome = recorded_in_room(&svc, &plan);
    outcome.problems.push(RuntimeWarning::LiveLoadStalled);
    let log = Arc::new(Mutex::new(Vec::new()));
    let report = cleanup_now(
        &svc,
        &outcome,
        &plan,
        work(&log, |_, _| panic!("nothing runs")),
        &*Fixed::cool(),
        &clocks(),
    );
    assert!(log.lock().unwrap().is_empty(), "no step ran");
    assert_eq!(report.left_before, Some(LeftUnprocessed::LiveLoadStalled));
    assert_eq!(report.outcome, None);
}

/// The next meeting recorded and cleaned up on `ticket` while an earlier step hangs or waits.
fn next_meeting_finishes(svc: &Services, ticket: QueueTicket) {
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let next = recorded_in_room(svc, &plan);
    let svc = svc.clone();
    // Bounded: its queue turn waits on a token nobody cancels.
    let report = in_background(move || {
        let log = Arc::new(Mutex::new(Vec::new()));
        let w = work(&log, |_, _| panic!("no re-transcription"));
        let ctx = CleanupContext {
            readings: &*Fixed::cool(),
            clocks: &clocks(),
            ticket: &ticket,
            stop: &CancelToken::new(),
        };
        cleanup(&svc, &next, &plan, w, &ctx)
    })
    .recv_timeout(WAIT)
    .expect("the next meeting's cleanup ends");
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::Complete {
            retranscribed: false
        })
    );
}

#[test]
fn in_person_cleanup_never_blocks_the_next_meeting_when_its_final_pass_hangs() {
    // T9.22: a final pass that stops answering is left by the watch; the next meeting records
    // and finishes its cleanup while the left thread still hangs.
    let dir = TempDir::new("in-person-next");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let first = recorded_in_room(&svc, &plan);
    let (release, hold) = mpsc::channel::<()>();
    let hung = CleanupWork {
        speakers: Box::new(move |_, _, _, _| {
            let _ = hold.recv();
            done(HostPost::NothingToProcess)
        }),
        retranscribe: Box::new(|| -> RunWork { Box::new(|_, _, _, _| unreachable!()) }),
        fallbacks: Arc::default(),
        ask: None,
    };
    let awake = HandClock::default();
    let watch = CleanupClocks {
        awake: awake.awake(),
        ..clocks()
    };
    let queue = MeetingQueue::new();
    let (t1, t2) = (queue.enter(), queue.enter());
    let (svc1, plan1) = (svc.clone(), plan.clone());
    let driver = in_background(move || {
        cleanup(
            &svc1,
            &first,
            &plan1,
            hung,
            &CleanupContext {
                readings: &*Fixed::cool(),
                clocks: &watch,
                ticket: &t1,
                stop: &CancelToken::new(),
            },
        )
    });
    awake.read_twice_more();
    awake.advance(AfterBounds::default().load);
    let report = driver.recv_timeout(WAIT).expect("the cleanup ends");
    assert_eq!(report.outcome, Some(CleanupOutcome::SpeakersFailed));
    assert!(report.speakers.is_none(), "left, not answered");
    assert_eq!(report.speakers_missing, Some(NoOutcome::Left));
    next_meeting_finishes(&svc, t2);
    release.send(()).unwrap();
}

#[test]
fn in_person_cleanup_leaves_a_hung_retranscription_and_the_next_meeting_finishes() {
    let dir = TempDir::new("in-person-hung-run");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let first = recorded_in_room(&svc, &plan);
    let (release, hold) = mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let (started_tx, started) = mpsc::channel::<usize>();
    let started_tx = Mutex::new(started_tx);
    let log = Arc::new(Mutex::new(Vec::new()));
    // A run that never polls and never returns until released.
    let w = work(&log, move |k, _| {
        started_tx.lock().unwrap().send(k).unwrap();
        let _ = hold.lock().unwrap().recv();
        run_done(HostPost::NothingToProcess)
    });
    let awake = HandClock::default();
    let watch = CleanupClocks {
        awake: awake.awake(),
        ..clocks()
    };
    let queue = MeetingQueue::new();
    let (t1, t2) = (queue.enter(), queue.enter());
    let (svc1, plan1) = (svc.clone(), plan.clone());
    let driver = in_background(move || {
        cleanup(
            &svc1,
            &first,
            &plan1,
            w,
            &CleanupContext {
                readings: &*Fixed::cool(),
                clocks: &watch,
                ticket: &t1,
                stop: &CancelToken::new(),
            },
        )
    });
    assert_eq!(started.recv_timeout(WAIT).expect("the run starts"), 0);
    awake.read_twice_more();
    awake.advance(AfterBounds::default().load);
    let report = driver.recv_timeout(WAIT).expect("the cleanup ends");
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::LiveWordsStand(DropReason::Failed))
    );
    assert!(
        report.retranscription.is_none(),
        "the left run never answered"
    );
    // The review of T10.4: a left run reads as left (its thread holds the meeting), not done.
    assert_eq!(report.retranscription_missing, Some(NoOutcome::Left));
    assert_eq!(report.verdict(), CleanupVerdict::Left);
    next_meeting_finishes(&svc, t2);
    release.send(()).unwrap();
}

#[test]
fn in_person_cleanup_lets_the_next_meeting_record_and_finish_while_a_run_waits_then_stops() {
    let dir = TempDir::new("in-person-pending");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let first = recorded_in_room(&svc, &plan);
    // Hot through the cleanup: the re-transcription waits for spare capacity.
    let readings = Fixed::cool();
    readings.set(ThermalState::Hot);
    let log = Arc::new(Mutex::new(Vec::new()));
    let w = work(&log, |_, _| panic!("no run while hot"));
    let queue = MeetingQueue::new();
    let (t1, t2) = (queue.enter(), queue.enter());
    let stop = CancelToken::new();
    let (svc1, plan1, r1, stop1) = (
        svc.clone(),
        plan.clone(),
        Arc::clone(&readings),
        stop.clone(),
    );
    let driver = in_background(move || {
        cleanup(
            &svc1,
            &first,
            &plan1,
            w,
            &CleanupContext {
                readings: &*r1,
                clocks: &clocks(),
                ticket: &t1,
                stop: &stop1,
            },
        )
    });
    readings.looked(10);
    // The first meeting's place in the queue ended with its final pass: the next one records and
    // finishes its own cleanup.
    next_meeting_finishes(&svc, t2);
    assert!(driver.try_recv().is_err(), "the first still waits");
    stop.cancel();
    let report = driver.recv_timeout(WAIT).expect("the stop ends it");
    assert!(report.stopped);
    assert_eq!(report.outcome, None);
    assert_eq!(*log.lock().unwrap(), ["speakers"]);
}

#[test]
fn in_person_cleanup_stop_cancels_a_running_step_without_waiting_for_it() {
    let dir = TempDir::new("in-person-stop-step");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let first = recorded_in_room(&svc, &plan);
    let (token_tx, token) = mpsc::channel::<CancelToken>();
    let (release, hold) = mpsc::channel::<()>();
    let hung = CleanupWork {
        speakers: Box::new(move |_, _, cancel, _| {
            token_tx.send(cancel.clone()).unwrap();
            let _ = hold.recv();
            done(HostPost::NothingToProcess)
        }),
        retranscribe: Box::new(|| -> RunWork { Box::new(|_, _, _, _| unreachable!()) }),
        fallbacks: Arc::default(),
        ask: None,
    };
    let queue = MeetingQueue::new();
    let ticket = queue.enter();
    let stop = CancelToken::new();
    let stop1 = stop.clone();
    let svc1 = svc.clone();
    let driver = in_background(move || {
        cleanup(
            &svc1,
            &first,
            &plan,
            hung,
            &CleanupContext {
                readings: &*Fixed::cool(),
                clocks: &clocks(),
                ticket: &ticket,
                stop: &stop1,
            },
        )
    });
    let step_token = token.recv_timeout(WAIT).expect("the final pass runs");
    stop.cancel();
    let report = driver.recv_timeout(WAIT).expect("the stop ends it at once");
    assert!(report.stopped);
    assert!(step_token.is_cancelled(), "the running step is cancelled");
    release.send(()).unwrap();
}

#[test]
fn in_person_cleanup_counts_a_panicking_final_pass_as_failed() {
    // A step's panic stays on its own thread (`run_after_watched` resumes it there): the step
    // failed, and the caller hears one report.
    let dir = TempDir::new("in-person-step-panic");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let panicking = CleanupWork {
        speakers: Box::new(|_, _, _, _| panic!("a final pass that panics")),
        retranscribe: Box::new(|| -> RunWork { Box::new(|_, _, _, _| unreachable!()) }),
        fallbacks: Arc::default(),
        ask: None,
    };
    let report = cleanup_now(&svc, &outcome, &plan, panicking, &*Fixed::cool(), &clocks());
    assert_eq!(report.outcome, Some(CleanupOutcome::SpeakersFailed));
    assert_eq!(report.speakers_missing, Some(NoOutcome::Panicked));
    assert!(!report.panicked, "the driver itself did not panic");
}

#[test]
fn in_person_cleanup_ends_with_one_report_when_the_driver_panics() {
    struct Panics;
    impl Readings for Panics {
        fn thermal(&self) -> ThermalState {
            panic!("a reading that panics")
        }
        fn power(&self) -> PowerSupply {
            PowerSupply::Mains
        }
        fn live_backlog(&self) -> Duration {
            Duration::ZERO
        }
    }
    let dir = TempDir::new("in-person-driver-panic");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let queue = MeetingQueue::new();
    let (t1, t2) = (queue.enter(), queue.enter());
    let report = cleanup(
        &svc,
        &outcome,
        &plan,
        work(&log, |_, _| panic!("no run")),
        &CleanupContext {
            readings: &Panics,
            clocks: &clocks(),
            ticket: &t1,
            stop: &CancelToken::new(),
        },
    );
    assert!(report.panicked);
    assert_eq!(report.outcome, None);
    // Its place in the queue ended with it.
    assert!(!t2.behind_older_work());
}

#[test]
fn in_person_cleanup_cancels_the_running_step_when_the_driver_panics() {
    // The driver panics while the final pass runs: the pass is cancelled on the unwind, so it
    // cannot run on beside the next meeting's once the place has ended.
    struct PanicsSecond(AtomicUsize);
    impl Readings for PanicsSecond {
        fn thermal(&self) -> ThermalState {
            assert!(
                self.0.fetch_add(1, Ordering::SeqCst) == 0,
                "a reading that panics on its second look"
            );
            ThermalState::Cool
        }
        fn power(&self) -> PowerSupply {
            PowerSupply::Mains
        }
        fn live_backlog(&self) -> Duration {
            Duration::ZERO
        }
    }
    let dir = TempDir::new("in-person-unwind");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let (token_tx, token) = mpsc::channel::<CancelToken>();
    let (release, hold) = mpsc::channel::<()>();
    let hung = CleanupWork {
        speakers: Box::new(move |_, _, cancel, _| {
            token_tx.send(cancel.clone()).unwrap();
            let _ = hold.recv();
            done(HostPost::NothingToProcess)
        }),
        retranscribe: Box::new(|| -> RunWork { Box::new(|_, _, _, _| unreachable!()) }),
        fallbacks: Arc::default(),
        ask: None,
    };
    let queue = MeetingQueue::new();
    let ticket = queue.enter();
    let ctx = CleanupContext {
        readings: &PanicsSecond(AtomicUsize::new(0)),
        clocks: &clocks(),
        ticket: &ticket,
        stop: &CancelToken::new(),
    };
    let report = cleanup(&svc, &outcome, &plan, hung, &ctx);
    assert!(report.panicked);
    let step = token.recv_timeout(WAIT).expect("the final pass started");
    assert!(step.is_cancelled(), "cancelled on the unwind");
    release.send(()).unwrap();
}

/// Loads for a held start: ONNX Runtime from `init`, no speaker work, the hold's end bound `stall`.
fn loads_with(
    init: impl Fn(&mut dyn FnMut(Accelerator, &RuntimeError)) -> Result<(), RuntimeError>
    + Send
    + Sync
    + 'static,
    speakers: Option<crate::live::HeldSpeakerFactory>,
    stall: Duration,
) -> HeldLoads {
    HeldLoads {
        init: Arc::new(init),
        speakers,
        load_stall: stall,
    }
}

/// A live factory whose track loads load nothing (`Ok(None)`): the hold runs, no live words.
fn loads_nothing(_: &InPersonPlan) -> Option<LiveAsrFactory> {
    Some(Box::new(|_, _| Ok(None)))
}

/// The warnings a session's events carried, through the host loop to `Ended`.
fn warnings_of(session: LiveSession) -> (Vec<RuntimeWarning>, LiveOutcome) {
    let mut warnings = Vec::new();
    let outcome = run_session(session, &|| false, &mut |e| {
        if let RuntimeEvent::Warning(w) = e {
            warnings.push(w.clone());
        }
    })
    .unwrap();
    (warnings, outcome)
}

#[test]
fn in_person_start_meeting_says_a_replaced_library_once_and_still_records() {
    // The review of T10.4j, moved onto the hold thread by T10.4o: each library `init_onnx_for`
    // replaced is one note for the meeting (keyed for the host), however many loads asked, and
    // the recording goes on.
    let dir = TempDir::new("in-person-fallbacks");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let queue = MeetingQueue::new();
    let ticket = Arc::new(queue.enter());
    let inits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&inits);
    let init = move |fallback: &mut dyn FnMut(Accelerator, &RuntimeError)| {
        counted.fetch_add(1, Ordering::SeqCst);
        fallback(Accelerator::Cuda, &RuntimeError::Internal("refused"));
        fallback(Accelerator::Qnn, &RuntimeError::Internal("refused"));
        Ok(())
    };
    // What each load found: how many times ONNX Runtime had been loaded when it began.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (by_speakers, by_live) = (
        (Arc::clone(&inits), Arc::clone(&seen)),
        (Arc::clone(&inits), Arc::clone(&seen)),
    );
    let speakers: crate::live::HeldSpeakerFactory = Arc::new(move |_| {
        let (inits, seen) = &by_speakers;
        seen.lock()
            .unwrap()
            .push(("speakers", inits.load(Ordering::SeqCst)));
        Ok(None)
    });
    let live = move |_: &InPersonPlan| -> Option<LiveAsrFactory> {
        let (inits, seen) = (Arc::clone(&by_live.0), Arc::clone(&by_live.1));
        Some(Box::new(move |_, _| {
            seen.lock()
                .unwrap()
                .push(("live", inits.load(Ordering::SeqCst)));
            Ok(None)
        }))
    };
    let loads = loads_with(init, Some(speakers), HOLD_LOAD_STALL);
    let session = start_meeting_on(
        room(1.0),
        &svc,
        &plan,
        replay_config(),
        &ticket,
        loads,
        &live,
    )
    .unwrap();
    let (warnings, _) = warnings_of(session);
    assert_eq!(
        inits.load(Ordering::SeqCst),
        2,
        "before the speaker models and before the live model"
    );
    // ONNX Runtime was loaded before each load began (T10.4o review).
    assert_eq!(*seen.lock().unwrap(), [("speakers", 1), ("live", 2)]);
    let notes: Vec<&RuntimeWarning> = warnings
        .iter()
        .filter(|w| matches!(w, RuntimeWarning::HostNote { .. }))
        .collect();
    assert_eq!(
        notes,
        [&RuntimeWarning::HostNote {
            key: ONNX_LIBRARY_NOTE.to_owned(),
            message: LIBRARY_FALLBACK_NOTE.to_owned(),
        }]
    );
    assert_eq!(svc.store().meetings().unwrap().len(), 1, "it recorded");
}

#[test]
fn in_person_start_meeting_with_no_fallback_says_nothing() {
    let dir = TempDir::new("in-person-no-fallback");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let queue = MeetingQueue::new();
    let ticket = Arc::new(queue.enter());
    let loads = loads_with(|_| Ok(()), None, HOLD_LOAD_STALL);
    let session = start_meeting_on(
        room(1.0),
        &svc,
        &plan,
        replay_config(),
        &ticket,
        loads,
        &loads_nothing,
    )
    .unwrap();
    let (warnings, _) = warnings_of(session);
    assert!(
        !warnings
            .iter()
            .any(|w| matches!(w, RuntimeWarning::HostNote { .. })),
        "{warnings:?}"
    );
}

/// A microphone: a replay that keeps its end back until it is stopped, saying when it has
/// delivered everything it holds and counting its stops.
struct Microphone {
    inner: ReplaySource,
    end: Option<EndOfStream>,
    delivered: Arc<AtomicBool>,
    stops: Arc<AtomicUsize>,
}

/// What a [`Microphone`] says.
#[derive(Clone)]
struct MicHandles {
    delivered: Arc<AtomicBool>,
    stops: Arc<AtomicUsize>,
}

fn microphone(inner: ReplaySource) -> (Microphone, MicHandles) {
    let handles = MicHandles {
        delivered: Arc::default(),
        stops: Arc::default(),
    };
    (
        Microphone {
            inner,
            end: None,
            delivered: Arc::clone(&handles.delivered),
            stops: Arc::clone(&handles.stops),
        },
        handles,
    )
}

/// Passes everything on but the end, which it keeps.
struct KeepEnd<'a> {
    sink: &'a mut dyn CaptureSink,
    end: &'a mut Option<EndOfStream>,
}

impl CaptureSink for KeepEnd<'_> {
    fn frames(&mut self, track: TrackId, frames: &[f32], device_ts: DeviceTime) {
        self.sink.frames(track, frames, device_ts);
    }
    fn discontinuity(&mut self, track: TrackId, discontinuity: Discontinuity) {
        self.sink.discontinuity(track, discontinuity);
    }
    fn end(&mut self, end: EndOfStream) {
        *self.end = Some(end);
    }
}

impl AudioSource for Microphone {
    type Error = <ReplaySource as AudioSource>::Error;

    fn session(&self) -> &CaptureSession {
        self.inner.session()
    }

    fn pump(&mut self, sink: &mut dyn CaptureSink) -> Result<SourceStatus, Self::Error> {
        if self.end.is_none() {
            let status = self.inner.pump(&mut KeepEnd {
                sink,
                end: &mut self.end,
            })?;
            if self.end.is_none() {
                return Ok(status);
            }
            self.delivered.store(true, Ordering::SeqCst);
        }
        if self.stops.load(Ordering::SeqCst) > 0
            && let Some(end) = self.end.take()
        {
            sink.end(end);
            return Ok(SourceStatus::Ended);
        }
        Ok(SourceStatus::Idle)
    }

    fn stop(&mut self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
        // Stopped by someone, not run out: what a real capture says.
        if let Some(end) = &mut self.end {
            end.reason = EndReason::Stopped;
        }
    }
}

/// Waits (bounded) until `flag` holds.
fn wait_for(flag: &AtomicBool) {
    let limit = std::time::Instant::now() + WAIT;
    while !flag.load(Ordering::SeqCst) {
        assert!(std::time::Instant::now() < limit, "never set");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A live factory whose track load says it is loading and then waits for `release` (dropped:
/// it returns a failure), polling nothing, as a stuck model load. A gate nobody opens or drops
/// within [`WAIT`] panics, so a lost hold fails a test instead of hanging it.
fn gated_load(
    loading: &Arc<AtomicBool>,
    release: mpsc::Receiver<()>,
) -> impl Fn(&InPersonPlan) -> Option<LiveAsrFactory> {
    let release = Mutex::new(Some(release));
    let loading = Arc::clone(loading);
    move |_| {
        let release = release.lock().unwrap().take()?;
        let loading = Arc::clone(&loading);
        Some(Box::new(move |_, _| {
            loading.store(true, Ordering::SeqCst);
            match release.recv_timeout(WAIT) {
                Ok(()) => Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    Err(RuntimeError::Internal("never loaded (test)"))
                }
                Err(mpsc::RecvTimeoutError::Timeout) => panic!("the load's gate was never opened"),
            }
        }))
    }
}

/// The meeting's track file being written (`<audio>/<meeting>/mic.flac.part`).
fn part_of(svc: &Services, meeting: EntityId) -> PathBuf {
    svc.data
        .root()
        .join("audio")
        .join(meeting.to_string())
        .join("mic.flac.part")
}

/// Waits (bounded) for the event `pred` picks; the events before it are returned with it.
fn until_event(
    events: &mpsc::Receiver<RuntimeEvent>,
    pred: impl Fn(&RuntimeEvent) -> bool,
) -> Vec<RuntimeEvent> {
    let mut seen = Vec::new();
    loop {
        let e = events.recv_timeout(WAIT).expect("the event came");
        let found = pred(&e);
        seen.push(e);
        if found {
            return seen;
        }
    }
}

#[test]
fn in_person_start_meeting_writes_the_room_from_frame_0_while_its_models_load() {
    // T10.4o (1): the meeting's row and its track's file exist when the start returns, and the
    // audio goes to the file from frame 0 while the live model's load is held at a gate.
    let dir = TempDir::new("in-person-held");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let queue = MeetingQueue::new();
    let ticket = Arc::new(queue.enter());
    let seconds = 10.0;
    let n = 160_000;
    let (source, mic) = microphone(room(seconds));
    let loading = Arc::new(AtomicBool::new(false));
    let (release, released) = mpsc::channel();
    let mut session = start_meeting_on(
        source,
        &svc,
        &plan,
        replay_config(),
        &ticket,
        loads_with(|_| Ok(()), None, HOLD_LOAD_STALL),
        &gated_load(&loading, released),
    )
    .unwrap();
    let meeting = session.meeting();
    assert!(
        svc.store().meeting(meeting).unwrap().is_some(),
        "the row is committed before any model loads"
    );
    let at_start = std::fs::metadata(part_of(&svc, meeting)).unwrap().len();
    let events = session.take_events().unwrap();
    wait_for(&mic.delivered);
    wait_for(&loading);
    // Everything the microphone delivered went to the file while the load is held.
    let grown = std::fs::metadata(part_of(&svc, meeting)).unwrap().len();
    assert!(grown > at_start, "the file grew: {at_start} -> {grown}");
    session.request_stop();
    let seen = until_event(&events, |e| {
        matches!(e, RuntimeEvent::RecordingSaved { .. })
    });
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e, RuntimeEvent::LiveBackend { .. })),
        "no live model before the gate opened: {seen:?}"
    );
    // The saved file holds the whole room from its first sample.
    let files = svc.store().audio_files(meeting).unwrap();
    assert_eq!(files.len(), 1);
    let (rate, samples) =
        earshot_store::read_flac(&svc.data.resolve(&files[0].path).unwrap()).unwrap();
    assert_eq!(rate, 16_000);
    assert_eq!(samples.len(), n, "every frame, from frame 0");
    let first = 0.2 * (7.0_f32 * 0.07).sin();
    assert!((samples[7] - first).abs() < 1e-3, "{}", samples[7]);
    release.send(()).unwrap();
    let outcome = session.wait().unwrap();
    assert!(outcome.problems.is_empty(), "{:?}", outcome.problems);
}

#[test]
fn in_person_a_model_load_that_never_finishes_leaves_a_saved_meeting_a_finish_picks_up() {
    // T10.4o (2) and (3): a live model load that never returns. Stop still stops the microphone
    // and saves the recording at once; at the end the hold's bound leaves the load
    // (`LiveLoadStalled`), the cleanup leaves the meeting unprocessed before any step, and T10.4m's
    // finish finds it unfinished.
    let dir = TempDir::new("in-person-stuck");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let queue = MeetingQueue::new();
    let ticket = Arc::new(queue.enter());
    let (source, mic) = microphone(room(2.0));
    let loading = Arc::new(AtomicBool::new(false));
    let (release, released) = mpsc::channel::<()>();
    let mut session = start_meeting_on(
        source,
        &svc,
        &plan,
        replay_config(),
        &ticket,
        loads_with(|_| Ok(()), None, Duration::from_millis(200)),
        &gated_load(&loading, released),
    )
    .unwrap();
    let meeting = session.meeting();
    let events = session.take_events().unwrap();
    wait_for(&mic.delivered);
    wait_for(&loading);
    session.request_stop();
    let seen = until_event(&events, |e| {
        matches!(e, RuntimeEvent::RecordingSaved { .. })
    });
    // (3) The microphone was stopped and the recording saved while the load still hangs.
    assert!(
        mic.stops.load(Ordering::SeqCst) >= 1,
        "the microphone stopped"
    );
    assert!(
        !seen.contains(&RuntimeEvent::Warning(RuntimeWarning::LiveLoadStalled)),
        "saved before the load was left: {seen:?}"
    );
    assert_eq!(svc.store().audio_files(meeting).unwrap().len(), 1);
    // (2) The session ends with the load left, still hanging.
    let outcome = session.wait().unwrap();
    assert_eq!(outcome.problems, [RuntimeWarning::LiveLoadStalled]);
    let log = Arc::new(Mutex::new(Vec::new()));
    let report = cleanup_now(
        &svc,
        &outcome,
        &plan,
        work(&log, |_, _| panic!("nothing runs")),
        &*Fixed::cool(),
        &clocks(),
    );
    assert!(log.lock().unwrap().is_empty(), "no step ran");
    assert_eq!(report.verdict(), CleanupVerdict::LoadStalled);
    let (found, recorded) = unfinished(&svc, meeting);
    assert_eq!(found.meeting, meeting);
    assert_eq!(found.tracks.len(), 1);
    assert_eq!(recorded, None, "no live stretches ran");
    // The load finally failing, long after, changes nothing.
    drop(release);
}

/// A step thread that cannot be started.
fn no_thread(_: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    Err(std::io::Error::other("no thread"))
}

#[test]
fn in_person_cleanup_whose_final_pass_cannot_start_reports_not_started_and_frees_the_queue() {
    // The review of T10.4j: a step thread that cannot start is `NoOutcome::NotStarted`, and the
    // meeting's final-pass place ends, so the next meeting's final pass may go.
    let dir = TempDir::new("in-person-not-started");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let queue = MeetingQueue::new();
    let (t1, t2) = (queue.enter(), queue.enter());
    let report = cleanup(
        &svc,
        &outcome,
        &plan,
        work(&log, |_, _| panic!("no run")),
        &CleanupContext {
            readings: &*Fixed::cool(),
            clocks: &CleanupClocks {
                spawn: no_thread,
                ..clocks()
            },
            ticket: &t1,
            stop: &CancelToken::new(),
        },
    );
    assert!(log.lock().unwrap().is_empty(), "nothing ran");
    assert_eq!(report.speakers_missing, Some(NoOutcome::NotStarted));
    assert_eq!(report.speakers.as_ref().map(|_| ()), None);
    assert_eq!(report.outcome, Some(CleanupOutcome::SpeakersFailed));
    assert!(!t2.behind_older_work(), "the next meeting is not held");
}

#[test]
fn in_person_cleanup_whose_retranscription_cannot_start_is_a_failed_run() {
    let dir = TempDir::new("in-person-run-not-started");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    // The final pass gets a thread; every later step does not.
    static SPAWNED: AtomicUsize = AtomicUsize::new(0);
    fn first_only(body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        if SPAWNED.fetch_add(1, Ordering::SeqCst) == 0 {
            std::thread::spawn(body);
            Ok(())
        } else {
            Err(std::io::Error::other("no thread"))
        }
    }
    let report = cleanup_now(
        &svc,
        &outcome,
        &plan,
        work(&log, |_, _| panic!("no run starts")),
        &*Fixed::cool(),
        &CleanupClocks {
            spawn: first_only,
            ..clocks()
        },
    );
    assert_eq!(*log.lock().unwrap(), ["speakers"]);
    assert!(report.speakers.is_some());
    assert!(report.runs >= 1, "a run was due");
    assert!(report.retranscription.is_none(), "none answered");
}

#[test]
fn in_person_cleanup_work_runs_no_summary_writer() {
    // The compile-level seam (T10.4): outside the runtime a `CleanupWork` is built only by
    // `production_work`, whose final pass runs with no summary writer, no offload and no order.
    let code = &crate::local::tests::without_test_items(include_str!("in_person_meeting.rs"));
    for field in ["summary: None,", "offload: None,", "order_run: None,"] {
        assert_eq!(code.matches(field).count(), 1, "{field}");
    }
    for name in [
        "SummaryService",
        "summary_order::",
        "offload::",
        "Some(&summary",
    ] {
        assert!(!code.contains(name), "{name}");
    }
    assert!(code.contains("    pub(crate) speakers: AfterWork,"));
    assert!(code.contains("    pub(crate) retranscribe: Box<dyn Fn() -> RunWork + Send>,"));
}

/// The no-summary scan reads past test items: a field placed after each kind is counted once
/// (T10.8i).
#[test]
fn in_person_cleanup_scan_reads_past_test_items() {
    for planted in crate::local::tests::after_test_items("let w = W { summary: None, };") {
        let code = crate::local::tests::without_test_items(&planted);
        assert_eq!(code.matches("summary: None,").count(), 1, "{planted}");
    }
}

#[test]
fn in_person_cleanup_verdict_puts_a_left_step_first_then_a_stop_then_a_failure() {
    let base = || CleanupReport::new(None);
    let done = CleanupReport {
        outcome: Some(CleanupOutcome::Complete {
            retranscribed: false,
        }),
        ..base()
    };
    assert_eq!(done.verdict(), CleanupVerdict::Done);
    let dropped = CleanupReport {
        outcome: Some(CleanupOutcome::LiveWordsStand(DropReason::Deadline)),
        ..base()
    };
    assert_eq!(
        dropped.verdict(),
        CleanupVerdict::Done,
        "the live words stand"
    );
    let failed = CleanupReport {
        outcome: Some(CleanupOutcome::SpeakersFailed),
        ..base()
    };
    assert_eq!(failed.verdict(), CleanupVerdict::Failed);
    let panicked = CleanupReport {
        panicked: true,
        ..base()
    };
    assert_eq!(panicked.verdict(), CleanupVerdict::Failed);
    let stopped = CleanupReport {
        stopped: true,
        ..base()
    };
    assert_eq!(stopped.verdict(), CleanupVerdict::Stopped);
    // A left step wins over everything else; a stalled model load is named apart (T10.4o).
    for stalled in [
        CleanupReport {
            left_before: Some(LeftUnprocessed::LiveLoadStalled),
            ..base()
        },
        CleanupReport {
            left_before: Some(LeftUnprocessed::LiveLoadStalled),
            stopped: true,
            panicked: true,
            ..base()
        },
    ] {
        assert_eq!(
            stalled.verdict(),
            CleanupVerdict::LoadStalled,
            "{stalled:?}"
        );
    }
    for left in [
        CleanupReport {
            left_before: Some(LeftUnprocessed::CatchUpStalled),
            ..base()
        },
        CleanupReport {
            speakers_missing: Some(NoOutcome::Left),
            stopped: true,
            ..base()
        },
        CleanupReport {
            retranscription_missing: Some(NoOutcome::Left),
            outcome: Some(CleanupOutcome::LiveWordsStand(DropReason::Failed)),
            ..base()
        },
    ] {
        assert_eq!(left.verdict(), CleanupVerdict::Left, "{left:?}");
    }
    // A run that could not start or panicked is not a left one.
    let run_failed = CleanupReport {
        retranscription_missing: Some(NoOutcome::Panicked),
        outcome: Some(CleanupOutcome::LiveWordsStand(DropReason::Failed)),
        ..base()
    };
    assert_eq!(run_failed.verdict(), CleanupVerdict::Done);
}

/// Readings that, at their second look (after a final pass that could not start), record whether
/// a newer meeting's final pass may go already, before the cleanup returns.
struct WatchesTheQueue {
    looks: AtomicUsize,
    newer: QueueTicket,
    newer_may_go: Mutex<Option<bool>>,
}

impl Readings for WatchesTheQueue {
    fn thermal(&self) -> ThermalState {
        if self.looks.fetch_add(1, Ordering::SeqCst) == 1 {
            // Bounded: a token cancelled after a few seconds ends the wait as "not yet".
            let token = CancelToken::new();
            let cancel = token.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(5));
                cancel.cancel();
            });
            *self.newer_may_go.lock().unwrap() = Some(self.newer.wait_final_passes(&token));
        }
        ThermalState::Cool
    }
    fn power(&self) -> PowerSupply {
        PowerSupply::Mains
    }
    fn live_backlog(&self) -> Duration {
        Duration::ZERO
    }
}

#[test]
fn in_person_cleanup_whose_final_pass_cannot_start_lets_newer_final_passes_go_at_once() {
    // The review of T10.4: with a re-transcription still due (a stepped-down plan), the
    // NotStarted arm marks the final pass done before the cleanup looks again, not only when its
    // place ends.
    let dir = TempDir::new("in-person-not-started-due");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    assert!(matches!(plan.retranscription, Retranscription::With(_)));
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let queue = MeetingQueue::new();
    let (t1, t2) = (queue.enter(), queue.enter());
    let readings = WatchesTheQueue {
        looks: AtomicUsize::new(0),
        newer: t2,
        newer_may_go: Mutex::new(None),
    };
    let report = cleanup(
        &svc,
        &outcome,
        &plan,
        work(&log, |_, _| panic!("no run")),
        &CleanupContext {
            readings: &readings,
            clocks: &CleanupClocks {
                spawn: no_thread,
                ..clocks()
            },
            ticket: &t1,
            stop: &CancelToken::new(),
        },
    );
    assert_eq!(report.speakers_missing, Some(NoOutcome::NotStarted));
    assert_eq!(report.verdict(), CleanupVerdict::Failed);
    assert_eq!(
        *readings.newer_may_go.lock().unwrap(),
        Some(true),
        "the newer meeting's final pass could go while this cleanup still ran"
    );
}

// ---- finishing a stored meeting (T10.4m) ----

/// The outcome and recorded model of an unfinished meeting.
fn unfinished(svc: &Services, meeting: EntityId) -> (LiveOutcome, Option<String>) {
    match unfinished_outcome(svc, meeting).unwrap() {
        FinishCheck::Unfinished {
            outcome,
            recorded_model,
        } => (*outcome, recorded_model),
        other => panic!("not unfinished: {other:?}"),
    }
}

/// A stretch record of the mic track of `meeting` that ran `model` with `options`.
fn store_stretches(
    svc: &Services,
    meeting: EntityId,
    model: &str,
    options: earshot_core::asr::TranscribeOptions,
) {
    use earshot_core::asr::{BackendInfo, DecodedPieces, PieceConfig};
    let record = crate::stretches::StretchRecord {
        backend: BackendInfo {
            kind: BackendKind::Cpu,
            device: "cpu".into(),
            model: model.into(),
        },
        options,
        pieces: PieceConfig::default(),
        vad: "invented-vad".into(),
        vad_frame: 512,
        decoded: DecodedPieces {
            pieces: Vec::new(),
            through: 0,
        },
        stopped: None,
    };
    crate::stretches::record_stretches(&mut svc.store(), meeting, TrackId::Mic, &record).unwrap();
}

#[test]
fn in_person_unfinished_outcome_of_a_recorded_meeting_asks_for_its_tracks() {
    let dir = TempDir::new("in-person-unfinished");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let recorded = recorded_in_room(&svc, &plan);
    let (stored, model) = unfinished(&svc, recorded.meeting);
    assert_eq!(stored.meeting, recorded.meeting);
    assert_eq!(stored.tracks, recorded.tracks);
    assert_eq!(stored.end, recorded.end, "the stored duration");
    let asked: Vec<_> = stored
        .final_pass
        .tracks
        .iter()
        .map(|t| (t.track, t.track_entity))
        .collect();
    let live: Vec<_> = recorded
        .tracks
        .iter()
        .map(|(t, id)| (*t, Some(*id)))
        .collect();
    assert_eq!(asked, live);
    assert_eq!(stored.final_pass.end, recorded.end);
    // No stretch record (the session decoded nothing live): the batch options, as a session
    // that failed asks for, and no recorded model.
    assert!(
        stored
            .final_pass
            .tracks
            .iter()
            .all(|t| t.options == earshot_core::asr::TranscribeOptions::batch())
    );
    assert_eq!(model, None);
    assert!(stored.problems.is_empty());
    assert_eq!(
        left_unprocessed(&stored),
        None,
        "nothing stalled in this process"
    );
}

#[test]
fn in_person_unfinished_outcome_asks_with_the_stored_stretches_own_options_and_model() {
    use earshot_core::asr::TranscribeOptions;
    let dir = TempDir::new("in-person-unfinished-stretches");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let recorded = recorded_in_room(&svc, &plan);
    store_stretches(
        &svc,
        recorded.meeting,
        "invented-model",
        TranscribeOptions::live(),
    );
    let (stored, model) = unfinished(&svc, recorded.meeting);
    assert_eq!(
        stored.final_pass.tracks[0].options,
        TranscribeOptions::live(),
        "the stretches' options, so the final pass can reuse them"
    );
    assert_eq!(model.as_deref(), Some("invented-model"));
    // A record whose options are not live ones (beam search) is not a live decode's: the batch
    // options and no recorded model.
    store_stretches(
        &svc,
        recorded.meeting,
        "invented-model",
        TranscribeOptions::batch(),
    );
    let (stored, model) = unfinished(&svc, recorded.meeting);
    assert_eq!(
        stored.final_pass.tracks[0].options,
        TranscribeOptions::batch()
    );
    assert_eq!(model, None);
    // A record this build cannot read: the same.
    crate::local::set(
        &mut svc.store(),
        &crate::stretches::record_key(recorded.meeting, TrackId::Mic),
        b"not a record",
    )
    .unwrap();
    let (stored, model) = unfinished(&svc, recorded.meeting);
    assert_eq!(
        stored.final_pass.tracks[0].options,
        TranscribeOptions::batch()
    );
    assert_eq!(model, None);
}

#[test]
fn in_person_unfinished_outcome_is_not_unfinished_while_a_job_holds_the_meeting() {
    let dir = TempDir::new("in-person-unfinished-busy");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let recorded = recorded_in_room(&svc, &plan);
    for job in [
        crate::MeetingJob::Processing,
        crate::MeetingJob::Waiting,
        crate::MeetingJob::Recording,
    ] {
        let lease = svc.lease_meeting_for(recorded.meeting, job).unwrap();
        assert_eq!(
            unfinished_outcome(&svc, recorded.meeting).unwrap(),
            FinishCheck::NotUnfinished,
            "{job:?}"
        );
        drop(lease);
    }
    unfinished(&svc, recorded.meeting);
}

#[test]
fn in_person_unfinished_outcome_of_a_finished_or_interrupted_meeting_is_not_unfinished() {
    let dir = TempDir::new("in-person-unfinished-ready");
    let (svc, _) = services(&dir);
    // Ready: final segments stored.
    let ready = crate::testutil::meeting(&svc, "Invented review", 7);
    assert_eq!(
        svc.meeting_activity(ready).unwrap(),
        Some(crate::MeetingActivity::Ready)
    );
    assert_eq!(
        unfinished_outcome(&svc, ready).unwrap(),
        FinishCheck::NotUnfinished
    );
    // Interrupted: no duration (recovery could not finish its audio).
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let recorded = recorded_in_room(&svc, &plan);
    {
        let mut db = svc.store();
        let (store, _) = db.parts();
        let mut m = store.meeting(recorded.meeting).unwrap().unwrap();
        m.duration_ms = None;
        store.put_meeting(m).unwrap();
    }
    assert_eq!(
        svc.meeting_activity(recorded.meeting).unwrap(),
        Some(crate::MeetingActivity::Interrupted)
    );
    assert_eq!(
        unfinished_outcome(&svc, recorded.meeting).unwrap(),
        FinishCheck::NotUnfinished
    );
}

#[test]
fn in_person_unfinished_outcome_refuses_a_call_and_a_meeting_without_its_recording() {
    use earshot_core::model::{AudioFileRepo, MeetingRepo};
    let dir = TempDir::new("in-person-unfinished-kind");
    let (svc, clock) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    // A call: a reference track beside the mic.
    let call = recorded_in_room(&svc, &plan);
    {
        let mut db = svc.store();
        let (store, hlc) = db.parts();
        let mut rng = os_seeded_rng();
        let mut stamp = earshot_core::model::Stamp {
            clock: &*clock,
            hlc,
            rng: &mut rng,
        };
        let reference = earshot_core::model::Track::new(
            call.meeting,
            TrackId::Reference,
            None,
            ClockDomain::Replay,
            &mut stamp,
        );
        store.put_track(reference).unwrap();
    }
    assert_eq!(
        unfinished_outcome(&svc, call.meeting).unwrap(),
        FinishCheck::NotInPerson
    );
    // In the room, but its recording is not on this device.
    let away = recorded_in_room(&svc, &plan);
    unfinished(&svc, away.meeting);
    let files = svc.store().audio_files(away.meeting).unwrap();
    assert!(!files.is_empty(), "a control: the recording was there");
    for f in files {
        std::fs::remove_file(svc.data.resolve(&f.path).unwrap()).unwrap();
    }
    assert_eq!(
        unfinished_outcome(&svc, away.meeting).unwrap(),
        FinishCheck::NoAudio
    );
    assert!(svc.store().meeting(away.meeting).unwrap().is_some());
}

/// T10.8h: a meeting another device recorded is never offered to finish here (its recording is
/// that device's), whether it still records there (no duration) or its cleanup did not complete
/// there (Unprocessed), and even with a recording at its layout path. Positive control: the same
/// meeting recorded here is unfinished.
#[test]
fn in_person_unfinished_outcome_refuses_a_meeting_another_device_recorded() {
    use earshot_core::model::MeetingRepo;
    let dir = TempDir::new("in-person-unfinished-elsewhere");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let recorded = recorded_in_room(&svc, &plan);
    unfinished(&svc, recorded.meeting);
    {
        let mut db = svc.store();
        let (store, _) = db.parts();
        let other = earshot_core::identity::DeviceId::from_bytes([0x5a; 16]);
        let mut m = store.meeting(recorded.meeting).unwrap().unwrap();
        m.meta.origin_device_id = other;
        store.put_meeting(m).unwrap();
        for mut t in store.tracks(recorded.meeting).unwrap() {
            t.meta.origin_device_id = other;
            store.put_track(t).unwrap();
        }
    }
    assert_eq!(
        svc.meeting_activity(recorded.meeting).unwrap(),
        Some(crate::MeetingActivity::Unprocessed)
    );
    assert_eq!(
        unfinished_outcome(&svc, recorded.meeting).unwrap(),
        FinishCheck::RecordedElsewhere
    );
    // Still recording there: no duration yet.
    {
        let mut db = svc.store();
        let (store, _) = db.parts();
        let mut m = store.meeting(recorded.meeting).unwrap().unwrap();
        m.duration_ms = None;
        store.put_meeting(m).unwrap();
    }
    assert_eq!(
        svc.meeting_activity(recorded.meeting).unwrap(),
        Some(crate::MeetingActivity::UnfinishedElsewhere)
    );
    assert_eq!(
        unfinished_outcome(&svc, recorded.meeting).unwrap(),
        FinishCheck::RecordedElsewhere
    );
}

#[test]
fn in_person_unfinished_outcome_of_an_unknown_meeting_is_not_found() {
    let dir = TempDir::new("in-person-unfinished-unknown");
    let (svc, clock) = services(&dir);
    let unknown = EntityId::generate(&*clock, &mut os_seeded_rng());
    assert!(matches!(
        unfinished_outcome(&svc, unknown),
        Err(RuntimeError::Edit(crate::edit::EditError::MeetingNotFound(m))) if m == unknown
    ));
}

#[test]
fn in_person_finish_plan_keeps_the_recorded_model_and_never_steps_below_it() {
    let ladder = cpu_english();
    // Hot now: the rule steps down a rung. The meeting was recorded on the chosen model: the
    // finish keeps it (with the rule's threads) and wants no re-transcription.
    let hot = plan_on(ThermalState::Hot, PowerSupply::Mains);
    assert_eq!(hot.live.model, ladder[1], "a control: the rule steps down");
    let plan = finish_plan(hot.clone(), &ladder, ladder[0]);
    assert_eq!(plan.live.model, ladder[0]);
    assert_eq!(plan.live.threads, hot.live.threads);
    assert_eq!(plan.live.steps_down, 0);
    assert_eq!(
        plan.retranscription,
        Retranscription::Skipped(NoRetranscription::SameModel)
    );
    // Recorded on a stepped-down model, cool now: the live stretches' model, then a
    // re-transcription with the chosen one, as after that recording.
    let cool = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let plan = finish_plan(cool.clone(), &ladder, ladder[1]);
    assert_eq!(plan.live.model, ladder[1]);
    assert_eq!(plan.live.steps_down, 1);
    assert_eq!(
        plan.retranscription,
        Retranscription::With(ladder[0].to_owned())
    );
    // Recorded on a model above the chosen one: kept, nothing after.
    let low = plan_over(&ladder[1..], ThermalState::Cool, PowerSupply::Mains);
    let plan = finish_plan(low, &ladder, ladder[0]);
    assert_eq!(plan.live.model, ladder[0]);
    assert_eq!(
        plan.retranscription,
        Retranscription::Skipped(NoRetranscription::RecordedNotBelow)
    );
    assert_eq!(plan.chosen.model, ladder[1]);
}

/// A models folder holding the speech helpers and stand-ins of `names`.
fn with_helpers(dir: &TempDir, names: &[&str]) -> ModelDir {
    let models = stand_in_models(dir, names);
    for rel in [
        crate::backends::SILERO,
        crate::backends::SEGMENTATION,
        crate::backends::CAMPPLUS,
    ] {
        let path = dir.0.join("models").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"stand-in").unwrap();
    }
    models
}

#[test]
fn in_person_plan_for_finish_runs_the_recorded_model_or_refuses_without_it() {
    let dir = TempDir::new("in-person-finish-plan");
    let (svc, _) = services(&dir);
    let ladder = cpu_english();
    let fallback = crate::host::FALLBACK_MODEL;
    let recorded = ladder
        .iter()
        .copied()
        .find(|m| *m != fallback)
        .expect("another model on the ladder");
    // The recorded model is not here: refused, never decoded with another in its place.
    let models = with_helpers(&dir, &[fallback]);
    let readings = Fixed::cool();
    assert_eq!(
        plan_for_finish(&svc, &models, &*readings, Some(recorded)).unwrap(),
        FinishPlan::RecordedModelMissing
    );
    // A control: the rule alone plans the host's model, which is not the recorded one.
    let rule = plan_for_meeting(&svc, &models, &*readings).unwrap();
    assert_eq!(rule.live.model, fallback);
    // Once it is here, the finish's final pass runs it.
    let models = with_helpers(&dir, &[fallback, recorded]);
    let FinishPlan::Ready(plan) =
        plan_for_finish(&svc, &models, &*readings, Some(recorded)).unwrap()
    else {
        panic!("refused");
    };
    assert_eq!(plan.live.model, recorded);
    // With no model check the rule now chooses `recorded` too (T10.4r), so a meeting recorded on
    // the other model shows the finish runs the recorded one, not the rule's.
    let FinishPlan::Ready(plan) =
        plan_for_finish(&svc, &models, &*readings, Some(fallback)).unwrap()
    else {
        panic!("refused");
    };
    assert_eq!(plan.live.model, fallback);
    assert_ne!(plan.chosen.model, fallback, "chosen and recorded differ");
    // Without a recorded model: the rule's plan.
    assert_eq!(
        plan_for_finish(&svc, &models, &*readings, None).unwrap(),
        FinishPlan::Ready(plan_for_meeting(&svc, &models, &*readings).unwrap())
    );
}

/// The phone's own downloads with no model check stored (the owner's phone test, 2026-11-29): the
/// speech helpers and the CPU English ladder's first rung, and nothing else. In particular no
/// [`crate::host::FALLBACK_MODEL`], which the phone offers last but a user need not download.
fn phone_downloads(dir: &TempDir) -> (ModelDir, &'static str) {
    // The first model the phone's Models page lists after the speech helpers.
    let offered = crate::phone_models::model_names(crate::phone_models::catalogue().unwrap());
    assert_eq!(offered[0], crate::catalogue::HELPERS_MODEL);
    let first = cpu_english()[0];
    assert_eq!(
        offered[1], first,
        "the phone lists the CPU English ladder best first"
    );
    assert_ne!(
        first,
        crate::host::FALLBACK_MODEL,
        "the phone's model is not the fallback"
    );
    (with_helpers(dir, &[first]), first)
}

#[test]
fn in_person_plan_with_no_model_check_plans_the_installed_ladder_model_not_the_fallback() {
    let dir = TempDir::new("in-person-no-check");
    let (svc, _) = services(&dir);
    let (models, first) = phone_downloads(&dir);
    let readings = Fixed::cool();
    let plan = plan_for_meeting(&svc, &models, &*readings).expect("planned, not refused");
    assert_eq!(plan.chosen.model, first);
    assert_eq!(plan.live.model, first);
    assert!(
        matches!(plan.source, TranscriptionSource::Recommended(_)),
        "{:?}",
        plan.source
    );
    // A finish with no recorded model plans the same; with the recorded model it runs that one.
    assert_eq!(
        plan_for_finish(&svc, &models, &*readings, None).unwrap(),
        FinishPlan::Ready(plan.clone())
    );
    let FinishPlan::Ready(finish) =
        plan_for_finish(&svc, &models, &*readings, Some(first)).unwrap()
    else {
        panic!("refused");
    };
    assert_eq!(finish.live.model, first);
    assert_eq!(
        finish.retranscription,
        Retranscription::Skipped(NoRetranscription::SameModel)
    );
}

#[test]
fn in_person_plan_with_no_model_check_and_another_rung_installed_plans_that_rung() {
    let dir = TempDir::new("in-person-no-check-lower");
    let (svc, _) = services(&dir);
    let ladder = cpu_english();
    let lower = ladder
        .iter()
        .copied()
        .skip(1)
        .find(|m| *m != crate::host::FALLBACK_MODEL)
        .expect("a second rung that is not the fallback");
    let models = with_helpers(&dir, &[lower]);
    let plan = plan_for_meeting(&svc, &models, &*Fixed::cool()).expect("planned, not refused");
    assert_eq!(plan.chosen.model, lower);
    // A meeting recorded on `lower` and finished once the top rung is here: the finish runs
    // `lower` (the recorded model, never the rule's) and re-transcribes with the top rung.
    let models = with_helpers(&dir, &[ladder[0], lower]);
    let rule = plan_for_meeting(&svc, &models, &*Fixed::cool()).unwrap();
    assert_eq!(rule.chosen.model, ladder[0]);
    let FinishPlan::Ready(finish) =
        plan_for_finish(&svc, &models, &*Fixed::cool(), Some(lower)).unwrap()
    else {
        panic!("refused");
    };
    assert_eq!(finish.live.model, lower);
    assert!(finish.live.steps_down > 0, "{finish:?}");
    assert_eq!(
        finish.retranscription,
        Retranscription::With(ladder[0].to_owned())
    );
}

#[test]
fn in_person_plan_with_no_model_check_and_no_ladder_model_is_still_a_models_refusal() {
    let dir = TempDir::new("in-person-no-check-none");
    let (svc, _) = services(&dir);
    // The helpers alone: nothing on the ladder to pick, so the refusal stays.
    let models = with_helpers(&dir, &[]);
    let e = plan_for_meeting(&svc, &models, &*Fixed::cool()).unwrap_err();
    assert!(is_models_refusal(&e), "{e:?}");
    let e = plan_for_finish(&svc, &models, &*Fixed::cool(), None).unwrap_err();
    assert!(is_models_refusal(&e), "{e:?}");
}

#[test]
fn in_person_cleanup_of_a_stored_meeting_hands_its_final_pass_the_stored_tracks() {
    let dir = TempDir::new("in-person-finish-stored");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let recorded = recorded_in_room(&svc, &plan);
    let (stored, _) = unfinished(&svc, recorded.meeting);
    let seen = Arc::new(Mutex::new(None));
    let into = Arc::clone(&seen);
    let work = CleanupWork {
        speakers: Box::new(move |_, outcome, _, _| {
            *into.lock().unwrap() = Some((outcome.meeting, outcome.final_pass.clone()));
            done(HostPost::NothingToProcess)
        }),
        retranscribe: Box::new(|| -> RunWork { Box::new(|_, _, _, _| panic!("no run")) }),
        fallbacks: Arc::default(),
        ask: None,
    };
    let report = cleanup_now(&svc, &stored, &plan, work, &*Fixed::cool(), &clocks());
    assert_eq!(report.verdict(), CleanupVerdict::Done);
    assert_eq!(
        *seen.lock().unwrap(),
        Some((recorded.meeting, stored.final_pass.clone()))
    );
}

#[test]
fn in_person_load_onnx_for_a_cleanup_asks_for_onnx_runtimes_library() {
    let dir = TempDir::new("in-person-onnx-cleanup");
    let models = ModelDir::new(dir.0.join("models"));
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let e = load_onnx_for(&models, &plan).unwrap_err();
    let library = std::path::Path::new(earshot_onnx::ORT_CPU_DYLIB)
        .file_name()
        .unwrap()
        .to_owned();
    assert!(
        matches!(&e, RuntimeError::ModelMissing { path, .. }
            if path.file_name() == Some(library.as_os_str())),
        "the start's library: {e:?}"
    );
}

// ---- the review of T10.4o ----

#[test]
fn in_person_a_meeting_given_up_with_its_load_stuck_never_holds_the_next_meetings_turn() {
    // T9.22's rule on the phone: a hold left in a load keeps a handle on the meeting's ticket, so
    // the place must end when the host gives the meeting up (its session ended in an error, its
    // body or cleanup dropped unrun), never only when the last handle goes.
    let dir = TempDir::new("in-person-ticket-end");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let queue = MeetingQueue::new();
    let first = TicketEnd::new(Arc::new(queue.enter()));
    let (source, mic) = microphone(room(2.0));
    let loading = Arc::new(AtomicBool::new(false));
    let (release, released) = mpsc::channel::<()>();
    let mut session = start_meeting_on(
        source,
        &svc,
        &plan,
        replay_config(),
        first.ticket(),
        loads_with(|_| Ok(()), None, Duration::from_millis(200)),
        &gated_load(&loading, released),
    )
    .unwrap();
    let _events = session.take_events().unwrap();
    wait_for(&mic.delivered);
    wait_for(&loading);
    session.request_stop();
    let outcome = session.wait().unwrap();
    assert_eq!(outcome.problems, [RuntimeWarning::LiveLoadStalled]);
    assert!(
        Arc::strong_count(first.ticket()) > 1,
        "the hold thread left in its load still holds the ticket"
    );
    // The host gives the meeting up with no cleanup: its owning handle goes.
    drop(first);
    let next = queue.enter();
    assert!(!next.behind_older_work(), "the old place ended");
    // The next meeting's cleanup takes its turn at once.
    let log = Arc::new(Mutex::new(Vec::new()));
    let next_outcome = recorded_in_room(&svc, &plan);
    let report = cleanup(
        &svc,
        &next_outcome,
        &plan,
        work(&log, |_, _| panic!("no re-transcription")),
        &CleanupContext {
            readings: &*Fixed::cool(),
            clocks: &clocks(),
            ticket: &next,
            stop: &CancelToken::new(),
        },
    );
    assert_eq!(*log.lock().unwrap(), ["speakers"]);
    assert_eq!(report.verdict(), CleanupVerdict::Done);
    drop(release);
}

#[test]
fn in_person_live_load_waits_for_the_older_meeting_to_end() {
    // The hold over the queue ticket (T10.4o): speaker work may start once older final passes
    // are over, the live model only once every older ticket has ended.
    let dir = TempDir::new("in-person-behind");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let queue = MeetingQueue::new();
    let older = queue.enter();
    older.final_pass_done();
    let ticket = Arc::new(queue.enter());
    let (spoke, speakers_loaded) = mpsc::channel::<()>();
    let spoke = Mutex::new(spoke);
    let speakers: crate::live::HeldSpeakerFactory = Arc::new(move |_| {
        let _ = spoke.lock().unwrap().send(());
        Ok(None)
    });
    // Whether an older ticket was still open when the live load began.
    let older_open_at_load = Arc::new(Mutex::new(None));
    let (slot, watched) = (Arc::clone(&older_open_at_load), Arc::clone(&ticket));
    let live = move |_: &InPersonPlan| -> Option<LiveAsrFactory> {
        let (slot, watched) = (Arc::clone(&slot), Arc::clone(&watched));
        Some(Box::new(move |_, _| {
            *slot.lock().unwrap() = Some(watched.behind_older_work());
            Ok(None)
        }))
    };
    let (source, mic) = microphone(room(2.0));
    let mut session = start_meeting_on(
        source,
        &svc,
        &plan,
        replay_config(),
        &ticket,
        loads_with(|_| Ok(()), Some(speakers), HOLD_LOAD_STALL),
        &live,
    )
    .unwrap();
    let _events = session.take_events().unwrap();
    speakers_loaded
        .recv_timeout(WAIT)
        .expect("speaker work started behind an older final pass that is over");
    wait_for(&mic.delivered);
    // Speaker work ran and the audio is in: behind an open older ticket no live load has begun.
    assert_eq!(
        *older_open_at_load.lock().unwrap(),
        None,
        "the live load began while the older ticket was open"
    );
    drop(older);
    let limit = std::time::Instant::now() + WAIT;
    while older_open_at_load.lock().unwrap().is_none() {
        assert!(
            std::time::Instant::now() < limit,
            "the live load never began"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        *older_open_at_load.lock().unwrap(),
        Some(false),
        "the live load began only once the older ticket ended"
    );
    session.request_stop();
    session.wait().unwrap();
}

static STEPS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

fn init_replacing_cuda(
    _: &ModelDir,
    _: &str,
    _: &[Accelerator],
    fallback: &mut dyn FnMut(Accelerator, &RuntimeError),
) -> Result<PathBuf, RuntimeError> {
    STEPS.lock().unwrap().push("init");
    fallback(Accelerator::Cuda, &RuntimeError::Internal("refused"));
    Ok(PathBuf::from("cpu-library"))
}

fn after_recording_order(
    _: &Services,
    _: &LiveOutcome,
    run: &AfterMeeting<'_>,
    _: &mut dyn FnMut(HostStep<'_>),
) -> HostOutcome {
    STEPS.lock().unwrap().push("after");
    assert!(run.summary.is_none(), "no summary writer");
    done(HostPost::NothingToProcess)
}

#[test]
fn in_person_production_work_loads_onnx_before_the_final_pass_and_says_what_it_replaced() {
    // T10.4o review: the final pass loads ONNX Runtime first (the hold may never have), and a
    // library it replaced reaches the report, never swallowed.
    let dir = TempDir::new("in-person-work-order");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let models = ModelDir::new(dir.0.join("models"));
    let outcome = recorded_in_room(&svc, &plan);
    let report = cleanup_now(
        &svc,
        &outcome,
        &plan,
        production_work_on(&models, &plan, init_replacing_cuda, after_recording_order),
        &*Fixed::cool(),
        &clocks(),
    );
    assert_eq!(*STEPS.lock().unwrap(), ["init", "after"]);
    assert_eq!(report.library_fallbacks, [Accelerator::Cuda]);
    assert_eq!(report.verdict(), CleanupVerdict::Done);
}

// ---- the cleanup that asks a computer (T10.9a) ----

/// Writes `n` more Final segments of `outcome`'s meeting on its first track (what a final pass or
/// a re-transcription stores).
fn put_finals(svc: &Services, outcome: &LiveOutcome, n: usize, seed: u64) {
    use earshot_core::asr::{MeetingTime, Segment, Word};
    use earshot_core::model::{SegmentRow, Stamp, TranscriptPass};
    use rand_core::SeedableRng;
    let clock = Arc::clone(&svc.clock);
    let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(seed);
    let mut db = svc.store();
    let (store, hlc) = db.parts();
    let stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    for i in 0..n {
        let start = 1_000 * (seed + i as u64);
        let words = vec![Word::new("invented", start, start + 300, 0.9)];
        let id = EntityId::generate(stamp.clock, &mut *stamp.rng);
        let s = Segment::from_words(
            id,
            outcome.tracks[0].1,
            words,
            MeetingTime::from_millis(start),
        );
        let row = SegmentRow::new(
            outcome.meeting,
            TranscriptPass::Final,
            s,
            stamp.hlc,
            stamp.clock,
        );
        store.put_segment(row).unwrap();
    }
}

/// The live Final segments of `meeting`.
fn finals(svc: &Services, meeting: EntityId) -> u64 {
    let db = svc.store();
    earshot_core::model::live_segments(&**db, meeting, earshot_core::model::TranscriptPass::Final)
        .unwrap()
        .len() as u64
}

/// Work whose final pass stores two Final segments (or fails) and whose re-transcription
/// stores three more, logging each step into `log`.
fn storing_work(log: &Arc<Mutex<Vec<String>>>, pass_fails: bool) -> CleanupWork {
    let (speakers_log, runs_log) = (Arc::clone(log), Arc::clone(log));
    CleanupWork {
        speakers: Box::new(move |svc, outcome, _, _| {
            speakers_log.lock().unwrap().push("speakers".into());
            if pass_fails {
                return HostOutcome::not_started(RuntimeError::Internal("the pass failed"));
            }
            put_finals(svc, outcome, 2, 10);
            done(HostPost::NothingToProcess)
        }),
        retranscribe: Box::new(move || -> RunWork {
            let log = Arc::clone(&runs_log);
            Box::new(move |svc, outcome, _, _| {
                log.lock().unwrap().push("retranscribe".into());
                put_finals(svc, outcome, 3, 20);
                run_done(HostPost::NothingToProcess)
            })
        }),
        fallbacks: Arc::default(),
        ask: None,
    }
}

/// An ask that logs how many Final segments it found, whether a newer meeting's ticket still
/// waits behind this one and whether its cancel was heard.
fn logging_ask(
    log: &Arc<Mutex<Vec<String>>>,
    newer: Option<Arc<QueueTicket>>,
) -> super::asking::Ask {
    let log = Arc::clone(log);
    Box::new(move |svc, meeting, cancel, case| {
        if case != super::asking::AskCase::Ask {
            log.lock().unwrap().push(format!("skip {case:?}"));
            return None;
        }
        let held = newer.as_ref().is_some_and(|t| t.behind_older_work());
        log.lock().unwrap().push(format!(
            "ask {} finals, newer held {held}, cancelled {}",
            finals(svc, meeting),
            cancel.is_cancelled()
        ));
        None
    })
}

/// The ask is its own step after the re-transcription (it reads the transcript the meeting
/// keeps), and the meeting's queue place has ended by then: a newer meeting's final pass does
/// not wait behind it (the witness: the newer ticket, read inside the ask, waits on no older
/// work).
#[test]
fn in_person_asking_follows_the_retranscription_with_the_queue_place_ended() {
    let dir = TempDir::new("in-person-ask-after");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let queue = MeetingQueue::new();
    let ticket = queue.enter();
    let newer = Arc::new(queue.enter());
    assert!(
        newer.behind_older_work(),
        "the control: held while the older cleanup is open"
    );
    let work = super::asking::asking_with(
        storing_work(&log, false),
        logging_ask(&log, Some(Arc::clone(&newer))),
    );
    let report = cleanup(
        &svc,
        &outcome,
        &plan,
        work,
        &CleanupContext {
            readings: &*Fixed::cool(),
            clocks: &clocks(),
            ticket: &ticket,
            stop: &CancelToken::new(),
        },
    );
    assert_eq!(
        *log.lock().unwrap(),
        [
            "speakers",
            "retranscribe",
            "ask 5 finals, newer held false, cancelled false"
        ]
    );
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::Complete {
            retranscribed: true
        })
    );
}

/// No ask after a final pass that failed, nor once the cleanup was stopped.
#[test]
fn in_person_asking_never_follows_a_failed_pass_or_a_stop() {
    let dir = TempDir::new("in-person-ask-never");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let log = Arc::new(Mutex::new(Vec::new()));
    let outcome = recorded_in_room(&svc, &plan);
    let work = super::asking::asking_with(storing_work(&log, true), logging_ask(&log, None));
    cleanup_now(&svc, &outcome, &plan, work, &*Fixed::cool(), &clocks());
    assert_eq!(
        *log.lock().unwrap(),
        ["speakers", "skip PassFailed"],
        "a failed pass asks nothing"
    );
    // Stopped as its final pass ends: no ask follows.
    log.lock().unwrap().clear();
    let outcome = recorded_in_room(&svc, &plan);
    let stop = CancelToken::new();
    let stopping = stop.clone();
    let mut work = storing_work(&log, false);
    let pass = work.speakers;
    work.speakers = Box::new(move |svc, outcome, cancel, progress| {
        let host = pass(svc, outcome, cancel, progress);
        stopping.cancel();
        host
    });
    let work = super::asking::asking_with(work, logging_ask(&log, None));
    let queue = MeetingQueue::new();
    let report = cleanup(
        &svc,
        &outcome,
        &plan,
        work,
        &CleanupContext {
            readings: &*Fixed::cool(),
            clocks: &clocks(),
            ticket: &queue.enter(),
            stop: &stop,
        },
    );
    assert!(report.stopped);
    let log = log.lock().unwrap();
    assert!(log.iter().all(|l| !l.starts_with("ask")), "{log:?}");
}

/// The production ask (`production_work_asking`'s step): after a final pass that stored its
/// transcript, the stored order's computer steps only are tried (sync is off here, so the step
/// is recorded `offline` and nothing is written); the default order asks and records nothing.
#[test]
fn in_person_asking_production_step_runs_only_the_orders_computer_steps() {
    use crate::summary_order::run::{OutcomeWord, RunView, run_view};
    use crate::summary_order::{OrderStep, SummaryOrder, set_summary_order};
    let desk = earshot_core::identity::DeviceId::from_bytes([7; 16]);
    let dir = TempDir::new("in-person-ask-production");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let writers =
        crate::offload::ComputersOnly::new(Arc::new(crate::sync::MemoryVault::default()), None);
    let log = Arc::new(Mutex::new(Vec::new()));
    let run = || {
        let outcome = recorded_in_room(&svc, &plan);
        let work = super::asking::asking(storing_work(&log, false), writers.clone());
        let report = cleanup_now(&svc, &outcome, &plan, work, &*Fixed::cool(), &clocks());
        (outcome.meeting, report)
    };
    let (m, report) = run();
    assert!(finals(&svc, m) > 0, "the pass stored its transcript");
    assert!(report.asked.is_none(), "the default order asks nothing");
    assert!(matches!(run_view(&svc.store(), m).unwrap(), RunView::None));
    set_summary_order(
        &mut svc.store(),
        &SummaryOrder::new(vec![OrderStep::LOCAL, OrderStep::Computer(desk)]).unwrap(),
        None,
    )
    .unwrap();
    let (m, report) = run();
    assert!(report.asked.is_some());
    let RunView::Ended(ended) = run_view(&svc.store(), m).unwrap() else {
        panic!("the run ended");
    };
    assert_eq!(ended.steps, [OrderStep::Computer(desk)]);
    assert_eq!(ended.outcome_of(0), Some(OutcomeWord::Offline));
    assert_eq!(ended.writer, None);
}

/// Through the relay with a computer that offers summaries: the production ask after a step-down
/// re-transcription writes one request, counting the transcript the meeting keeps (the pass's two
/// Final segments plus the re-transcription's three), not the pass's.
#[test]
fn in_person_asking_request_counts_the_retranscribed_transcript() {
    use earshot_core::model::SummaryRequestRepo;
    let pair = asking_pair();
    let (phone, desk_id) = (pair.phone.clone(), pair.desk_id);

    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&phone, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let writers = pair.writers();
    let work = super::asking::asking(storing_work(&log, false), writers);
    let report = cleanup_now(&phone, &outcome, &plan, work, &*Fixed::cool(), &clocks());
    assert_eq!(*log.lock().unwrap(), ["speakers", "retranscribe"]);
    assert!(report.asked.is_some());
    let requests = phone.store().summary_requests().unwrap();
    assert_eq!(requests.len(), 1, "one request");
    assert_eq!(requests[0].target_device, desk_id);
    assert_eq!(requests[0].segment_count, 5);
    assert_eq!(requests[0].segment_count, finals(&phone, outcome.meeting));
}

/// Readings that count each look and, once armed, cancel `stop` at the look: the
/// driver looks after its stop check and before asking the scheduler, so a stop armed after the
/// final pass's outcome lands exactly between the two.
struct StopAtLook {
    looks: Arc<AtomicUsize>,
    armed: Arc<AtomicBool>,
    stop: CancelToken,
}

impl Readings for StopAtLook {
    fn thermal(&self) -> ThermalState {
        self.looks.fetch_add(1, Ordering::SeqCst);
        if self.armed.load(Ordering::SeqCst) {
            self.stop.cancel();
        }
        ThermalState::Cool
    }
    fn power(&self) -> PowerSupply {
        PowerSupply::Mains
    }
    fn live_backlog(&self) -> Duration {
        Duration::ZERO
    }
}

/// A stop that arrives once the scheduler is done (after the loop's own stop check, as the
/// scheduler answers Done) still asks nothing. The final pass waits for one look made while it
/// runs (the second), so its outcome is received in that look's wait (a long poll), and the next
/// look, the one whose scheduler answer is Done, cancels the stop.
#[test]
fn in_person_asking_a_stop_as_the_scheduler_finishes_asks_nothing() {
    let dir = TempDir::new("in-person-ask-stop-at-done");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let looks = Arc::new(AtomicUsize::new(0));
    let armed = Arc::new(AtomicBool::new(false));
    let stop = CancelToken::new();
    let readings = StopAtLook {
        looks: Arc::clone(&looks),
        armed: Arc::clone(&armed),
        stop: stop.clone(),
    };
    let mut work = storing_work(&log, false);
    let pass = work.speakers;
    work.speakers = Box::new(move |svc, outcome, cancel, progress| {
        // The first look came before this step was started; wait for the second, made in the
        // look whose wait then receives this outcome.
        let until = std::time::Instant::now() + WAIT;
        while looks.load(Ordering::SeqCst) < 2 {
            assert!(
                std::time::Instant::now() < until,
                "the driver stopped looking"
            );
            std::thread::yield_now();
        }
        let host = pass(svc, outcome, cancel, progress);
        armed.store(true, Ordering::SeqCst);
        host
    });
    let work = super::asking::asking_with(work, logging_ask(&log, None));
    let queue = MeetingQueue::new();
    let report = cleanup(
        &svc,
        &outcome,
        &plan,
        work,
        &CleanupContext {
            readings: &readings,
            clocks: &CleanupClocks {
                poll: Duration::from_secs(60),
                ..clocks()
            },
            ticket: &queue.enter(),
            stop: &stop,
        },
    );
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::Complete {
            retranscribed: false
        }),
        "the scheduler finished"
    );
    assert!(stop.is_cancelled() && report.stopped);
    let log = log.lock().unwrap();
    assert_eq!(*log, ["speakers"], "no ask after the stop");
}

/// A phone and a computer paired through the in-process relay; the computer offers summaries and
/// has sent its presence, and the phone's order is that computer alone.
struct AskingPair {
    phone: Services,
    phone_vault: Arc<crate::sync::MemoryVault>,
    desk_id: earshot_core::identity::DeviceId,
    _relay: earshot_sync_server::LocalRelay,
    _dirs: [TempDir; 3],
}

impl AskingPair {
    fn writers(&self) -> crate::offload::ComputersOnly {
        crate::offload::ComputersOnly::new(
            Arc::clone(&self.phone_vault) as Arc<dyn crate::sync::SyncVault>,
            None,
        )
    }
}

fn asking_pair() -> AskingPair {
    use crate::summary_order::{OrderStep, SummaryOrder, set_summary_order};
    use crate::sync::{
        MemoryVault, SyncClient, SyncVault, join_with_code, offer_pairing_code,
        set_offer_summaries, set_up_first_device,
    };
    use earshot_sync_server::{Config, LocalRelay, Relay};
    const SECRET: &str = "an-invented-setup-secret-for-in-person-tests";
    let dir = TempDir::new("in-person-ask-relay");
    let relay = LocalRelay::start(
        Relay::open(&Config {
            setup_secret: SECRET.into(),
            data: dir.0.join("relay"),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .unwrap(),
    )
    .unwrap();
    let (phone_dir, desk_dir) = (
        TempDir::new("in-person-ask-phone"),
        TempDir::new("in-person-ask-desk"),
    );
    let (phone, _) = services(&phone_dir);
    let (desk, _) = services(&desk_dir);
    let (phone_vault, desk_vault) = (
        Arc::new(MemoryVault::default()),
        Arc::new(MemoryVault::default()),
    );
    set_up_first_device(&phone, &*phone_vault, &relay.url(), SECRET).unwrap();
    let offer = offer_pairing_code(&phone, Arc::clone(&phone_vault) as Arc<dyn SyncVault>).unwrap();
    join_with_code(&desk, &*desk_vault, &relay.url(), offer.code()).unwrap();
    set_offer_summaries(&desk, true).unwrap();
    SyncClient::new(desk.clone(), Arc::clone(&desk_vault) as Arc<dyn SyncVault>)
        .unwrap()
        .send_presence(false)
        .unwrap();
    let desk_id = desk.store().device();
    set_summary_order(
        &mut phone.store(),
        &SummaryOrder::new(vec![OrderStep::Computer(desk_id)]).unwrap(),
        None,
    )
    .unwrap();
    AskingPair {
        phone,
        phone_vault,
        desk_id,
        _relay: relay,
        _dirs: [dir, phone_dir, desk_dir],
    }
}

/// The phone's requests.
fn requests_of(svc: &Services) -> Vec<earshot_core::model::SummaryRequest> {
    use earshot_core::model::SummaryRequestRepo;
    svc.store().summary_requests().unwrap()
}

/// A cleanup stopped before it was done (the app closing while the ask waits) leaves its pending
/// ask; start-up recovery then asks once, and a second start asks nothing. The control: a
/// cleanup that ran to its end leaves no record, and a failed final pass leaves none either.
#[test]
fn in_person_asking_a_stopped_cleanup_is_asked_once_at_start_up() {
    let pair = asking_pair();
    let phone = pair.phone.clone();
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let log = Arc::new(Mutex::new(Vec::new()));

    // Stopped as the final pass ends.
    let outcome = recorded_in_room(&phone, &plan);
    let stop = CancelToken::new();
    let stopping = stop.clone();
    let mut work = storing_work(&log, false);
    let pass = work.speakers;
    work.speakers = Box::new(move |svc, outcome, cancel, progress| {
        let host = pass(svc, outcome, cancel, progress);
        stopping.cancel();
        host
    });
    let work = super::asking::asking(work, pair.writers());
    let queue = MeetingQueue::new();
    let report = cleanup(
        &phone,
        &outcome,
        &plan,
        work,
        &CleanupContext {
            readings: &*Fixed::cool(),
            clocks: &clocks(),
            ticket: &queue.enter(),
            stop: &stop,
        },
    );
    assert!(report.stopped && report.asked.is_none());
    assert!(crate::offload::ask_is_pending(&phone, outcome.meeting).unwrap());
    assert!(requests_of(&phone).is_empty());

    let first = crate::offload::ask_pending(&phone, &pair.writers(), &CancelToken::new()).unwrap();
    assert_eq!(
        first,
        crate::offload::PendingAsks {
            asked: 1,
            forgotten: 0,
            kept: 0
        }
    );
    let asked = requests_of(&phone);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].target_device, pair.desk_id);
    assert!(!crate::offload::ask_is_pending(&phone, outcome.meeting).unwrap());
    let again = crate::offload::ask_pending(&phone, &pair.writers(), &CancelToken::new()).unwrap();
    assert_eq!(again, crate::offload::PendingAsks::default());
    assert_eq!(requests_of(&phone).len(), 1, "asked once");

    // The controls: a cleanup run to its end, and one whose final pass failed, leave no record.
    for fails in [false, true] {
        let outcome = recorded_in_room(&phone, &plan);
        let work = super::asking::asking(storing_work(&log, fails), pair.writers());
        cleanup_now(&phone, &outcome, &plan, work, &*Fixed::cool(), &clocks());
        assert!(
            !crate::offload::ask_is_pending(&phone, outcome.meeting).unwrap(),
            "fails {fails}"
        );
    }
}

/// A re-transcription the watch left (its thread still holds the meeting) is no reason to ask:
/// the step is skipped and the pending ask kept for start-up recovery.
#[test]
fn in_person_asking_a_left_retranscription_asks_nothing_and_keeps_the_record() {
    let dir = TempDir::new("in-person-ask-left-run");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let (release, hold) = mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let (started_tx, started) = mpsc::channel::<()>();
    let started_tx = Mutex::new(started_tx);
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut w = storing_work(&log, false);
    w.retranscribe = Box::new(move || -> RunWork {
        let started_tx = started_tx.lock().unwrap().clone();
        let hold = std::mem::replace(&mut *hold.lock().unwrap(), mpsc::channel().1);
        Box::new(move |_, _, _, _| {
            started_tx.send(()).unwrap();
            let _ = hold.recv();
            run_done(HostPost::NothingToProcess)
        })
    });
    // An order with a computer step, so an ask would write a run record (none must appear).
    let desk = earshot_core::identity::DeviceId::from_bytes([7; 16]);
    crate::summary_order::set_summary_order(
        &mut svc.store(),
        &crate::summary_order::SummaryOrder::new(vec![crate::summary_order::OrderStep::Computer(
            desk,
        )])
        .unwrap(),
        None,
    )
    .unwrap();
    assert!(
        crate::offload::computer_steps(
            &crate::summary_order::summary_order(&svc.store()).unwrap().0
        )
        .is_some(),
        "the stored order has a computer step"
    );
    // The production step (its StepLeft arm keeps the record), its case logged.
    let writers =
        crate::offload::ComputersOnly::new(Arc::new(crate::sync::MemoryVault::default()), None);
    let production = super::asking::production_ask(writers);
    let cases = Arc::clone(&log);
    let w = super::asking::asking_with(
        w,
        Box::new(move |svc, meeting, cancel, case| {
            cases.lock().unwrap().push(format!("case {case:?}"));
            production(svc, meeting, cancel, case)
        }),
    );
    let awake = HandClock::default();
    let watch = CleanupClocks {
        awake: awake.awake(),
        ..clocks()
    };
    let queue = MeetingQueue::new();
    let ticket = queue.enter();
    let (svc1, plan1, out1) = (svc.clone(), plan.clone(), outcome.clone());
    let driver = in_background(move || {
        cleanup(
            &svc1,
            &out1,
            &plan1,
            w,
            &CleanupContext {
                readings: &*Fixed::cool(),
                clocks: &watch,
                ticket: &ticket,
                stop: &CancelToken::new(),
            },
        )
    });
    started.recv_timeout(WAIT).expect("the run starts");
    awake.read_twice_more();
    awake.advance(AfterBounds::default().load);
    let report = driver.recv_timeout(WAIT).expect("the cleanup ends");
    assert_eq!(report.retranscription_missing, Some(NoOutcome::Left));
    assert_eq!(*log.lock().unwrap(), ["speakers", "case StepLeft"]);
    assert!(report.asked.is_none());
    assert!(matches!(
        crate::summary_order::run::run_view(&svc.store(), outcome.meeting).unwrap(),
        crate::summary_order::run::RunView::None
    ));
    assert!(crate::offload::ask_is_pending(&svc, outcome.meeting).unwrap());
    release.send(()).unwrap();
}

/// The cleanup's ask meeting another asker that holds the meeting (start-up recovery deciding
/// now) does nothing and keeps the pending record for that asker to settle. The other asker's
/// lease is taken as the final pass ends and held past the cleanup.
#[test]
fn in_person_asking_a_busy_meeting_keeps_the_pending_record() {
    use crate::summary_order::{OrderStep, SummaryOrder, set_summary_order};
    let dir = TempDir::new("in-person-ask-busy");
    let (svc, _) = services(&dir);
    let desk = earshot_core::identity::DeviceId::from_bytes([7; 16]);
    set_summary_order(
        &mut svc.store(),
        &SummaryOrder::new(vec![OrderStep::Computer(desk)]).unwrap(),
        None,
    )
    .unwrap();
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let held: Arc<Mutex<Option<crate::MeetingLease>>> = Arc::default();
    let holder = Arc::clone(&held);
    let mut work = storing_work(&log, false);
    let pass = work.speakers;
    work.speakers = Box::new(move |svc, outcome, cancel, progress| {
        let host = pass(svc, outcome, cancel, progress);
        *holder.lock().unwrap() = Some(
            svc.lease_meeting_alone(outcome.meeting, crate::MeetingJob::Processing)
                .unwrap(),
        );
        host
    });
    let writers =
        crate::offload::ComputersOnly::new(Arc::new(crate::sync::MemoryVault::default()), None);
    let work = super::asking::asking(work, writers);
    let report = cleanup_now(&svc, &outcome, &plan, work, &*Fixed::cool(), &clocks());
    assert!(
        held.lock().unwrap().is_some(),
        "the other asker holds the meeting"
    );
    let asked = report.asked.expect("the step answered");
    assert!(
        matches!(
            asked.summary,
            crate::summary_step::SummaryResult::Failed {
                error: RuntimeError::MeetingBusy(_),
                ..
            }
        ),
        "{:?}",
        asked.summary
    );
    assert!(
        crate::offload::ask_is_pending(&svc, outcome.meeting).unwrap(),
        "kept for the other asker"
    );
}
