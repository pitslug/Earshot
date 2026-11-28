//! Summary writers in order in the app (T12.63b; docs/summary-order.md sections 2, 4.4, 4.5, 5
//! and 10; the rules are `earshot_runtime::summary_order`).
//!
//! - The Summaries page's one "Who writes the summary" section edits the order: up to three
//!   steps, or no summary ([`order_view`], [`set_order`]); each step shows where the transcript
//!   goes ([`destination`]).
//! - A meeting's summary runs the order read when the summary is due (the meeting driver's
//!   `after`, through [`SummaryProbes`] and [`with_writers`]); a summary written by a later step,
//!   or none, says why in banner [`STEPS_BANNER_KEY`] ([`steps_text`]); a step known to fail at
//!   the start says so once ([`start_banners`]).
//! - Re-summarise offers "Use my order", the local model and the one online service picked
//!   when they can run here now ([`resummarise_view`]); a writer named there is a named run with
//!   no next step, and an online writer that is not the pick is refused ([`named_step_allowed`]).
//! - The one online service (T14.72, docs/summary-order.md 12): the page's Online service row
//!   ([`OnlineRowView`]) and its picker ([`pick_service`]); the rules are the runtime's.
//! - The meeting detail shows the last run's account: interrupted, a named computer's hand-back,
//!   or the steps ([`run_note`]).
//!
//! All copy is fixed, from `fixtures/ui/summary_order_cases.json` ([`COPY`], read by the UI and
//! its mock too). A computer's name is the user's own, from its presence; the endpoint's host is
//! the user's own setting; no meeting content appears here.

use std::sync::Arc;

use earshot_core::identity::{DeviceId, EntityId};
use earshot_runtime::Services;
use earshot_runtime::backends::ModelDir;
use earshot_runtime::claude_code::ClaudeCodeProbe;
use earshot_runtime::codex::CodexProbe;
use earshot_runtime::host::{self, SettingsWriters};
use earshot_runtime::keep_local::SummaryPrivacy;
use earshot_runtime::offload::OffloadChoice;
use earshot_runtime::summary_order::run::{OutcomeWord, RunStepView};
use earshot_runtime::summary_order::{
    OrderStep, Service, SummaryOrder, SummaryOrderError, WriterStep,
};
use earshot_runtime::summary_settings::{ApiKeyStore, EndpointProvider, SummarySettings};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::ipc::IpcError;
use crate::meeting_events::{MeetingEvent, WarningKind};
use crate::summaries::SummarySettingsValue;
use crate::sync_settings::SyncHost;

// The run's account and its copy, shared with the phone (T10.2b1b): one copy, in earshot-views.
pub use earshot_views::summary_order::{
    COPY, Named, StepContext, StepTexts, fill, steps_text, tried_steps, word, writer_name,
};

/// [`StepContext::of`] with the computers this process has heard of
/// ([`crate::offload::known_computers`]).
#[must_use]
pub fn context_of(settings: &SummarySettings) -> StepContext {
    StepContext::of(settings, crate::offload::known_computers())
}

/// [`StepContext::read`] with the computers this process has heard of.
#[must_use]
pub fn context(services: &Services) -> StepContext {
    StepContext::read(services, crate::offload::known_computers())
}

/// The fixed sentence for a local summary failure of `kind` (T14.66, docs/summary-order.md
/// 11.13): never the error's text. `None` for a cancel and for any other failure, whose copy is
/// the caller's.
#[must_use]
pub fn local_failure_copy(
    kind: earshot_runtime::summary::LocalFailureKind,
) -> Option<&'static str> {
    use earshot_runtime::summary::LocalFailureKind as K;
    let t = &COPY.local_failures;
    Some(match kind {
        K::TooLong => &t.too_long,
        K::ReplyUnusable => &t.reply_unusable,
        K::CardStopped => &t.card_stopped,
        K::Stalled => &t.stalled,
        K::LoadFailed => &t.load_failed,
        K::LoadStuck => &t.load_stuck,
        K::WrongBackend => &t.wrong_backend,
        K::CudaChanged => &t.cuda_changed,
        K::Other | K::Cancelled => return None,
    })
}

