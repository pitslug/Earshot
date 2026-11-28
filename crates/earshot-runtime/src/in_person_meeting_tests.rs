//! Tests of the in-person meeting driver (T10.4j). Every name contains `in_person`. Recordings
//! are replays; the cleanup's work and readings are fakes.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use earshot_core::asr::{BackendKind, CancelToken};
use earshot_core::audio::{MonoBuffer, PIPELINE_RATE};
use earshot_core::capture::{DeviceTime, ReplayBuilder, ReplaySource, TrackId};
use earshot_core::model::ClockDomain;
use earshot_proc::HandClock;

use super::*;
use crate::in_person::DropReason;
use crate::live::RuntimeWarning;
use crate::model_check::{LADDERS, Scope};
use crate::testutil::{TempDir, services};

/// The CPU's English ladder, best first.
fn cpu_english() -> Vec<&'static str> {
    LADDERS
        .iter()
        .find(|l| l.backend == BackendKind::Cpu && l.scope == Scope::English)
        .expect("the CPU has an English ladder")
        .models
        .to_vec()
}

fn plan_on(thermal: ThermalState, power: PowerSupply) -> InPersonPlan {
    let ladder = cpu_english();
    plan_in_person(
        ModelChoice {
            model: ladder[0].to_owned(),
            backend: None,
        },
        ModelSource::Requested,
        &ladder,
        vec![Accelerator::Cpu],
        (thermal, power),
        8,
    )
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

/// Readings a test sets.
struct Fixed {
    thermal: Mutex<ThermalState>,
    power: PowerSupply,
}

impl Fixed {
    fn cool() -> Arc<Self> {
        Arc::new(Self {
            thermal: Mutex::new(ThermalState::Cool),
            power: PowerSupply::Mains,
        })
    }

    fn set(&self, t: ThermalState) {
        *self.thermal.lock().unwrap() = t;
    }
}

impl Readings for Fixed {
    fn thermal(&self) -> ThermalState {
        *self.thermal.lock().unwrap()
    }

    fn power(&self) -> PowerSupply {
        self.power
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
fn in_person_start_hands_the_plans_model_and_threads_to_the_factory_and_records_the_room() {
    let dir = TempDir::new("in-person-start");
    let (svc, _) = services(&dir);
    for (thermal, power, model, threads) in [
        (ThermalState::Cool, PowerSupply::Mains, 0, 4),
        (ThermalState::Hot, PowerSupply::Mains, 1, 2),
        (ThermalState::Cool, PowerSupply::Battery, 0, 2),
    ] {
        let plan = plan_on(thermal, power);
        let seen = Mutex::new(None);
        let factory = |p: &InPersonPlan| {
            *seen.lock().unwrap() = Some((p.live.model.clone(), p.live.threads.get()));
            None
        };
        let session = start_in_person(room(2.0), &svc, &plan, replay_config(), &factory).unwrap();
        let mut ended = 0;
        let outcome = run_session(session, &|| false, &mut |e| {
            ended += usize::from(matches!(e, RuntimeEvent::Ended(_)));
        })
        .unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            Some((cpu_english()[model].to_owned(), threads)),
            "{thermal:?} {power:?}"
        );
        assert_eq!(ended, 1, "the loop ran to Ended");
        let tracks: Vec<TrackId> = outcome.tracks.iter().map(|(t, _)| *t).collect();
        assert_eq!(tracks, [TrackId::Mic], "the room: the microphone only");
    }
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

/// How long a test waits for something it expects (a bound for a failing test only).
const WAIT: Duration = Duration::from_secs(60);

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

/// A finished step's outcome.
fn done(post: HostPost) -> HostOutcome {
    HostOutcome {
        post: Ok(post),
        ..HostOutcome::not_started(RuntimeError::Internal("unused"))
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
    run: impl Fn(usize, &CancelToken) -> HostOutcome + Send + Sync + 'static,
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
        retranscribe: Box::new(move || -> AfterWork {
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
    }
}

fn clocks() -> CleanupClocks {
    CleanupClocks {
        poll: Duration::from_millis(5),
        ..CleanupClocks::default()
    }
}

/// Polls `cancel` until it is cancelled (a run that answers its cancel).
fn until_cancelled(cancel: &CancelToken) -> HostOutcome {
    while !cancel.is_cancelled() {
        std::thread::sleep(Duration::from_millis(1));
    }
    done(cancelled())
}

#[test]
fn in_person_cleanup_runs_speakers_and_skips_the_retranscription_for_the_same_model() {
    let dir = TempDir::new("in-person-same-model");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Cool, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let report = cleanup(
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
}

#[test]
fn in_person_cleanup_runs_speakers_first_then_the_retranscription_after_a_step_down() {
    let dir = TempDir::new("in-person-step-down");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    // Cool again by the end of the meeting: capacity to spare.
    let report = cleanup(
        &svc,
        &outcome,
        &plan,
        work(&log, |_, _| done(HostPost::NothingToProcess)),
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
}

#[test]
fn in_person_cleanup_cancels_a_run_when_capacity_is_lost_and_runs_again_when_it_returns() {
    let dir = TempDir::new("in-person-capacity");
    let (svc, _) = services(&dir);
    let plan = plan_on(ThermalState::Hot, PowerSupply::Mains);
    let outcome = recorded_in_room(&svc, &plan);
    let readings = Fixed::cool();
    let log = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started) = mpsc::channel::<usize>();
    let started_tx = Mutex::new(started_tx);
    let w = work(&log, move |k, cancel| {
        started_tx.lock().unwrap().send(k).unwrap();
        if k == 0 {
            until_cancelled(cancel)
        } else {
            done(HostPost::NothingToProcess)
        }
    });
    let (svc2, r2) = (svc.clone(), Arc::clone(&readings));
    let driver = in_background(move || cleanup(&svc2, &outcome, &plan, w, &*r2, &clocks()));
    assert_eq!(started.recv_timeout(WAIT).expect("the run starts"), 0);
    // Hot: the run is cancelled and waited for, and no other starts while hot.
    readings.set(ThermalState::Hot);
    std::thread::sleep(Duration::from_millis(100));
    assert!(started.try_recv().is_err(), "no run while hot");
    readings.set(ThermalState::Cool);
    assert_eq!(
        started.recv_timeout(WAIT).expect("the run starts"),
        1,
        "a new run once cool again"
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
    let driver = in_background(move || cleanup(&svc, &outcome, &plan, w, &*Fixed::cool(), &clocks));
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
    let report = cleanup(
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

#[test]
fn in_person_cleanup_never_blocks_the_next_meeting() {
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
        retranscribe: Box::new(|| -> AfterWork { Box::new(|_, _, _, _| unreachable!()) }),
    };
    let awake = HandClock::default();
    let watch = CleanupClocks {
        awake: awake.awake(),
        ..clocks()
    };
    let (svc1, plan1) = (svc.clone(), plan.clone());
    let driver =
        in_background(move || cleanup(&svc1, &first, &plan1, hung, &*Fixed::cool(), &watch));
    awake.read_twice_more();
    awake.advance(AfterBounds::default().load);
    let report = driver.recv_timeout(WAIT).expect("the cleanup ends");
    assert_eq!(report.outcome, Some(CleanupOutcome::SpeakersFailed));
    assert!(report.speakers.is_none(), "left, not answered");

    // The next meeting, with the first's final pass still hanging.
    let next = recorded_in_room(&svc, &plan);
    let log = Arc::new(Mutex::new(Vec::new()));
    let report = cleanup(
        &svc,
        &next,
        &plan,
        work(&log, |_, _| panic!("no re-transcription")),
        &*Fixed::cool(),
        &clocks(),
    );
    assert_eq!(
        report.outcome,
        Some(CleanupOutcome::Complete {
            retranscribed: false
        })
    );
    release.send(()).unwrap();
}

#[test]
fn in_person_android_onnx_library_is_registered_once() {
    let onnx = crate::backends::AndroidOnnx::new();
    assert!(
        matches!(onnx.library(), Err(RuntimeError::Unavailable(_))),
        "no load before a registration"
    );
    let first = std::path::Path::new("first-lib-dir");
    assert!(onnx.register(first));
    assert!(!onnx.register(std::path::Path::new("second-lib-dir")));
    assert_eq!(
        onnx.library().unwrap(),
        earshot_onnx::android_library(first)
    );
}
