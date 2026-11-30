//! The phone's Summaries section (T10.9b): who writes this phone's summaries, in order (the
//! user's computers and the one online service), and the online service's setup (address,
//! model and the Anthropic API key). The rules are T10.10a's (`phone_summaries`) and the
//! runtime's; this file only shapes what the page shows and maps refusals to fixed copy.
//!
//! - The view ([`page`]) carries the desktop's shapes where the page reuses its parts
//!   (`StepView`, `StepChoice`, `OnlineRowView`, `ServiceChoice`, pinned by key names in the
//!   tests): the stored steps, the computers the vault lists as offering summaries (asked of the
//!   relay only while sync is on), the one online row (only the Anthropic API or your own server:
//!   Claude Code and Codex cannot run here, [`agent_cli`]) and whether a key is saved for the
//!   address. The key itself never enters a view or an error. Steps the phone does not run (the
//!   local model, which a fresh store's default order holds, and the agent CLIs) are not shown,
//!   so a save of the page's order leaves them out.
//! - The relay is asked for the computers only when the section opens ([`page`]); a change
//!   answers with the section read without listing ([`reread`]), or with nothing when that read
//!   fails, because the change is already stored ([`answer`]).
//! - Every refusal is fixed copy: the desktop's order and settings refusals (from
//!   `summary_order_cases.json` and the runtime's reasons as sentences), the phone's words for
//!   Android Keystore failing ([`key_unreadable`]) and for a step the phone cannot run.

use std::collections::BTreeMap;

use earshot_core::identity::DeviceId;
use earshot_keystore_android::ApiKeyVault;
use earshot_runtime::Services;
use earshot_runtime::summary_order::{
    OrderStep, Service, SummaryOrderError, WriterStep, online_service, summary_order,
};
use earshot_runtime::summary_settings::{
    ANTHROPIC_DEFAULT_URL, ApiKeyError, EndpointProvider, SummarySettings, SummarySettingsError,
    summary_settings,
};
use earshot_views::summary_order::{
    COPY, Here, Named, StepContext, destination, sentence, step_label,
};
use serde::{Deserialize, Serialize};

use crate::PhoneError;
use crate::phone_summaries::{Endpoint, PhoneKeyError, PhoneOrderError, PhoneService, online_view};
use crate::phone_sync::PhoneSync;

/// The kind of a refused setting, as the desktop's (`invalid_setting`).
pub const INVALID_KIND: &str = "invalid_setting";

/// The kind of a key that could not be stored, read or removed, as the desktop's (`api_key`).
pub const API_KEY_KIND: &str = "api_key";

/// What the phone says when Android Keystore could not be read (approved by the owner,
/// 2026-11-30; the table's `phone.key_unreadable`).
#[must_use]
pub fn key_unreadable() -> &'static str {
    &COPY.phone.key_unreadable
}

/// What the phone says of a stored pick of Claude Code or Codex (the table's `phone.agent_cli`).
#[must_use]
pub fn agent_cli() -> &'static str {
    &COPY.phone.agent_cli
}

/// One step as the page sends and reads it (the desktop's `StepChoice` shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum StepChoice {
    /// The local model (never offered here; read back only from an order stored elsewhere).
    Local,
    /// The one endpoint.
    Endpoint,
    /// Claude through Claude Code (never offered here).
    ClaudeCode,
    /// OpenAI through Codex (never offered here).
    Codex,
    /// One of the user's computers.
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
    /// [`INVALID_KIND`] for a device id that is not one.
    pub fn step(&self) -> Result<OrderStep, PhoneError> {
        Ok(match self {
            Self::Local => OrderStep::LOCAL,
            Self::Endpoint => OrderStep::Writer(WriterStep::Endpoint),
            Self::ClaudeCode => OrderStep::Writer(WriterStep::ClaudeCode),
            Self::Codex => OrderStep::Writer(WriterStep::Codex),
            Self::Computer { device } => OrderStep::Computer(device_id(device)?),
        })
    }
}

