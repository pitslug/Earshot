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
//! 2. **The recording** ([`start_meeting`], [`run_session`]): ONNX Runtime loaded for the plan's
//!    model ([`crate::host::init_onnx_for`], as every host does before a session), then
//!    `start_live` on a mic-only source (the room: no reference track, so no canceller) with the
//!    plan's live model and threads in the live factory ([`live_factory_for`]), no provisional
//!    words (the owner, 2026-11-28: no live words while recording on the phone), then the host
//!    loop to `Ended`.
//! 3. **The cleanup** ([`cleanup`]): T10.4b's [`CleanupScheduler`] over the device's
//!    [`Capacity`], each step on a thread of its own under T10.4i's watch
//!    ([`run_after_watched`]):
//!    - Speakers first: the final pass through [`crate::host::after_meeting`] with no summary
//!      (summaries on the phone are T10.4a), in the meeting's turn of the queue (T9.1l: it waits
//!      for older meetings' tickets, and marks its final pass done for newer ones).
//!    - Then, out of the queue (the meeting's place ends after the final pass), a
//!      re-transcription only when the live words came from a model the rule stepped down from
//!      the chosen one, and then with the chosen model ([`Retranscription`]): it is the desktop's
//!      Re-transcribe job run by the scheduler, and meeting jobs stay outside the queue, so a
//!      pending one never holds the next meeting's final pass for its 30 minutes. When the live
//!      model is the chosen model it is skipped, because D20 makes a same-model re-decode
//!      identical (decided by the coordinator under the owner's delegation, 2026-11-29).
//!    - A meeting whose live work already stalled is left before any step
//!      ([`left_unprocessed`]). A step that stops answering is left and its thread never joined;
//!      a step that panics is a failed step (its thread ends; the panic never reaches the
//!      caller). The caller's stop token (the app closing, the user) ends the cleanup at once,
//!      cancelling the running step without waiting for it.
//!    - Anything else that panics in the driver ends it with [`CleanupReport::panicked`]: one
//!      terminal report, always.
//!
//! Needs the `engines` feature.

use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use earshot_core::asr::{BackendKind, CancelToken};
use earshot_core::capture::AudioSource;
use earshot_proc::AwakeClock;

use crate::after_watch::{
    AfterBounds, AfterWork, LeftUnprocessed, MeetingCancel, left_unprocessed, run_after_watched,
};
use crate::backends::{Accelerator, ModelDir, WhisperLoader};
use crate::host::{
    self, AfterMeeting, DEFAULT_LANGUAGES, HostOutcome, HostPost, HostStep, ModelChoice,
    ModelSource, SkipReason, SummaryResult,
};
use crate::in_person::{
    Capacity, CleanupAction, CleanupOutcome, CleanupScheduler, CleanupStep, DeadlineClock,
    InPersonChoice, InPersonInputs, RunReport, choose_in_person,
};
use crate::live::{LiveAsrFactory, LiveConfig, LiveOutcome, LiveSession, RuntimeEvent, start_live};
use crate::meeting_queue::QueueTicket;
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
    fn live_backlog(&self) -> Duration;
}

/// Reads the largest live backlog of any meeting recording now.
pub type BacklogFn = Box<dyn Fn() -> Duration + Send + Sync>;

/// [`Readings`] from a [`ThermalSource`] (the phone's `PhoneThermal`), a [`PowerSource`]
/// (`PhonePower`) and the host's live backlog (the next meeting's, while one records beside the
/// cleanup).
pub struct DeviceReadings<T, P> {
    thermal: T,
    power: P,
    backlog: BacklogFn,
}

impl<T: ThermalSource, P: PowerSource> DeviceReadings<T, P> {
    /// Readings from `thermal`, `power` and `backlog`.
    pub fn new(thermal: T, power: P, backlog: BacklogFn) -> Self {
        Self {
            thermal,
            power,
            backlog,
        }
    }
}

impl<T: ThermalSource, P: PowerSource> Readings for DeviceReadings<T, P> {
    fn thermal(&self) -> ThermalState {
        self.thermal.state()
    }

    fn power(&self) -> PowerSupply {
        self.power.supply()
    }

