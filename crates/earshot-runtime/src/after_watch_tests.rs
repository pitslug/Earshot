use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use earshot_core::asr::{BackendKind, CancelToken};
use earshot_core::capture::TrackId;
use earshot_proc::HandClock;

use super::*;
use crate::host::tests::recorded;
use crate::host::{HostPost, SkipReason, SummaryResult};
use crate::live::{LiveOutcome, RuntimeWarning};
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
    let load = AfterBounds::default().load;
    let night = Duration::from_secs(8 * 3600);
    let clock = HandClock::default();
    let w = watch_on(
        &svc,
        &outcome,
        &MeetingCancel::new(),
        clock.awake(),
        hung_load,
    );
    clock.read_twice_more();
    // A night asleep is not silence.
    clock.sleep(night);
    clock.read_twice_more();
    clock.advance(load - Duration::from_secs(1));
    clock.read_twice_more();
    assert!(w.result.try_recv().is_err(), "left short of its bound");
    clock.advance(Duration::from_secs(1));
    let host = w.result.recv_timeout(RESULT_WAIT).expect("the watch ends");
    assert!(host.is_none(), "left once the load bound passed");
    let token = w.token.recv().unwrap();
    assert!(token.is_cancelled(), "the left work's token is cancelled");
    // The thread left behind ends on its own.
    w.release.send(()).unwrap();

    // The negative control: on a clock that counts the sleep, as `Instant` does on Windows, the
    // same night leaves the work.
    let clock = HandClock::default();
    let w = watch_on(
        &svc,
        &outcome,
        &MeetingCancel::new(),
        clock.wall(),
        hung_load,
    );
    clock.read_twice_more();
    clock.sleep(night);
    let host = w.result.recv_timeout(RESULT_WAIT).expect("the watch ends");
    assert!(host.is_none(), "a clock counting sleep leaves it");
    w.release.send(()).unwrap();
}

/// A watch running on a thread of its own: its result, the release of the blocked work, and the
/// work's token.
struct Watched {
    result: mpsc::Receiver<Option<HostOutcome>>,
    release: mpsc::Sender<()>,
    token: mpsc::Receiver<CancelToken>,
}

