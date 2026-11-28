//! Tests of the in-person policy (T10.4b). Every name contains `in_person`. The scheduler is
//! read on an `earshot_proc::HandClock`, never on real time.

use std::time::Duration;

use earshot_core::asr::BackendKind;
use earshot_proc::HandClock;

use super::*;
use crate::model_check::{LADDERS, Scope};

/// The CPU's English ladder (`model_check::LADDERS`), best first.
fn cpu_english() -> Vec<&'static str> {
    LADDERS
        .iter()
        .find(|l| l.backend == BackendKind::Cpu && l.scope == Scope::English)
        .expect("the CPU has an English ladder")
        .models
        .to_vec()
}

fn inputs<'a>(ladder: &'a [&'a str], chosen: &'a str) -> InPersonInputs<'a> {
    InPersonInputs {
        thermal: ThermalState::Cool,
        power: PowerSupply::Mains,
        backlog: Duration::ZERO,
        backend: BackendKind::Cpu,
        cores: 8,
        ladder,
        chosen,
    }
}

#[test]
fn in_person_rule_cool_on_mains_keeps_the_chosen_model_and_the_one_track_budget() {
    let ladder = cpu_english();
    let choice = choose_in_person(&inputs(&ladder, ladder[0]));
    assert_eq!(choice.model, ladder[0]);
    assert_eq!(choice.steps_down, 0);
    assert!(choice.reasons.is_empty());
    // T6.10b for one track on 8 cores: half the cores, at most 4.
    assert_eq!(choice.threads.get(), 4);
    assert_eq!(
        choice.threads,
        live_whisper_threads(BackendKind::Cpu, 8, 1),
        "the T6.10b rule itself"
    );
}

#[test]
fn in_person_rule_warm_and_unknown_change_nothing() {
    let ladder = cpu_english();
    let cool = choose_in_person(&inputs(&ladder, ladder[0]));
    for thermal in [ThermalState::Warm, ThermalState::Unknown] {
        for power in [
            PowerSupply::Mains,
            PowerSupply::NoBattery,
            PowerSupply::Unknown,
        ] {
            let choice = choose_in_person(&InPersonInputs {
                thermal,
                power,
                ..inputs(&ladder, ladder[0])
            });
            assert_eq!(choice, cool, "{thermal:?} {power:?}");
        }
    }
}

#[test]
fn in_person_rule_hot_steps_one_rung_down_on_the_two_track_budget() {
    let ladder = cpu_english();
    let choice = choose_in_person(&InPersonInputs {
        thermal: ThermalState::Hot,
        ..inputs(&ladder, ladder[0])
    });
    assert_eq!(choice.model, ladder[1]);
    assert_eq!(choice.steps_down, 1);
    assert_eq!(choice.reasons, [InPersonReason::Hot]);
    // The two-track budget (what a call gives each track): on 8 cores fewer than one track's
    // 4, a quarter of the cores.
    assert_eq!(choice.threads.get(), 2);
}

#[test]
fn in_person_rule_two_track_budget_is_fewer_threads_only_below_the_cap() {
    // The T6.10b cap (4 per track) makes the one- and two-track budgets equal from 16 cores.
    let ladder = cpu_english();
    for (cores, cool, hot) in [(4, 2, 1), (8, 4, 2), (12, 4, 3), (16, 4, 4), (32, 4, 4)] {
        let calm = choose_in_person(&InPersonInputs {
            cores,
            ..inputs(&ladder, ladder[0])
        });
        for heat in [
            InPersonInputs {
                thermal: ThermalState::Hot,
                cores,
                ..inputs(&ladder, ladder[0])
            },
            InPersonInputs {
                power: PowerSupply::Battery,
                cores,
                ..inputs(&ladder, ladder[0])
            },
        ] {
            let cut = choose_in_person(&heat);
            assert_eq!(
                (calm.threads.get(), cut.threads.get()),
                (cool, hot),
                "{cores}"
            );
            if cores < 16 {
                assert!(cut.threads < calm.threads, "{cores}: strictly fewer");
            } else {
                assert_eq!(cut.threads, calm.threads, "{cores}: the cap binds both");
            }
        }
    }
}

