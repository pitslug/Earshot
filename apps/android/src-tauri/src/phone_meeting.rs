//! The phone's in-person meetings (T10.4, Android only): [`PhoneMeetings`] is the recording
//! screen's [`Meetings`] over the runtime's in-person driver (`earshot_runtime::in_person_meeting`,
//! T10.4j), whose rules are tested on the host there; this file is the glue, and
//! `record_screen.rs` and `finish_meeting.rs` hold everything here that can be tested on the host.
//!
//! - **Plan** ([`Meetings::prepare`], before the microphone prompt): ONNX Runtime's folder is
//!   registered ([`register_onnx`]) before any ONNX load, then `plan_for_meeting` over the
//!   phone's store, its models folder (`models::models_dir`) and its thermal and power readings
//!   (T10.4e's `PhoneThermal`, `PhonePower`), inside `ModelJobs::without_removal`, which takes
//!   the plan's models in use (`host::use_model`: the live model, the re-transcription model and
//!   the speech helpers) so no removal can come between the plan and the meeting. A model the
//!   plan needs and does not find is [`crate::record_screen::models_missing`].
//! - **Recording** ([`Meetings::start`], [`Meeting::run`]): the meeting takes its place in the
//!   phone's queue, then `start_meeting` on the recorder's `AndroidSource` (behind a
//!   [`ProblemTap`]) with a hold over that place (T10.4o): it returns once the meeting's rows
//!   and file exist, and the models load on the session's hold thread while the audio is kept
//!   from frame 0. Then `run_session` to `Ended`; the screen reads the session's events through
//!   [`screen_update`] (the hold's notes included), and the live transcript's lag is the backlog
//!   the next meeting's cleanup reads. No live words reach the screen (the owner, 2026-11-28).
//! - **Cleanup** (the [`CleanupFn`] the run hands over, run by the screen on a thread of its
//!   own): `cleanup` with `production_work_asking` (T10.9a): `production_work`, the only way
//!   outside the runtime to build its work, then the stored order's summary step through the
//!   phone's writers (`phone_summaries::writers`, T10.10a): its computers asked, or the one
//!   online service writing the summary on the phone, after the bounded push of the meeting's
//!   rows and within `offload::ONLINE_SUMMARY_LIMIT`; the local model and the agent CLIs are
//!   never built, and an order with neither a computer nor the online service asks nothing. The
//!   final pass itself runs no summary writer. With a [`CleanupContext`]
//!   of the phone's readings, the meeting's queue ticket, a stop token the app's exit cancels
//!   ([`PhoneMeetings::stop_cleanups`]) and the recording meeting's backlog; a newer meeting's
//!   needs reach it through that backlog (a re-transcription waits while a meeting falls behind)
//!   and the queue (its final pass waits for older ones). The models stay in use until it ends.
//!   The meeting is claimed in [`Cleaning`] from its start ([`Phase::Recording`]) to the end of
//!   its cleanup ([`Phase::Cleaning`] once its recording has ended).
//! - **Finish** ([`Finisher::prepare_finish`], T10.4m): a stored meeting whose cleanup did not
//!   complete gets the same cleanup: `unfinished_outcome` (only an in-person meeting reading
//!   Unprocessed with its recording here), `plan_for_finish` inside `ModelJobs::without_removal`
//!   (the model its live stretches ran, never a smaller one, else refused; the readings give its
//!   threads), ONNX Runtime loaded for it (`load_onnx_for`: after the app started again nothing
//!   has loaded it; a library replaced by the processor's is the start's note), then a new place
//!   at the end of the queue and the cleanup above, stopped by the same exit.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use earshot_capture_android::AndroidSource;
use earshot_core::asr::CancelToken;
use earshot_core::identity::EntityId;
use earshot_core::model::ClockDomain;
use earshot_device_android::{PhonePower, PhoneThermal};
use earshot_runtime::backends::{ANDROID_ONNX, ModelDir};
use earshot_runtime::host::{self, ModelUse};
use earshot_runtime::in_person_meeting::{
    CleanupClocks, CleanupContext, CleanupVerdict, DeviceReadings, FinishCheck, FinishPlan,
    InPersonPlan, Readings, Retranscription, load_onnx_for, plan_for_finish, plan_for_meeting,
    production_work_asking, run_session, start_meeting, unfinished_outcome,
};
use earshot_runtime::live::{LiveConfig, LiveOutcome, LiveSession, RuntimeEvent};
use earshot_runtime::meeting_queue::{MeetingQueue, TicketEnd};
use earshot_runtime::model_names::HELPERS_MODEL;
use earshot_runtime::offload::ComputersAndOnline;
use earshot_runtime::{RuntimeError, Services};

