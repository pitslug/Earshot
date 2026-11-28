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
    // The budget a call gives each of its two tracks: a quarter of 8 cores.
    assert_eq!(choice.threads.get(), 2);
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

/// Runs the final pass to the end on `s` and checks it came first.
fn speakers_done(s: &mut CleanupScheduler, capacity: &Capacity) {
    assert!(matches!(s.next(capacity), CleanupAction::RunSpeakers));
    assert!(matches!(s.next(&cool()), CleanupAction::Wait));
    s.finished(CleanupStep::Speakers, true);
}

fn run_token(action: CleanupAction) -> CancelToken {
    match action {
        CleanupAction::RunRetranscription { cancel } => cancel,
        other => panic!("expected a re-transcription, got {other:?}"),
    }
}

#[test]
fn in_person_cleanup_deadline_is_thirty_minutes() {
    assert_eq!(CLEANUP_DEADLINE, Duration::from_secs(30 * 60));
}

#[test]
fn in_person_cleanup_runs_speakers_first_even_when_hot() {
    let clock = HandClock::default();
    let mut s = CleanupScheduler::new(clock.wall(), true);
    // Hot: the final pass still starts at once, and nothing else runs beside it.
    speakers_done(&mut s, &hot());
    // Still hot: no re-transcription.
    assert!(matches!(s.next(&hot()), CleanupAction::Wait));
    // Cool again: the re-transcription starts.
    let token = run_token(s.next(&cool()));
    assert!(matches!(s.next(&cool()), CleanupAction::Wait));
    s.finished(CleanupStep::Retranscription, true);
    assert!(matches!(
        s.next(&hot()),
        CleanupAction::Done(CleanupOutcome::Complete {
            retranscribed: true
        })
    ));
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
        let mut s = CleanupScheduler::new(clock.wall(), true);
        speakers_done(&mut s, &capacity);
        for _ in 0..3 {
            clock.advance(Duration::from_secs(60));
            assert!(
                matches!(s.next(&capacity), CleanupAction::Wait),
                "{capacity:?}"
            );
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
            let mut s = CleanupScheduler::new(HandClock::default().wall(), true);
            speakers_done(&mut s, &capacity);
            run_token(s.next(&capacity));
        }
    }
}

#[test]
fn in_person_cleanup_cancels_a_run_the_device_grows_hot_during_and_starts_again() {
    let clock = HandClock::default();
    let mut s = CleanupScheduler::new(clock.wall(), true);
    speakers_done(&mut s, &cool());
    let first = run_token(s.next(&cool()));
    // Warm is not hot: a running re-transcription goes on.
    assert!(matches!(
        s.next(&Capacity {
            thermal: ThermalState::Warm,
            ..cool()
        }),
        CleanupAction::Wait
    ));
    assert_eq!(first.polls(), 0);
    clock.advance(Duration::from_secs(120));
    assert!(matches!(s.next(&hot()), CleanupAction::Wait));
    assert!(first.is_cancelled(), "hot cancels the run");
    // The cancelled run's late report changes nothing.
    s.finished(CleanupStep::Retranscription, true);
    assert!(matches!(s.next(&hot()), CleanupAction::Wait));
    clock.advance(Duration::from_secs(120));
    let second = run_token(s.next(&cool()));
    assert_eq!(second.polls(), 0);
    assert!(!second.is_cancelled(), "a fresh token for the new run");
    s.finished(CleanupStep::Retranscription, true);
    assert!(matches!(
        s.next(&cool()),
        CleanupAction::Done(CleanupOutcome::Complete {
            retranscribed: true
        })
    ));
}

#[test]
fn in_person_cleanup_drops_the_retranscription_at_the_deadline() {
    let clock = HandClock::default();
    let mut s = CleanupScheduler::new(clock.wall(), true);
    speakers_done(&mut s, &hot());
    clock.advance(CLEANUP_DEADLINE - Duration::from_millis(1));
    assert!(matches!(s.next(&hot()), CleanupAction::Wait));
    assert!(!s.past_deadline());
    clock.advance(Duration::from_millis(1));
    assert!(s.past_deadline());
    // Past it nothing starts, even with capacity: the live words stand.
    assert!(matches!(
        s.next(&cool()),
        CleanupAction::Done(CleanupOutcome::LiveWordsStand(DropReason::Deadline))
    ));
    assert!(matches!(
        s.next(&cool()),
        CleanupAction::Done(CleanupOutcome::LiveWordsStand(DropReason::Deadline))
    ));
}

