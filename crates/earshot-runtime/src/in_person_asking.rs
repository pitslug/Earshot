//! The phone's cleanup that asks a computer to write the meeting's summary (T10.9a): the work of
//! [`super::production_work`], whose final pass runs no summary writer, plus a summary step of
//! its own, [`crate::offload::ask_computers`]. The cleanup runs it once its scheduler is done:
//! after a re-transcription completed or was dropped (so the request counts the transcript the
//! meeting keeps), only after a final pass that completed, never once stopped or after a step the
//! watch left, and with the meeting's queue place already ended (a newer meeting's final pass
//! never waits behind a peer lookup). The writers are [`ComputersOnly`]: they can build no local
//! or online writer (pinned by `offload_asking_builds_no_writer` and a scan of this file).
//! T10.10's online service is a path of its own.
//!
//! The ask can wait a long time behind the re-transcription (up to `CLEANUP_DEADLINE`), so it is
//! recorded as pending ([`crate::offload::mark_ask_pending`]) when the final pass starts, before
//! it stores anything: no moment exists with a stored final transcript and no record (the final
//! pass's own write transaction lives in `post`, which knows nothing of summaries). The record
//! is forgotten once the ask ran, or when it will not happen (the final pass did not complete;
//! a later Finish writes it again). It is kept when the cleanup is stopped (the app closing, or
//! the user's stop of the cleanup's work, which is not a refusal of the summary), panics, or a
//! step is left: start-up recovery asks then ([`crate::offload::ask_pending`]).

use earshot_core::asr::CancelToken;
use earshot_core::identity::EntityId;

use crate::Services;
use crate::after_watch::AfterWork;
use crate::backends::ModelDir;
use crate::offload::{ComputersOnly, ask_computers, clear_ask_pending, mark_ask_pending};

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
/// docs).
#[must_use]
pub fn production_work_asking(
    models: &ModelDir,
    plan: &InPersonPlan,
    writers: ComputersOnly,
) -> CleanupWork {
    asking(production_work(models, plan), writers)
}

/// `work` with the production summary step over `writers`.
pub(crate) fn asking(work: CleanupWork, writers: ComputersOnly) -> CleanupWork {
    asking_with(
        work,
        Box::new(move |svc, meeting, cancel, case| match case {
            AskCase::Ask => {
                let run = ask_computers(svc, meeting, &writers, cancel);
                // Ran: its run record is the account from here (a stop during the ask itself
                // ends that run cancelled, and says so).
                let _ = clear_ask_pending(svc, meeting);
                run
            }
            AskCase::PassFailed => {
                let _ = clear_ask_pending(svc, meeting);
                None
            }
            AskCase::StepLeft => None,
        }),
    )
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
