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
//! 2. **The recording** ([`start_meeting`], [`run_session`]): `start_live` on a mic-only source
//!    (the room: no reference track, so no canceller) with a hold over the meeting's queue ticket
//!    (T9.1l, T10.4o: the owner, 2026-11-29): the source, the meeting's rows and the FLAC writer
//!    first, the audio kept from frame 0, and on the session's hold thread ONNX Runtime for the
//!    plan's model ([`crate::host::init_onnx_for`]), the speaker models ([`speaker_factory_for`])
//!    and the plan's live model and threads ([`live_factory_for`], speakers off). No provisional
//!    words (the owner, 2026-11-28: no live words while recording on the phone). Then the host
//!    loop to `Ended`.
//! 3. **The cleanup** ([`cleanup`]): T10.4b's [`CleanupScheduler`] over the device's
//!    [`Capacity`], each step on a thread of its own under T10.4i's watch
//!    ([`run_after_watched`]):
//!    - Speakers first: ONNX Runtime for the plan's model (the hold may never have loaded it: a
//!      meeting stopped while it waited), then the final pass through
//!      [`crate::host::after_meeting`] with no summary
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
    ModelSource, SkipReason, SummaryResult, TranscriptionSource,
};
use crate::in_person::{
    Capacity, CleanupAction, CleanupOutcome, CleanupScheduler, CleanupStep, DeadlineClock,
    InPersonChoice, InPersonInputs, RunReport, choose_in_person,
};
use crate::live::{
    HOLD_LOAD_STALL, HeldSpeakerFactory, LiveAsrFactory, LiveConfig, LiveHold, LiveOutcome,
    LiveSession, ONNX_LIBRARY_NOTE, RuntimeEvent, start_live,
};
use crate::meeting_queue::{MeetingHold, QueueTicket};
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
    /// A finish (T10.4m) keeps the model the meeting was recorded with, which is not below the
    /// chosen one on the ladder (or not on it): a re-decode would not be better.
    RecordedNotBelow,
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
    pub source: TranscriptionSource,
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
    source: TranscriptionSource,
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
    let (plan, _) = rule_plan(services, models, readings)?;
    require_plan(models, &plan)?;
    Ok(plan)
}

/// The rule's plan on `readings` with the backend's installed ladder (best first), nothing
/// checked present yet.
fn rule_plan(
    services: &Services,
    models: &ModelDir,
    readings: &dyn Readings,
) -> Result<(InPersonPlan, Vec<&'static str>), RuntimeError> {
    let (checked, source) = {
        let store = services.store();
        host::choose_model(None, &store, models, DEFAULT_LANGUAGES)?
    };
    let build = host::settled_order();
    let installed_ladder = |backend: BackendKind| -> Vec<&'static str> {
        crate::model_check::candidates(backend, DEFAULT_LANGUAGES)
            .into_iter()
            .filter(|m| host::require_transcription_model(models, m).is_ok())
            .collect()
    };
    let (chosen, source) = match source {
        ModelSource::ModelCheck => (checked, TranscriptionSource::ModelCheck),
        ModelSource::Requested => (checked, TranscriptionSource::Setting),
        // No current check (the phone runs none yet): the most accurate installed model of the
        // CPU English ladder, the list the phone's Models page offers, rather than the fallback
        // model, which a phone may not have downloaded. The desktop's recommendation is not used:
        // its thread and memory judgements were made on Windows machines (T10.4k). With no ladder
        // model present the fallback stays and `require_plan` refuses it as missing (T10.4r).
        ModelSource::Fallback(why) => match installed_ladder(BackendKind::Cpu).first() {
            Some(model) => (
                ModelChoice {
                    model: (*model).to_owned(),
                    backend: None,
                },
                TranscriptionSource::Recommended(format!(
                    "{why}; the most accurate English model installed for the processor"
                )),
            ),
            None => (checked, TranscriptionSource::Fallback(why)),
        },
    };
    let order = chosen.order(&build);
    let backend = chosen.backend.unwrap_or(BackendKind::Cpu);
    let ladder = installed_ladder(backend);
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let plan = plan_in_person(
        chosen,
        source,
        &ladder,
        order,
        (readings.thermal(), readings.power()),
        cores,
    );
    Ok((plan, ladder))
}