use crate::finish_meeting::{
    Cleaning, CleaningClaim, Finisher, Phase, Prepared, finish_refusal, no_audio, not_in_person,
    not_needed, recorded_model_missing,
};
use crate::models::ModelJobs;
use crate::record_screen::{
    BacklogSlot, Backlogs, CleanupEnd, CleanupFn, Finished, LIBRARY_FALLBACK_COPY, LastProblem,
    Meeting, Meetings, MicSource, ProblemTap, RECORDING_NOT_FINISHED_COPY, START_FAILED_COPY,
    ScreenUpdate, meeting_refusal, screen_update,
};
use crate::{OPEN_WAIT, PhoneError, StoreSlot};

/// Registers the APK's ONNX Runtime folder with the runtime, once, before any ONNX load: the
/// folder comes from `DeviceReadings.nativeLibraryDir` (earshot-device-android), known once
/// `MainActivity` started the readings. Whether a folder is registered.
fn register_onnx() -> bool {
    if ANDROID_ONNX.library().is_ok() {
        return true;
    }
    match earshot_device_android::native_library_dir() {
        Some(dir) => {
            ANDROID_ONNX.register(&dir);
            true
        }
        None => false,
    }
}

/// A failed start's fixed copy.
fn start_failed() -> PhoneError {
    PhoneError::new("internal", START_FAILED_COPY, false)
}

impl PhoneMeetings {
    /// Stops every running cleanup at once (the app closing).
    pub fn stop_cleanups(&self) {
        self.stops.cancel_all();
    }
}

/// The phone's thermal and power readings, with the largest backlog of the meetings recording.
fn readings(backlogs: &Arc<Backlogs>) -> DeviceReadings<PhoneThermal, PhonePower> {
    let backlogs = Arc::clone(backlogs);
    DeviceReadings::new(
        PhoneThermal,
        PhonePower,
        Box::new(move || backlogs.largest()),
    )
}

/// How a cleanup's verdict reads to the screen; `replaced`: the final pass's load replaced a
/// speech library with the processor's (said only when nothing worse is).
fn end_of(verdict: CleanupVerdict, replaced: bool) -> CleanupEnd {
    match verdict {
        CleanupVerdict::Done if replaced => CleanupEnd::LibraryReplaced,
        CleanupVerdict::Done => CleanupEnd::Done,
        CleanupVerdict::Stopped => CleanupEnd::Stopped,
        CleanupVerdict::Left => CleanupEnd::Left,
        CleanupVerdict::LoadStalled => CleanupEnd::LoadStalled,
        CleanupVerdict::Failed => CleanupEnd::Failed,
    }
}

/// The stop tokens of the cleanups running now.
#[derive(Default)]
struct Stops(Mutex<Vec<(u64, CancelToken)>>, AtomicU64);

impl Stops {
    fn add(&self) -> (u64, CancelToken) {
        let id = self.1.fetch_add(1, Ordering::Relaxed);
        let token = CancelToken::new();
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((id, token.clone()));
        (id, token)
    }

    fn remove(&self, id: u64) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(i, _)| *i != id);
    }

    fn cancel_all(&self) {
        for (_, token) in self.0.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            token.cancel();
        }
    }
}

/// The phone's in-person meetings (module docs).
pub struct PhoneMeetings {
    slot: Arc<StoreSlot>,
    models: ModelDir,
    jobs: Arc<ModelJobs>,
    queue: MeetingQueue,
    /// The live transcript lag of each meeting recording.
    backlogs: Arc<Backlogs>,
    stops: Arc<Stops>,
    /// The meetings a cleanup runs on now (shared with the finishes).
    cleaning: Arc<Cleaning>,
    /// The writers a cleanup runs the summary step with (T10.9a; T10.10a: and the online service).
    asking: ComputersAndOnline,
}

