//! The phone's in-person meetings (T10.4, Android only): [`PhoneMeetings`] is the recording
//! screen's [`Meetings`] over the runtime's in-person driver (`earshot_runtime::in_person_meeting`,
//! T10.4j), whose rules are tested on the host there; this file is the glue, and
//! `record_screen.rs` holds everything here that can be tested on the host.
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
//!   [`ProblemTap`]) and `run_session` to `Ended`; the screen reads the session's events through
//!   [`screen_update`], and the live transcript's lag is the backlog the next meeting's cleanup
//!   reads. No live words reach the screen (the owner, 2026-11-28).
//! - **Cleanup** (the [`CleanupFn`] the run hands over, run by the screen on a thread of its
//!   own): `cleanup` with `production_work`, the only way outside the runtime to build its work,
//!   which runs no summary writer (summaries on the phone are T10.4a), and a [`CleanupContext`]
//!   of the phone's readings, the meeting's queue ticket, a stop token the app's exit cancels
//!   ([`PhoneMeetings::stop_cleanups`]) and the recording meeting's backlog; a newer meeting's
//!   needs reach it through that backlog (a re-transcription waits while a meeting falls behind)
//!   and the queue (its final pass waits for older ones). The models stay in use until it ends.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use earshot_capture_android::AndroidSource;
use earshot_core::asr::CancelToken;
use earshot_core::model::ClockDomain;
use earshot_device_android::{PhonePower, PhoneThermal};
use earshot_runtime::Services;
use earshot_runtime::backends::{ANDROID_ONNX, ModelDir};
use earshot_runtime::host::{self, ModelUse};
use earshot_runtime::in_person::CleanupOutcome;
use earshot_runtime::in_person_meeting::{
    CleanupClocks, CleanupContext, CleanupReport, DeviceReadings, InPersonPlan, NoOutcome,
    Retranscription, StartedMeeting, is_models_refusal, plan_for_meeting, production_work,
    run_session, start_meeting,
};
use earshot_runtime::live::{LiveConfig, RuntimeEvent};
use earshot_runtime::meeting_queue::{MeetingQueue, QueueTicket};
use earshot_runtime::model_names::HELPERS_MODEL;