/// Every model `plan` loads is present (the speech helpers with its live model).
fn require_plan(models: &ModelDir, plan: &InPersonPlan) -> Result<(), RuntimeError> {
    host::require_models(models, &plan.live.model, true)?;
    if let Retranscription::With(model) = &plan.retranscription {
        host::require_models(models, model, true)?;
    }
    Ok(())
}

/// What a finish runs with (T10.4m, [`plan_for_finish`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishPlan {
    /// The plan.
    Ready(InPersonPlan),
    /// The model the meeting was recorded with is not on this device: a finish never decodes the
    /// meeting with another (smaller) one in its place.
    RecordedModelMissing,
}

/// The plan of a finish (T10.4m) of a meeting whose live stretches ran `recorded` (from
/// [`FinishCheck::Unfinished`]): the final pass runs that model, so the live stretches are
/// reused and the meeting is never decoded again with a smaller model than the one that recorded
/// it ([`finish_plan`]); the readings decide only its threads. Without a recorded model it is
/// [`plan_for_meeting`] on the readings.
///
/// # Errors
/// As [`plan_for_meeting`]; a missing chosen model when a re-transcription with it is due.
pub fn plan_for_finish(
    services: &Services,
    models: &ModelDir,
    readings: &dyn Readings,
    recorded: Option<&str>,
) -> Result<FinishPlan, RuntimeError> {
    let Some(recorded) = recorded else {
        return plan_for_meeting(services, models, readings).map(FinishPlan::Ready);
    };
    // Only the recorded model is named here; a missing speech helper is the plan's own refusal.
    match host::require_transcription_model(models, recorded) {
        Ok(()) => {}
        Err(e) if e.is_missing_models() => return Ok(FinishPlan::RecordedModelMissing),
        Err(e) => return Err(e),
    }
    let (rule, ladder) = rule_plan(services, models, readings)?;
    let plan = finish_plan(rule, &ladder, recorded);
    require_plan(models, &plan)?;
    Ok(FinishPlan::Ready(plan))
}

/// [`plan_for_finish`]'s rule, pure: the live model is `recorded` with the rule's threads; a
/// re-transcription with the chosen model follows only when `recorded` is below it on `ladder`
/// (the meeting was recorded on a stepped-down model), as after a recording.
#[must_use]
pub fn finish_plan(rule: InPersonPlan, ladder: &[&str], recorded: &str) -> InPersonPlan {
    let at = |m: &str| ladder.iter().position(|l| *l == m);
    let steps_down = match (at(recorded), at(&rule.chosen.model)) {
        (Some(r), Some(c)) if r > c => r - c,
        _ => 0,
    };
    let retranscription = if steps_down > 0 {
        Retranscription::With(rule.chosen.model.clone())
    } else if recorded == rule.chosen.model {
        Retranscription::Skipped(NoRetranscription::SameModel)
    } else {
        Retranscription::Skipped(NoRetranscription::RecordedNotBelow)
    };
    InPersonPlan {
        live: InPersonChoice {
            model: recorded.to_owned(),
            threads: rule.live.threads,
            steps_down,
            reasons: Vec::new(),
        },
        retranscription,
        ..rule
    }
}

/// Whether `error` is the refusal of a meeting whose models are not all present (unknown,
/// missing or an incomplete copy): the host tells the user to download the models.
#[must_use]
pub fn is_models_refusal(error: &RuntimeError) -> bool {
    error.is_missing_models()
}

/// The live factory of `plan` (module docs, step 2): its live model with its threads on every
/// track, without speaker models: under the meeting's hold its speaker work comes only from
/// [`speaker_factory_for`] (a track that brought its own would be a failed load).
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
        false,
        Some(plan.live.threads),
    )
}

/// The speaker work of an in-person meeting's hold (module docs, step 2): the speaker windows
/// computed during the meeting with the final pass's window settings, as the desktop's
/// [`host::MeetingModels::speaker_factory`].
#[must_use]
pub fn speaker_factory_for(models: &ModelDir) -> HeldSpeakerFactory {
    let models = models.clone();
    Arc::new(move |_track| {
        Ok(Some(crate::backends::live_speakers(
            models.clone(),
            host::ONNX_ACCELERATOR,
            crate::post::PostConfig::default().diarization,
        )))
    })
}