impl PhoneMeetings {
    /// Meetings over the store in `slot`, the models in `models` taken through `jobs`, each
    /// claimed in `cleaning` until its cleanup ends, each summary step run with
    /// `asking`.
    pub(crate) fn new(
        slot: Arc<StoreSlot>,
        models: ModelDir,
        jobs: Arc<ModelJobs>,
        cleaning: Arc<Cleaning>,
        asking: ComputersAndOnline,
    ) -> Self {
        Self {
            slot,
            models,
            jobs,
            queue: MeetingQueue::new(),
            backlogs: Arc::new(Backlogs::default()),
            stops: Arc::new(Stops::default()),
            cleaning,
            asking,
        }
    }

    /// The plan `make` gives on the phone's readings now, with its models taken in use inside
    /// `ModelJobs::without_removal`.
    fn plan(
        &self,
        services: Services,
        make: impl FnOnce(&Services, &ModelDir, &dyn Readings) -> Result<InPersonPlan, PhoneError>,
    ) -> Result<Ready, PhoneError> {
        let readings = readings(&self.backlogs);
        self.jobs.without_removal(|| {
            let plan = make(&services, &self.models, &readings)?;
            let mut uses = vec![
                host::use_model(&self.models, &plan.live.model),
                host::use_model(&self.models, HELPERS_MODEL),
            ];
            if let Retranscription::With(model) = &plan.retranscription {
                uses.push(host::use_model(&self.models, model));
            }
            Ok(Ready {
                services,
                plan,
                uses,
            })
        })
    }

    /// What a cleanup needs of these meetings.
    fn parts(&self) -> CleanupParts {
        CleanupParts {
            models: self.models.clone(),
            backlogs: Arc::clone(&self.backlogs),
            stops: Arc::clone(&self.stops),
            asking: self.asking.clone(),
        }
    }
}

/// What a cleanup needs of [`PhoneMeetings`].
struct CleanupParts {
    models: ModelDir,
    backlogs: Arc<Backlogs>,
    stops: Arc<Stops>,
    asking: ComputersAndOnline,
}

impl CleanupParts {
    /// The cleanup of `outcome` with `ready`'s plan, in `ticket`'s turn, stopped by the app's
    /// exit (module docs); `claim` ends with it. The cleanup owns `ticket`: run or dropped unrun,
    /// it ends the meeting's place (T9.22, whatever a hold thread still holds).
    fn cleanup(
        self,
        ready: Ready,
        outcome: LiveOutcome,
        ticket: TicketEnd,
        claim: Option<CleaningClaim>,
    ) -> CleanupFn {
        let Self {
            models,
            backlogs,
            stops,
            asking,
        } = self;
        Box::new(move || {
            let Ready {
                services,
                plan,
                uses,
            } = ready;
            let (id, stop) = stops.add();
            let readings = readings(&backlogs);
            let clocks = CleanupClocks::default();
            let report = earshot_runtime::in_person_meeting::cleanup(
                &services,
                &outcome,
                &plan,
                production_work_asking(&models, &plan, asking),
                &CleanupContext {
                    readings: &readings,
                    clocks: &clocks,
                    ticket: ticket.ticket(),
                    stop: &stop,
                },
            );
            stops.remove(id);
            drop(uses);
            drop(claim);
            drop(ticket);
            end_of(report.verdict(), !report.library_fallbacks.is_empty())
        })
    }
}

/// A planned meeting: the plan, the store and the models it holds in use.
pub struct Ready {
    services: Services,
    plan: InPersonPlan,
    uses: Vec<ModelUse>,
}

impl Meetings for PhoneMeetings {
    type Source = MicSource<AndroidSource>;
    type Ready = Ready;

    fn prepare(&self) -> Result<Ready, PhoneError> {
        let services = self.slot.services(OPEN_WAIT)?;
        if !register_onnx() {
            return Err(start_failed());
        }
        self.plan(services, |s, m, r| {
            plan_for_meeting(s, m, r).map_err(|e| meeting_refusal(&e))
        })
    }