#[test]
fn in_person_rule_falls_back_a_rung_from_the_caught_up_backlog_on() {
    let ladder = cpu_english();
    let just_under = choose_in_person(&InPersonInputs {
        backlog: CAUGHT_UP_BACKLOG - Duration::from_millis(1),
        ..inputs(&ladder, ladder[0])
    });
    assert_eq!(just_under.model, ladder[0]);
    assert!(just_under.reasons.is_empty());
    let behind = choose_in_person(&InPersonInputs {
        backlog: CAUGHT_UP_BACKLOG,
        ..inputs(&ladder, ladder[0])
    });
    assert_eq!(behind.model, ladder[1]);
    assert_eq!(behind.reasons, [InPersonReason::FallingBehind]);
    // Falling behind alone does not cut threads: fewer would only fall further behind.
    assert_eq!(behind.threads.get(), 4);
    assert_eq!(CAUGHT_UP_BACKLOG, Duration::from_secs(5));
}

#[test]
fn in_person_rule_hot_and_behind_step_two_rungs() {
    let ladder = cpu_english();
    let choice = choose_in_person(&InPersonInputs {
        thermal: ThermalState::Hot,
        backlog: Duration::from_secs(60),
        ..inputs(&ladder, ladder[0])
    });
    assert_eq!(choice.model, ladder[2]);
    assert_eq!(choice.steps_down, 2);
    assert_eq!(
        choice.reasons,
        [InPersonReason::Hot, InPersonReason::FallingBehind]
    );
}

#[test]
fn in_person_rule_never_goes_below_the_last_rung() {
    let ladder = cpu_english();
    let last = ladder[ladder.len() - 1];
    let choice = choose_in_person(&InPersonInputs {
        thermal: ThermalState::Hot,
        backlog: Duration::from_secs(60),
        ..inputs(&ladder, ladder[1])
    });
    assert_eq!(choice.model, last);
    assert_eq!(choice.steps_down, 1);
    assert_eq!(
        choice.reasons,
        [
            InPersonReason::Hot,
            InPersonReason::FallingBehind,
            InPersonReason::NoLowerRung
        ]
    );
}

#[test]
fn in_person_rule_keeps_a_model_that_is_not_on_the_ladder() {
    let ladder = cpu_english();
    let calm = choose_in_person(&inputs(&ladder, "tiny.en"));
    assert_eq!(calm.model, "tiny.en");
    assert!(calm.reasons.is_empty());
    let hot = choose_in_person(&InPersonInputs {
        thermal: ThermalState::Hot,
        ..inputs(&ladder, "tiny.en")
    });
    assert_eq!(hot.model, "tiny.en");
    assert_eq!(hot.steps_down, 0);
    assert_eq!(
        hot.reasons,
        [InPersonReason::Hot, InPersonReason::NoLowerRung]
    );
}

#[test]
fn in_person_rule_on_battery_keeps_the_model_on_the_two_track_budget() {
    let ladder = cpu_english();
    let choice = choose_in_person(&InPersonInputs {
        power: PowerSupply::Battery,
        ..inputs(&ladder, ladder[0])
    });
    assert_eq!(choice.model, ladder[0]);
    assert_eq!(choice.reasons, [InPersonReason::OnBattery]);
    assert_eq!(choice.threads.get(), 2);
}

#[test]
fn in_person_rule_on_a_gpu_keeps_the_gpu_thread_count() {
    let ladder = ["parakeet-tdt-0.6b-v2", "parakeet-tdt-110m", "base.en"];
    for thermal in [ThermalState::Cool, ThermalState::Hot] {
        let choice = choose_in_person(&InPersonInputs {
            thermal,
            backend: BackendKind::Cuda,
            cores: 32,
            ..inputs(&ladder, ladder[0])
        });
        assert_eq!(choice.threads.get(), 2, "{thermal:?}");
    }
}