/// The answer to the waiting banner's Stop (T14.66): `None` when it stopped (the page reads the
/// meeting again and its run note says so), else fixed copy to show.
#[must_use]
pub fn stop_copy(
    answer: earshot_runtime::summary_order::run::StopAnswer,
    cx: &StepContext,
) -> Option<String> {
    use earshot_runtime::summary_order::run::StopAnswer;
    match answer {
        StopAnswer::Stopped { .. } => None,
        StopAnswer::AlreadyWritten {
            device: Some(device),
        } => Some(fill(
            &COPY.stop.already_written,
            &[("device", &cx.device(device))],
        )),
        // Another device may have written it: no device is named.
        StopAnswer::AlreadyWritten { device: None } => Some(COPY.stop.already_summarised.clone()),
        StopAnswer::NotWaiting => Some(COPY.stop.not_waiting.clone()),
    }
}

/// The banner key of a summary written by a later step, or of none.
pub const STEPS_BANNER_KEY: &str = "summary-steps";

fn texts_of(texts: &StepTexts, step: OrderStep, cx: &StepContext) -> String {
    match step {
        OrderStep::Writer(WriterStep::Local) => texts.local.clone(),
        OrderStep::Writer(WriterStep::Endpoint) => match (cx.provider, &cx.host) {
            (_, None) => texts.endpoint_unset.clone(),
            (EndpointProvider::Anthropic, Some(_)) => texts.endpoint_anthropic.clone(),
            (EndpointProvider::OpenAiCompatible, Some(host)) => {
                fill(&texts.endpoint_server, &[("host", host)])
            }
        },
        OrderStep::Writer(WriterStep::ClaudeCode) => texts.claude_code.clone(),
        OrderStep::Writer(WriterStep::Codex) => texts.codex.clone(),
        OrderStep::Computer(d) => match cx.writer_kind(d) {
            Some(k) => fill(
                &texts.computer,
                &[
                    ("device", &cx.device(d)),
                    (
                        "writer",
                        crate::offload::computer_writer_label(k, cx.model_place(d)),
                    ),
                ],
            ),
            None => fill(&texts.computer_no_writer, &[("device", &cx.device(d))]),
        },
    }
}

/// A step's label (the Summaries page and the re-summarise menu).
#[must_use]
pub fn step_label(step: OrderStep, cx: &StepContext) -> String {
    texts_of(&COPY.steps, step, cx)
}

/// Where a step sends the transcript.
#[must_use]
pub fn destination(step: OrderStep, cx: &StepContext) -> String {
    texts_of(&COPY.destinations, step, cx)
}

// ---- banners ----

/// The `summary-steps` banner of a run with `views`, when [`steps_text`] has one.
#[must_use]
pub fn steps_banner(views: &[RunStepView], cx: &StepContext) -> Option<MeetingEvent> {
    steps_text(views, cx).map(|message| MeetingEvent::Warning {
        key: STEPS_BANNER_KEY.into(),
        kind: WarningKind::Backend,
        message,
    })
}

/// The meeting-start banners of the steps known to fail now (docs/summary-order.md 4.5): one per
/// failing step of a run of two or more (a one-step order keeps today's banners), keys
/// `summary-start-<i>`. They never block recording; every step is still tried.
#[must_use]
pub fn start_banners(
    steps: &[OrderStep],
    failing: &[(usize, OutcomeWord)],
    cx: &StepContext,
) -> Vec<MeetingEvent> {
    if steps.len() < 2 {
        return Vec::new();
    }
    failing
        .iter()
        .map(|(i, w)| {
            let next = (i + 1..steps.len()).find(|j| !failing.iter().any(|(f, _)| f == j));
            let writer = writer_name(steps[*i], cx);
            let word = word(*w);
            let message = match next {
                Some(j) => fill(
                    &COPY.start_check,
                    &[
                        ("writer", &writer),
                        ("word", &word),
                        ("next", &writer_name(steps[j], cx)),
                    ],
                ),
                None => fill(
                    &COPY.start_check_last,
                    &[("writer", &writer), ("word", &word)],
                ),
            };
            MeetingEvent::Warning {
                key: format!("summary-start-{i}"),
                kind: WarningKind::Backend,
                message,
            }
        })
        .collect()
}

