//! The phone's cleanup that asks a computer to write the meeting's summary (T10.9a): the work of
//! [`super::production_work`], whose final pass runs no summary writer, plus a summary step of
//! its own, [`crate::offload::ask_computers`]. The cleanup runs it once its scheduler is done:
//! after a re-transcription completed or was dropped (so the request counts the transcript the
//! meeting keeps), only after a final pass that completed, never once stopped, and with the
//! meeting's queue place already ended (a newer meeting's final pass never waits behind a peer
//! lookup). The writers are [`ComputersOnly`]: they can build no local or online writer (pinned
//! by `offload_asking_builds_no_writer` and a scan of this file). T10.10's online service is a
//! path of its own.

use earshot_core::asr::CancelToken;
use earshot_core::identity::EntityId;

use crate::Services;
use crate::backends::ModelDir;
use crate::offload::{ComputersOnly, ask_computers};

use super::{CleanupWork, InPersonPlan, production_work};

/// What the cleanup's summary step did: the run's outcome.
pub type AskOutcome = crate::summary_order::run::RunOutcome;

/// The cleanup's summary step: the meeting, and the cleanup's stop token as its cancel. `None`
/// when nothing was asked.
pub(crate) type Ask =
    Box<dyn FnOnce(&Services, EntityId, &CancelToken) -> Option<AskOutcome> + Send>;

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
        Box::new(move |svc, meeting, cancel| ask_computers(svc, meeting, &writers, cancel)),
    )
}

/// `work` with the summary step `ask` (a seam: tests watch when it runs).
pub(crate) fn asking_with(mut work: CleanupWork, ask: Ask) -> CleanupWork {
    work.ask = Some(ask);
    work
}