#[test]
fn in_person_rule_never_chooses_above_the_chosen_model_or_its_budget() {
    let ladder = cpu_english();
    let thermals = [
        ThermalState::Cool,
        ThermalState::Warm,
        ThermalState::Hot,
        ThermalState::Unknown,
    ];
    let powers = [
        PowerSupply::NoBattery,
        PowerSupply::Mains,
        PowerSupply::Battery,
        PowerSupply::Unknown,
    ];
    let backlogs = [0, 4_999, 5_000, 600_000].map(Duration::from_millis);
    for cores in [1, 2, 4, 8, 12, 32] {
        for (at, chosen) in ladder.iter().enumerate() {
            for thermal in thermals {
                for power in powers {
                    for backlog in backlogs {
                        let i = InPersonInputs {
                            thermal,
                            power,
                            backlog,
                            cores,
                            ..inputs(&ladder, chosen)
                        };
                        let c = choose_in_person(&i);
                        let to = ladder.iter().position(|m| *m == c.model).unwrap();
                        assert!(to >= at, "{i:?} -> {c:?}");
                        assert_eq!(to - at, c.steps_down, "{i:?}");
                        assert!(
                            c.threads <= live_whisper_threads(BackendKind::Cpu, cores, 1),
                            "{i:?} -> {c:?}"
                        );
                        // Hot is never on the full budget nor on the chosen rung when a
                        // lower one exists.
                        if thermal.is_hot() {
                            assert_eq!(c.threads, live_whisper_threads(BackendKind::Cpu, cores, 2));
                            assert!(to > at || at == ladder.len() - 1, "{i:?}");
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------- the cleanup

fn cool() -> Capacity {
    Capacity {
        thermal: ThermalState::Cool,
        power: PowerSupply::Mains,
        live_backlog: Duration::ZERO,
    }
}

fn hot() -> Capacity {
    Capacity {
        thermal: ThermalState::Hot,
        ..cool()
    }
}

/// A scheduler on `clock`'s time with time asleep (the production clock's kind).
fn scheduler(clock: &HandClock, retranscribe: bool) -> CleanupScheduler {
    CleanupScheduler::new(DeadlineClock::from_clock(clock.wall()), retranscribe)
}

/// Runs the final pass to the end on `s` and checks it came first.
fn speakers_done(s: &mut CleanupScheduler, capacity: &Capacity) {
    assert!(matches!(s.next(capacity), CleanupAction::RunSpeakers));
    assert!(matches!(s.next(&cool()), CleanupAction::Wait));
    s.finished(CleanupStep::Speakers, RunReport::Completed);
}

fn started(action: CleanupAction) -> (RunId, CancelToken) {
    match action {
        CleanupAction::RunRetranscription { run, cancel } => (run, cancel),
        other => panic!("expected a re-transcription, got {other:?}"),
    }
}

fn is_wait(action: &CleanupAction) -> bool {
    matches!(action, CleanupAction::Wait)
}

fn is_done(action: &CleanupAction, outcome: CleanupOutcome) -> bool {
    matches!(action, CleanupAction::Done(o) if *o == outcome)
}

const DEADLINE_DROP: CleanupOutcome = CleanupOutcome::LiveWordsStand(DropReason::Deadline);
const RETRANSCRIBED: CleanupOutcome = CleanupOutcome::Complete {
    retranscribed: true,
};

#[test]
fn in_person_cleanup_deadline_is_thirty_minutes() {
    assert_eq!(CLEANUP_DEADLINE, Duration::from_secs(30 * 60));
}

#[test]
fn in_person_cleanup_runs_speakers_first_even_when_hot() {
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    // Hot: the final pass still starts at once, and nothing else runs beside it.
    speakers_done(&mut s, &hot());
    // Still hot: no re-transcription.
    assert!(is_wait(&s.next(&hot())));
    // Cool again: the re-transcription starts.
    let (run, token) = started(s.next(&cool()));
    assert!(is_wait(&s.next(&cool())));
    s.finished(CleanupStep::Retranscription(run), RunReport::Completed);
    assert!(is_done(&s.next(&hot()), RETRANSCRIBED));
    assert_eq!(
        token.polls(),
        0,
        "the scheduler never polls the run's token"
    );
}

#[test]
fn in_person_cleanup_retranscribes_only_with_spare_capacity() {
    let busy = [
        Capacity {
            thermal: ThermalState::Warm,
            ..cool()
        },
        Capacity {
            power: PowerSupply::Battery,
            ..cool()
        },
        Capacity {
            live_backlog: CAUGHT_UP_BACKLOG,
            ..cool()
        },
        hot(),
    ];
    for capacity in busy {
        assert!(!capacity.spare(), "{capacity:?}");
        let clock = HandClock::default();
        let mut s = scheduler(&clock, true);
        speakers_done(&mut s, &capacity);
        for _ in 0..3 {
            clock.advance(Duration::from_secs(60));
            assert!(is_wait(&s.next(&capacity)), "{capacity:?}");
        }
    }
    // Spare: cool or unknown, on mains or no battery or unknown, nothing behind.
    for thermal in [ThermalState::Cool, ThermalState::Unknown] {
        for power in [
            PowerSupply::Mains,
            PowerSupply::NoBattery,
            PowerSupply::Unknown,
        ] {
            let capacity = Capacity {
                thermal,
                power,
                live_backlog: CAUGHT_UP_BACKLOG - Duration::from_millis(1),
            };
            assert!(capacity.spare(), "{capacity:?}");
            let mut s = scheduler(&HandClock::default(), true);
            speakers_done(&mut s, &capacity);
            started(s.next(&capacity));
        }
    }
}

#[test]
fn in_person_cleanup_cancels_a_run_when_capacity_stops_being_spare() {
    // Each way capacity can stop being spare mid-run: the run is cancelled and waited for,
    // and a new one starts (with a new identity) once capacity returns and the old one reported.
    let busy = [
        hot(),
        Capacity {
            thermal: ThermalState::Warm,
            ..cool()
        },
        Capacity {
            power: PowerSupply::Battery,
            ..cool()
        },
        Capacity {
            live_backlog: CAUGHT_UP_BACKLOG,
            ..cool()
        },
    ];
    for capacity in busy {
        let clock = HandClock::default();
        let mut s = scheduler(&clock, true);
        speakers_done(&mut s, &cool());
        let (first, token) = started(s.next(&cool()));
        clock.advance(Duration::from_secs(120));
        assert!(is_wait(&s.next(&capacity)), "{capacity:?}");
        assert_eq!(token.polls(), 0);
        assert!(token.is_cancelled(), "{capacity:?} cancels the run");
        // Capacity is back, but the cancelled run has not reported: nothing new starts.
        for _ in 0..3 {
            assert!(is_wait(&s.next(&cool())), "{capacity:?}");
        }
        s.finished(CleanupStep::Retranscription(first), RunReport::Cancelled);
        let (second, fresh) = started(s.next(&cool()));
        assert_ne!(first, second, "{capacity:?}");
        assert_eq!(fresh.polls(), 0);
        assert!(!fresh.is_cancelled(), "a fresh token for the new run");
        s.finished(CleanupStep::Retranscription(second), RunReport::Completed);
        assert!(is_done(&s.next(&cool()), RETRANSCRIBED), "{capacity:?}");
    }
}

#[test]
fn in_person_cleanup_a_cancelled_runs_late_failure_is_not_the_next_runs() {
    // The cancelled run reports only after capacity has long been back: no second run was
    // handed out meanwhile, and its failure (it stopped on its cancel) starts a new one.
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &cool());
    let (first, _token) = started(s.next(&cool()));
    assert!(is_wait(&s.next(&hot())));
    for _ in 0..5 {
        clock.advance(Duration::from_secs(30));
        assert!(is_wait(&s.next(&cool())), "no run while one is stopping");
    }
    s.finished(CleanupStep::Retranscription(first), RunReport::Cancelled);
    let (second, _) = started(s.next(&cool()));
    // The second run's own result decides: its failure is a failure, not ignored.
    s.finished(CleanupStep::Retranscription(second), RunReport::Failed);
    assert!(is_done(
        &s.next(&cool()),
        CleanupOutcome::LiveWordsStand(DropReason::Failed)
    ));
}

#[test]
fn in_person_cleanup_a_cancelled_run_that_still_completed_counts() {
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &cool());
    let (run, _token) = started(s.next(&cool()));
    assert!(is_wait(&s.next(&hot())));
    // It finished its write before it saw the cancel.
    s.finished(CleanupStep::Retranscription(run), RunReport::Completed);
    assert!(is_done(&s.next(&hot()), RETRANSCRIBED));
}

#[test]
fn in_person_cleanup_ignores_a_report_of_another_run() {
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &cool());
    let (first, _) = started(s.next(&cool()));
    assert!(is_wait(&s.next(&hot())));
    s.finished(CleanupStep::Retranscription(first), RunReport::Cancelled);
    let (second, second_token) = started(s.next(&cool()));
    // A stale report of the first run, success or failure, changes nothing for the second.
    s.finished(CleanupStep::Retranscription(first), RunReport::Completed);
    s.finished(CleanupStep::Retranscription(first), RunReport::Failed);
    assert!(is_wait(&s.next(&cool())));
    assert_eq!(second_token.polls(), 0);
    assert!(!second_token.is_cancelled());
    // Nor does a stale report while the second is stopping.
    assert!(is_wait(&s.next(&hot())));
    s.finished(CleanupStep::Retranscription(first), RunReport::Completed);
    assert!(
        is_wait(&s.next(&cool())),
        "still waiting for the second's own report"
    );
    s.finished(CleanupStep::Retranscription(second), RunReport::Completed);
    assert!(is_done(&s.next(&cool()), RETRANSCRIBED));
    // And nothing after the end.
    s.finished(CleanupStep::Retranscription(first), RunReport::Failed);
    assert!(is_done(&s.next(&cool()), RETRANSCRIBED));
}

#[test]
fn in_person_cleanup_drops_the_retranscription_at_the_deadline() {
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &hot());
    clock.advance(CLEANUP_DEADLINE - Duration::from_millis(1));
    assert!(is_wait(&s.next(&hot())));
    assert!(!s.past_deadline());
    clock.advance(Duration::from_millis(1));
    assert!(s.past_deadline());
    // Past it nothing starts, even with capacity: the live words stand.
    assert!(is_done(&s.next(&cool()), DEADLINE_DROP));
    assert!(is_done(&s.next(&cool()), DEADLINE_DROP));
}

#[test]
fn in_person_cleanup_a_run_stopped_by_the_deadline_leaves_the_live_words() {
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &cool());
    clock.advance(Duration::from_secs(20 * 60));
    let (run, token) = started(s.next(&cool()));
    clock.advance(Duration::from_secs(10 * 60));
    // Cancelled, and waited for: the outcome is the run's own report.
    assert!(is_wait(&s.next(&cool())));
    assert!(token.is_cancelled());
    assert!(is_wait(&s.next(&cool())));
    s.finished(CleanupStep::Retranscription(run), RunReport::Cancelled);
    assert!(is_done(&s.next(&cool()), DEADLINE_DROP));
}

#[test]
fn in_person_cleanup_a_run_that_completes_at_the_deadline_counts() {
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &cool());
    clock.advance(Duration::from_secs(25 * 60));
    let (run, token) = started(s.next(&cool()));
    clock.advance(Duration::from_secs(5 * 60));
    assert!(is_wait(&s.next(&cool())));
    assert!(token.is_cancelled());
    // It had written before it saw the cancel: retranscribed.
    s.finished(CleanupStep::Retranscription(run), RunReport::Completed);
    assert!(is_done(&s.next(&cool()), RETRANSCRIBED));
}

#[test]
fn in_person_cleanup_a_run_stopped_for_heat_reporting_after_the_deadline_is_dropped() {
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &cool());
    let (run, _) = started(s.next(&cool()));
    assert!(is_wait(&s.next(&hot())));
    clock.advance(CLEANUP_DEADLINE);
    assert!(is_wait(&s.next(&cool())), "still waiting for its report");
    s.finished(CleanupStep::Retranscription(run), RunReport::Cancelled);
    assert!(is_done(&s.next(&cool()), DEADLINE_DROP));
}