/// The writer steps of `steps` known to fail now, with their words (the meeting start's checks;
/// docs/summary-order.md 4.5). Computer steps are not asked at the start: asking the relay would
/// hold up the recording, and a computer's state at the start says little about it at the end.
#[must_use]
pub fn writer_start_checks(
    services: &Services,
    steps: &[OrderStep],
    writers: &dyn earshot_runtime::summary_order::run::StepWriters,
) -> Vec<(usize, OutcomeWord)> {
    use earshot_runtime::summary_order::run::{Built, skip_word};
    steps
        .iter()
        .enumerate()
        .filter_map(|(i, step)| match step {
            OrderStep::Writer(w) => match writers.writer(services, *w) {
                Built::Service(_) => None,
                Built::Skip(reason) => Some((i, skip_word(&reason).unwrap_or(OutcomeWord::Failed))),
                Built::Stop(_) => Some((i, OutcomeWord::Failed)),
            },
            OrderStep::Computer(_) => None,
        })
        .collect()
}

/// A probe asked once: the meeting start's checks and its summary setup share one answer.
pub struct Once<'a, P: ?Sized, S> {
    probe: &'a P,
    answer: std::cell::OnceCell<S>,
}

impl<'a, P: ?Sized, S> Once<'a, P, S> {
    /// `probe`, asked at most once.
    #[must_use]
    pub fn new(probe: &'a P) -> Self {
        Self {
            probe,
            answer: std::cell::OnceCell::new(),
        }
    }
}

impl ClaudeCodeProbe
    for Once<'_, dyn ClaudeCodeProbe + '_, earshot_runtime::claude_code::ClaudeCodeStatus>
{
    fn status(&self) -> earshot_runtime::claude_code::ClaudeCodeStatus {
        self.answer.get_or_init(|| self.probe.status()).clone()
    }
}

impl CodexProbe for Once<'_, dyn CodexProbe + '_, earshot_runtime::codex::CodexStatus> {
    fn status(&self) -> earshot_runtime::codex::CodexStatus {
        self.answer.get_or_init(|| self.probe.status()).clone()
    }
}

/// The first warning of a re-summary going on with the next step after `device` handed it back.
#[must_use]
pub fn continue_note(device: DeviceId, cx: &StepContext) -> String {
    fill(&COPY.continue_note, &[("device", &cx.device(device))])
}

// ---- the writers of a run ----

/// What a summary step reads when it is tried: the Anthropic key store and the two agent CLIs.
#[derive(Clone)]
pub struct SummaryProbes {
    /// The Anthropic key store.
    pub keys: Arc<dyn ApiKeyStore + Send + Sync>,
    /// Claude Code.
    pub claude: Arc<dyn ClaudeCodeProbe + Send + Sync>,
    /// Codex.
    pub codex: Arc<dyn CodexProbe + Send + Sync>,
}

impl SummaryProbes {
    /// The installed ones: Credential Manager, and the CLIs with the meeting start's deadline.
    #[must_use]
    pub fn installed() -> Self {
        Self {
            keys: Arc::new(crate::credentials::CredentialManager::anthropic()),
            claude: Arc::new(earshot_runtime::claude_code::InstalledClaudeCode::meeting_start()),
            codex: Arc::new(earshot_runtime::codex::InstalledCodex::meeting_start()),
        }
    }
}

/// Decides whether to ask one of the user's computers now (the app:
/// `offload::choose_device_now` once sync is ready).
pub type ComputerChooser = Arc<dyn Fn(DeviceId) -> OffloadChoice + Send + Sync>;

/// Where the app puts its [`ComputerChooser`] once sync is ready (shared by the meeting driver's
/// pre-flight, the jobs and the offload host).
pub type ComputerSlot = Arc<std::sync::OnceLock<ComputerChooser>>;