    fn live_backlog(&self) -> Duration {
        (self.backlog)()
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
    /// The host's model (before the in-person rule).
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
        .filter(|m| host::require_transcription_model(models, m).is_ok())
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
    error.is_missing_models()
}

/// The live factory of `plan` (module docs, step 2): its live model with its threads on every
/// track, and the speaker windows computed during the meeting.
pub fn live_factory_for(
    services: &Services,
    models: &ModelDir,
    plan: &InPersonPlan,
) -> LiveAsrFactory {
    live_factory_for_on(host::evidence_loader, services, models, plan)
}

/// [`live_factory_for`] with the whisper loader from `make_loader` (tests record what reaches it).
pub(crate) fn live_factory_for_on<L: WhisperLoader + Send + Sync + 'static>(
    make_loader: impl FnOnce(Option<NonZeroUsize>) -> L,
    services: &Services,
    models: &ModelDir,
    plan: &InPersonPlan,
) -> LiveAsrFactory {
    host::live_factory_on(
        make_loader,
        models,
        &plan.live.model,
        &plan.order,
        Arc::clone(&services.clock),
        true,
        Some(plan.live.threads),
    )
}

/// Makes the live factory of a plan ([`start_in_person`]'s seam).
pub type FactoryFn<'a> = &'a dyn Fn(&InPersonPlan) -> Option<LiveAsrFactory>;

/// A recording started by [`start_meeting`].
#[derive(Debug)]
pub struct StartedMeeting {
    /// The session.
    pub session: LiveSession,
    /// ONNX Runtime libraries that did not load and were replaced by the CPU library (the phone
    /// has only the CPU library, so normally empty): the host says so in its own copy.
    pub library_fallbacks: Vec<Accelerator>,
}

/// Starts the recording of an in-person meeting on the production paths (module docs, step 2):
/// ONNX Runtime for the plan's model first, then [`start_in_person`] with [`live_factory_for`].
/// The meeting stores this device's UTC offset at its start ([`crate::live::UtcOffset::ThisComputer`]),
/// whatever `config` says: this is a recording funnel, as `backends::start_wasapi_session_on`.
///
/// # Errors
/// ONNX Runtime cannot be loaded (nothing records); as [`start_in_person`].
pub fn start_meeting<S>(
    source: S,
    services: &Services,
    models: &ModelDir,
    plan: &InPersonPlan,
    config: LiveConfig,
) -> Result<StartedMeeting, RuntimeError>
where
    S: AudioSource + Send + 'static,
    S::Error: std::fmt::Debug,
{
    let mut init = |on_fallback: &mut dyn FnMut(Accelerator, &RuntimeError)| {
        host::init_onnx_for(models, &plan.live.model, &plan.order, on_fallback)
    };
    // A recording on a real microphone: the meeting stores this device's UTC offset at its start
    // (T14.67, docs/sync-spec.md 18.4; the phone's in-person start, the owner 2026-11-29). Tests
    // start through `start_meeting_on`, which keeps the config's explicit offset.
    let config = LiveConfig {
        utc_offset: crate::live::UtcOffset::ThisComputer,
        ..config
    };
    start_meeting_on(source, services, plan, config, &mut init, &|p| {
        Some(live_factory_for(services, models, p))
    })
}

/// Loads ONNX Runtime, telling the caller of each library it replaced ([`start_meeting_on`]'s
/// seam: production is [`host::init_onnx_for`]).
pub(crate) type InitFn<'a> = &'a mut dyn FnMut(
    &mut dyn FnMut(Accelerator, &RuntimeError),
) -> Result<std::path::PathBuf, RuntimeError>;

/// [`start_meeting`] with ONNX Runtime loaded by `init` and the live factory from `factory`
/// (tests hear the fallbacks without a library).
pub(crate) fn start_meeting_on<S>(
    source: S,
    services: &Services,
    plan: &InPersonPlan,
    config: LiveConfig,
    init: InitFn<'_>,
    factory: FactoryFn<'_>,
) -> Result<StartedMeeting, RuntimeError>
where
    S: AudioSource + Send + 'static,
    S::Error: std::fmt::Debug,
{
    let mut library_fallbacks = Vec::new();
    init(&mut |accel, _| library_fallbacks.push(accel))?;
    let session = start_in_person(source, services, plan, config, factory)?;
    Ok(StartedMeeting {
        session,
        library_fallbacks,
    })
}

/// Starts the recording of an in-person meeting with the live factory from `factory`: `source`
/// must be mic-only. ONNX Runtime must already be loaded for a factory that loads models
/// ([`start_meeting`] does it).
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