#[test]
fn in_person_cleanup_deadline_counts_time_asleep() {
    // The deadline is the user's time: a device that slept past it has nothing left to
    // re-transcribe, however little time it was awake.
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &hot());
    clock.advance(Duration::from_secs(60));
    clock.sleep(CLEANUP_DEADLINE);
    assert!(is_done(&s.next(&cool()), DEADLINE_DROP));

    // Negative control: on a clock of time awake (a stall rule's clock) the same night
    // would leave the re-transcription to start long after the deadline.
    let clock = HandClock::default();
    let mut awake = CleanupScheduler::new(DeadlineClock::from_clock(clock.awake()), true);
    speakers_done(&mut awake, &hot());
    clock.advance(Duration::from_secs(60));
    clock.sleep(CLEANUP_DEADLINE);
    assert!(matches!(
        awake.next(&cool()),
        CleanupAction::RunRetranscription { .. }
    ));
}

#[test]
fn in_person_cleanup_system_deadline_clock_never_goes_back() {
    let clock = DeadlineClock::system();
    let mut last = clock.0.now();
    for _ in 0..1000 {
        let now = clock.0.now();
        assert!(now >= last, "{now:?} < {last:?}");
        last = now;
    }
}

#[test]
fn in_person_cleanup_speakers_run_whatever_the_deadline() {
    // A final pass that takes past the deadline still stores the meeting; only the
    // re-transcription is dropped.
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    assert!(matches!(s.next(&hot()), CleanupAction::RunSpeakers));
    clock.advance(CLEANUP_DEADLINE + Duration::from_secs(60));
    assert!(is_wait(&s.next(&cool())));
    s.finished(CleanupStep::Speakers, RunReport::Completed);
    assert!(is_done(&s.next(&cool()), DEADLINE_DROP));
}