/// Runs `f` with the production writers of a run (`host::SettingsWriters`) over `models` and
/// `probes`; each computer step from `computers` (none: every computer reads as sync off).
pub fn with_writers<R>(
    models: &ModelDir,
    keys: &dyn ApiKeyStore,
    claude: &dyn ClaudeCodeProbe,
    codex: &dyn CodexProbe,
    computers: Option<&dyn Fn(DeviceId) -> OffloadChoice>,
    f: impl FnOnce(&SettingsWriters<'_>) -> R,
) -> R {
    let hardware = earshot_runtime::hardware();
    let writers = SettingsWriters {
        models,
        keys,
        claude,
        codex,
        dll_dirs: host::dll_search_dirs(),
        order: earshot_runtime::backends::accelerator_order(),
        hardware: &hardware,
        computers,
    };
    f(&writers)
}

/// The chooser in `slot`, remembering each computer's name and writer kind for the copy.
#[must_use]
pub fn chooser_of(slot: &ComputerSlot) -> Option<ComputerChooser> {
    slot.get().cloned()
}

/// `choose` as a borrowed `Fn`, remembering what it answers about each computer.
pub fn remembering(choose: &ComputerChooser, device: DeviceId) -> OffloadChoice {
    let choice = choose(device);
    match &choice {
        OffloadChoice::Ask { name, writer, .. } => crate::offload::remember_computer(
            device,
            Some(name.clone()).filter(|n| !n.is_empty()),
            Some(*writer),
        ),
        OffloadChoice::HereInstead { name, .. } => {
            crate::offload::remember_computer(device, name.clone(), None);
        }
        OffloadChoice::Here => {}
    }
    choice
}

// ---- the Summaries page ----

/// One step as the page sends and reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind")]
pub enum StepChoice {
    /// The local model.
    Local,
    /// The user's one endpoint.
    Endpoint,
    /// Claude through Claude Code.
    ClaudeCode,
    /// OpenAI through Codex.
    Codex,
    /// One of the user's other computers.
    Computer {
        /// Its device id.
        device: String,
    },
}

impl StepChoice {
    /// The choice of `step`.
    #[must_use]
    pub fn of(step: OrderStep) -> Self {
        match step {
            OrderStep::Writer(WriterStep::Local) => Self::Local,
            OrderStep::Writer(WriterStep::Endpoint) => Self::Endpoint,
            OrderStep::Writer(WriterStep::ClaudeCode) => Self::ClaudeCode,
            OrderStep::Writer(WriterStep::Codex) => Self::Codex,
            OrderStep::Computer(d) => Self::Computer {
                device: d.to_string(),
            },
        }
    }

    /// The step of this choice.
    ///
    /// # Errors
    /// [`IpcError::invalid`] for a device id that is not one.
    pub fn step(&self) -> Result<OrderStep, IpcError> {
        Ok(match self {
            Self::Local => OrderStep::LOCAL,
            Self::Endpoint => OrderStep::Writer(WriterStep::Endpoint),
            Self::ClaudeCode => OrderStep::Writer(WriterStep::ClaudeCode),
            Self::Codex => OrderStep::Writer(WriterStep::Codex),
            Self::Computer { device } => OrderStep::Computer(crate::offload::device_id(device)?),
        })
    }
}

/// One step with its copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct StepView {
    /// The step.
    pub step: StepChoice,
    /// Its label.
    pub label: String,
    /// Where it sends the transcript.
    pub destination: String,
}

/// The order as the page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SummaryOrderView {
    /// No summary.
    pub none: bool,
    /// The steps in order (empty with `none`).
    pub steps: Vec<StepView>,
    /// Every step the page can offer besides the online service: the local model, then each
    /// computer that writes summaries for the others, or is in the order (T14.72).
    pub offered: Vec<StepView>,
    /// The one Online service row (T14.72, docs/summary-order.md 12.8).
    pub online: OnlineRowView,
    /// What the user is told about the stored order (fixed copy).
    pub notes: Vec<String>,
    /// The most steps an order holds.
    pub max_steps: u32,
}

/// A service the Online service row's picker names (T14.72; the runtime's `Service`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub enum ServiceChoice {
    /// Claude through Claude Code.
    ClaudeCode,
    /// OpenAI through Codex.
    Codex,
    /// The endpoint on the Anthropic API.
    AnthropicApi,
    /// The endpoint on the user's own server.
    OwnServer,
}

