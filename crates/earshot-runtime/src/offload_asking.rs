//! A device that writes no summary itself asks its computers (T10.9a, PLAN D19): the phone.
//!
//! - [`ComputersOnly`] is the order's writers for such a device: every writer step is skipped
//!   ([`SkipReason::NotChosen`]) and nothing is ever built, so no local model, endpoint or agent
//!   CLI can run through it; a computer step looks the device up with [`choose_device_within`],
//!   the whole lookup, every redirect hop included, bounded by [`PEER_LOOKUP_LIMIT`] of time awake
//!   (a peer lookup that hangs must not hang the summary step). A cancel heard during the lookup
//!   writes no request.
//! - [`ask_computers`] runs the stored order's computer steps only, read when the summary is
//!   due. An order with no computer step runs nothing: no run record, no request, no summary,
//!   so the meeting shows no run note.
//! - [`AskingHost`] is the sync thread's offload host for such a device: a hand-back of an order
//!   run goes on with the same writers on a thread of its own under the meeting's lease, a
//!   request asked before the order of writers is settled, and a request addressed to this
//!   device is declined [`reason::NO_WRITER`].
//!
//! A meeting kept on its device keeps today's rule: computer steps are asked, and a helper writes
//! only with its own local model, else declines (`kept_local_no_model`).
//!
//! T10.10 (the phone's online service) is its own named path: nothing here may build a writer
//! (pinned by `offload_asking_builds_no_writer` and the scan of this file).

use std::sync::Arc;
use std::time::Duration;

use earshot_core::asr::CancelToken;
use earshot_core::identity::{DeviceId, EntityId};
use earshot_core::model::SummaryRequest;

use super::{
    Continuation, ContinueAnswer, OffloadChoice, OffloadHost, WriteHere, decide, decline, reason,
};
use crate::services::MeetingJob;
use crate::summary_order::run::{
    Built, RunOutcome, RunPlan, RunStart, StepWriters, run_summary_order,
};
use crate::summary_order::{OrderStep, SummaryOrder, WriterStep};
use crate::summary_step::SkipReason;
use crate::sync::{PresenceListener, SyncClient, SyncVault};
use crate::{RuntimeError, Services};

/// How long a computer step's peer lookup may take, at most, in time awake (a judgement: one
/// small presence request, given at most the time left, each redirect hop the same).
pub const PEER_LOOKUP_LIMIT: Duration = Duration::from_secs(30);

/// The time left of `limit` from now on `clock`: what each request of a bounded lookup is given.
fn time_left(limit: Duration, clock: &earshot_proc::AwakeClock) -> crate::sync::TimeLeft {
    let (clock, begun) = (clock.clone(), clock.now());
    Arc::new(move || limit.saturating_sub(clock.since(begun)))
}

/// [`super::choose_device_now`] bounded by `limit` on `clock`: every hop of its request is given
/// at most the time left, read again before each hop (nothing goes out once it has come), telling `heard` what the presence it read says
/// of each device (the phone's names for its banner).
#[must_use]
pub fn choose_device_within(
    services: &Services,
    vault: Arc<dyn SyncVault>,
    device: DeviceId,
    limit: Duration,
    clock: &earshot_proc::AwakeClock,
    heard: Option<&PresenceListener>,
) -> OffloadChoice {
    let left = time_left(limit, clock);
    let sync_on = crate::sync::sync_settings(&services.store()).is_ok_and(|s| s.on);
    if !sync_on || !vault.has().unwrap_or(false) {
        return decide(Some(device), None, false);
    }
    let peers = SyncClient::new(services.clone(), vault)
        .map(|c| c.with_request_limit(left))
        .and_then(|c| c.peers());
    match peers {
        Ok(peers) => {
            if let Some(heard) = heard {
                let said: Vec<_> = peers.iter().filter_map(crate::sync::Peer::heard).collect();
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| heard(&said)));
            }
            decide(Some(device), Some(&peers), false)
        }
        Err(_) => decide(Some(device), None, true),
    }
}

/// The order's writers for a device that writes no summary itself (module docs).
#[derive(Clone)]
pub struct ComputersOnly {
    vault: Arc<dyn SyncVault>,
    heard: Option<PresenceListener>,
    clock: earshot_proc::AwakeClock,
    limit: Duration,
}

impl ComputersOnly {
    /// Writers over `vault`, telling `heard` what each lookup's presence says.
    #[must_use]
    pub fn new(vault: Arc<dyn SyncVault>, heard: Option<PresenceListener>) -> Self {
        Self {
            vault,
            heard,
            clock: earshot_proc::AwakeClock::system(),
            limit: PEER_LOOKUP_LIMIT,
        }
    }

