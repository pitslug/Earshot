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
    s.finished(CleanupStep::Speakers, true);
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
    s.finished(CleanupStep::Retranscription(run), true);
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
        s.finished(CleanupStep::Retranscription(first), false);
        let (second, fresh) = started(s.next(&cool()));
        assert_ne!(first, second, "{capacity:?}");
        assert_eq!(fresh.polls(), 0);
        assert!(!fresh.is_cancelled(), "a fresh token for the new run");
        s.finished(CleanupStep::Retranscription(second), true);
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
    s.finished(CleanupStep::Retranscription(first), false);
    let (second, _) = started(s.next(&cool()));
    // The second run's own result decides: its failure is a failure, not ignored.
    s.finished(CleanupStep::Retranscription(second), false);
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
    s.finished(CleanupStep::Retranscription(run), true);
    assert!(is_done(&s.next(&hot()), RETRANSCRIBED));
}

#[test]
fn in_person_cleanup_ignores_a_report_of_another_run() {
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    speakers_done(&mut s, &cool());
    let (first, _) = started(s.next(&cool()));
    assert!(is_wait(&s.next(&hot())));
    s.finished(CleanupStep::Retranscription(first), false);
    let (second, second_token) = started(s.next(&cool()));
    // A stale report of the first run, success or failure, changes nothing for the second.
    s.finished(CleanupStep::Retranscription(first), true);
    s.finished(CleanupStep::Retranscription(first), false);
    assert!(is_wait(&s.next(&cool())));
    assert_eq!(second_token.polls(), 0);
    assert!(!second_token.is_cancelled());
    // Nor does a stale report while the second is stopping.
    assert!(is_wait(&s.next(&hot())));
    s.finished(CleanupStep::Retranscription(first), true);
    assert!(
        is_wait(&s.next(&cool())),
        "still waiting for the second's own report"
    );
    s.finished(CleanupStep::Retranscription(second), true);
    assert!(is_done(&s.next(&cool()), RETRANSCRIBED));
    // And nothing after the end.
    s.finished(CleanupStep::Retranscription(first), false);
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
    s.finished(CleanupStep::Retranscription(run), false);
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
    s.finished(CleanupStep::Retranscription(run), true);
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
    s.finished(CleanupStep::Retranscription(run), false);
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
    s.finished(CleanupStep::Speakers, true);
    assert!(is_done(&s.next(&cool()), DEADLINE_DROP));
}

#[test]
fn in_person_cleanup_a_failed_or_left_final_pass_ends_it() {
    // The after-meeting watch leaving the pass is reported as a failure: nothing more runs,
    // even with capacity and time left, and a later report changes nothing.
    let clock = HandClock::default();
    let mut s = scheduler(&clock, true);
    assert!(matches!(s.next(&cool()), CleanupAction::RunSpeakers));
    s.finished(CleanupStep::Speakers, false);
    s.finished(CleanupStep::Speakers, true);
    for _ in 0..2 {
        assert!(is_done(&s.next(&cool()), CleanupOutcome::SpeakersFailed));
    }
}

#[test]
fn in_person_cleanup_a_failed_retranscription_is_not_retried() {
    let mut s = scheduler(&HandClock::default(), true);
    speakers_done(&mut s, &cool());
    let (run, _) = started(s.next(&cool()));
    s.finished(CleanupStep::Retranscription(run), false);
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

/// Shipped code builds a cleanup scheduler only on the system's deadline clock (time asleep
/// counted), never on a clock it made itself.
#[test]
fn in_person_cleanup_shipped_code_uses_only_the_system_deadline_clock() {
    use std::path::{Path, PathBuf};
    fn scan(dir: &Path, found: &mut Vec<(PathBuf, String)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_dir() {
                // Test-only trees and build output.
                if !matches!(name, "tests" | "target" | "node_modules" | "gen") {
                    scan(&path, found);
                }
            } else if path.extension().is_some_and(|e| e == "rs")
                && !name.ends_with("_tests.rs")
                && name != "in_person.rs"
            {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                for line in text.lines() {
                    if line.contains(concat!("CleanupScheduler", "::new("))
                        || line.contains(concat!("DeadlineClock", "::from_clock"))
                    {
                        found.push((path.clone(), line.trim().to_owned()));
                    }
                }
            }
        }
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for top in ["crates", "apps"] {
        let dir = repo.join(top);
        assert!(dir.is_dir(), "{} is not a folder", dir.display());
        scan(&dir, &mut found);
    }
    let wrong: Vec<_> = found.iter().filter(|(_, line)| wrong_use(line)).collect();
    assert!(wrong.is_empty(), "{wrong:?}");
    // Controls of the line rule: what it refuses and what it lets through.
    let new = concat!("CleanupScheduler", "::new(");
    assert!(wrong_use(&format!("{new}clock, true)")));
    assert!(wrong_use(&format!(
        "{new}{}(c), true)",
        concat!("DeadlineClock", "::from_clock")
    )));
    assert!(!wrong_use(&format!(
        "{new}{}, true)",
        concat!("DeadlineClock", "::system()")
    )));
    // And the scan reads real sources: this crate's test helper calls the constructor through
    // the refused form, in a file the scan leaves out only for its `_tests.rs` name.
    let mut all = Vec::new();
    for entry in std::fs::read_dir(repo.join("crates/earshot-runtime/src")).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().and_then(|n| n.to_str()) == Some("in_person_tests.rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            all.extend(text.lines().filter(|l| wrong_use(l)).map(str::to_owned));
        }
    }
    assert!(!all.is_empty(), "the rule finds the test helper's calls");
}

/// Whether a source line builds a scheduler other than on [`DeadlineClock::system`].
fn wrong_use(line: &str) -> bool {
    line.contains(concat!("DeadlineClock", "::from_clock"))
        || (line.contains(concat!("CleanupScheduler", "::new("))
            && !line.contains(concat!("DeadlineClock", "::system()")))
}