impl ServiceChoice {
    /// The choice of `service`.
    #[must_use]
    pub fn of(service: Service) -> Self {
        match service {
            Service::ClaudeCode => Self::ClaudeCode,
            Service::Codex => Self::Codex,
            Service::AnthropicApi => Self::AnthropicApi,
            Service::OwnServer => Self::OwnServer,
        }
    }

    /// The service of this choice.
    #[must_use]
    pub fn service(self) -> Service {
        match self {
            Self::ClaudeCode => Service::ClaudeCode,
            Self::Codex => Service::Codex,
            Self::AnthropicApi => Service::AnthropicApi,
            Self::OwnServer => Service::OwnServer,
        }
    }
}

/// The one Online service row (T14.72, docs/summary-order.md 12.8): never an online writer that
/// is not the pick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct OnlineRowView {
    /// The service picked; `null` before one is.
    pub service: Option<ServiceChoice>,
    /// The step the row ticks; `null` while it cannot be ticked (no service picked, or an
    /// endpoint service not set up).
    pub step: Option<StepChoice>,
    /// Why it cannot be ticked (fixed copy); `null` when it can.
    pub reason: Option<String>,
    /// The picked service's step label, as a [`StepView`] of its step carries it
    /// ([`step_label`]); `null` with no pick.
    pub label: Option<String>,
    /// Where the picked service sends the transcript, as a [`StepView`] of its step carries it
    /// ([`destination`]); `null` with no pick.
    pub destination: Option<String>,
}

/// The Online service row of `services`' store, and the notes about the pick (fixed copy).
///
/// # Errors
/// Store errors.
pub fn online_row(services: &Services) -> Result<(OnlineRowView, Vec<String>), IpcError> {
    let (pick, notes, settings) = {
        let db = services.store();
        let (pick, notes) = earshot_runtime::summary_order::online_service(&db)?;
        let (settings, _) = earshot_runtime::summary_settings::summary_settings(&db)?;
        (pick, notes, settings)
    };
    // The same functions as every StepView, so the UI keeps no name rule.
    let cx = context_of(&settings);
    let picked = pick.map(|s| {
        let mut view = step_view(OrderStep::Writer(s.step()), &cx);
        // An Anthropic pick with no address yet is still Anthropic (docs/summary-order.md 12.8):
        // the step rule names any endpoint without a host "Your own server".
        if s == Service::AnthropicApi && cx.host.is_none() {
            view.label = COPY.steps.endpoint_anthropic.clone();
            view.destination = COPY.destinations.endpoint_anthropic.clone();
        }
        view
    });
    let step = pick
        .filter(|s| s.step() != WriterStep::Endpoint || settings.has_endpoint())
        .map(|s| StepChoice::of(OrderStep::Writer(s.step())));
    let reason = match (pick, &step) {
        (None, _) => Some(COPY.page.choose_service.clone()),
        (Some(_), None) => Some(COPY.page.not_set_up.clone()),
        (Some(_), Some(_)) => None,
    };
    Ok((
        OnlineRowView {
            service: pick.map(ServiceChoice::of),
            step,
            reason,
            label: picked.as_ref().map(|v| v.label.clone()),
            destination: picked.map(|v| v.destination),
        },
        notes,
    ))
}

fn step_view(step: OrderStep, cx: &StepContext) -> StepView {
    StepView {
        step: StepChoice::of(step),
        label: step_label(step, cx),
        destination: destination(step, cx),
    }
}

