//! The phone's cleanup that asks a computer to write the meeting's summary (T10.9a), or writes it
//! with the one online service (T10.10a): the work of
//! [`super::production_work`], whose final pass runs no summary writer, plus a summary step of
//! its own, [`crate::offload::ask_computers`]. The cleanup runs it once its scheduler is done:
//! after a re-transcription completed or was dropped (so the request counts the transcript the
//! meeting keeps), only after a final pass that completed, never once stopped or after a step the
//! watch left, and with the meeting's queue place already ended (a newer meeting's final pass
//! never waits behind a peer lookup). The writers are a sealed [`crate::offload::AskWriters`]:
//! [`crate::offload::ComputersOnly`] asks computers and builds no writer (pinned by
//! `offload_asking_builds_no_writer`); the phone passes [`crate::offload::ComputersAndOnline`]
//! (T10.10a), whose endpoint step may write the summary on the phone with the one online
//! service, bounded by `offload::ONLINE_SUMMARY_LIMIT`. This file names no writer itself (a scan
//! of this file).
//!
//! The ask can wait a long time behind the re-transcription (up to `CLEANUP_DEADLINE`), so it is
//! recorded as pending ([`crate::offload::mark_ask_pending`]) when the final pass starts, before
//! it stores anything: no moment exists with a stored final transcript and no record (the final
//! pass's own write transaction lives in `post`, which knows nothing of summaries). The record
//! is forgotten once the ask ran, or when it will not happen (the final pass did not complete;
//! a later Finish writes it again). It is kept when the cleanup is stopped (the app closing, or
//! the user's stop of the cleanup's work, which is not a refusal of the summary), panics, or a
//! step is left: start-up recovery asks then ([`crate::offload::ask_pending`]). The record only
//! means "maybe ask": the ask itself is once per meeting ([`crate::offload::ask_computers`] asks
//! nothing for a meeting with a summary, a request of this device, or a run that waits,
//! continues or was ended by the user's Stop, decided in the transaction that starts the run),
//! so a death mid-ask asks again, an existing summary or a Stop is never asked over, and
//! recovery racing a Finish asks once.

use earshot_core::asr::CancelToken;
use earshot_core::identity::EntityId;

use crate::Services;
use crate::after_watch::AfterWork;
use crate::backends::ModelDir;
use crate::offload::{AskWriters, ask_computers, clear_ask_pending, mark_ask_pending};

use super::{CleanupWork, InPersonPlan, production_work};

/// What the cleanup's summary step did: the run's outcome.
pub type AskOutcome = crate::summary_order::run::RunOutcome;

/// What the scheduler's end says about the summary step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AskCase {
    /// Ask now.
    Ask,
    /// The final pass did not complete: no ask (a Finish asks again).
    PassFailed,
    /// A step was left by the watch: no ask now, start-up recovery later.
    StepLeft,
}

/// The cleanup's summary step: the meeting, the cleanup's stop token as its cancel, and the case.
/// `None` when nothing was asked.
pub(crate) type Ask =
    Box<dyn FnOnce(&Services, EntityId, &CancelToken, AskCase) -> Option<AskOutcome> + Send>;

/// [`production_work`] with a summary step that asks the computers of the stored order (module
/// docs), through `writers` ([`crate::offload::ComputersOnly`], or the phone's T10.10a path
/// [`crate::offload::ComputersAndOnline`], which may also write with the one online service).
#[must_use]
pub fn production_work_asking(
    models: &ModelDir,
    plan: &InPersonPlan,
    writers: impl AskWriters + 'static,
) -> CleanupWork {
    asking(production_work(models, plan), writers)
}

/// `work` with the production summary step over `writers`.
pub(crate) fn asking(work: CleanupWork, writers: impl AskWriters + 'static) -> CleanupWork {
    asking_with(work, production_ask(writers))
}

/// The production summary step over `writers` (tests wrap it to watch its case).
pub(crate) fn production_ask(writers: impl AskWriters + 'static) -> Ask {
    Box::new(move |svc, meeting, cancel, case| match case {
        AskCase::Ask => {
            // At most once per meeting ([`ask_computers`]): a summary, a request of this
            // device or a waiting, continuing or stopped run asks nothing. Busy means another
            // asker (start-up recovery) holds the meeting now and settles the record itself.
            let run = ask_computers(svc, meeting, &writers, cancel);
            let busy = matches!(
                &run,
                Some(r) if matches!(
                    &r.summary,
                    crate::summary_step::SummaryResult::Failed {
                        error: crate::RuntimeError::MeetingBusy(_),
                        ..
                    }
                )
            );
            // T10.9c: an ask that could not reach anyone stays pending for a later pass.
            if !busy && !run.as_ref().is_some_and(|r| r.not_reached) {
                let _ = clear_ask_pending(svc, meeting);
            }
            run
        }
        AskCase::PassFailed => {
            let _ = clear_ask_pending(svc, meeting);
            None
        }
        AskCase::StepLeft => None,
    })
}

/// `work` with the summary step `ask`, the pending record written as its final pass starts (a
/// seam: tests watch when the step runs).
pub(crate) fn asking_with(work: CleanupWork, ask: Ask) -> CleanupWork {
    let CleanupWork {
        speakers,
        retranscribe,
        fallbacks,
        ask: _,
    } = work;
    let speakers: AfterWork = Box::new(move |svc, outcome, cancel, progress| {
        // A store error here leaves the ask to the cleanup alone, as before the record existed.
        let _ = mark_ask_pending(svc, outcome.meeting);
        speakers(svc, outcome, cancel, progress)
    });
    CleanupWork {
        speakers,
        retranscribe,
        fallbacks,
        ask: Some(ask),
    }
}