/// A device id from the UI (or from the relay's list).
fn device_id(text: &str) -> Result<DeviceId, PhoneError> {
    // A device id is a UUID as an entity id is (the same text form).
    text.parse::<earshot_core::identity::EntityId>()
        .map(|id| DeviceId::from_bytes(*id.as_uuid().as_bytes()))
        .map_err(|_| PhoneError::new(crate::INVALID_ID_KIND, crate::INVALID_ID_COPY, false))
}

/// One step with its copy (the desktop's `StepView` shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepView {
    /// The step.
    pub step: StepChoice,
    /// Its label.
    pub label: String,
    /// Where it sends the transcript.
    pub destination: String,
}

fn step_view(step: OrderStep, cx: &StepContext) -> StepView {
    StepView {
        step: StepChoice::of(step),
        label: step_label(step, cx),
        destination: destination(step, cx),
    }
}

/// The two services the phone's picker names (the desktop's `ServiceChoice` words).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceChoice {
    /// The endpoint on the Anthropic API.
    AnthropicApi,
    /// The endpoint on the user's own server.
    OwnServer,
}

impl ServiceChoice {
    /// The phone's service of this choice.
    #[must_use]
    pub fn phone(self) -> PhoneService {
        match self {
            Self::AnthropicApi => PhoneService::AnthropicApi,
            Self::OwnServer => PhoneService::OwnServer,
        }
    }

    fn of(service: PhoneService) -> Self {
        match service {
            PhoneService::AnthropicApi => Self::AnthropicApi,
            PhoneService::OwnServer => Self::OwnServer,
        }
    }
}

/// The one Online service row (the desktop's `OnlineRowView` shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OnlineRowView {
    /// The service picked; `null` before one is, and for Claude Code or Codex.
    pub service: Option<ServiceChoice>,
    /// The step the row ticks; `null` while it cannot be ticked.
    pub step: Option<StepChoice>,
    /// Why it cannot be ticked (fixed copy); `null` when it can.
    pub reason: Option<String>,
    /// The picked service's step label; `null` with no pick.
    pub label: Option<String>,
    /// Where the picked service sends the transcript; `null` with no pick.
    pub destination: Option<String>,
}

/// The endpoint's provider (the desktop's `ProviderChoice` words).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ProviderChoice {
    /// An OpenAI-compatible server.
    OpenAiCompatible,
    /// The Anthropic API.
    Anthropic,
}

/// The endpoint as the setup form shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EndpointView {
    /// Its provider.
    pub provider: ProviderChoice,
    /// The address, empty when none.
    pub url: String,
    /// The model, empty when none.
    pub model: String,
}

/// The phone's Summaries section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneSummariesView {
    /// The steps in order (empty: nothing chosen).
    pub steps: Vec<StepView>,
    /// The computers the page offers: each that offers summaries, then any in the order.
    pub offered: Vec<StepView>,
    /// The one Online service row.
    pub online: OnlineRowView,
    /// What the user is told about the stored order and pick (fixed copy).
    pub notes: Vec<String>,
    /// The most steps an order holds.
    pub max_steps: u32,
    /// Why the computers could not be listed (fixed copy), `null` when they were or sync is off.
    pub devices_problem: Option<String>,
    /// The endpoint's settings.
    pub endpoint: EndpointView,
    /// The Anthropic API address, offered when the address is empty.
    pub anthropic_url: String,
    /// The stored address's host, `null` without a usable address: what the disclosure names.
    pub endpoint_host: Option<String>,
    /// Whether the stored address is this device or the local network (no disclosure then).
    pub endpoint_local: bool,
    /// Whether an Anthropic key is saved for the address (never the key).
    pub key_saved: bool,
    /// [`key_unreadable`] when Android Keystore could not be read.
    pub key_problem: Option<String>,
    /// [`agent_cli`] when the stored pick is Claude Code or Codex.
    pub agent_cli_note: Option<String>,
}

/// What the page asks of the phone's sync (production: [`PhoneSync`]): whether sync is set up
/// and on, the vault's devices from the relay (one request each call), and the names heard.
pub trait Computers {
    /// Whether sync is set up and on (read from this device only, no request).
    fn on(&self, services: &Services) -> bool;
    /// The vault's devices, asked of the relay.
    ///
    /// # Errors
    /// Fixed copy of the problem.
    fn devices(
        &self,
        services: &Services,
    ) -> Result<Vec<earshot_views::sync::SyncDeviceView>, PhoneError>;
    /// The computers' names, kinds and places heard so far.
    fn names(&self) -> BTreeMap<DeviceId, Named>;
}