/// The order of `services`' store as the page shows it (asks the server for the computers when
/// sync is on).
///
/// # Errors
/// Store errors.
pub fn order_view(services: &Services, host: &SyncHost) -> Result<SummaryOrderView, IpcError> {
    let (order, notes) = earshot_runtime::summary_order::summary_order(&services.store())?;
    // Reading the computers also remembers their names and writer kinds.
    let helpers = crate::offload::helpers_view(services, host)?;
    let cx = context(services);
    let (online, pick_notes) = online_row(services)?;
    let mut offered: Vec<OrderStep> = vec![OrderStep::LOCAL];
    for h in &helpers.helpers {
        if let Ok(d) = crate::offload::device_id(&h.id) {
            offered.push(OrderStep::Computer(d));
        }
    }
    for s in order.steps() {
        // The online writer is the Online service row, never an offered step.
        if !offered.contains(s) && !matches!(s, OrderStep::Writer(w) if w.is_online()) {
            offered.push(*s);
        }
    }
    let mut notes = notes;
    notes.extend(pick_notes);
    Ok(SummaryOrderView {
        none: order.is_none(),
        steps: order.steps().iter().map(|s| step_view(*s, &cx)).collect(),
        offered: offered.into_iter().map(|s| step_view(s, &cx)).collect(),
        online,
        notes,
        max_steps: u32::try_from(earshot_runtime::summary_order::MAX_STEPS).unwrap_or(u32::MAX),
    })
}

/// The UI error of a refused order.
#[must_use]
pub fn order_error(e: SummaryOrderError) -> IpcError {
    match e {
        SummaryOrderError::Store(e) => IpcError::from(e),
        SummaryOrderError::Settings(e) => crate::summaries::settings_error(e),
        SummaryOrderError::StaleProvider => IpcError::invalid(COPY.page.settings_changed.clone()),
        SummaryOrderError::NotThePick | SummaryOrderError::TwoOnline => {
            IpcError::invalid(COPY.page.not_the_service.clone())
        }
        other => IpcError::invalid(crate::summaries::sentence(&other.to_string())),
    }
}

/// Stores the order of `steps` (empty: no summary), with `settings` when the page changes both
/// (the endpoint form under a step); returns the order as stored.
///
/// # Errors
/// `invalid_setting` (nothing stored): too many steps, a step twice, this computer, an endpoint
/// step without usable endpoint fields; store errors.
pub fn set_order(
    services: &Services,
    host: &SyncHost,
    steps: &[StepChoice],
    settings: Option<&SummarySettingsValue>,
) -> Result<SummaryOrderView, IpcError> {
    let steps = steps
        .iter()
        .map(StepChoice::step)
        .collect::<Result<Vec<_>, _>>()?;
    let order = SummaryOrder::new(steps).map_err(order_error)?;
    let settings = settings.map(SummarySettingsValue::settings);
    earshot_runtime::summary_order::set_summary_order(
        &mut services.store(),
        &order,
        settings.as_ref(),
    )
    .map_err(order_error)?;
    order_view(services, host)
}

/// The Summaries page's order (asks the server for the computers).
#[tauri::command]
#[specta::specta]
pub async fn summary_order(
    state: tauri::State<'_, crate::ipc::AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
) -> Result<SummaryOrderView, IpcError> {
    let services = state.services()?;
    let host = Arc::clone(&sync);
    crate::ipc::blocking(move || order_view(&services, &host)).await
}

/// Stores the order of summary writers (empty: no summary), with the endpoint settings when the
/// page changes both.
#[tauri::command]
#[specta::specta]
pub async fn set_summary_order(
    state: tauri::State<'_, crate::ipc::AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    steps: Vec<StepChoice>,
    settings: Option<SummarySettingsValue>,
) -> Result<SummaryOrderView, IpcError> {
    let services = state.services()?;
    let host = Arc::clone(&sync);
    crate::ipc::blocking(move || set_order(&services, &host, &steps, settings.as_ref())).await
}

/// What picking a service returns: both views the Summaries page caches (T12.63b's rule: the
/// hook replaces both before it releases busy).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct OnlineServiceSaved {
    /// The settings as stored.
    pub settings: crate::summaries::SummarySettingsView,
    /// The order as stored.
    pub order: SummaryOrderView,
}

/// Picks `service` as the one online service (docs/summary-order.md 12.6, through
/// `summary_order::set_online_service`); returns both views as stored.
///
/// # Errors
/// `invalid_setting` (nothing stored); store errors.
pub fn pick_service(
    services: &Services,
    host: &SyncHost,
    service: ServiceChoice,
) -> Result<OnlineServiceSaved, IpcError> {
    earshot_runtime::summary_order::set_online_service(&mut services.store(), service.service())
        .map_err(order_error)?;
    Ok(OnlineServiceSaved {
        settings: crate::summaries::settings_view(services)?,
        order: order_view(services, host)?,
    })
}

