//! The in-person meeting driver (T10.4j): one in-person meeting (one mic track, no canceller,
//! single-track diarisation) from its model choice to the end of its cleanup, on the host's
//! production paths. The phone (T10.4) wires its capture and readings into it; everything here
//! is tested on the host with replays and fakes.
//!
//! 1. **The plan** ([`plan_for_meeting`], its rule [`plan_in_person`]): the host's model
//!    ([`crate::host::choose_model`]), then T10.4b's [`choose_in_person`] on the device's readings
//!    over the backend's installed ladder, with the core count from
//!    [`std::thread::available_parallelism`]. A model the plan needs and does not find is a typed
//!    refusal ([`is_models_refusal`]); nothing records.
//! 2. **The recording** ([`start_in_person`], [`run_session`]): `start_live` on a mic-only source
//!    (the room: no reference track, so no canceller), the plan's model and threads reaching the
//!    live factory ([`live_factory_with_threads`]), no provisional words (the owner, 2026-11-28:
//!    no live words while recording on the phone), then the host loop to `Ended`.
//! 3. **The cleanup** ([`cleanup`]): T10.4b's [`CleanupScheduler`] over the device's
//!    [`Capacity`], each step under T10.4i's watch ([`run_after_watched`]): speakers first (the
//!    final pass through [`crate::host::after_meeting`] with no summary; summaries on the phone
//!    are T10.4a), then a re-transcription only when the live words came from a model the rule
//!    stepped down from the chosen one, and then with the chosen model ([`Retranscription`]).
//!    When the live model is the chosen model it is skipped, because D20 makes a same-model
//!    re-decode identical (decided by the coordinator under the owner's delegation,
//!    2026-11-29). A meeting whose live work already stalled is left before any step
//!    ([`left_unprocessed`]). A step that stops answering is left and its thread never joined,
//!    so the next meeting is never held back by it.
//!
//! Needs the `engines` feature.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use earshot_core::asr::BackendKind;
use earshot_core::capture::AudioSource;
use earshot_proc::AwakeClock;

use crate::after_watch::{
    AfterBounds, AfterWork, LeftUnprocessed, MeetingCancel, left_unprocessed, run_after_watched,
};
use crate::backends::{Accelerator, EvidenceLoader, ModelDir, asr_model};
use crate::host::{
    self, AfterMeeting, DEFAULT_LANGUAGES, HostOutcome, HostPost, HostStep, ModelChoice,
    ModelSource, SkipReason,
};
use crate::in_person::{
    Capacity, CleanupAction, CleanupOutcome, CleanupScheduler, CleanupStep, DeadlineClock,
    InPersonChoice, InPersonInputs, RunReport, choose_in_person,
};
use crate::live::{LiveAsrFactory, LiveConfig, LiveOutcome, LiveSession, RuntimeEvent, start_live};
use crate::power::{PowerSource, PowerSupply};
use crate::thermal::{ThermalSource, ThermalState};
use crate::{RuntimeError, Services, os_seeded_rng};

/// The device's readings the driver asks for: at the start (the plan) and through the cleanup
/// (its capacity).
pub trait Readings: Send + Sync {
    /// How hot the device runs.
    fn thermal(&self) -> ThermalState;
    /// Where the power comes from.
    fn power(&self) -> PowerSupply;
    /// The largest live backlog of any meeting recording now (zero when none records).
    fn live_backlog(&self) -> Duration {
        Duration::ZERO
    }
}

/// [`Readings`] from a [`ThermalSource`] and a [`PowerSource`] (the phone's `PhoneThermal` and
/// `PhonePower`), with no meeting recording beside the cleanup.
pub struct DeviceReadings<T, P> {
    /// The thermal state.
    pub thermal: T,
    /// The power supply.
    pub power: P,
}

impl<T: ThermalSource, P: PowerSource> Readings for DeviceReadings<T, P> {
    fn thermal(&self) -> ThermalState {
        self.thermal.state()
    }

    fn power(&self) -> PowerSupply {
        self.power.supply()
    }
}

/// Why no re-transcription is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRetranscription {
    /// The live words came from the chosen model: D20 makes a re-decode with it identical.
    SameModel,
}

/// The re-transcription a meeting wants after its final pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retranscription {
    /// With this model (the chosen one the live model was stepped down from).
    With(String),
    /// None, for this reason.
    Skipped(NoRetranscription),
}

/// What an in-person meeting runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InPersonPlan {
    /// The host's model (before the in-person rule) and where it came from.
    pub chosen: ModelChoice,
    /// Where [`InPersonPlan::chosen`] came from.
    pub source: ModelSource,
    /// The live model, its threads and why it differs from the chosen one.
    pub live: InPersonChoice,
    /// The re-transcription after the final pass.
    pub retranscription: Retranscription,
    /// Accelerators to try, best first.
    pub order: Vec<Accelerator>,
}