#[test]
fn in_person_cleanup_a_failed_or_left_final_pass_ends_it() {
    // The after-meeting watch leaving the pass is reported as a failure: nothing more runs,
    // even with capacity and time left, and a later report changes nothing.
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    assert!(matches!(s.next(&cool()), CleanupAction::RunSpeakers));
    s.finished(CleanupStep::Speakers, RunReport::Failed);
    s.finished(CleanupStep::Speakers, RunReport::Completed);
    for _ in 0..2 {
        assert!(is_done(&s.next(&cool()), CleanupOutcome::SpeakersFailed));
    }
}

#[test]
fn in_person_cleanup_a_failed_retranscription_is_not_retried() {
    let mut s = scheduler(&HandClock::default(), true);
    speakers_done(&mut s, &cool());
    let (run, _) = started(s.next(&cool()));
    s.finished(CleanupStep::Retranscription(run), RunReport::Failed);
    for _ in 0..2 {
        assert!(is_done(
            &s.next(&cool()),
            CleanupOutcome::LiveWordsStand(DropReason::Failed)
        ));
    }
}

#[test]
fn in_person_cleanup_without_a_retranscription_ends_after_the_speakers() {
    let mut s = scheduler(&HandClock::default(), false);
    speakers_done(&mut s, &cool());
    assert!(is_done(
        &s.next(&cool()),
        CleanupOutcome::Complete {
            retranscribed: false
        }
    ));
}