/// Makes the live factory of a plan ([`start_in_person`]'s seam).
pub type FactoryFn<'a> = &'a dyn Fn(&InPersonPlan) -> Option<LiveAsrFactory>;

/// The message of the hold's note when ONNX Runtime replaced a library with the processor's
/// (key [`ONNX_LIBRARY_NOTE`]). The phone shows its own fixed copy for the key; this text is
/// what a host that shows notes as they are would show.
pub const LIBRARY_FALLBACK_NOTE: &str =
    "A speech library did not load, so the processor's library is used.";

/// Starts the recording of an in-person meeting on the production paths (module docs, step 2):
/// [`start_in_person`] with a hold over `ticket` ([`MeetingHold`], T9.1l), so the source, the
/// meeting's rows and the FLAC writer come first and the audio is kept from frame 0, while ONNX
/// Runtime for the plan's model, the speaker models ([`speaker_factory_for`]) and the live model
/// ([`live_factory_for`]) load on the session's hold thread. Nothing about models can cost the
/// meeting its recording: a load that fails is a warning (the final pass does the work whole), a
/// library replaced by the processor's is a note keyed [`ONNX_LIBRARY_NOTE`], and a load that
/// never returns is left at the end ([`RuntimeWarning::LiveLoadStalled`]: the meeting is saved
/// and left unprocessed). The meeting stores this device's UTC offset at its start
/// ([`crate::live::UtcOffset::ThisComputer`]), whatever `config` says: this is a recording
/// funnel, as `backends::start_wasapi_session_on`.
///
/// [`RuntimeWarning::LiveLoadStalled`]: crate::live::RuntimeWarning::LiveLoadStalled
///
/// # Errors
/// As [`start_in_person`].
pub fn start_meeting<S>(
    source: S,
    services: &Services,
    models: &ModelDir,
    plan: &InPersonPlan,
    config: LiveConfig,
    ticket: &Arc<QueueTicket>,
) -> Result<LiveSession, RuntimeError>
where
    S: AudioSource + Send + 'static,
    S::Error: std::fmt::Debug,
{
    let (m, model, order) = (models.clone(), plan.live.model.clone(), plan.order.clone());
    let init: InitFn =
        Arc::new(move |on_fallback| host::init_onnx_for(&m, &model, &order, on_fallback).map(drop));
    // A recording on a real microphone: the meeting stores this device's UTC offset at its start
    // (T14.67, docs/sync-spec.md 18.4; the phone's in-person start, the owner 2026-11-29). Tests
    // start through `start_meeting_on`, which keeps the config's explicit offset.
    let config = LiveConfig {
        utc_offset: crate::live::UtcOffset::ThisComputer,
        ..config
    };
    let loads = HeldLoads {
        init,
        speakers: Some(speaker_factory_for(models)),
        load_stall: HOLD_LOAD_STALL,
    };
    start_meeting_on(source, services, plan, config, ticket, loads, &|p| {
        Some(live_factory_for(services, models, p))
    })
}

/// Loads ONNX Runtime, telling the caller of each library it replaced ([`start_meeting_on`]'s
/// seam: production is [`host::init_onnx_for`]). Runs on the hold thread, before each load.
pub(crate) type InitFn = Arc<
    dyn Fn(&mut dyn FnMut(Accelerator, &RuntimeError)) -> Result<(), RuntimeError> + Send + Sync,
>;

/// What the hold of [`start_meeting_on`] loads, and its bound at the end.
pub(crate) struct HeldLoads {
    /// ONNX Runtime, before the speaker models and before the live model.
    pub(crate) init: InitFn,
    /// The speaker work (`None`: the final pass diarises the track whole).
    pub(crate) speakers: Option<HeldSpeakerFactory>,
    /// [`LiveHold::load_stall`].
    pub(crate) load_stall: Duration,
}

