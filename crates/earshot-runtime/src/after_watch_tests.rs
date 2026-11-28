use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use earshot_core::asr::BackendKind;
use earshot_proc::HandClock;

use super::*;
use crate::host::tests::recorded;
use crate::host::{HostPost, SkipReason, SummaryResult};
use crate::post::PostStage;
use crate::testutil::{TempDir, services};

#[test]
fn after_watch_rule_is_no_sign_of_life_for_the_phase_bound() {
    // T9.22b, clock-free: the bound of the phase the work is in, counted from its last step or
    // token poll; the summary is watched elsewhere.
    let s = Duration::from_secs;
    let bounds = AfterBounds::default();
    assert_eq!((bounds.load, bounds.step), (s(600), s(120)));
    let mut w = AfterWatch::new(bounds);
    assert!(!w.stalled(AfterPhase::Loading, 0, 0, s(0), None));
    assert!(!w.stalled(AfterPhase::Loading, 0, 0, s(599), None));
    assert!(
        w.stalled(AfterPhase::Loading, 0, 0, s(600), None),
        "a load that never returns"
    );
    // A step starts the step bound afresh, whatever time it came at.
    assert!(!w.stalled(AfterPhase::Steps, 1, 0, s(700), None));
    assert!(!w.stalled(AfterPhase::Steps, 1, 0, s(819), None));
    assert!(
        w.stalled(AfterPhase::Steps, 1, 0, s(820), None),
        "a step that never returns"
    );
    // Any sign of life starts it again: a poll of the token, a step.
    let mut w = AfterWatch::new(bounds);
    for (k, (steps, polls)) in [(1, 0), (1, 1), (2, 1)].into_iter().enumerate() {
        let at = s(1000 * k as u64);
        assert!(!w.stalled(AfterPhase::Steps, steps, polls, at, None));
        assert!(!w.stalled(AfterPhase::Steps, steps, polls, at + s(119), None));
    }
    // A decode that polls slowly but steadily is never cut, however long it takes.
    let mut slow = AfterWatch::new(bounds);
    for minute in 0..600u64 {
        assert!(!slow.stalled(AfterPhase::Steps, 1, minute, s(60 * minute), None));
    }
    // Nor is a summary, whatever it does: its own watch decides.
    let mut summary = AfterWatch::new(bounds);
    assert!(!summary.stalled(AfterPhase::Summary, 3, 0, s(0), None));
    assert!(!summary.stalled(AfterPhase::Summary, 3, 0, s(86_400), None));
}

#[test]
fn after_watch_gives_cancelled_work_a_short_grace() {
    // Clock-free: the grace applies only to a step that polled its token after the cancel (so it
    // has seen it), counted from its last sign of life. A load, and a step that has not polled
    // since the cancel, keep their phase's bound.
    let s = Duration::from_secs;
    let bounds = AfterBounds::default();
    assert_eq!(bounds.cancelled, s(30));
    // A cancelled load that polls nothing: only the load bound.
    let mut w = AfterWatch::new(bounds);
    assert!(!w.stalled(AfterPhase::Loading, 0, 0, s(0), Some(0)));
    assert!(!w.stalled(AfterPhase::Loading, 0, 0, s(599), Some(0)));
    assert!(w.stalled(AfterPhase::Loading, 0, 0, s(600), Some(0)));
    // Nor does a poll shorten a load's bound.
    let mut w = AfterWatch::new(bounds);
    assert!(!w.stalled(AfterPhase::Loading, 0, 0, s(0), Some(0)));
    assert!(!w.stalled(AfterPhase::Loading, 0, 1, s(10), Some(0)));
    assert!(!w.stalled(AfterPhase::Loading, 0, 1, s(609), Some(0)));
    assert!(w.stalled(AfterPhase::Loading, 0, 1, s(610), Some(0)));
    // A cancelled step inside one long engine call (no poll since the cancel): the step bound.
    let mut w = AfterWatch::new(bounds);
    assert!(!w.stalled(AfterPhase::Steps, 1, 3, s(0), None));
    assert!(!w.stalled(AfterPhase::Steps, 1, 3, s(50), Some(3)));
    assert!(!w.stalled(AfterPhase::Steps, 1, 3, s(119), Some(3)));
    assert!(w.stalled(AfterPhase::Steps, 1, 3, s(120), Some(3)));
    // A step that polled after the cancel and then went silent: the grace, from that poll.
    let mut w = AfterWatch::new(bounds);
    assert!(!w.stalled(AfterPhase::Steps, 1, 3, s(0), Some(3)));
    assert!(!w.stalled(AfterPhase::Steps, 1, 4, s(20), Some(3)));
    assert!(!w.stalled(AfterPhase::Steps, 1, 4, s(49), Some(3)));
    assert!(w.stalled(AfterPhase::Steps, 1, 4, s(50), Some(3)));
    // The summary keeps its own watch, cancelled or not.
    let mut summary = AfterWatch::new(bounds);
    assert!(!summary.stalled(AfterPhase::Summary, 3, 0, s(0), Some(0)));
    assert!(!summary.stalled(AfterPhase::Summary, 3, 0, s(86_400), Some(0)));
}