    /// These writers with each lookup bounded by `limit` on `clock` (tests move a hand clock).
    #[must_use]
    pub fn bounded_by(mut self, limit: Duration, clock: earshot_proc::AwakeClock) -> Self {
        self.limit = limit;
        self.clock = clock;
        self
    }
}

impl std::fmt::Debug for ComputersOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputersOnly")
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl StepWriters for ComputersOnly {
    /// Never a service: every writer step is not chosen here.
    fn writer(&self, _services: &Services, _step: WriterStep) -> Built {
        Built::Skip(SkipReason::NotChosen)
    }

    fn computer(&self, services: &Services, device: DeviceId) -> OffloadChoice {
        choose_device_within(
            services,
            Arc::clone(&self.vault),
            device,
            self.limit,
            &self.clock,
            self.heard.as_ref(),
        )
    }
}

/// The computer steps of `order`, in order; `None` when it holds none.
#[must_use]
pub fn computer_steps(order: &SummaryOrder) -> Option<SummaryOrder> {
    let steps: Vec<OrderStep> = order
        .steps()
        .iter()
        .copied()
        .filter(|s| matches!(s, OrderStep::Computer(_)))
        .collect();
    if steps.is_empty() {
        return None;
    }
    SummaryOrder::new(steps).ok()
}

/// A run of `meeting`'s summary that only asks computers (module docs): the stored order, read
/// now, its computer steps only, under the meeting's lease (taken here: the caller holds none).
/// `None` when the order holds no computer step: nothing is written, asked or recorded.
#[must_use]
pub fn ask_computers(
    services: &Services,
    meeting: EntityId,
    writers: &ComputersOnly,
    cancel: &CancelToken,
) -> Option<RunOutcome> {
    let order = match crate::summary_order::summary_order(&services.store()) {
        Ok((order, _)) => computer_steps(&order)?,
        Err(e) => return Some(RunOutcome::from_error(e)),
    };
    let _lease = match services.lease_meeting_alone(meeting, MeetingJob::Processing) {
        Ok(lease) => lease,
        Err(e) => return Some(RunOutcome::from_error(e)),
    };
    Some(run_summary_order(
        services,
        meeting,
        RunStart::Order(order),
        &plan(writers),
        cancel,
    ))
}

fn plan(writers: &ComputersOnly) -> RunPlan<'_> {
    RunPlan {
        writers,
        local_not_now: &|| false,
        order: None,
    }
}

/// How the host starts a thread (a seam: tests make it fail).
pub type Spawn = fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// The name of a continuation's thread.
pub const CONTINUE_THREAD: &str = "earshot-summary-continue";

/// The offload host of a device that writes no summary itself (module docs).
pub struct AskingHost {
    services: Arc<dyn Fn() -> Option<Services> + Send + Sync>,
    writers: ComputersOnly,
    spawn: Spawn,
}

impl AskingHost {
    /// A host over the store `services` gives once open (`None` while it is not: a hand-back is
    /// then refused and handed again), asking with `writers`, its threads started by `spawn`.
    #[must_use]
    pub fn new(
        services: Arc<dyn Fn() -> Option<Services> + Send + Sync>,
        writers: ComputersOnly,
        spawn: Spawn,
    ) -> Self {
        Self {
            services,
            writers,
            spawn,
        }
    }
}

impl OffloadHost for AskingHost {
    fn continue_run(&self, job: WriteHere) -> ContinueAnswer {
        let Continuation::Order { word } = job.continuation else {
            // A request asked before the order of writers: this device has no writer to write it.
            return ContinueAnswer::Settled;
        };
        let Some(services) = (self.services)() else {
            return ContinueAnswer::Refused;
        };
        // Taken here, never waited for: a meeting in use refuses, and the next step hands it again.
        let Ok(lease) = services.lease_meeting_alone(job.meeting, MeetingJob::Processing) else {
            return ContinueAnswer::Refused;
        };
        let writers = self.writers.clone();
        let started = (self.spawn)(
            CONTINUE_THREAD,
            Box::new(move || {
                let _lease = lease;
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_summary_order(
                        &services,
                        job.meeting,
                        RunStart::Continue {
                            request: job.request,
                            word,
                        },
                        &plan(&writers),
                        &CancelToken::new(),
                    )
                }));
            }),
        );
        if started.is_ok() {
            ContinueAnswer::Started
        } else {
            ContinueAnswer::Refused
        }
    }

    /// Declined: this device writes no summary for another.
    fn write_for(&self, request: SummaryRequest) {
        if let Some(services) = (self.services)() {
            let _: Result<bool, RuntimeError> = decline(&services, request.id, reason::NO_WRITER);
        }
    }

    fn writing(&self) -> Vec<EntityId> {
        Vec::new()
    }

    fn cancel_writing(&self, _request: EntityId) {}
}

#[cfg(test)]
#[path = "offload_asking_tests.rs"]
mod tests;