/// [`start_meeting`] with the hold's loads from `loads` and the live factory from `factory`
/// (tests gate the loads and hear the fallbacks without a library).
pub(crate) fn start_meeting_on<S>(
    source: S,
    services: &Services,
    plan: &InPersonPlan,
    config: LiveConfig,
    ticket: &Arc<QueueTicket>,
    loads: HeldLoads,
    factory: FactoryFn<'_>,
) -> Result<LiveSession, RuntimeError>
where
    S: AudioSource + Send + 'static,
    S::Error: std::fmt::Debug,
{
    let HeldLoads {
        init,
        speakers,
        load_stall,
    } = loads;
    let notes = crate::live::HoldNotes::default();
    // ONNX Runtime first on the hold thread, with each replaced library said once.
    let load_onnx = {
        let notes = Arc::clone(&notes);
        let said = Arc::new(std::sync::atomic::AtomicBool::new(false));
        move || {
            init(&mut |_, _| {
                if !said.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    notes.lock().unwrap_or_else(PoisonError::into_inner).push(
                        crate::live::RuntimeWarning::HostNote {
                            key: ONNX_LIBRARY_NOTE.to_owned(),
                            message: LIBRARY_FALLBACK_NOTE.to_owned(),
                        },
                    );
                }
            })
        }
    };
    let load_onnx = Arc::new(load_onnx);
    let mut hold = LiveHold::new(Arc::new(MeetingHold::new(Arc::clone(ticket))));
    hold.notes = notes;
    hold.load_stall = load_stall;
    hold.speakers = speakers.map(|inner| -> HeldSpeakerFactory {
        let load_onnx = Arc::clone(&load_onnx);
        Arc::new(move |track| {
            load_onnx()?;
            inner(track)
        })
    });
    let held = move |plan: &InPersonPlan| -> Option<LiveAsrFactory> {
        let mut inner = factory(plan)?;
        let load_onnx = Arc::clone(&load_onnx);
        Some(Box::new(move |track, entity| {
            load_onnx()?;
            inner(track, entity)
        }))
    };
    let config = LiveConfig {
        hold: Some(hold),
        ..config
    };
    start_in_person(source, services, plan, config, &held)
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

/// What [`unfinished_outcome`] found of a stored meeting (T10.4m).
#[derive(Debug, Clone, PartialEq)]
pub enum FinishCheck {
    /// Its cleanup did not complete and can run on `outcome`; `recorded_model` is the model its
    /// live stretches ran, from this app's own record of them (`None`: no record that reads).
    Unfinished {
        /// What the cleanup runs on.
        outcome: Box<LiveOutcome>,
        /// The model the live stretches ran.
        recorded_model: Option<String>,
    },
    /// It does not read Unprocessed now: finished, recording, an interrupted recording that
    /// start-up recovery could not finish, or a job of this process holds it.
    NotUnfinished,
    /// It is not an in-person meeting (a mic track alone): the in-person cleanup is not its.
    NotInPerson,
    /// None of its recording is on this device.
    NoAudio,
    /// Another device recorded it ([`crate::recorded_elsewhere`], T10.8h): its recording is that
    /// device's (audio never syncs), whether it still records there or its cleanup did not
    /// complete there.
    RecordedElsewhere,
}