/// The outcome a stored meeting's cleanup runs on (T10.4m: finishing a meeting whose cleanup
/// did not complete, as a recording that started again after the app stopped, or a cleanup that
/// was stopped, failed or left): `None` unless the meeting reads
/// [`MeetingActivity::Unprocessed`](crate::MeetingActivity::Unprocessed), so never while a job
/// of this process holds it (recording, processing, waiting) and never for an interrupted
/// recording that start-up recovery could not finish.
///
/// [`cleanup`] reads only an outcome's meeting, final-pass request and problems: the request
/// asks for every live Track row, ending at the stored duration, each with the options of its
/// stored stretch record when one reads (so the final pass can reuse what the live decode kept,
/// as it does after a recording), else [`TranscribeOptions::batch`], as a session that failed
/// asks; there are no problems (a stall belongs to the process it happened in). The other fields
/// are what the rows say (`reason` [`EndReason::Finished`], no device or echo facts).
///
/// # Errors
/// [`crate::edit::EditError::MeetingNotFound`] for an unknown or deleted meeting; store errors.
///
/// [`TranscribeOptions::batch`]: earshot_core::asr::TranscribeOptions::batch
/// [`EndReason::Finished`]: earshot_core::capture::EndReason::Finished
pub fn unfinished_outcome(
    services: &Services,
    meeting: earshot_core::identity::EntityId,
) -> Result<Option<LiveOutcome>, RuntimeError> {
    use earshot_core::asr::{MeetingTime, TranscribeOptions};
    use earshot_core::model::MeetingRepo;
    use earshot_core::pipeline::{FinalPassRequest, FinalPassTrack};
    match services.meeting_activity(meeting)? {
        None => return Err(crate::edit::EditError::MeetingNotFound(meeting).into()),
        Some(crate::MeetingActivity::Unprocessed) => {}
        Some(_) => return Ok(None),
    }
    let db = services.store();
    let Some(m) = db.meeting(meeting)?.filter(|m| !m.meta.deleted) else {
        return Err(crate::edit::EditError::MeetingNotFound(meeting).into());
    };
    let end = MeetingTime::from_millis(m.duration_ms.unwrap_or(0));
    let mut rows: Vec<_> = db
        .tracks(meeting)?
        .into_iter()
        .filter(|t| !t.meta.deleted)
        .collect();
    rows.sort_by_key(|t| t.kind);
    let mut tracks = Vec::with_capacity(rows.len());
    for t in &rows {
        let options = match crate::stretches::stretch_record(&db, meeting, t.kind)? {
            Some(crate::stretches::StoredStretches::Record(r)) => r.options,
            _ => TranscribeOptions::batch(),
        };
        tracks.push(FinalPassTrack {
            track: t.kind,
            track_entity: Some(t.id),
            options,
        });
    }
    Ok(Some(LiveOutcome {
        meeting,
        tracks: rows.iter().map(|t| (t.kind, t.id)).collect(),
        end,
        reason: earshot_core::capture::EndReason::Finished,
        final_pass: FinalPassRequest { end, tracks },
        audio_files: Vec::new(),
        unavailable_at_end: Vec::new(),
        problems: Vec::new(),
        echo_words_removed: 0,
        echo_locks: Vec::new(),
    }))
}

/// Loads ONNX Runtime for `plan`'s model, as [`start_meeting`] does before a recording, for a
/// cleanup with no recording before it in this process (T10.4m: finishing a stored meeting after
/// the app started again). Returns the libraries it replaced with the processor's.
///
/// # Errors
/// ONNX Runtime cannot be loaded (nothing is cleaned up).
pub fn load_onnx_for(
    models: &ModelDir,
    plan: &InPersonPlan,
) -> Result<Vec<Accelerator>, RuntimeError> {
    let mut replaced = Vec::new();
    host::init_onnx_for(models, &plan.live.model, &plan.order, &mut |accel, _| {
        replaced.push(accel);
    })?;
    Ok(replaced)
}

/// What a re-transcription run did.
#[derive(Debug)]
pub struct RunResult {
    /// Its outcome: the pass ([`HostPost`]) or the error that stopped it, and the tracks without a
    /// recording.
    pub host: HostOutcome,
    /// The meeting's summary no longer matches the new transcript (offer to summarise again).
    pub summary_stale: bool,
}