impl Computers for PhoneSync {
    fn on(&self, services: &Services) -> bool {
        crate::phone_sync::view(services, self).is_ok_and(|v| v.set_up && v.on)
    }
    fn devices(
        &self,
        services: &Services,
    ) -> Result<Vec<earshot_views::sync::SyncDeviceView>, PhoneError> {
        crate::phone_sync::devices(services, self)
    }
    fn names(&self) -> BTreeMap<DeviceId, Named> {
        PhoneSync::names(self)
    }
}

/// The computers the vault lists as offering summaries (never this phone), with the names the
/// phone has heard. The relay is asked only when `list` and while sync is set up and on.
fn listed(
    services: &Services,
    sync: Option<&dyn Computers>,
    list: bool,
) -> (Vec<DeviceId>, Option<String>, BTreeMap<DeviceId, Named>) {
    let Some(sync) = sync else {
        return (Vec::new(), None, BTreeMap::new());
    };
    if !list || !sync.on(services) {
        return (Vec::new(), None, sync.names());
    }
    match sync.devices(services) {
        Ok(devices) => (
            devices
                .iter()
                .filter(|d| !d.this_device && d.offers_summaries)
                .filter_map(|d| device_id(&d.id).ok())
                .collect(),
            None,
            sync.names(),
        ),
        Err(e) => (Vec::new(), Some(e.message), sync.names()),
    }
}

/// The online row of `pick` and `settings` (the desktop's rule for the two endpoint services:
/// a pick with no address or model cannot be ticked yet; an Anthropic pick with no address is
/// still named Anthropic).
fn online_row(
    pick: Option<Service>,
    settings: &SummarySettings,
    cx: &StepContext,
) -> OnlineRowView {
    let phone = pick.and_then(PhoneService::of);
    let endpoint = OrderStep::Writer(WriterStep::Endpoint);
    let picked = phone.map(|s| {
        let mut view = step_view(endpoint, cx);
        if s == PhoneService::AnthropicApi && cx.host.is_none() {
            view.label = COPY.steps.endpoint_anthropic.clone();
            view.destination = COPY.destinations.endpoint_anthropic.clone();
        }
        view
    });
    let step = phone
        .filter(|_| settings.has_endpoint())
        .map(|_| StepChoice::Endpoint);
    let reason = match (phone, &step) {
        (None, _) => Some(COPY.page.choose_service.clone()),
        (Some(_), None) => Some(COPY.page.not_set_up.clone()),
        (Some(_), Some(_)) => None,
    };
    OnlineRowView {
        service: phone.map(ServiceChoice::of),
        step,
        reason,
        label: picked.as_ref().map(|v| v.label.clone()),
        destination: picked.map(|v| v.destination),
    }
}

/// Whether the phone runs `step`: a computer, or the one endpoint.
fn runs_here(step: OrderStep) -> bool {
    matches!(
        step,
        OrderStep::Computer(_) | OrderStep::Writer(WriterStep::Endpoint)
    )
}

/// The phone's Summaries section as it is now, the computers asked of the relay.
///
/// # Errors
/// Fixed copy of a store failure.
pub fn page(
    services: &Services,
    sync: Option<&dyn Computers>,
    keys: &dyn ApiKeyVault,
) -> Result<PhoneSummariesView, PhoneError> {
    page_listing(services, sync, keys, true)
}