/// The stored meeting a finish cleans up (T10.4m: a recording the app stopped during, whose
/// audio start-up recovery adopted, or a meeting whose cleanup was stopped, failed or left).
/// Only a meeting that this device recorded (never one [`crate::recorded_elsewhere`] says another
/// device did, T10.8h), reads [`MeetingActivity::Unprocessed`](crate::MeetingActivity::Unprocessed)
/// (never while a job of this process holds it), is an in-person meeting (its live Track rows are
/// the mic alone) and has a recording on this device is unfinished.
///
/// [`cleanup`] reads only an outcome's meeting, final-pass request and problems: the request
/// asks for the mic track up to the stored duration, with the options of its stretch record when
/// one reads and they are live options (greedy decoding, as `backends::check_live_options`
/// requires of a live decode; the record is this app's own, written at the end of its live
/// session, so the final pass reuses what the live decode kept), else
/// [`TranscribeOptions::batch`], as a session that failed asks, and no recorded model; there are
/// no problems (a stall belongs to the process it happened in). The other fields are what the
/// rows say (`reason` [`EndReason::Finished`], no device or echo facts).
///
/// # Errors
/// [`crate::edit::EditError::MeetingNotFound`] for an unknown or deleted meeting; store errors.
///
/// [`TranscribeOptions::batch`]: earshot_core::asr::TranscribeOptions::batch
/// [`EndReason::Finished`]: earshot_core::capture::EndReason::Finished
pub fn unfinished_outcome(
    services: &Services,
    meeting: earshot_core::identity::EntityId,
) -> Result<FinishCheck, RuntimeError> {
    use crate::MeetingActivity as A;
    use earshot_core::asr::{DecodingStrategy, MeetingTime, TranscribeOptions};
    use earshot_core::capture::TrackId;
    use earshot_core::model::{AudioFileRepo, MeetingRepo};
    use earshot_core::pipeline::{FinalPassRequest, FinalPassTrack};
    let Some(activity) = services.meeting_activity(meeting)? else {
        return Err(crate::edit::EditError::MeetingNotFound(meeting).into());
    };
    // Another device's recording is not here, whatever its state (T10.8h).
    {
        let db = services.store();
        if crate::recorded_elsewhere(&**db, db.device(), meeting)? {
            return Ok(FinishCheck::RecordedElsewhere);
        }
    }
    match activity {
        A::Unprocessed => {}
        A::Recording
        | A::Processing
        | A::Waiting
        | A::UnfinishedElsewhere
        | A::Interrupted
        | A::Ready => return Ok(FinishCheck::NotUnfinished),
    }
    let db = services.store();
    let Some(m) = db.meeting(meeting)?.filter(|m| !m.meta.deleted) else {
        return Err(crate::edit::EditError::MeetingNotFound(meeting).into());
    };
    let rows: Vec<_> = db
        .tracks(meeting)?
        .into_iter()
        .filter(|t| !t.meta.deleted)
        .collect();
    let [mic] = rows.as_slice() else {
        return Ok(FinishCheck::NotInPerson);
    };
    if mic.kind != TrackId::Mic {
        return Ok(FinishCheck::NotInPerson);
    }
    let kept = db
        .audio_files(meeting)?
        .iter()
        .any(|f| services.data.resolve(&f.path).is_ok_and(|p| p.exists()));
    if !kept {
        return Ok(FinishCheck::NoAudio);
    }
    let end = MeetingTime::from_millis(m.duration_ms.unwrap_or(0));
    let live = match crate::stretches::stretch_record(&db, meeting, mic.kind)? {
        Some(crate::stretches::StoredStretches::Record(r))
            if r.options.decoding.strategy == DecodingStrategy::Greedy =>
        {
            Some(r)
        }
        _ => None,
    };
    let (options, recorded_model) = match live {
        Some(r) => (r.options, Some(r.backend.model)),
        None => (TranscribeOptions::batch(), None),
    };
    let tracks = vec![FinalPassTrack {
        track: mic.kind,
        track_entity: Some(mic.id),
        options,
    }];
    Ok(FinishCheck::Unfinished {
        outcome: Box::new(LiveOutcome {
            meeting,
            tracks: vec![(mic.kind, mic.id)],
            end,
            reason: earshot_core::capture::EndReason::Finished,
            final_pass: FinalPassRequest { end, tracks },
            audio_files: Vec::new(),
            unavailable_at_end: Vec::new(),
            problems: Vec::new(),
            echo_words_removed: 0,
            echo_locks: Vec::new(),
        }),
        recorded_model,
    })
}

/// Loads ONNX Runtime for `plan`'s model, as [`start_meeting`]'s hold does, for a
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
    /// ONNX Runtime libraries the final pass's load replaced with the processor's, read into
    /// [`CleanupReport::library_fallbacks`] once the final pass answered.
    pub(crate) fallbacks: Arc<Mutex<Vec<Accelerator>>>,
    /// The summary step that asks a computer (T10.9a, [`production_work_asking`]), run once the
    /// scheduler is done; `None`: no summary.
    pub(crate) ask: Option<Ask>,
}

/// Loads ONNX Runtime ([`host::init_onnx_for`]'s shape; [`production_work_on`]'s seam).
pub(crate) type InitOnnx = fn(
    &ModelDir,
    &str,
    &[Accelerator],
    &mut dyn FnMut(Accelerator, &RuntimeError),
) -> Result<std::path::PathBuf, RuntimeError>;

/// Runs the final pass ([`host::after_meeting`]'s shape; [`production_work_on`]'s seam).
pub(crate) type RunAfter =
    fn(&Services, &LiveOutcome, &AfterMeeting<'_>, &mut dyn FnMut(HostStep<'_>)) -> HostOutcome;

