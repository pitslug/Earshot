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
//! The phone moves on from an unclaimed computer (T10.9c, docs/sync-spec.md 10.1): a computer
//! step is asked even when the computer looks offline ([`decide_asking`], presence at most
//! [`ASKING_PRESENCE_MAX_AGE`] old), and its request is left open for a claim for
//! [`super::ASKING_CLAIM_WITHIN_MS`], or on the run's last step (no later step these writers
//! could run, [`AskWriters::could_run`]) for [`super::ASKING_LAST_STEP_OPEN_MS`], by this
//! device's clock from when the request reached the relay, acting only after a tick that pulled
//! to the end; unclaimed by then, the asker's offload step withdraws it and hands the run back
//! (the next step, or the end with no summary), because [`AskingHost`] says it writes no summary
//! itself ([`OffloadHost::writes_no_summary_itself`]). A claimed last step is held to its 7 days
//! whatever the helper's presence says. A relay out of reach, or an online endpoint out of reach
//! while the relay is too ([`StepWriters::holds_when_offline`],
//! [`StepWriters::relay_unreachable`]), holds the run: it ends with that step not tried and the
//! ask marked pending in the same transaction, and [`AskingHost`] asks again after the next tick
//! the relay answers. An endpoint down while the relay answers is a failure that moves on. While the run is handed
//! back its record still waits, so start-up recovery asks nothing meanwhile
//! ([`RunStart::OrderOnce`]). The phone acts on these timers only when a pass runs (its screen's
//! sync thread, or the background pass, which Android delays under Doze).
//!
//! A meeting kept on its device keeps today's rule: computer steps are asked, and a helper writes
//! only with its own local model, else declines (`kept_local_no_model`).
//!
//! T10.10 (the phone's online service) is its own named path, `offload::ComputersAndOnline`
//! (`offload_online.rs`): nothing here may build a writer (pinned by
//! `offload_asking_builds_no_writer` and the scan of this file). The ask, its recovery and the
//! host take any [`AskWriters`], so the phone hands them that path's writers.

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

/// The oldest presence a device that writes no summary itself still asks a computer on when
/// that computer looks offline (T10.9c review: 30 days, a judgement): a computer that turned
/// sync off, was uninstalled or has not been seen for longer moves on at once, as not offering.
pub const ASKING_PRESENCE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long a computer step's peer lookup may take, at most, in time awake (a judgement: one
/// small presence request, given at most the time left, each redirect hop the same).
pub const PEER_LOOKUP_LIMIT: Duration = Duration::from_secs(30);

/// The time left of `limit` from now on `clock`: what each request of a bounded lookup is given.
pub(super) fn time_left(
    limit: Duration,
    clock: &earshot_proc::AwakeClock,
) -> crate::sync::TimeLeft {
    let (clock, begun) = (clock.clone(), clock.now());
    Arc::new(move || limit.saturating_sub(clock.since(begun)))
}

/// [`super::choose_device_now`] bounded by `limit` on `clock`, deciding as [`decide_asking`]: every
/// hop of its request is given at most the time left, read again before each hop (nothing goes
/// out once it has come), telling `heard` what the presence it read says of each device (the
/// phone's names for its banner).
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
            decide_asking(device, &peers)
        }
        Err(_) => decide(Some(device), None, true),
    }
}