/// The work of [`watch_on`]: given the work's token, its progress and a receiver to block on.
type Body = Box<dyn FnOnce(&CancelToken, &mut dyn FnMut(HostStep<'_>), &mpsc::Receiver<()>) + Send>;

/// Runs `run_after_watched` with the default bounds on `awake`, on a thread of its own, over
/// `body`.
fn watch_on(
    svc: &Services,
    outcome: &LiveOutcome,
    meeting_cancel: &MeetingCancel,
    awake: earshot_proc::AwakeClock,
    body: impl FnOnce(&CancelToken, &mut dyn FnMut(HostStep<'_>), &mpsc::Receiver<()>) + Send + 'static,
) -> Watched {
    let body: Body = Box::new(body);
    let (release, hold) = mpsc::channel::<()>();
    let (token_tx, token) = mpsc::channel();
    let after: AfterWork = Box::new(move |_, _, cancel, progress| {
        let _ = token_tx.send(cancel.clone());
        body(cancel, progress, &hold);
        skipped()
    });
    let (tx, result) = mpsc::channel();
    let (svc, outcome, meeting_cancel) = (svc.clone(), outcome.clone(), meeting_cancel.clone());
    std::thread::spawn(move || {
        let host = run_after_watched(
            after,
            &svc,
            &outcome,
            &meeting_cancel,
            |_: &HostStep<'_>| None::<()>,
            (AfterBounds::default(), &awake),
            &|()| {},
        );
        let _ = tx.send(host);
    });
    Watched {
        result,
        release,
        token,
    }
}

/// How long a test waits for a watch it expects to end (a bound for a failing test only).
const RESULT_WAIT: Duration = Duration::from_secs(60);

/// A load that never returns: blocks without polling.
fn hung_load(_: &CancelToken, _: &mut dyn FnMut(HostStep<'_>), hold: &mpsc::Receiver<()>) {
    let _ = hold.recv();
}

/// The final pass's first step.
fn post_starting(progress: &mut dyn FnMut(HostStep<'_>)) {
    progress(HostStep::PostStarting {
        fallbacks: &[],
        work: &[],
        asr_backend: BackendKind::Fake,
    });
}

#[test]
fn after_watch_gives_a_step_that_polled_after_the_cancel_the_grace() {
    // End to end: a step polls once after the user's Cancel (so it has seen it), then hangs. It is
    // left after the cancelled grace, not the step bound.
    let dir = TempDir::new("after-watch-grace");
    let (svc, _) = services(&dir);
    let outcome = recorded(&svc, 43);
    let bounds = AfterBounds::default();
    let clock = HandClock::default();
    let meeting_cancel = MeetingCancel::new();
    let (poll_now, poll) = mpsc::channel::<()>();
    let (polled_tx, polled) = mpsc::channel::<bool>();
    let w = watch_on(
        &svc,
        &outcome,
        &meeting_cancel,
        clock.awake(),
        move |cancel, progress, hold| {
            post_starting(progress);
            let _ = poll.recv();
            let _ = polled_tx.send(cancel.is_cancelled());
            let _ = hold.recv();
        },
    );
    clock.read_twice_more();
    meeting_cancel.cancel();
    poll_now.send(()).unwrap();
    assert!(polled.recv().unwrap(), "the step saw the cancel");
    clock.read_twice_more();
    clock.advance(bounds.cancelled - Duration::from_secs(1));
    clock.read_twice_more();
    assert!(w.result.try_recv().is_err(), "left short of the grace");
    clock.advance(Duration::from_secs(1));
    let host = w.result.recv_timeout(RESULT_WAIT).expect("the watch ends");
    assert!(host.is_none(), "left after the grace");
    w.release.send(()).unwrap();
}

#[test]
fn after_watch_keeps_the_step_bound_for_a_step_that_has_not_polled_since_the_cancel() {
    // End to end: a step inside one long engine call never polls after the Cancel, so it keeps
    // the step bound (it may still be working).
    let dir = TempDir::new("after-watch-no-grace");
    let (svc, _) = services(&dir);
    let outcome = recorded(&svc, 44);
    let bounds = AfterBounds::default();
    let clock = HandClock::default();
    let meeting_cancel = MeetingCancel::new();
    let (started_tx, started) = mpsc::channel::<()>();
    let w = watch_on(
        &svc,
        &outcome,
        &meeting_cancel,
        clock.awake(),
        move |_, progress, hold| {
            post_starting(progress);
            let _ = started_tx.send(());
            let _ = hold.recv();
        },
    );
    // The step is queued before this, so the watch's next reads have heard it.
    started.recv().unwrap();
    clock.read_twice_more();
    meeting_cancel.cancel();
    clock.read_twice_more();
    clock.advance(bounds.cancelled);
    clock.read_twice_more();
    assert!(w.result.try_recv().is_err(), "no grace without a poll");
    clock.advance(bounds.step - bounds.cancelled - Duration::from_secs(1));
    clock.read_twice_more();
    assert!(w.result.try_recv().is_err(), "left short of the step bound");
    clock.advance(Duration::from_secs(1));
    let host = w.result.recv_timeout(RESULT_WAIT).expect("the watch ends");
    assert!(host.is_none(), "left at the step bound");
    w.release.send(()).unwrap();
}

#[test]
fn after_watch_left_unprocessed_names_the_first_stall_in_the_outcome() {
    let dir = TempDir::new("after-watch-left-unprocessed");
    let (svc, _) = services(&dir);
    let mut outcome = recorded(&svc, 45);
    let catch_up = RuntimeWarning::LiveCatchUpStalled {
        track: TrackId::Mic,
    };
    let load = RuntimeWarning::LiveLoadStalled;
    let other = RuntimeWarning::RecordingGap {
        total: Duration::from_secs(3),
    };
    let cases = [
        (vec![], None),
        (vec![other.clone()], None),
        (
            vec![other.clone(), catch_up.clone()],
            Some(LeftUnprocessed::CatchUpStalled),
        ),
        (
            vec![other.clone(), load.clone()],
            Some(LeftUnprocessed::LiveLoadStalled),
        ),
        // The first match decides.
        (
            vec![catch_up.clone(), load.clone()],
            Some(LeftUnprocessed::CatchUpStalled),
        ),
        (
            vec![load.clone(), catch_up.clone()],
            Some(LeftUnprocessed::LiveLoadStalled),
        ),
    ];
    for (problems, want) in cases {
        outcome.problems = problems.clone();
        assert_eq!(left_unprocessed(&outcome), want, "{problems:?}");
    }
}

#[test]
fn after_watch_never_polls_the_meetings_token_on_the_watching_side() {
    // T9.22: the token's polls are the work's sign of life only if the watch never polls it
    // itself. The watching side reads the poll count and cancels; it never asks whether the token
    // is cancelled.
    let needle = concat!("is_", "cancelled");
    assert!(
        !include_str!("after_watch.rs").contains(needle),
        "after_watch.rs polls a cancel token"
    );
    // Positive control: the needle is what a poll looks like (this file polls in its fakes).
    assert!(include_str!("after_watch_tests.rs").contains(needle));
}