/// Picks the one online service; returns the settings and the order as stored.
#[tauri::command]
#[specta::specta]
pub async fn set_online_service(
    state: tauri::State<'_, crate::ipc::AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    service: ServiceChoice,
) -> Result<OnlineServiceSaved, IpcError> {
    let services = state.services()?;
    let host = Arc::clone(&sync);
    crate::ipc::blocking(move || pick_service(&services, &host, service)).await
}

// ---- re-summarise ----

/// One writer the re-summarise menu offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ResummariseItem {
    /// The writer.
    pub step: StepChoice,
    /// Its label.
    pub label: String,
    /// Why it cannot be chosen (a meeting kept on this computer); `null` when it can.
    pub disabled: Option<String>,
}

/// The re-summarise menu's writers on this computer (computers come from the helpers list).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ResummariseView {
    /// Every writer that can run here now, labelled as on the Summaries page.
    pub writers: Vec<ResummariseItem>,
}

/// What can run on this computer now, for the re-summarise menu (production:
/// [`InstalledWriters`]).
pub trait WritersHere {
    /// The local summary model is installed.
    fn local_installed(&self, services: &Services) -> bool;
    /// An Anthropic API key is saved.
    fn key_saved(&self) -> bool;
    /// Claude Code is installed.
    fn claude_installed(&self) -> bool;
    /// Codex is installed.
    fn codex_installed(&self) -> bool;
}

/// The production [`WritersHere`]: the models folder, Credential Manager (asked whether a key
/// is saved, never read) and the CLIs found where they are installed (nothing is run).
pub struct InstalledWriters;

impl WritersHere for InstalledWriters {
    fn local_installed(&self, services: &Services) -> bool {
        local_installed(services, &host::model_dir(&services.data))
    }

    fn key_saved(&self) -> bool {
        use crate::credentials::KeyVault;
        crate::credentials::CredentialManager::anthropic()
            .has()
            .unwrap_or(false)
    }

    fn claude_installed(&self) -> bool {
        earshot_runtime::claude_code::ClaudeCli::find().is_some()
    }

    fn codex_installed(&self) -> bool {
        earshot_runtime::codex::CodexCli::find().is_some()
    }
}

/// Whether the local summary model the settings choose is installed in `models`.
#[must_use]
pub fn local_installed(services: &Services, models: &ModelDir) -> bool {
    let settings = {
        let db = services.store();
        host::summary_for_writer(
            &db,
            earshot_runtime::summary_settings::SummaryWriter::OnThisComputer,
            &earshot_runtime::backends::accelerator_order(),
            &earshot_runtime::hardware(),
            &earshot_runtime::summary_settings::NoApiKeys,
            SummaryPrivacy::Writer,
        )
    };
    settings.is_ok_and(|s| {
        matches!(
            host::summary_plan(
                &s.request,
                earshot_store::total_memory(),
                s.placement.gpu,
                models
            ),
            Ok(host::SummaryPlan::Local(_))
        )
    })
}