    fn start(
        &self,
        ready: Ready,
        source: MicSource<AndroidSource>,
    ) -> Result<Box<dyn Meeting>, PhoneError> {
        // Counted as a meeting from here, before it has an id, so a background sync run sends
        // nothing while it starts (T10.8va); a failed start drops it.
        let starting = self.cleaning.starting();
        // Owned by the meeting, then its cleanup: whichever way it goes, its place ends.
        let ticket = TicketEnd::new(Arc::new(self.queue.enter()));
        let source = ProblemTap::new(source);
        let problem = source.problem();
        let config = LiveConfig {
            clock_domain: ClockDomain::AndroidMonotonic,
            ..LiveConfig::default()
        };
        let session = start_meeting(
            source,
            &ready.services,
            &self.models,
            &ready.plan,
            config,
            ticket.ticket(),
        )
        .map_err(|e| meeting_refusal(&e))?;
        // A new meeting: nothing else holds it, so the claim is always given.
        let claim = self.cleaning.claim(session.meeting(), Phase::Recording);
        drop(starting);
        Ok(Box::new(PhoneMeeting {
            session,
            claim,
            ready,
            ticket,
            problem,
            backlog: self.backlogs.track(),
            parts: self.parts(),
        }))
    }
}

impl Finisher for PhoneMeetings {
    fn prepare_finish(&self, meeting: EntityId) -> Result<Prepared, PhoneError> {
        let services = self.slot.services(OPEN_WAIT)?;
        if !register_onnx() {
            return Err(finish_refusal(&RuntimeError::Internal(
                "no ONNX Runtime folder",
            )));
        }
        let (outcome, recorded) =
            match unfinished_outcome(&services, meeting).map_err(|e| finish_refusal(&e))? {
                FinishCheck::Unfinished {
                    outcome,
                    recorded_model,
                } => (*outcome, recorded_model),
                FinishCheck::NotUnfinished => return Err(not_needed()),
                FinishCheck::NotInPerson => return Err(not_in_person()),
                // Another device's recording is not on this phone either (T10.8h).
                FinishCheck::NoAudio | FinishCheck::RecordedElsewhere => return Err(no_audio()),
            };
        let ready = self.plan(services, |s, m, r| {
            match plan_for_finish(s, m, r, recorded.as_deref()).map_err(|e| finish_refusal(&e))? {
                FinishPlan::Ready(plan) => Ok(plan),
                FinishPlan::RecordedModelMissing => Err(recorded_model_missing()),
            }
        })?;
        let replaced = load_onnx_for(&self.models, &ready.plan).map_err(|e| finish_refusal(&e))?;
        // The claim is the caller's (`FinishJobs::start`), held until the cleanup ends.
        Ok(Prepared {
            cleanup: self.parts().cleanup(
                ready,
                outcome,
                TicketEnd::new(Arc::new(self.queue.enter())),
                None,
            ),
            note: (!replaced.is_empty()).then_some(LIBRARY_FALLBACK_COPY),
        })
    }
}

/// A meeting recording on the phone.
struct PhoneMeeting {
    session: LiveSession,
    /// The meeting's place in [`Cleaning`], to the end of its cleanup.
    claim: Option<CleaningClaim>,
    ready: Ready,
    /// The meeting's place in the queue, ended when this meeting is given up (a session that
    /// ended in an error, or a body dropped unrun) or passed to its cleanup.
    ticket: TicketEnd,
    problem: LastProblem,
    /// This meeting's own lag, removed when its run ends.
    backlog: BacklogSlot,
    parts: CleanupParts,
}

impl Meeting for PhoneMeeting {
    fn run(self: Box<Self>, stop: &dyn Fn() -> bool, on: &mut dyn FnMut(ScreenUpdate)) -> Finished {
        let Self {
            session,
            claim,
            ready,
            ticket,
            problem,
            backlog,
            parts,
        } = *self;
        let ran = run_session(session, stop, &mut |event| {
            if let RuntimeEvent::TranscriptLag { behind, .. } = event {
                backlog.set(*behind);
            }
            if let Some(update) = screen_update(event, problem.get()) {
                on(update);
            }
        });
        drop(backlog);
        // The recording has ended: from here the page reads the meeting as finishing.
        if let Some(claim) = &claim {
            claim.recording_ended();
        }
        let Ok(outcome) = ran else {
            return Finished {
                problem: Some(RECORDING_NOT_FINISHED_COPY),
                cleanup: None,
            };
        };
        Finished {
            problem: None,
            cleanup: Some(parts.cleanup(ready, outcome, ticket, claim)),
        }
    }
}