/// [`page`], asking the relay for the computers only when `list`: the section's opening. A
/// meeting's page and the answer to every change read without listing (the section keeps the
/// computers it last listed), so a relay that does not answer never holds up a tick.
///
/// # Errors
/// Fixed copy of a store failure.
pub fn page_listing(
    services: &Services,
    sync: Option<&dyn Computers>,
    keys: &dyn ApiKeyVault,
    list: bool,
) -> Result<PhoneSummariesView, PhoneError> {
    let (computers, devices_problem, names) = listed(services, sync, list);
    let online = online_view(services, keys).map_err(key_error)?;
    let (order, pick, settings, notes) = {
        let db = services.store();
        let (order, notes) = summary_order(&db).map_err(store_error)?;
        let (pick, pick_notes) = online_service(&db).map_err(store_error)?;
        let (settings, _) = summary_settings(&db).map_err(store_error)?;
        let mut all = notes;
        all.extend(pick_notes);
        (order, pick, settings, all)
    };
    let cx = StepContext::of(&settings, names).on(Here::Phone);
    let mut offered: Vec<OrderStep> = computers.into_iter().map(OrderStep::Computer).collect();
    for s in order.steps() {
        if matches!(s, OrderStep::Computer(_)) && !offered.contains(s) {
            offered.push(*s);
        }
    }
    Ok(PhoneSummariesView {
        // Only the steps the phone runs: the local model (the default order of a fresh store)
        // and the agent CLIs write nothing here, so the page never shows them as chosen.
        steps: order
            .steps()
            .iter()
            .filter(|s| runs_here(**s))
            .map(|s| step_view(*s, &cx))
            .collect(),
        offered: offered.into_iter().map(|s| step_view(s, &cx)).collect(),
        online: online_row(pick, &settings, &cx),
        notes,
        max_steps: u32::try_from(earshot_runtime::summary_order::MAX_STEPS).unwrap_or(u32::MAX),
        devices_problem,
        endpoint: EndpointView {
            provider: match settings.provider {
                EndpointProvider::Anthropic => ProviderChoice::Anthropic,
                EndpointProvider::OpenAiCompatible => ProviderChoice::OpenAiCompatible,
            },
            url: settings.url.clone(),
            model: settings.model.clone(),
        },
        anthropic_url: ANTHROPIC_DEFAULT_URL.to_owned(),
        endpoint_host: settings.endpoint_host(),
        endpoint_local: settings.endpoint_is_local(),
        key_saved: online.key_saved,
        key_problem: online.key_unreadable.then(|| key_unreadable().to_owned()),
        agent_cli_note: online.agent_cli_picked.then(|| agent_cli().to_owned()),
    })
}

/// A store failure, in the phone's words.
fn store_error(e: impl Into<earshot_runtime::RuntimeError>) -> PhoneError {
    crate::speaker_error(
        earshot_views::ViewError::Runtime(e.into()),
        crate::READ_FAILED_COPY,
    )
}

/// The page's words for a refused setting (the desktop's `settings_error`).
fn settings_error(e: SummarySettingsError) -> PhoneError {
    match e {
        SummarySettingsError::Store(e) => change_error(e),
        SummarySettingsError::StaleProvider => {
            PhoneError::new(INVALID_KIND, &COPY.page.settings_changed, false)
        }
        SummarySettingsError::NotTheService => {
            PhoneError::new(INVALID_KIND, &COPY.page.not_the_service, false)
        }
        other => PhoneError::new(INVALID_KIND, &sentence(&other.to_string()), false),
    }
}

/// A store failure while changing something, in the phone's words.
fn change_error(e: earshot_runtime::RuntimeError) -> PhoneError {
    crate::speaker_error(
        earshot_views::ViewError::Runtime(e),
        crate::CHANGE_FAILED_COPY,
    )
}

/// The page's words for a refused order (the desktop's `order_error`).
#[must_use]
pub fn order_error(e: SummaryOrderError) -> PhoneError {
    match e {
        SummaryOrderError::Store(e) => change_error(e),
        SummaryOrderError::Settings(e) => settings_error(e),
        SummaryOrderError::StaleProvider => {
            PhoneError::new(INVALID_KIND, &COPY.page.settings_changed, false)
        }
        SummaryOrderError::NotThePick | SummaryOrderError::TwoOnline => {
            PhoneError::new(INVALID_KIND, &COPY.page.not_the_service, false)
        }
        other => PhoneError::new(INVALID_KIND, &sentence(&other.to_string()), false),
    }
}