/// [`decide`] for a device that writes no summary itself (T10.9c): a computer whose presence
/// reads but says it is offline (asleep, or not sent for a while) is asked all the same when that
/// presence offers summaries with a writer and is at most [`ASKING_PRESENCE_MAX_AGE`] old (an
/// older one is not offering), and its recording flag (from before it went quiet) is not read;
/// the request then waits [`super::ASKING_CLAIM_WITHIN_MS`] (or, on the run's last
/// step, [`super::ASKING_LAST_STEP_OPEN_MS`]) for its claim. An online computer, and one with no
/// presence that reads, are decided as [`decide`] does (a computer that never said it writes
/// summaries is not asked).
#[must_use]
pub(super) fn decide_asking(device: DeviceId, peers: &[crate::sync::Peer]) -> OffloadChoice {
    let offline = peers
        .iter()
        .find(|p| p.device == device)
        .filter(|p| !p.online)
        .and_then(|p| p.presence.as_ref().map(|presence| (presence, p.age_s)));
    let Some((presence, age_s)) = offline else {
        return decide(Some(device), Some(peers), false);
    };
    let name = Some(presence.name.clone()).filter(|n| !n.is_empty());
    let why = if !presence.offers_summaries || age_s > ASKING_PRESENCE_MAX_AGE.as_secs() {
        super::Unavailable::NotOffering
    } else if let Some(writer) = presence
        .writer_kind
        .as_deref()
        .and_then(super::WriterKind::parse)
    {
        return OffloadChoice::Ask {
            device,
            name: name.unwrap_or_default(),
            writer,
        };
    } else {
        super::Unavailable::NoWriter
    };
    OffloadChoice::HereInstead { device, name, why }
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

/// The seal of [`AskWriters`]: a trait no code outside the offload module can name, so no other
/// type can implement it (T10.10a review).
pub(super) mod sealed {
    /// Implemented only by [`super::ComputersOnly`] and [`super::super::ComputersAndOnline`].
    pub trait Sealed {}
}

impl sealed::Sealed for ComputersOnly {}

/// The writers a device that writes no summary itself asks with: which steps of the stored
/// order it runs, and how each is tried ([`StepWriters`]). [`ComputersOnly`] runs its computer
/// steps only; T10.10a's [`super::ComputersAndOnline`] adds the one online service. Sealed: no
/// other type implements it (pinned by `offload_online_ask_writers_has_exactly_two_impls`).
pub trait AskWriters: sealed::Sealed + StepWriters + Send + Sync {
    /// The steps of `order` this device runs, in order; `None` when none (nothing is asked).
    fn steps(&self, order: &SummaryOrder) -> Option<SummaryOrder>;
    /// Whether `step` is one these writers could run now (T10.9c review: what makes a computer
    /// step not the last). Asked with no store lock held; builds nothing that sends.
    fn could_run(&self, services: &Services, step: OrderStep) -> bool;
}

impl AskWriters for ComputersOnly {
    fn steps(&self, order: &SummaryOrder) -> Option<SummaryOrder> {
        computer_steps(order)
    }

    /// Computers only.
    fn could_run(&self, _services: &Services, step: OrderStep) -> bool {
        matches!(step, OrderStep::Computer(_))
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

    /// The relay out of reach holds the run (T10.9c).
    fn holds_when_offline(&self) -> bool {
        true
    }

    /// One presence request to the paired relay could not reach it (the transport kind,
    /// [`crate::sync::SyncProblem::Unreachable`]), given at most the lookup's own limit and what
    /// is left of the failed step's time. Any other problem (this device removed, an update
    /// needed, the relay's own error) means the device is online with sync broken: not offline,
    /// so the step's failure moves on. With sync off, or no time left to ask, it is not offline
    /// either (nothing shows that it is).
    fn relay_unreachable(&self, services: &Services, within: Option<Duration>) -> bool {
        let limit = within.map_or(self.limit, |w| w.min(self.limit));
        let sync_on = crate::sync::sync_settings(&services.store()).is_ok_and(|s| s.on);
        if limit.is_zero() || !sync_on || !self.vault.has().unwrap_or(false) {
            return false;
        }
        matches!(
            SyncClient::new(services.clone(), Arc::clone(&self.vault))
                .map(|c| c.with_request_limit(time_left(limit, &self.clock)))
                .and_then(|c| c.peers()),
            Err(crate::sync::SyncProblem::Unreachable)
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
/// now, the steps `writers` runs ([`AskWriters::steps`]: with [`ComputersOnly`] its computer
/// steps only), under the meeting's lease (taken here: the caller holds none).
///
/// It asks at most once per meeting (T10.9a review), decided in the transaction that starts the
/// run ([`RunStart::OrderOnce`], [`crate::summary_order::run::settled_tx`]), so a summary synced in
/// just before the start is seen: nothing starts when the meeting has a current summary, a
/// request this device asked (its hand-back owns what follows), a run that waits on a computer or
/// continues after a hand-back, or a run the user's Stop ended. A run that died before its
/// request, or ended without one any other way (the app closing mid-ask, no computer reachable),
/// is asked again. A second asker meets the first's lease (refused, busy) or, after it, its
/// request. `None` when nothing was asked: no computer step, or one of those.
#[must_use]
pub fn ask_computers(
    services: &Services,
    meeting: EntityId,
    writers: &dyn AskWriters,
    cancel: &CancelToken,
) -> Option<RunOutcome> {
    let order = match crate::summary_order::summary_order(&services.store()) {
        Ok((order, _)) => writers.steps(&order)?,
        Err(e) => return Some(RunOutcome::from_error(e)),
    };
    let _lease = match services.lease_meeting_alone(meeting, MeetingJob::Processing) {
        Ok(lease) => lease,
        Err(e) => return Some(RunOutcome::from_error(e)),
    };
    let run = run_summary_order(
        services,
        meeting,
        RunStart::OrderOnce(order),
        &plan(writers),
        cancel,
    );
    (!run.settled).then_some(run)
}

fn plan(writers: &dyn AskWriters) -> RunPlan<'_> {
    RunPlan {
        writers,
        local_not_now: &|| false,
        order: None,
    }
}

// ---- an ask the cleanup did not reach (T10.9a review) ----

/// The version of a pending ask record (its whole value).
const PENDING_VERSION: u32 = 1;

/// `summary-ask-pending/<meeting>`: the meeting's cleanup will ask its computers and has not yet.
pub(crate) fn pending_ask_key(meeting: EntityId) -> crate::local::LocalKey {
    crate::local::MeetingRecord::SummaryAskPending.key(&[], meeting, &[])
}

/// Records that `meeting`'s cleanup will ask a computer for its summary (written before its final
/// pass, so no moment exists with a stored final transcript and no record).
///
/// # Errors
/// Store errors.
pub fn mark_ask_pending(services: &Services, meeting: EntityId) -> Result<(), RuntimeError> {
    crate::local::set(
        &mut services.store(),
        &pending_ask_key(meeting),
        &PENDING_VERSION.to_le_bytes(),
    )?;
    Ok(())
}

/// [`mark_ask_pending`] inside `tx` (T10.9c: written in the transaction that ends a run that could
/// not reach anyone, so no moment exists with that end and no pending ask).
///
/// # Errors
/// Store errors.
pub(crate) fn mark_ask_pending_tx(
    tx: &mut earshot_store::StoreTx<'_>,
    meeting: EntityId,
) -> Result<(), RuntimeError> {
    crate::local::set_tx(
        tx,
        &pending_ask_key(meeting),
        &PENDING_VERSION.to_le_bytes(),
    )?;
    Ok(())
}

/// Forgets `meeting`'s pending ask: it was asked, or it will not be.
///
/// # Errors
/// Store errors.
pub fn clear_ask_pending(services: &Services, meeting: EntityId) -> Result<(), RuntimeError> {
    services
        .store()
        .delete_local_value(pending_ask_key(meeting).as_str())?;
    Ok(())
}

/// Whether `meeting` has a pending ask.
///
/// # Errors
/// Store errors.
pub fn ask_is_pending(services: &Services, meeting: EntityId) -> Result<bool, RuntimeError> {
    Ok(services
        .store()
        .local_value(pending_ask_key(meeting).as_str())?
        .is_some())
}

/// What [`ask_pending`] did, by meeting count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingAsks {
    /// Asked now.
    pub asked: usize,
    /// Forgotten without asking: the meeting is gone, or [`ask_computers`] found nothing to ask
    /// (no computer step, a summary, a request of this device, or a waiting, continuing or
    /// stopped run).
    pub forgotten: usize,
    /// Kept for later: the meeting is in use here, has no final transcript yet, or was busy.
    pub kept: usize,
}

/// Start-up recovery of asks a cleanup did not reach (the process ended, the cleanup was
/// stopped, or one of its steps was left): each pending meeting that is live and reads
/// [`crate::MeetingActivity::Ready`] here (nothing records or finishes it, and its final
/// transcript is stored) goes through [`ask_computers`] with `writers`, which asks at most once
/// per meeting. A deleted meeting's record is forgotten; anything not Ready, or busy, waits for
/// the next start.
///
/// # Errors
/// Store errors listing the records or clearing one.
pub fn ask_pending(
    services: &Services,
    writers: &dyn AskWriters,
    cancel: &CancelToken,
) -> Result<PendingAsks, RuntimeError> {
    ask_pending_where(services, writers, cancel, false)
}

/// [`ask_pending`] at a later pass (T10.9c, [`OffloadHost::after_step`]): only the meetings
/// whose run already ended without reaching anyone, so a cleanup that has not asked yet (its
/// record is written as its final pass starts, before any run) is never overtaken.
fn ask_again(
    services: &Services,
    writers: &dyn AskWriters,
    cancel: &CancelToken,
) -> Result<PendingAsks, RuntimeError> {
    ask_pending_where(services, writers, cancel, true)
}

fn ask_pending_where(
    services: &Services,
    writers: &dyn AskWriters,
    cancel: &CancelToken,
    only_ended: bool,
) -> Result<PendingAsks, RuntimeError> {
    use crate::summary_order::run::{RunRecord, RunState, read};
    use earshot_core::model::MeetingRepo;
    let prefix = crate::local::MeetingRecord::SummaryAskPending.prefix();
    let meetings: Vec<EntityId> = services
        .store()
        .local_keys()?
        .iter()
        .filter(|k| k.starts_with(prefix))
        .filter_map(|k| crate::local::meeting_of(k))
        .collect();
    let mut done = PendingAsks::default();
    for meeting in meetings {
        if cancel.is_cancelled() {
            break;
        }
        let live = services
            .store()
            .meeting(meeting)?
            .is_some_and(|m| !m.meta.deleted);
        if !live {
            clear_ask_pending(services, meeting)?;
            done.forgotten += 1;
            continue;
        }
        if services.meeting_activity(meeting)? != Some(crate::MeetingActivity::Ready) {
            done.kept += 1;
            continue;
        }
        if only_ended
            && !matches!(
                read(&services.store(), meeting)?,
                RunRecord::Read(run) if run.state == RunState::Ended && run.stopped.is_none()
            )
        {
            done.kept += 1;
            continue;
        }
        match ask_computers(services, meeting, writers, cancel) {
            Some(RunOutcome {
                summary:
                    crate::summary_step::SummaryResult::Failed {
                        error: RuntimeError::MeetingBusy(_),
                        ..
                    },
                ..
            }) => done.kept += 1,
            // T10.9c: nothing could be reached; asked again at a later pass.
            Some(run) if run.not_reached => done.kept += 1,
            Some(_) => {
                clear_ask_pending(services, meeting)?;
                done.asked += 1;
            }
            None => {
                clear_ask_pending(services, meeting)?;
                done.forgotten += 1;
            }
        }
    }
    Ok(done)
}

/// What [`resume_continuations`] did, by meeting count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Resumed {
    /// Runs that went on from their own steps.
    pub resumed: usize,
    /// Left for a later start: the meeting was busy here, or its record moved on meanwhile.
    pub kept: usize,
    /// Meetings whose row or run record could not be read: left as they are, the others go on.
    pub unreadable: usize,
}

/// Start-up recovery of continuations whose thread ended before them (T10.9a review: the process
/// died inside [`AskingHost::continue_run`]'s thread after the hand-back recorded the run
/// `continuing`). Nothing else resumes one: the asker's offload step settles a request whose run
/// no longer waits on it. Each live meeting whose run reads `continuing` goes on from its own
/// steps with `writers` ([`RunStart::Resume`]) under the meeting's lease; a run that moved on (it
/// asked its next computer or ended) is no longer `continuing`, so a later start does nothing. A
/// busy meeting waits for the next start. Only a device that writes no summary itself calls it:
/// on the desktop a restart during `continuing` stays interrupted (docs/summary-order.md 4.3).
///
/// # Errors
/// Store errors listing the records. A meeting whose own row or record cannot be read is counted
/// as [`Resumed::unreadable`] and the others go on.
pub fn resume_continuations(
    services: &Services,
    writers: &dyn AskWriters,
    cancel: &CancelToken,
) -> Result<Resumed, RuntimeError> {
    use crate::summary_order::run::{RunOrigin, RunRecord, RunState, read};
    use earshot_core::model::MeetingRepo;
    let prefix = crate::local::MeetingRecord::SummaryRun.prefix();
    let meetings: Vec<EntityId> = services
        .store()
        .local_keys()?
        .iter()
        .filter(|k| k.starts_with(prefix))
        .filter_map(|k| crate::local::meeting_of(k))
        .collect();
    let mut done = Resumed::default();
    for meeting in meetings {
        if cancel.is_cancelled() {
            break;
        }
        let waiting = (|| -> Result<bool, RuntimeError> {
            let db = services.store();
            let live = db.meeting(meeting)?.is_some_and(|m| !m.meta.deleted);
            Ok(live
                && matches!(
                    read(&db, meeting)?,
                    RunRecord::Read(run)
                        if run.state == RunState::Continuing && run.origin == RunOrigin::Order
                ))
        })();
        match waiting {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => {
                done.unreadable += 1;
                continue;
            }
        }
        let Ok(_lease) = services.lease_meeting_alone(meeting, MeetingJob::Processing) else {
            done.kept += 1;
            continue;
        };
        let run = run_summary_order(services, meeting, RunStart::Resume, &plan(writers), cancel);
        if run.settled {
            done.kept += 1;
        } else {
            done.resumed += 1;
        }
    }
    Ok(done)
}

/// How the host starts a thread (a seam: tests make it fail).
pub type Spawn = fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// The name of a continuation's thread.
pub const CONTINUE_THREAD: &str = "earshot-summary-continue";

/// The name of the thread that asks again the meetings whose ask could not reach anyone
/// ([`OffloadHost::after_step`], T10.9c).
pub const ASK_AGAIN_THREAD: &str = "earshot-summary-ask-again";

/// Whether any meeting's ask is pending ([`mark_ask_pending`]).
fn any_ask_pending(services: &Services) -> bool {
    let prefix = crate::local::MeetingRecord::SummaryAskPending.prefix();
    services
        .store()
        .local_keys()
        .is_ok_and(|keys| keys.iter().any(|k| k.starts_with(prefix)))
}

/// The offload host of a device that writes no summary itself (module docs).
pub struct AskingHost {
    services: Arc<dyn Fn() -> Option<Services> + Send + Sync>,
    writers: Arc<dyn AskWriters>,
    spawn: Spawn,
    stop: CancelToken,
    /// An ask-again thread runs ([`OffloadHost::after_step`]): no second one starts.
    asking_again: Arc<std::sync::atomic::AtomicBool>,
}

impl AskingHost {
    /// A host over the store `services` gives once open (`None` while it is not: a hand-back is
    /// then refused and handed again), asking with `writers`, its threads started by `spawn`.
    #[must_use]
    pub fn new(
        services: Arc<dyn Fn() -> Option<Services> + Send + Sync>,
        writers: impl AskWriters + 'static,
        spawn: Spawn,
    ) -> Self {
        Self {
            services,
            writers: Arc::new(writers),
            spawn,
            stop: CancelToken::new(),
            asking_again: Arc::default(),
        }
    }

    /// This host with every continuation it starts cancelled by `stop` (T10.10a review: the app's
    /// exit; a continuation may now be an endpoint's request).
    #[must_use]
    pub fn stopped_by(mut self, stop: CancelToken) -> Self {
        self.stop = stop;
        self
    }
}

impl OffloadHost for AskingHost {
    fn continue_run(&self, job: WriteHere) -> ContinueAnswer {
        let Continuation::Order { word } = job.continuation else {
            // A request asked before the order of writers: this device has no writer to write it.
            return ContinueAnswer::Settled;
        };
        // Stopped (the app's exit): no continuation starts, so the run keeps waiting and the next
        // start's step hands it back again (T10.8vc). An exit landing after this check (or during
        // a continuation already running) can still end the run as cancelled: a narrow window
        // while the process is ending, accepted (T10.8vc review).
        if self.stop.is_cancelled() {
            return ContinueAnswer::Refused;
        }
        let Some(services) = (self.services)() else {
            return ContinueAnswer::Refused;
        };
        // Taken here, never waited for: a meeting in use refuses, and the next step hands it again.
        let Ok(lease) = services.lease_meeting_alone(job.meeting, MeetingJob::Processing) else {
            return ContinueAnswer::Refused;
        };
        let writers = Arc::clone(&self.writers);
        let stop = self.stop.clone();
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
                        &plan(&*writers),
                        &stop,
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

    fn could_run(&self, services: &Services, step: OrderStep) -> bool {
        self.writers.could_run(services, step)
    }

    /// After a tick the relay answered, the meetings whose ask could not reach anyone are asked
    /// again ([`ask_pending`]) on a thread of its own, one at a time, unless the app is exiting.
    fn after_step(&self, relay_answered: bool) {
        use std::sync::atomic::Ordering;
        if !relay_answered || self.stop.is_cancelled() {
            return;
        }
        let Some(services) = (self.services)() else {
            return;
        };
        if !any_ask_pending(&services) || self.asking_again.swap(true, Ordering::SeqCst) {
            return;
        }
        let (writers, stop, running) = (
            Arc::clone(&self.writers),
            self.stop.clone(),
            Arc::clone(&self.asking_again),
        );
        let started = (self.spawn)(
            ASK_AGAIN_THREAD,
            Box::new(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    ask_again(&services, &*writers, &stop)
                }));
                running.store(false, Ordering::SeqCst);
            }),
        );
        if started.is_err() {
            self.asking_again.store(false, Ordering::SeqCst);
        }
    }

    /// This device writes no summary itself: its requests wait for a claim as T10.9c says.
    fn writes_no_summary_itself(&self) -> bool {
        true
    }
}

#[cfg(test)]
#[path = "offload_asking_tests.rs"]
mod tests;