/// One re-transcription run.
pub type RunWork = Box<
    dyn FnOnce(&Services, &LiveOutcome, &CancelToken, &mut dyn FnMut(HostStep<'_>)) -> RunResult
        + Send,
>;

/// The work of the cleanup's steps. Outside the runtime it is built only by [`production_work`],
/// whose final pass runs no summary writer (T10.4: summaries on the phone are T10.4a), so a host
/// that cleans up an in-person meeting cannot hand it one: its fields are the crate's.
pub struct CleanupWork {
    /// The final pass.
    pub(crate) speakers: AfterWork,
    /// A re-transcription run, made for each run.
    pub(crate) retranscribe: Box<dyn Fn() -> RunWork + Send>,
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
    let retranscribe = Box::new(move || -> RunWork {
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

/// A re-transcription's result as a [`RunResult`]: no summary ran (a re-transcription writes
/// none), and an error stops the pass.
#[must_use]
pub fn retranscribed(result: Result<crate::edit::Retranscribed, RuntimeError>) -> RunResult {
    let (missing_tracks, post, summary_stale) = match result {
        Ok(r) => (r.missing_tracks, Ok(r.post), r.summary_stale),
        Err(e) => (Vec::new(), Err(e), false),
    };
    let host = HostOutcome {
        missing_tracks,
        post,
        summary: SummaryResult::Skipped {
            reason: SkipReason::NotRequested,
        },
        ..HostOutcome::not_started(RuntimeError::Internal("replaced"))
    };
    RunResult {
        host,
        summary_stale,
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
    /// How long the cleanup waits before asking the scheduler or the stop token again.
    pub poll: Duration,
    /// Starts a step's thread ([`spawn_step_thread`]; tests make it fail).
    pub spawn: StepSpawn,
}

/// Starts a cleanup step's thread.
pub type StepSpawn = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// The production [`StepSpawn`]: a thread named `earshot-in-person-cleanup`.
///
/// # Errors
/// The thread could not be started.
pub fn spawn_step_thread(body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("earshot-in-person-cleanup".into())
        .spawn(body)
        .map(drop)
}

impl Default for CleanupClocks {
    fn default() -> Self {
        Self {
            bounds: AfterBounds::default(),
            awake: AwakeClock::system(),
            deadline: DeadlineClock::system(),
            poll: Duration::from_secs(1),
            spawn: spawn_step_thread,
        }
    }
}

/// What the cleanup did.
#[derive(Debug)]
pub struct CleanupReport {
    /// The meeting was left before any step because its live work stalled.
    pub left_before: Option<LeftUnprocessed>,
    /// The final pass's outcome (`None`: not run, or [`CleanupReport::speakers_missing`]).
    pub speakers: Option<HostOutcome>,
    /// Why the final pass gave no outcome although it was due (`None`: it answered, or never was
    /// due). A left pass keeps its lease until it ends, so the host asks for a restart (T9.22).
    pub speakers_missing: Option<NoOutcome>,
    /// How the scheduler ended (`None` when left before any step, stopped or panicked).
    pub outcome: Option<CleanupOutcome>,
    /// Why no re-transcription was wanted (`None`: one was wanted).
    pub skipped: Option<NoRetranscription>,
    /// How many re-transcription runs started.
    pub runs: usize,
    /// Why the last re-transcription run that was due gave no outcome (`None`: it answered, or
    /// none was due). A left run keeps its lease until it ends, so the host asks for a restart.
    pub retranscription_missing: Option<NoOutcome>,
    /// The last re-transcription run that answered: its pass or error, missing tracks and whether
    /// the summary is out of date (`None`: none answered).
    pub retranscription: Option<RunResult>,
    /// The stop token ended the cleanup (the running step was cancelled, not waited for).
    pub stopped: bool,
    /// The driver itself panicked: nothing more ran.
    pub panicked: bool,
}

impl CleanupReport {
    fn new(skipped: Option<NoRetranscription>) -> Self {
        Self {
            left_before: None,
            speakers: None,
            speakers_missing: None,
            outcome: None,
            skipped,
            runs: 0,
            retranscription_missing: None,
            retranscription: None,
            stopped: false,
            panicked: false,
        }
    }
}

/// How a cleanup ended, as a host tells its user ([`CleanupReport::verdict`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupVerdict {
    /// It ran to its end (a dropped re-transcription included: the live words stand).
    Done,
    /// The stop token ended it: nothing to tell.
    Stopped,
    /// A step was left by the watch, or the meeting's live work had stalled: its work holds the
    /// meeting until the app starts again (T9.22's restart copy).
    Left,
    /// The final pass could not start, panicked or failed, or the driver panicked.
    Failed,
}

impl CleanupReport {
    /// How this cleanup ended for its user: a left step first (whatever else happened, its
    /// thread still holds the meeting), then a stop, then a failure.
    #[must_use]
    pub fn verdict(&self) -> CleanupVerdict {
        let left = Some(NoOutcome::Left);
        if self.left_before.is_some()
            || self.speakers_missing == left
            || self.retranscription_missing == left
        {
            CleanupVerdict::Left
        } else if self.stopped {
            CleanupVerdict::Stopped
        } else if self.panicked || self.outcome == Some(CleanupOutcome::SpeakersFailed) {
            CleanupVerdict::Failed
        } else {
            CleanupVerdict::Done
        }
    }
}

/// Why a due step gave no outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoOutcome {
    /// Its thread could not be started.
    NotStarted,
    /// It stopped answering and the watch left it (its thread is never joined).
    Left,
    /// It panicked (on its own thread).
    Panicked,
}

/// The driver's surroundings: the device's readings, the clocks, the meeting's place in the queue
/// and the caller's stop token (the app closing, the user).
pub struct CleanupContext<'a> {
    /// The device's readings.
    pub readings: &'a dyn Readings,
    /// How the cleanup waits and watches.
    pub clocks: &'a CleanupClocks,
    /// The meeting's place in the queue (module docs, step 3).
    pub ticket: &'a QueueTicket,
    /// Ends the cleanup at once.
    pub stop: &'a CancelToken,
}

/// The running step, cancelled whenever it is dropped still running: on a stop, and on a panic's
/// unwind, so a final pass never runs on beside the next meeting's once the place has ended.
struct CurrentStep(Option<Step>);

impl Drop for CurrentStep {
    fn drop(&mut self) {
        if let Some(s) = &self.0 {
            s.cancel.cancel();
        }
    }
}

/// How a step's outcome reads to the scheduler: left by the watch or failed, cancelled, or done.
fn report_of(host: Option<&HostOutcome>) -> RunReport {
    match host.map(|h| &h.post) {
        Some(Ok(HostPost::Done(_) | HostPost::NothingToProcess)) => RunReport::Completed,
        Some(Ok(HostPost::Cancelled { .. })) => RunReport::Cancelled,
        _ => RunReport::Failed,
    }
}

/// Ends the meeting's place in the queue on every way out of the cleanup.
struct EndTicket<'a>(&'a QueueTicket);

impl Drop for EndTicket<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// Which step runs.
enum Running {
    Speakers,
    Retranscription {
        run: crate::in_person::RunId,
        scheduler_cancel: CancelToken,
        stale: Arc<Mutex<Option<bool>>>,
    },
}

/// A step on a thread of its own under the watch: its cancel and where its outcome arrives
/// (disconnected: the step panicked).
struct Step {
    running: Running,
    cancel: MeetingCancel,
    done: mpsc::Receiver<Option<HostOutcome>>,
}

fn spawn_step(
    running: Running,
    after: AfterWork,
    services: &Services,
    outcome: &LiveOutcome,
    clocks: &CleanupClocks,
) -> Option<Step> {
    let cancel = MeetingCancel::new();
    let (tx, done) = mpsc::channel();
    let (svc, out, mc) = (services.clone(), outcome.clone(), cancel.clone());
    let (bounds, awake) = (clocks.bounds, clocks.awake.clone());
    (clocks.spawn)(Box::new(move || {
        let host = run_after_watched(
            after,
            &svc,
            &out,
            &mc,
            |_: &HostStep<'_>| None::<()>,
            (bounds, &awake),
            &|()| {},
        );
        let _ = tx.send(host);
    }))
    .ok()?;
    Some(Step {
        running,
        cancel,
        done,
    })
}

/// The cleanup of an in-person meeting (module docs, step 3), in the context's queue turn.
/// Blocks until the scheduler is done, the stop token is cancelled, or the driver panics; a step
/// that stops answering is left, never joined.
pub fn cleanup(
    services: &Services,
    outcome: &LiveOutcome,
    plan: &InPersonPlan,
    work: CleanupWork,
    ctx: &CleanupContext<'_>,
) -> CleanupReport {
    let skipped = match &plan.retranscription {
        Retranscription::With(_) => None,
        Retranscription::Skipped(why) => Some(*why),
    };
    let _end = EndTicket(ctx.ticket);
    std::panic::catch_unwind(AssertUnwindSafe(|| {
        drive(services, outcome, work, ctx, skipped)
    }))
    .unwrap_or_else(|_| CleanupReport {
        panicked: true,
        ..CleanupReport::new(skipped)
    })
}

fn drive(
    services: &Services,
    outcome: &LiveOutcome,
    work: CleanupWork,
    ctx: &CleanupContext<'_>,
    skipped: Option<NoRetranscription>,
) -> CleanupReport {
    let CleanupContext {
        readings,
        clocks,
        ticket,
        stop,
    } = *ctx;
    let mut report = CleanupReport::new(skipped);
    report.left_before = left_unprocessed(outcome);
    if report.left_before.is_some() {
        return report;
    }
    if !ticket.wait_turn(stop) {
        report.stopped = true;
        return report;
    }
    let CleanupWork {
        speakers,
        retranscribe,
    } = work;
    let mut speakers = Some(speakers);
    let mut scheduler = CleanupScheduler::new(clocks.deadline.clone(), skipped.is_none());
    // Dropped (cancelling a running step) on every way out.
    let mut current = CurrentStep(None);
    loop {
        if stop.is_cancelled() {
            report.stopped = true;
            return report;
        }
        let capacity = Capacity {
            thermal: readings.thermal(),
            power: readings.power(),
            live_backlog: readings.live_backlog(),
        };
        match scheduler.next(&capacity) {
            CleanupAction::RunSpeakers => {
                let spawned = speakers.take().and_then(|after| {
                    spawn_step(Running::Speakers, after, services, outcome, clocks)
                });
                match spawned {
                    Some(s) => current.0 = Some(s),
                    None => {
                        scheduler.finished(CleanupStep::Speakers, RunReport::Failed);
                        report.speakers_missing = Some(NoOutcome::NotStarted);
                        ticket.final_pass_done();
                    }
                }
            }
            CleanupAction::RunRetranscription { run, cancel } => {
                report.runs += 1;
                let work = retranscribe();
                let slot = Arc::new(Mutex::new(None));
                let into = Arc::clone(&slot);
                // The run's outcome goes to the watch; whether the summary is out of date waits
                // in the slot.
                let after: AfterWork = Box::new(move |svc, out, token, progress| {
                    let result = work(svc, out, token, progress);
                    *into.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(result.summary_stale);
                    result.host
                });
                let running = Running::Retranscription {
                    run,
                    scheduler_cancel: cancel,
                    stale: slot,
                };
                match spawn_step(running, after, services, outcome, clocks) {
                    Some(s) => current.0 = Some(s),
                    None => {
                        scheduler.finished(CleanupStep::Retranscription(run), RunReport::Failed);
                        report.retranscription_missing = Some(NoOutcome::NotStarted);
                    }
                }
            }
            CleanupAction::Wait => {
                let Some(s) = &current.0 else {
                    std::thread::sleep(clocks.poll);
                    continue;
                };
                if let Running::Retranscription {
                    scheduler_cancel, ..
                } = &s.running
                    && scheduler_cancel.is_cancelled()
                {
                    // The scheduler cancels its token; the run hears it through the meeting's.
                    s.cancel.cancel();
                }
                let (host, missing) = match s.done.recv_timeout(clocks.poll) {
                    Ok(Some(host)) => (Some(host), None),
                    Ok(None) => (None, Some(NoOutcome::Left)),
                    Err(RecvTimeoutError::Timeout) => continue,
                    // The step panicked: a failed step.
                    Err(RecvTimeoutError::Disconnected) => (None, Some(NoOutcome::Panicked)),
                };
                let finished = report_of(host.as_ref());
                match &s.running {
                    Running::Speakers => {
                        scheduler.finished(CleanupStep::Speakers, finished);
                        report.speakers = host;
                        report.speakers_missing = missing;
                        // Newer meetings' final passes may go; a re-transcription is a job and
                        // runs out of the queue.
                        ticket.final_pass_done();
                        ticket.end();
                    }
                    Running::Retranscription { run, stale, .. } => {
                        scheduler.finished(CleanupStep::Retranscription(*run), finished);
                        report.retranscription_missing = missing;
                        if let Some(host) = host {
                            let summary_stale = stale
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .take()
                                .unwrap_or(false);
                            report.retranscription = Some(RunResult {
                                host,
                                summary_stale,
                            });
                        }
                    }
                }
                current.0 = None;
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