/// The plan's rule (module docs), pure: `chosen` is the host's model, `ladder` the backend's
/// installed models best first.
#[must_use]
pub fn plan_in_person(
    chosen: ModelChoice,
    source: ModelSource,
    ladder: &[&str],
    order: Vec<Accelerator>,
    (thermal, power): (ThermalState, PowerSupply),
    cores: usize,
) -> InPersonPlan {
    // The phone runs on the CPU (PLAN: CPU on Android): a model not from the check runs there.
    let backend = chosen.backend.unwrap_or(BackendKind::Cpu);
    let live = choose_in_person(&InPersonInputs {
        thermal,
        power,
        // Zero at the start: nothing is decoding yet.
        backlog: Duration::ZERO,
        backend,
        cores,
        ladder,
        chosen: &chosen.model,
    });
    let retranscription = if live.steps_down > 0 {
        Retranscription::With(chosen.model.clone())
    } else {
        Retranscription::Skipped(NoRetranscription::SameModel)
    };
    InPersonPlan {
        chosen,
        source,
        live,
        retranscription,
        order,
    }
}

/// Whether every file of transcription model `model` is in `models`.
fn installed(models: &ModelDir, model: &str) -> bool {
    asr_model(model).is_ok_and(|m| m.files().iter().all(|f| models.require(f).is_ok()))
}

/// The plan of a meeting starting now (module docs, step 1): the host's model from `services`'
/// store, the rule on `readings`, and every model the meeting will load checked present.
///
/// # Errors
/// A store error; a refusal for a model the plan needs and does not find
/// ([`is_models_refusal`]).
pub fn plan_for_meeting(
    services: &Services,
    models: &ModelDir,
    readings: &dyn Readings,
) -> Result<InPersonPlan, RuntimeError> {
    let (chosen, source) = {
        let store = services.store();
        host::choose_model(None, &store, models, DEFAULT_LANGUAGES)?
    };
    let order = chosen.order(&host::settled_order());
    let backend = chosen.backend.unwrap_or(BackendKind::Cpu);
    let ladder: Vec<&str> = crate::model_check::candidates(backend, DEFAULT_LANGUAGES)
        .into_iter()
        .filter(|m| installed(models, m))
        .collect();
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let plan = plan_in_person(
        chosen,
        source,
        &ladder,
        order,
        (readings.thermal(), readings.power()),
        cores,
    );
    host::require_models(models, &plan.live.model, true)?;
    if let Retranscription::With(model) = &plan.retranscription {
        host::require_models(models, model, true)?;
    }
    Ok(plan)
}

/// Whether `error` is the refusal of a meeting whose models are not all present (unknown,
/// missing or an incomplete copy): the host tells the user to download the models.
#[must_use]
pub fn is_models_refusal(error: &RuntimeError) -> bool {
    matches!(
        error,
        RuntimeError::ModelMissing { .. }
            | RuntimeError::ModelIncomplete { .. }
            | RuntimeError::UnknownModel(_)
    )
}

/// Live transcription of `model` with `threads` CPU threads per track, and the speaker windows
/// computed during the meeting ([`host::live_factory`] with the in-person rule's threads).
pub fn live_factory_with_threads(
    services: &Services,
    models: &ModelDir,
    model: &str,
    order: &[Accelerator],
    threads: NonZeroUsize,
) -> LiveAsrFactory {
    let loader = Arc::new(EvidenceLoader {
        threads: Some(threads),
        live_tracks: None,
    });
    let factory = crate::backends::live_asr_factory_with_threads(
        loader,
        models.clone(),
        model.to_owned(),
        order.to_vec(),
        host::ONNX_ACCELERATOR,
        Arc::clone(&services.clock),
        os_seeded_rng(),
        Some(threads),
    );
    crate::backends::with_live_speakers(
        factory,
        models.clone(),
        host::ONNX_ACCELERATOR,
        crate::post::PostConfig::default().diarization,
    )
}

/// Makes the live factory of a plan: [`live_factory_with_threads`] in production; tests record
/// what reached it.
pub type FactoryFn<'a> = &'a dyn Fn(&InPersonPlan) -> Option<LiveAsrFactory>;