use crate::models::ModelJobs;
use crate::record_screen::{
    CleanupEnd, CleanupFn, Finished, LIBRARY_FALLBACK_COPY, LastProblem, Meeting, Meetings,
    ProblemTap, RECORDING_NOT_FINISHED_COPY, START_FAILED_COPY, ScreenUpdate, models_missing,
    screen_update,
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

/// The phone's thermal and power readings, with the recording meeting's backlog.
fn readings(backlog: &Arc<AtomicU64>) -> DeviceReadings<PhoneThermal, PhonePower> {
    let backlog = Arc::clone(backlog);
    DeviceReadings::new(
        PhoneThermal,
        PhonePower,
        Box::new(move || Duration::from_millis(backlog.load(Ordering::Acquire))),
    )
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
    /// The recording meeting's live transcript lag (ms; zero when none records).
    backlog: Arc<AtomicU64>,
    stops: Arc<Stops>,
}

impl PhoneMeetings {
    /// Meetings over the store in `slot`, the models in `models` taken through `jobs`.
    pub(crate) fn new(slot: Arc<StoreSlot>, models: ModelDir, jobs: Arc<ModelJobs>) -> Self {
        Self {
            slot,
            models,
            jobs,
            queue: MeetingQueue::new(),
            backlog: Arc::new(AtomicU64::new(0)),
            stops: Arc::new(Stops::default()),
        }
    }

    /// Cancels every running cleanup at once (the app closing).
    pub fn stop_cleanups(&self) {
        self.stops.cancel_all();
    }
}

/// A planned meeting: the plan, the store and the models it holds in use.
pub struct Ready {
    services: Services,
    plan: InPersonPlan,
    uses: Vec<ModelUse>,
}

impl Meetings for PhoneMeetings {
    type Source = AndroidSource;
    type Ready = Ready;

    fn prepare(&self) -> Result<Ready, PhoneError> {
        let services = self.slot.services(OPEN_WAIT)?;
        if !register_onnx() {
            return Err(start_failed());
        }
        let readings = readings(&self.backlog);
        self.jobs.without_removal(|| {
            let plan = plan_for_meeting(&services, &self.models, &readings).map_err(|e| {
                if is_models_refusal(&e) {
                    models_missing()
                } else {
                    start_failed()
                }
            })?;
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

    fn start(&self, ready: Ready, source: AndroidSource) -> Result<Box<dyn Meeting>, PhoneError> {
        let ticket = self.queue.enter();
        let source = ProblemTap::new(source);
        let problem = source.problem();
        let config = LiveConfig {
            clock_domain: ClockDomain::AndroidMonotonic,
            ..LiveConfig::default()
        };
        let started = start_meeting(source, &ready.services, &self.models, &ready.plan, config)
            .map_err(|e| {
                if is_models_refusal(&e) {
                    models_missing()
                } else {
                    start_failed()
                }
            })?;
        Ok(Box::new(PhoneMeeting {
            started,
            ready,
            ticket,
            problem,
            models: self.models.clone(),
            backlog: Arc::clone(&self.backlog),
            stops: Arc::clone(&self.stops),
        }))
    }
}

/// A meeting recording on the phone.
struct PhoneMeeting {
    started: StartedMeeting,
    ready: Ready,
    ticket: QueueTicket,
    problem: LastProblem,
    models: ModelDir,
    backlog: Arc<AtomicU64>,
    stops: Arc<Stops>,
}

impl Meeting for PhoneMeeting {
    fn note(&self) -> Option<&'static str> {
        (!self.started.library_fallbacks.is_empty()).then_some(LIBRARY_FALLBACK_COPY)
    }

    fn run(self: Box<Self>, stop: &dyn Fn() -> bool, on: &mut dyn FnMut(ScreenUpdate)) -> Finished {
        let Self {
            started,
            ready,
            ticket,
            problem,
            models,
            backlog,
            stops,
        } = *self;
        let ran = run_session(started.session, stop, &mut |event| {
            if let RuntimeEvent::TranscriptLag { behind, .. } = event {
                let ms = u64::try_from(behind.as_millis()).unwrap_or(u64::MAX);
                backlog.store(ms, Ordering::Release);
            }
            if let Some(update) = screen_update(event, problem.get()) {
                on(update);
            }
        });
        backlog.store(0, Ordering::Release);
        let Ok(outcome) = ran else {
            return Finished {
                problem: Some(RECORDING_NOT_FINISHED_COPY),
                cleanup: None,
            };
        };
        let cleanup: CleanupFn = Box::new(move || {
            let Ready {
                services,
                plan,
                uses,
            } = ready;
            let (id, stop) = stops.add();
            let readings = readings(&backlog);
            let clocks = CleanupClocks::default();
            let report = earshot_runtime::in_person_meeting::cleanup(
                &services,
                &outcome,
                &plan,
                production_work(&models, &plan),
                &CleanupContext {
                    readings: &readings,
                    clocks: &clocks,
                    ticket: &ticket,
                    stop: &stop,
                },
            );
            stops.remove(id);
            drop(uses);
            end_of(&report)
        });
        Finished {
            problem: None,
            cleanup: Some(cleanup),
        }
    }
}

/// How a cleanup's report reads to the screen.
fn end_of(report: &CleanupReport) -> CleanupEnd {
    if report.left_before.is_some() || report.speakers_missing == Some(NoOutcome::Left) {
        CleanupEnd::Left
    } else if report.stopped {
        CleanupEnd::Stopped
    } else if report.panicked || report.outcome == Some(CleanupOutcome::SpeakersFailed) {
        CleanupEnd::Failed
    } else {
        CleanupEnd::Done
    }
}
