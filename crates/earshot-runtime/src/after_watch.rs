//! The watched work after a meeting (T9.22, T9.22b; moved here from the desktop's meeting driver
//! in T10.4i so every host runs one copy).
//!
//! The work after a meeting (the host's final pass and summary, [`crate::host::after_meeting`])
//! runs on a thread of its own ([`run_after_watched`]), watched for signs of life
//! ([`AfterBounds`]): a final pass that stops answering is left, its token cancelled, and the
//! thread is never joined. A meeting whose live catch-up or live model load already stopped
//! answering is left before its turn ([`left_unprocessed`]). What each host tells the user about
//! either is its own copy.
//!
//! Needs the `engines` feature (it runs [`crate::host`]'s work).

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use earshot_core::asr::CancelToken;

use crate::host::{HostOutcome, HostStep};
use crate::live::{LiveOutcome, RuntimeWarning};
use crate::{RuntimeError, Services};

/// The work after the meeting: the host's post-meeting runner, with the token that cancels both
/// its final pass and its summary and its progress callback. It runs on a thread of its own,
/// watched by the caller ([`AfterBounds`]), so it can be left if it stops answering.
pub type AfterWork = Box<
    dyn FnOnce(&Services, &LiveOutcome, &CancelToken, &mut dyn FnMut(HostStep<'_>)) -> HostOutcome
        + Send,
>;

/// Why the session's outcome leaves the meeting unprocessed before its turn (T9.22).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftUnprocessed {
    /// The live transcript's catch-up stopped answering after the recording.
    CatchUpStalled,
    /// A live model load did not return after the recording (T9.22b).
    LiveLoadStalled,
}

/// Why the session's outcome leaves the meeting unprocessed before its turn (T9.22): a live
/// catch-up or a live model load that stopped answering may hang the final pass too. `None`: it
/// takes its turn.
#[must_use]
pub fn left_unprocessed(outcome: &LiveOutcome) -> Option<LeftUnprocessed> {
    outcome.problems.iter().find_map(|p| match p {
        RuntimeWarning::LiveCatchUpStalled { .. } => Some(LeftUnprocessed::CatchUpStalled),
        RuntimeWarning::LiveLoadStalled => Some(LeftUnprocessed::LiveLoadStalled),
        _ => None,
    })
}

/// When the work after a meeting is given up (T9.22b): no sign of life (a [`HostStep`], or a poll
/// of the meeting's cancel token, which every shipped decode makes between engine calls) for the
/// bound of the phase it is in, counted in time awake (T14.8, `earshot_proc::AwakeClock`): work
/// that was going when the computer went to sleep has not stalled for the hours it slept. Then the
/// meeting's turn passes to the next, the meeting is left unprocessed, and the thread is left to
/// end on its own, never joined, as a stalled GPU summary is (T8.4ab). Nothing here cuts work that
/// is merely slow. The summary is not watched here: a local model's load and run have their own
/// watch (`summary::attempt_local`, the GPU child), a remote request its timeout, an agent CLI its
/// deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AfterBounds {
    /// Up to the final pass's first step: the recordings read and its models loaded, which poll
    /// nothing. 10 minutes, a judgement: as a GPU summary's load (`summary::GPU_LOAD_LIMIT`), it
    /// may first read gigabytes from a slow disk.
    pub load: Duration,
    /// The final pass's steps. 2 minutes, a judgement: the live catch-up's
    /// (`LiveConfig::catch_up_stall`), since every decode polls its token many times a minute and
    /// no single engine call may take that long.
    pub step: Duration,
    /// Once the meeting is cancelled and a step has polled its token since (so it has seen the
    /// cancel): work that answers then returns, so silence this long after that poll is a stall,
    /// without waiting for the step bound. Never in `load`: a model load polls nothing and cannot
    /// be interrupted, and a step that has not polled since the cancel may be inside one long
    /// engine call; both keep their phase's bound. 30 seconds, a judgement: the grace a cancelled
    /// local summary gets (`summary::STALL_CANCEL_GRACE`).
    pub cancelled: Duration,
}

impl Default for AfterBounds {
    fn default() -> Self {
        Self {
            load: Duration::from_secs(600),
            step: Duration::from_secs(120),
            cancelled: Duration::from_secs(30),
        }
    }
}

/// Where the work after a meeting is, for [`AfterWatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterPhase {
    /// Before the final pass's steps: reading the recordings, loading its models.
    Loading,
    /// The final pass's steps.
    Steps,
    /// The summary (not watched here, [`AfterBounds`]).
    Summary,
}

impl AfterPhase {
    /// The phase a step begins.
    #[must_use]
    pub(crate) fn of(step: &HostStep<'_>) -> Self {
        match step {
            HostStep::PostLoaded { .. } => Self::Loading,
            HostStep::PostStarting { .. } | HostStep::Post(_) => Self::Steps,
            HostStep::PostFinished(_) | HostStep::SummaryStarting | HostStep::SummaryRunChanged => {
                Self::Summary
            }
        }
    }
}

/// The rule of [`AfterBounds`], clock-free: fed the steps heard and the token's polls, with the
/// time since the watch began.
#[derive(Debug)]
pub(crate) struct AfterWatch {
    bounds: AfterBounds,
    sign: Option<[u64; 2]>,
    since: Duration,
}

impl AfterWatch {
    /// A watch with `bounds` that has seen nothing yet.
    #[must_use]
    pub(crate) fn new(bounds: AfterBounds) -> Self {
        Self {
            bounds,
            sign: None,
            since: Duration::ZERO,
        }
    }