/// The page's words for an order the phone refused before storing it.
#[must_use]
pub fn phone_order_error(e: PhoneOrderError) -> PhoneError {
    match e {
        // Claude Code and Codex: the page's own note about them.
        PhoneOrderError::NotOnPhone(OrderStep::Writer(
            WriterStep::ClaudeCode | WriterStep::Codex,
        )) => PhoneError::new(INVALID_KIND, agent_cli(), false),
        // The page never offers the local model.
        PhoneOrderError::NotOnPhone(_) => {
            PhoneError::new(INVALID_KIND, crate::CHANGE_FAILED_COPY, false)
        }
        PhoneOrderError::PlainHttpToItself => {
            PhoneError::new(INVALID_KIND, &COPY.phone.loopback_http, false)
        }
        PhoneOrderError::Order(e) => order_error(e),
    }
}

/// The page's words for a key that could not be stored, read or removed: never the key or the
/// Keystore's own text.
#[must_use]
pub fn key_error(e: PhoneKeyError) -> PhoneError {
    match e {
        // Not a key (nothing stored): the runtime's reason, as the desktop shows it.
        PhoneKeyError::Key(e @ ApiKeyError::Invalid(_)) => {
            PhoneError::new(INVALID_KIND, &sentence(&e.to_string()), false)
        }
        PhoneKeyError::Key(
            ApiKeyError::Missing | ApiKeyError::Unsupported | ApiKeyError::Store(_),
        ) => PhoneError::new(API_KEY_KIND, key_unreadable(), true),
        PhoneKeyError::Store(e) => change_error(e),
    }
}

/// How the section is read after a change (production: [`reread`]).
pub type Reread<'a> = &'a dyn Fn(&Services) -> Result<PhoneSummariesView, PhoneError>;

/// The section after a change: read without asking the relay.
///
/// # Errors
/// Fixed copy of a store failure.
pub fn reread(
    services: &Services,
    sync: Option<&dyn Computers>,
    keys: &dyn ApiKeyVault,
) -> Result<PhoneSummariesView, PhoneError> {
    page_listing(services, sync, keys, false)
}

/// The answer to a change already stored: the section read again, or `None` when that read
/// failed (the change stands: it never answers as a refusal, AGENTS T11.6c).
fn answer(services: &Services, read: Reread<'_>) -> Option<PhoneSummariesView> {
    read(services).ok()
}

/// Stores the order of `steps`, with the endpoint's address and model when `endpoint` is given,
/// then reads the section again without listing ([`answer`]).
///
/// # Errors
/// Fixed copy of the refusal (nothing stored).
pub fn set_order(
    services: &Services,
    steps: &[StepChoice],
    endpoint: Option<Endpoint>,
    read: Reread<'_>,
) -> Result<Option<PhoneSummariesView>, PhoneError> {
    let steps = steps
        .iter()
        .map(StepChoice::step)
        .collect::<Result<Vec<_>, _>>()?;
    crate::phone_summaries::set_order(services, steps, endpoint).map_err(phone_order_error)?;
    Ok(answer(services, read))
}

/// Picks `service` as the one online service, then reads the section again ([`answer`]).
///
/// # Errors
/// Fixed copy of the refusal (nothing stored).
pub fn pick(
    services: &Services,
    service: ServiceChoice,
    read: Reread<'_>,
) -> Result<Option<PhoneSummariesView>, PhoneError> {
    crate::phone_summaries::pick_service(services, service.phone()).map_err(order_error)?;
    Ok(answer(services, read))
}

/// Stores the Anthropic API key (`key` is wiped inside, on every path), then reads the section
/// again ([`answer`]). The answer never holds the key.
///
/// # Errors
/// Fixed copy of the refusal; the key is never in it.
pub fn save_key(
    services: &Services,
    keys: &dyn ApiKeyVault,
    key: String,
    read: Reread<'_>,
) -> Result<Option<PhoneSummariesView>, PhoneError> {
    crate::phone_summaries::set_api_key(services, keys, key).map_err(key_error)?;
    Ok(answer(services, read))
}

/// Removes the Anthropic API key, then reads the section again ([`answer`]).
///
/// # Errors
/// Fixed copy of the refusal.
pub fn remove_key(
    services: &Services,
    keys: &dyn ApiKeyVault,
    read: Reread<'_>,
) -> Result<Option<PhoneSummariesView>, PhoneError> {
    crate::phone_summaries::remove_api_key(services, keys).map_err(key_error)?;
    Ok(answer(services, read))
}

#[cfg(test)]
#[path = "phone_summary_page_tests.rs"]
mod tests;