#[test]
fn in_person_cleanup_deadline_clock_combines_wall_and_monotonic_time() {
    let s = Duration::from_secs;
    // Awake: wall and monotonic time agree.
    assert_eq!(combine(s(10), s(10), s(9)), s(10));
    // A 10-minute sleep: the wall clock counts it, the monotonic clock does not.
    assert_eq!(combine(s(610), s(10), s(10)), s(610));
    // The wall clock stepped forward an hour: the reading jumps (the deadline ends early).
    assert_eq!(combine(s(3_610), s(10), s(10)), s(3_610));
    // Stepped back past the origin: wall time since it reads zero, the reading holds.
    assert_eq!(combine(Duration::ZERO, s(20), s(600)), s(600));
    // Stepped back 300 s at 600 s, then a 100 s sleep: wall reads 400, so the sleep is not
    // counted (the documented gap) ...
    assert_eq!(combine(s(400), s(30), s(600)), s(600));
    // ... until the wall clock has made up the step.
    assert_eq!(combine(s(700), s(40), s(600)), s(700));
    // Never below any input.
    for wall in [0, 5, 600, 3_600] {
        for mono in [0, 5, 600, 3_600] {
            for last in [0, 5, 600, 3_600] {
                let got = combine(s(wall), s(mono), s(last));
                assert!(got >= s(wall) && got >= s(mono) && got >= s(last));
                assert_eq!(got, s(wall.max(mono).max(last)));
            }
        }
    }
}