/// The production work of `plan`'s cleanup: ONNX Runtime for the live model (each library it
/// replaces kept for [`CleanupReport::library_fallbacks`]), then the final pass with it and no
/// summary; a re-transcription with the plan's re-transcription model.
#[must_use]
pub fn production_work(models: &ModelDir, plan: &InPersonPlan) -> CleanupWork {
    production_work_on(models, plan, host::init_onnx_for, host::after_meeting)
}

/// [`production_work`] with ONNX Runtime loaded by `init` and the final pass run by `after`
/// (tests record their order and the replaced libraries).
pub(crate) fn production_work_on(
    models: &ModelDir,
    plan: &InPersonPlan,
    init: InitOnnx,
    after: RunAfter,
) -> CleanupWork {
    let (m, live, order) = (models.clone(), plan.live.model.clone(), plan.order.clone());
    let fallbacks: Arc<Mutex<Vec<Accelerator>>> = Arc::default();
    let replaced = Arc::clone(&fallbacks);
    let speakers: AfterWork = Box::new(move |svc, outcome, cancel, progress| {
        // Loaded by the meeting's hold when its work started; not when it was stopped first.
        let loaded = init(&m, &live, &order, &mut |library, _| {
            replaced
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(library);
        });
        if let Err(e) = loaded {
            return HostOutcome::not_started(e);
        }
        after(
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
        fallbacks,
        ask: None,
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
    /// What asking a computer for the summary did (T10.9a): `None` when it was not asked (no ask
    /// in the work, an order with no computer step, a final pass that did not complete, or a
    /// stop).
    pub asked: Option<AskOutcome>,
    /// ONNX Runtime libraries the final pass's load replaced with the processor's (the phone has
    /// only the processor's, so normally empty): the host says so in its own copy.
    pub library_fallbacks: Vec<Accelerator>,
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
            asked: None,
            library_fallbacks: Vec::new(),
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
    /// The meeting was left before any step because its live models never finished loading
    /// ([`LeftUnprocessed::LiveLoadStalled`], T10.4o): the recording is saved and unprocessed,
    /// and the load still holds its thread until the app starts again.
    LoadStalled,
    /// The final pass could not start, panicked or failed, or the driver panicked.
    Failed,
}

impl CleanupReport {
    /// How this cleanup ended for its user: a left step first (whatever else happened, its
    /// thread still holds the meeting; a stalled model load named apart), then a stop, then a
    /// failure.
    #[must_use]
    pub fn verdict(&self) -> CleanupVerdict {
        let left = Some(NoOutcome::Left);
        if self.left_before == Some(LeftUnprocessed::LiveLoadStalled) {
            CleanupVerdict::LoadStalled
        } else if self.left_before.is_some()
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
        fallbacks,
        ask,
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
                        report.library_fallbacks = std::mem::take(
                            &mut *fallbacks.lock().unwrap_or_else(PoisonError::into_inner),
                        );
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
                // The summary (T10.9a): its own step, after the re-transcription completed or
                // was dropped, only after a final pass that completed and no step the watch
                // left, and never once stopped. The queue place has already ended: the Wait arm
                // ends it when the final pass answers, and no path reaches an ask without that
                // answer (a final pass that never started is SpeakersFailed), so newer meetings
                // never wait behind the ask. A left step or a stop keeps the pending ask for
                // start-up recovery.
                let left = Some(NoOutcome::Left);
                let case =
                    if report.speakers_missing == left || report.retranscription_missing == left {
                        AskCase::StepLeft
                    } else if done == CleanupOutcome::SpeakersFailed
                        || report_of(report.speakers.as_ref()) != RunReport::Completed
                    {
                        AskCase::PassFailed
                    } else {
                        AskCase::Ask
                    };
                if let Some(ask) = ask
                    && !stop.is_cancelled()
                {
                    report.asked = ask(services, outcome.meeting, stop, case);
                }
                report.stopped = stop.is_cancelled();
                return report;
            }
        }
    }
}

// The cleanup whose summary step asks a computer (T10.9a), a path of its own: the work above
// stays the one that runs no summary at all.
#[path = "in_person_asking.rs"]
mod asking;
pub use asking::AskOutcome;
pub use asking::production_work_asking;
use asking::{Ask, AskCase};

#[cfg(test)]
#[path = "in_person_meeting_tests.rs"]
mod tests;