/// The re-summarise menu's writers for `meeting` (docs/summary-order.md 5 and 12.9): the local
/// model if installed; the one online service picked, ticked or not, when it can run by today's
/// rule (Claude Code or Codex installed; the endpoint set, with a key saved for its address when
/// it is Anthropic). No other online writer is offered. For a meeting kept on this computer the
/// online one is disabled with the reason until "Allow".
///
/// # Errors
/// Store errors.
pub fn resummarise_view(
    services: &Services,
    meeting: EntityId,
    here: &dyn WritersHere,
) -> Result<ResummariseView, IpcError> {
    let (settings, _) = earshot_runtime::summary_settings::summary_settings(&services.store())?;
    let kept = earshot_runtime::keep_local::summary_privacy(&services.store(), meeting)
        == SummaryPrivacy::KeptLocal;
    let cx = context_of(&settings);
    let mut steps = Vec::new();
    if here.local_installed(services) {
        steps.push(WriterStep::Local);
    }
    // An Anthropic key counts only for the address it was saved for (T14.31), as on the
    // Summaries page and in the run itself.
    let key_usable = || -> Result<bool, IpcError> {
        Ok(here.key_saved()
            && earshot_runtime::summary_settings::api_key_bound(&services.store(), &settings)?)
    };
    let (pick, _) = earshot_runtime::summary_order::online_service(&services.store())?;
    match pick.map(Service::step) {
        Some(WriterStep::Endpoint)
            if settings.has_endpoint()
                && (settings.provider != EndpointProvider::Anthropic || key_usable()?) =>
        {
            steps.push(WriterStep::Endpoint);
        }
        Some(WriterStep::ClaudeCode) if here.claude_installed() => {
            steps.push(WriterStep::ClaudeCode);
        }
        Some(WriterStep::Codex) if here.codex_installed() => steps.push(WriterStep::Codex),
        _ => {}
    }
    Ok(ResummariseView {
        writers: steps
            .into_iter()
            .map(|w| ResummariseItem {
                step: StepChoice::of(OrderStep::Writer(w)),
                label: step_label(OrderStep::Writer(w), &cx),
                disabled: (kept && w.is_remote()).then(|| COPY.resummarise.kept_local.clone()),
            })
            .collect(),
    })
}

/// The re-summarise menu's writers for a meeting.
#[tauri::command]
#[specta::specta]
pub async fn resummarise_writers(
    state: tauri::State<'_, crate::ipc::AppState>,
    meeting: String,
) -> Result<ResummariseView, IpcError> {
    let services = state.services()?;
    crate::ipc::blocking(move || {
        resummarise_view(
            &services,
            crate::detail::parse_id(&meeting)?,
            &InstalledWriters,
        )
    })
    .await
}

/// Whether a re-summarise may name `step` (docs/summary-order.md 12.9): an online writer only
/// when it is the service picked, read now. The menu is not the check: a menu read before the
/// pick changed may still name another.
///
/// # Errors
/// `invalid_setting` with `page.not_the_service`; store errors.
pub fn named_step_allowed(services: &Services, step: OrderStep) -> Result<(), IpcError> {
    if let OrderStep::Writer(w) = step
        && w.is_online()
    {
        let (pick, _) = earshot_runtime::summary_order::online_service(&services.store())?;
        if pick.map(Service::step) != Some(w) {
            return Err(IpcError::invalid(COPY.page.not_the_service.clone()));
        }
    }
    Ok(())
}

/// Starts a re-summary of `meeting` by the one writer `step` names (a named run: no next step).
/// A computer is asked through `ask_summary_helper`. An online writer that is not the service
/// picked is refused before a job starts ([`named_step_allowed`]).
#[tauri::command]
#[specta::specta]
pub async fn resummarise_with(
    state: tauri::State<'_, crate::ipc::AppState>,
    jobs: tauri::State<'_, crate::jobs::JobRunner>,
    meeting: String,
    step: StepChoice,
) -> Result<(), IpcError> {
    let services = state.services()?;
    let jobs = jobs.inner().clone();
    crate::ipc::blocking(move || resummarise_named(&services, &jobs, &meeting, &step)).await
}

/// The body of [`resummarise_with`] (its only caller, and the tests'): a writer step only (a
/// computer goes through `ask_summary_helper`), an online writer only when it is the pick
/// ([`named_step_allowed`]), then the job.
///
/// # Errors
/// `invalid_setting` with `page.not_the_service`; a meeting id that is not one; the job
/// runner's refusals (busy); store errors.
pub fn resummarise_named(
    services: &Services,
    jobs: &crate::jobs::JobRunner,
    meeting: &str,
    step: &StepChoice,
) -> Result<(), IpcError> {
    let step = match step.step()? {
        OrderStep::Writer(w) => OrderStep::Writer(w),
        OrderStep::Computer(_) => return Err(IpcError::internal()),
    };
    let meeting = crate::detail::parse_id(meeting)?;
    named_step_allowed(services, step)?;
    jobs.start_summary(
        services,
        meeting,
        crate::jobs::SummaryStart::Named(step),
        None,
    )
}

#[cfg(test)]
#[path = "summary_order_tests.rs"]
mod tests;