#[test]
fn in_person_cleanup_cancels_a_run_still_going_at_the_deadline() {
    let clock = HandClock::default();
    let mut s = CleanupScheduler::new(clock.wall(), true);
    speakers_done(&mut s, &cool());
    clock.advance(Duration::from_secs(20 * 60));
    let token = run_token(s.next(&cool()));
    clock.advance(Duration::from_secs(10 * 60));
    assert!(matches!(
        s.next(&cool()),
        CleanupAction::Done(CleanupOutcome::LiveWordsStand(DropReason::Deadline))
    ));
    assert!(token.is_cancelled());
    // A report after the drop changes nothing.
    s.finished(CleanupStep::Retranscription, true);
    assert!(matches!(
        s.next(&cool()),
        CleanupAction::Done(CleanupOutcome::LiveWordsStand(DropReason::Deadline))
    ));
}

#[test]
fn in_person_cleanup_deadline_counts_time_asleep() {
    // The deadline is the user's time: a device that slept past it has nothing left to
    // re-transcribe, however little time it was awake.
    let clock = HandClock::default();
    let mut s = CleanupScheduler::new(clock.wall(), true);
    speakers_done(&mut s, &hot());
    clock.advance(Duration::from_secs(60));
    clock.sleep(CLEANUP_DEADLINE);
    assert!(matches!(
        s.next(&cool()),
        CleanupAction::Done(CleanupOutcome::LiveWordsStand(DropReason::Deadline))
    ));

    // Negative control: on a clock of time awake (a stall rule's clock) the same night
    // would leave the re-transcription to start long after the deadline.
    let clock = HandClock::default();
    let mut awake = CleanupScheduler::new(clock.awake(), true);
    speakers_done(&mut awake, &hot());
    clock.advance(Duration::from_secs(60));
    clock.sleep(CLEANUP_DEADLINE);
    assert!(matches!(
        awake.next(&cool()),
        CleanupAction::RunRetranscription { .. }
    ));
}

#[test]
fn in_person_cleanup_speakers_run_whatever_the_deadline() {
    // A final pass that takes past the deadline still stores the meeting; only the
    // re-transcription is dropped.
    let clock = HandClock::default();
    let mut s = CleanupScheduler::new(clock.wall(), true);
    assert!(matches!(s.next(&hot()), CleanupAction::RunSpeakers));
    clock.advance(CLEANUP_DEADLINE + Duration::from_secs(60));
    assert!(matches!(s.next(&cool()), CleanupAction::Wait));
    s.finished(CleanupStep::Speakers, true);
    assert!(matches!(
        s.next(&cool()),
        CleanupAction::Done(CleanupOutcome::LiveWordsStand(DropReason::Deadline))
    ));
}

#[test]
fn in_person_cleanup_a_failed_final_pass_ends_it() {
    let mut s = CleanupScheduler::new(HandClock::default().wall(), true);
    assert!(matches!(s.next(&cool()), CleanupAction::RunSpeakers));
    s.finished(CleanupStep::Speakers, false);
    for _ in 0..2 {
        assert!(matches!(
            s.next(&cool()),
            CleanupAction::Done(CleanupOutcome::SpeakersFailed)
        ));
    }
}

#[test]
fn in_person_cleanup_a_failed_retranscription_is_not_retried() {
    let mut s = CleanupScheduler::new(HandClock::default().wall(), true);
    speakers_done(&mut s, &cool());
    run_token(s.next(&cool()));
    s.finished(CleanupStep::Retranscription, false);
    for _ in 0..2 {
        assert!(matches!(
            s.next(&cool()),
            CleanupAction::Done(CleanupOutcome::LiveWordsStand(DropReason::Failed))
        ));
    }
}

#[test]
fn in_person_cleanup_without_a_retranscription_ends_after_the_speakers() {
    let mut s = CleanupScheduler::new(HandClock::default().wall(), false);
    speakers_done(&mut s, &cool());
    assert!(matches!(
        s.next(&cool()),
        CleanupAction::Done(CleanupOutcome::Complete {
            retranscribed: false
        })
    ));
}