#[test]
fn in_person_cleanup_a_failure_while_stopping_is_not_retried() {
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &cool());
    let (run, _) = started(s.next(&cool()));
    assert!(is_wait(&s.next(&hot())));
    // It failed for a reason of its own before it saw the cancel: no new run.
    s.finished(CleanupStep::Retranscription(run), RunReport::Failed);
    for _ in 0..2 {
        assert!(is_done(
            &s.next(&cool()),
            CleanupOutcome::LiveWordsStand(DropReason::Failed)
        ));
    }

    // Negative control: the same run stopping on its cancel lets another start.
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &cool());
    let (run, _) = started(s.next(&cool()));
    assert!(is_wait(&s.next(&hot())));
    s.finished(CleanupStep::Retranscription(run), RunReport::Cancelled);
    let (again, _) = started(s.next(&cool()));
    assert_ne!(again, run);
}

#[test]
fn in_person_cleanup_a_cancel_the_scheduler_did_not_make_counts_as_failed() {
    // A running run that reports a cancel (the app closed it) is not retried either.
    let mut s = scheduler(&HandClock::default(), true);
    speakers_done(&mut s, &cool());
    let (run, _) = started(s.next(&cool()));
    s.finished(CleanupStep::Retranscription(run), RunReport::Cancelled);
    assert!(is_done(
        &s.next(&cool()),
        CleanupOutcome::LiveWordsStand(DropReason::Failed)
    ));
    // A final pass that reports a cancel ends the cleanup like a failed one.
    let mut s = scheduler(&HandClock::default(), true);
    assert!(matches!(s.next(&cool()), CleanupAction::RunSpeakers));
    s.finished(CleanupStep::Speakers, RunReport::Cancelled);
    assert!(is_done(&s.next(&cool()), CleanupOutcome::SpeakersFailed));
}

/// Shipped code never names the test-only deadline clock constructor (the compiler already
/// keeps it out: it exists only in test builds and the field is private; this pins that no one
/// widens it). Any shipped construction through `DeadlineClock::system()` passes, however it
/// is written or wrapped.
#[test]
fn in_person_cleanup_shipped_code_uses_only_the_system_deadline_clock() {
    use std::path::{Path, PathBuf};
    fn scan(repo: &Path, dir: &Path, found: &mut Vec<PathBuf>, files: &mut usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_dir() {
                // Test-only trees, build output and the generated Android project.
                let skipped = matches!(name, "tests" | "target" | "node_modules")
                    || path == repo.join("apps/android/src-tauri/gen");
                if !skipped {
                    scan(repo, &path, found, files);
                }
            } else if path.extension().is_some_and(|e| e == "rs")
                && !name.ends_with("_tests.rs")
                && name != "in_person.rs"
            {
                *files += 1;
                if names_test_clock(&std::fs::read_to_string(&path).unwrap_or_default()) {
                    found.push(path);
                }
            }
        }
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let (mut found, mut files) = (Vec::new(), 0);
    for top in ["crates", "apps"] {
        let dir = repo.join(top);
        assert!(dir.is_dir(), "{} is not a folder", dir.display());
        scan(&repo, &dir, &mut found, &mut files);
    }
    assert!(
        found.is_empty(),
        "shipped code names the test clock: {found:?}"
    );
    assert!(
        files > 100,
        "the scan read the shipped sources ({files} files)"
    );
    // Controls of the rule: the test constructor however written, and what it lets through.
    let from = concat!("from_", "clock");
    assert!(names_test_clock(&format!("DeadlineClock::{from}(c)")));
    assert!(names_test_clock(&format!(
        "CleanupScheduler::new(\n    DeadlineClock::{from}(\n        c,\n    ),\n    true,\n)"
    )));
    assert!(names_test_clock(&format!(
        "use crate::in_person::DeadlineClock as D; D::{from}(c)"
    )));
    let system = "let clock = DeadlineClock::system();\nCleanupScheduler::new(clock, true)";
    assert!(!names_test_clock(system));
    assert!(!names_test_clock(
        "CleanupScheduler::new(\n    DeadlineClock::system(),\n    true,\n)"
    ));
    // And this file, left out only for its name, is caught by the rule.
    let here = std::fs::read_to_string(repo.join("crates/earshot-runtime/src/in_person_tests.rs"))
        .unwrap();
    assert!(names_test_clock(&here));
}

/// Whether source text names the test-only deadline clock constructor.
fn names_test_clock(text: &str) -> bool {
    text.contains(concat!("::from_", "clock"))
}
