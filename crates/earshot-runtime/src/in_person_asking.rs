//! The phone's cleanup that asks a computer to write the meeting's summary (T10.9a): the work of
//! [`super::production_work`], whose final pass runs no summary writer, then
//! [`crate::offload::ask_computers`] once the final pass has stored its transcript. The writers
//! are [`ComputersOnly`]: they can build no local or online writer (pinned by
//! `in_person_asking_builds_no_writer` and a scan of this file). T10.10's online service is a path
//! of its own.

use crate::after_watch::AfterWork;
use crate::backends::ModelDir;
use crate::host::HostStep;
use crate::offload::{ComputersOnly, ask_computers};

use super::{CleanupWork, InPersonPlan, production_work};

/// [`production_work`] whose summary step asks the computers of the stored order (module docs).
#[must_use]
pub fn production_work_asking(
    models: &ModelDir,
    plan: &InPersonPlan,
    writers: ComputersOnly,
) -> CleanupWork {
    asking(production_work(models, plan), writers)
}

/// `work` with its final pass followed by the ask (a seam: tests give fake work).
pub(crate) fn asking(work: CleanupWork, writers: ComputersOnly) -> CleanupWork {
    let CleanupWork {
        speakers,
        retranscribe,
        fallbacks,
    } = work;
    let speakers: AfterWork = Box::new(move |svc, outcome, cancel, progress| {
        let mut host = speakers(svc, outcome, cancel, progress);
        // Only after a final pass that stored its transcript (a request counts its segments),
        // never once the cleanup was stopped.
        if host.post.is_err() || cancel.is_cancelled() {
            return host;
        }
        progress(HostStep::SummaryStarting);
        if let Some(run) = ask_computers(svc, outcome.meeting, &writers, cancel) {
            host.summary = run.summary;
            host.offload = run.offload;
            host.steps = run.steps;
        }
        host
    });
    CleanupWork {
        speakers,
        retranscribe,
        fallbacks,
    }
}