/// Starts the recording of an in-person meeting (module docs, step 2): `source` must be mic-only.
///
/// # Errors
/// [`RuntimeError::Internal`] for a source with a reference track; as `start_live`.
pub fn start_in_person<S>(
    source: S,
    services: &Services,
    plan: &InPersonPlan,
    config: LiveConfig,
    factory: FactoryFn<'_>,
) -> Result<LiveSession, RuntimeError>
where
    S: AudioSource + Send + 'static,
    S::Error: std::fmt::Debug,
{
    if source.session().reference.is_some() {
        return Err(RuntimeError::Internal(
            "an in-person meeting records the microphone only",
        ));
    }
    let config = LiveConfig {
        previews: None,
        ..config
    };
    start_live(
        source,
        services.clone(),
        config,
        factory(plan),
        os_seeded_rng(),
    )
}

/// How long the host loop waits for an event before it asks `stop` again.
pub const EVENT_WAIT: Duration = Duration::from_millis(100);

/// The host loop (module docs, step 2): hands each event to `on_event` until `Ended`, asking
/// `stop` before every event and requesting the stop once when it says so.
///
/// # Errors
/// As [`LiveSession::wait`].
pub fn run_session(
    mut session: LiveSession,
    stop: &dyn Fn() -> bool,
    on_event: &mut dyn FnMut(&RuntimeEvent),
) -> Result<LiveOutcome, RuntimeError> {
    let events = session.take_events();
    let mut stopped = false;
    if let Some(events) = events {
        loop {
            if !stopped && stop() {
                session.request_stop();
                stopped = true;
            }
            match events.recv_timeout(EVENT_WAIT) {
                Ok(event) => {
                    let ended = matches!(event, RuntimeEvent::Ended(_));
                    on_event(&event);
                    if ended {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    session.wait()
}

/// The work of the cleanup's steps (production: [`production_work`]).
pub struct CleanupWork {
    /// The final pass.
    pub speakers: AfterWork,
    /// A re-transcription run, made for each run.
    pub retranscribe: Box<dyn Fn() -> AfterWork + Send>,
}

/// The production work of `plan`'s cleanup: the final pass with the live model and no summary,
/// a re-transcription with the plan's re-transcription model.
#[must_use]
pub fn production_work(models: &ModelDir, plan: &InPersonPlan) -> CleanupWork {
    let (m, live, order) = (models.clone(), plan.live.model.clone(), plan.order.clone());
    let speakers: AfterWork = Box::new(move |svc, outcome, cancel, progress| {
        host::after_meeting(
            svc,
            outcome,
            &AfterMeeting {
                models: &m,
                model: &live,
                order: &order,
                post: true,
                whole_pass: false,
                summary: None,
                no_summary: SkipReason::NotRequested,
                post_cancel: cancel,
                summary_cancel: cancel,
                offload: None,
                order_run: None,
            },
            progress,
        )
    });
    let chosen = match &plan.retranscription {
        Retranscription::With(model) => model.clone(),
        Retranscription::Skipped(_) => plan.chosen.model.clone(),
    };
    let (m, order) = (models.clone(), plan.order.clone());
    let retranscribe = Box::new(move || -> AfterWork {
        let (m, chosen, order) = (m.clone(), chosen.clone(), order.clone());
        Box::new(move |svc, outcome, cancel, progress| {
            let run = crate::edit::Retranscribe {
                models: &m,
                model: &chosen,
                order: &order,
                cancel,
            };
            retranscribed(crate::edit::retranscribe(
                svc,
                outcome.meeting,
                &run,
                progress,
            ))
        })
    });
    CleanupWork {
        speakers,
        retranscribe,
    }
}

/// A re-transcription's result as the outcome the watch hands back.
#[must_use]
pub fn retranscribed(result: Result<crate::edit::Retranscribed, RuntimeError>) -> HostOutcome {
    match result {
        Ok(r) => HostOutcome {
            missing_tracks: r.missing_tracks,
            post: Ok(r.post),
            ..HostOutcome::not_started(RuntimeError::Internal("unused"))
        },
        Err(e) => HostOutcome::not_started(e),
    }
}

/// How the cleanup waits and watches.
#[derive(Debug, Clone)]
pub struct CleanupClocks {
    /// The watch of each step.
    pub bounds: AfterBounds,
    /// The watch's clock (time awake).
    pub awake: AwakeClock,
    /// The deadline's clock (counts time asleep).
    pub deadline: DeadlineClock,
    /// How long the cleanup waits before asking the scheduler again.
    pub poll: Duration,
}

impl Default for CleanupClocks {
    fn default() -> Self {
        Self {
            bounds: AfterBounds::default(),
            awake: AwakeClock::system(),
            deadline: DeadlineClock::system(),
            poll: Duration::from_secs(1),
        }
    }
}

/// What the cleanup did.
#[derive(Debug)]
pub struct CleanupReport {
    /// The meeting was left before any step because its live work stalled.
    pub left_before: Option<LeftUnprocessed>,
    /// The final pass's outcome (`None`: not run, or left by the watch).
    pub speakers: Option<HostOutcome>,
    /// How the scheduler ended (`None` when left before any step).
    pub outcome: Option<CleanupOutcome>,
    /// Why no re-transcription was wanted (`None`: one was wanted).
    pub skipped: Option<NoRetranscription>,
    /// How many re-transcription runs started.
    pub runs: usize,
}

/// How a step's outcome reads to the scheduler: left by the watch or failed, cancelled, or done.
fn report_of(host: Option<&HostOutcome>) -> RunReport {
    match host.map(|h| &h.post) {
        Some(Ok(HostPost::Done(_) | HostPost::NothingToProcess)) => RunReport::Completed,
        Some(Ok(HostPost::Cancelled { .. })) => RunReport::Cancelled,
        _ => RunReport::Failed,
    }
}

/// The cleanup of an in-person meeting (module docs, step 3). Blocks until the scheduler is done;
/// a step that stops answering is left, never joined.
pub fn cleanup(
    services: &Services,
    outcome: &LiveOutcome,
    plan: &InPersonPlan,
    work: CleanupWork,
    readings: &dyn Readings,
    clocks: &CleanupClocks,
) -> CleanupReport {
    let skipped = match &plan.retranscription {
        Retranscription::With(_) => None,
        Retranscription::Skipped(why) => Some(*why),
    };
    let mut report = CleanupReport {
        left_before: left_unprocessed(outcome),
        speakers: None,
        outcome: None,
        skipped,
        runs: 0,
    };
    if report.left_before.is_some() {
        return report;
    }
    let CleanupWork {
        speakers,
        retranscribe,
    } = work;
    let mut speakers = Some(speakers);
    let mut scheduler = CleanupScheduler::new(clocks.deadline.clone(), skipped.is_none());
    // The re-transcription running now: its run, cancel, and where its result arrives.
    let mut running = None;
    loop {
        let capacity = Capacity {
            thermal: readings.thermal(),
            power: readings.power(),
            live_backlog: readings.live_backlog(),
        };
        match scheduler.next(&capacity) {
            CleanupAction::RunSpeakers => {
                let Some(after) = speakers.take() else {
                    scheduler.finished(CleanupStep::Speakers, RunReport::Failed);
                    continue;
                };
                let host = run_after_watched(
                    after,
                    services,
                    outcome,
                    &MeetingCancel::new(),
                    |_: &HostStep<'_>| None::<()>,
                    (clocks.bounds, &clocks.awake),
                    &|()| {},
                );
                scheduler.finished(CleanupStep::Speakers, report_of(host.as_ref()));
                report.speakers = host;
            }
            CleanupAction::RunRetranscription { run, cancel } => {
                report.runs += 1;
                let meeting_cancel = MeetingCancel::new();
                let (tx, rx) = mpsc::channel();
                let (svc, out, mc, after) = (
                    services.clone(),
                    outcome.clone(),
                    meeting_cancel.clone(),
                    retranscribe(),
                );
                let (bounds, awake) = (clocks.bounds, clocks.awake.clone());
                let spawned = std::thread::Builder::new()
                    .name("earshot-in-person-retranscribe".into())
                    .spawn(move || {
                        let host = run_after_watched(
                            after,
                            &svc,
                            &out,
                            &mc,
                            |_: &HostStep<'_>| None::<()>,
                            (bounds, &awake),
                            &|()| {},
                        );
                        let _ = tx.send(report_of(host.as_ref()));
                    });
                if spawned.is_err() {
                    scheduler.finished(CleanupStep::Retranscription(run), RunReport::Failed);
                    continue;
                }
                running = Some((run, cancel, meeting_cancel, rx));
            }
            CleanupAction::Wait => {
                let Some((run, cancel, meeting_cancel, rx)) = &running else {
                    std::thread::sleep(clocks.poll);
                    continue;
                };
                // The scheduler cancels its token; the run hears it through the meeting's.
                if cancel.is_cancelled() {
                    meeting_cancel.cancel();
                }
                match rx.recv_timeout(clocks.poll) {
                    Ok(done) => {
                        scheduler.finished(CleanupStep::Retranscription(*run), done);
                        running = None;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        scheduler.finished(CleanupStep::Retranscription(*run), RunReport::Failed);
                        running = None;
                    }
                }
            }
            CleanupAction::Done(done) => {
                report.outcome = Some(done);
                return report;
            }
        }
    }
}

#[cfg(test)]
#[path = "in_person_meeting_tests.rs"]
mod tests;