    /// Whether the work in `phase` has stalled at `now`, given `steps` heard and `polls` of its
    /// token, and the token's polls right after the user's Cancel (`None`: not cancelled). Every
    /// step changes the count, so a new phase always starts its bound afresh.
    pub(crate) fn stalled(
        &mut self,
        phase: AfterPhase,
        steps: u64,
        polls: u64,
        now: Duration,
        polls_at_cancel: Option<u64>,
    ) -> bool {
        let sign = [steps, polls];
        if self.sign != Some(sign) {
            self.sign = Some(sign);
            self.since = now;
            return false;
        }
        let bound = match phase {
            AfterPhase::Loading => self.bounds.load,
            AfterPhase::Steps => self.bounds.step,
            AfterPhase::Summary => return false,
        };
        // Counted from the last sign of life, which is that poll or later.
        let polled_since_cancel = polls_at_cancel.is_some_and(|at| polls > at);
        let graced = phase == AfterPhase::Steps
            && polled_since_cancel
            && now.saturating_sub(self.since) >= self.bounds.cancelled;
        graced || now.saturating_sub(self.since) >= bound
    }
}

/// How often the caller's thread looks at the work after the meeting.
pub(crate) const AFTER_WATCH_POLL: Duration = Duration::from_millis(50);

/// What the thread of the work after the meeting tells the watching thread.
enum FromAfter<E> {
    /// A step, the phase it begins and what the host makes of it.
    Step(AfterPhase, Option<E>),
    /// The work is over.
    Done(Box<HostOutcome>),
}

/// What cancels a meeting past its recording: its token, and the token's poll count right after
/// the user's Cancel, so the watch of the work after the meeting can tell polls made after the
/// Cancel (the work has seen it) without polling the token itself.
#[derive(Debug, Clone)]
pub struct MeetingCancel {
    token: CancelToken,
    polls_at_cancel: Arc<OnceLock<u64>>,
}

impl Default for MeetingCancel {
    fn default() -> Self {
        Self::new()
    }
}

impl MeetingCancel {
    /// A meeting not cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            token: CancelToken::new(),
            polls_at_cancel: Arc::new(OnceLock::new()),
        }
    }

    /// The meeting's token.
    #[must_use]
    pub fn token(&self) -> &CancelToken {
        &self.token
    }

    /// The user's Cancel. The count is read after the cancel, so a poll it misses came after the
    /// cancel too: the watch then keeps the phase's own bound, never a shorter one.
    pub fn cancel(&self) {
        self.token.cancel();
        let _ = self.polls_at_cancel.set(self.token.polls());
    }
}

/// Runs `after` on a thread of its own and watches it ([`AfterBounds`] on `awake`); `on_step`
/// runs on that thread for each step, in order, and what it returns is handed to `send` on the
/// caller's thread. `None`: it stopped answering and was left, its token cancelled, so it stops if
/// its call ever returns (its result then goes nowhere). The caller's thread never polls the token
/// here: its polls are the work's sign of life, and the user's Cancel is read from
/// `meeting_cancel`'s count. A caller that must keep other work out while a thread left behind
/// still runs hands `after` whatever holds it, so it is dropped only when the thread ends.
pub fn run_after_watched<E: Send + 'static>(
    after: AfterWork,
    svc: &Services,
    outcome: &LiveOutcome,
    meeting_cancel: &MeetingCancel,
    mut on_step: impl FnMut(&HostStep<'_>) -> Option<E> + Send + 'static,
    (bounds, awake): (AfterBounds, &earshot_proc::AwakeClock),
    send: &dyn Fn(E),
) -> Option<HostOutcome> {
    let cancel = &meeting_cancel.token;
    let (tx, rx) = mpsc::channel();
    let work = {
        let (svc, outcome, cancel) = (svc.clone(), outcome.clone(), cancel.clone());
        move || {
            let host = after(&svc, &outcome, &cancel, &mut |step| {
                let event = on_step(&step);
                let _ = tx.send(FromAfter::Step(AfterPhase::of(&step), event));
            });
            let _ = tx.send(FromAfter::Done(Box::new(host)));
        }
    };
    let worker = match std::thread::Builder::new()
        .name("earshot-after-meeting".into())
        .spawn(work)
    {
        Ok(w) => w,
        Err(e) => return Some(HostOutcome::not_started(RuntimeError::Spawn(e))),
    };
    let mut watch = AfterWatch::new(bounds);
    let started = awake.now();
    let (mut phase, mut steps) = (AfterPhase::Loading, 0u64);
    loop {
        match rx.recv_timeout(AFTER_WATCH_POLL) {
            Ok(FromAfter::Step(p, event)) => {
                phase = p;
                steps += 1;
                if let Some(e) = event {
                    send(e);
                }
            }
            Ok(FromAfter::Done(host)) => {
                let _ = worker.join();
                return Some(*host);
            }
            Err(RecvTimeoutError::Timeout) => {}
            // It ended without a result: a panic, which goes on as it did on this thread.
            Err(RecvTimeoutError::Disconnected) => {
                return match worker.join() {
                    Err(panic) => std::panic::resume_unwind(panic),
                    Ok(()) => Some(HostOutcome::not_started(RuntimeError::Internal(
                        "the work after the meeting sent no result",
                    ))),
                };
            }
        }
        let at_cancel = meeting_cancel.polls_at_cancel.get().copied();
        let now = awake.since(started);
        if watch.stalled(phase, steps, cancel.polls(), now, at_cancel) {
            cancel.cancel();
            drop(worker);
            return None;
        }
    }
}

#[cfg(test)]
#[path = "after_watch_tests.rs"]
mod tests;