#[test]
fn after_watch_phase_follows_the_host_steps() {
    let post = Ok(HostPost::Skipped);
    assert_eq!(
        AfterPhase::of(&HostStep::PostLoaded { missing: &[] }),
        AfterPhase::Loading
    );
    let starting = HostStep::PostStarting {
        fallbacks: &[],
        work: &[],
        asr_backend: BackendKind::Fake,
    };
    assert_eq!(AfterPhase::of(&starting), AfterPhase::Steps);
    assert_eq!(
        AfterPhase::of(&HostStep::Post(PostStage::EchoChecked {
            elapsed: Duration::ZERO
        })),
        AfterPhase::Steps
    );
    assert_eq!(
        AfterPhase::of(&HostStep::PostFinished(&post)),
        AfterPhase::Summary
    );
    assert_eq!(
        AfterPhase::of(&HostStep::SummaryStarting),
        AfterPhase::Summary
    );
}

/// A finished run's outcome (nothing processed, no summary).
fn skipped() -> HostOutcome {
    HostOutcome {
        post: Ok(HostPost::Skipped),
        summary: SummaryResult::Skipped {
            reason: SkipReason::NotRequested,
        },
        ..HostOutcome::not_started(RuntimeError::Internal("unused"))
    }
}

#[test]
fn after_watch_returns_the_result_and_hands_each_step_over_in_order() {
    let dir = TempDir::new("after-watch-result");
    let (svc, _) = services(&dir);
    let outcome = recorded(&svc, 41);
    let seen_on_worker = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&seen_on_worker);
    let after: AfterWork = Box::new(|_, _, _, progress| {
        progress(HostStep::PostLoaded { missing: &[] });
        progress(HostStep::SummaryStarting);
        skipped()
    });
    let sent = Mutex::new(Vec::new());
    let clock = HandClock::default();
    let host = run_after_watched(
        after,
        &svc,
        &outcome,
        &MeetingCancel::new(),
        move |step| {
            let phase = AfterPhase::of(step);
            seen.lock()
                .unwrap()
                .push(std::thread::current().name().map(str::to_owned));
            Some(phase)
        },
        (AfterBounds::default(), &clock.awake()),
        &|e| sent.lock().unwrap().push(e),
    )
    .expect("a run that ends is not left");
    assert!(
        matches!(host.post, Ok(HostPost::Skipped)),
        "{:?}",
        host.post
    );
    assert_eq!(
        *sent.lock().unwrap(),
        [AfterPhase::Loading, AfterPhase::Summary]
    );
    let names = seen_on_worker.lock().unwrap().clone();
    assert_eq!(
        names,
        [
            Some("earshot-after-meeting".to_owned()),
            Some("earshot-after-meeting".to_owned())
        ],
        "each step is mapped on the work's own thread"
    );
}

#[test]
fn after_watch_leaves_a_load_that_never_returns_after_its_bound_of_time_awake() {
    let dir = TempDir::new("after-watch-left");
    let (svc, _) = services(&dir);
    let outcome = recorded(&svc, 42);
    let (release, hold) = mpsc::channel::<()>();
    let (token_tx, token_rx) = mpsc::channel();
    let after: AfterWork = Box::new(move |_, _, cancel, _| {
        let _ = token_tx.send(cancel.clone());
        let _ = hold.recv();
        skipped()
    });
    let bounds = AfterBounds::default();
    let clock = HandClock::default();
    let driver = clock.clone();
    let watcher = std::thread::spawn(move || {
        driver.read_twice_more();
        // A night asleep is not silence.
        driver.sleep(Duration::from_secs(8 * 3600));
        driver.read_twice_more();
        driver.advance(bounds.load - Duration::from_secs(1));
        driver.read_twice_more();
        driver.advance(Duration::from_secs(1));
    });
    let host = run_after_watched(
        after,
        &svc,
        &outcome,
        &MeetingCancel::new(),
        |_: &HostStep<'_>| None::<()>,
        (bounds, &clock.awake()),
        &|()| {},
    );
    watcher.join().unwrap();
    assert!(host.is_none(), "left once the load bound passed");
    let token = token_rx.recv().unwrap();
    assert!(token.is_cancelled(), "the left work's token is cancelled");
    // The thread left behind ends on its own.
    release.send(()).unwrap();
}
