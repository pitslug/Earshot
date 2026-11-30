//! The phone's summaries through the user's one online service (T10.10a, PLAN D19 and D26), its
//! third network user and the one file that builds its writers.
//!
//! - [`writers`] is the only place the phone builds `offload::ComputersAndOnline` (pinned by
//!   `network_scan`): its cleanup, its start-up recovery and its offload host ask the stored
//!   order's computers and may write with the one online service when it is the endpoint (an
//!   OpenAI-compatible server or the Anthropic API). That path, its pins and its rules (the pick,
//!   the address rule, the key's binding to its address read with no store lock held, a kept
//!   meeting never sent, every request within `offload::ONLINE_SUMMARY_LIMIT` in all) are the
//!   runtime's (`offload_online.rs`); its one client's allowlist is exactly the endpoint's
//!   address. Claude Code and Codex cannot run on Android: the run refuses them as not installed.
//!   Before the online step's first request the phone pushes the finished meeting's rows
//!   ([`push_first`]), so they never wait for the summary.
//! - The settings the phone's Summaries page (T10.10b) writes: the pick ([`pick_service`], the
//!   two services the phone can run, so an agent CLI cannot be picked here), the order with the
//!   endpoint's address and model ([`set_order`]: computers and the online service only), and
//!   the Anthropic API key in Android Keystore ([`set_api_key`], [`has_api_key`],
//!   [`remove_api_key`]), through the desktop's rules (`summary_settings::checked_key`,
//!   the key's record naming its address, `bind_address`, `api_key_bound`). The key is never
//!   read back for a view ([`online_view`] says only whether one is saved for this address)
//!   and never enters an error.
//!
//! The commands that call these are registered with the Summaries section that calls them
//! (T10.9b, `phone_summary_page`).

use std::sync::Arc;

use earshot_core::asr::CancelToken;
use earshot_keystore_android::ApiKeyVault;
use earshot_runtime::offload::{ComputersAndOnline, ComputersOnly};
use earshot_runtime::summary_order::{
    OrderStep, Service, SummaryOrder, SummaryOrderError, WriterStep, online_service,
    set_online_service, set_summary_order,
};
use earshot_runtime::summary_settings::{
    ApiKeyError, EndpointProvider, anthropic_key_address, api_key_bound, bind_address, checked_key,
    key_saved, summary_settings, unbind_api_key,
};
use earshot_runtime::{RuntimeError, Services};

use crate::phone_sync::PhoneSync;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

/// What runs once before the online step's first request.
pub type BeforeOnline = Arc<dyn Fn(&Services) + Send + Sync>;

/// The writers the phone asks with: its computers through `computers`, the endpoint with the
/// Anthropic key in `keys`, `before` run once the endpoint step is set up and before its first
/// request (production: [`push_first`]) (module docs).
#[must_use]
pub fn writers(
    computers: ComputersOnly,
    keys: Arc<dyn ApiKeyVault>,
    before: Option<BeforeOnline>,
) -> ComputersAndOnline {
    let writers = ComputersAndOnline::new(computers, keys);
    match before {
        Some(before) => writers.before_online(before),
        None => writers,
    }
}

/// The phone's step before an online summary (T10.10a review): the bounded pass after a
/// meeting (`PhoneSync::pass_after_cleanup_on`, the paired relay only, at most its own limit),
/// so the finished meeting's rows reach the user's other devices before the summary's requests,
/// however long the endpoint takes. `stop` (the app's exit) ends it: nothing starts once it is
/// cancelled, and a pass on its way ends within the host's look interval ([`stoppable_clock`]).
/// Held weakly: the sync host owns these writers.
#[must_use]
pub fn push_first(sync: &Arc<PhoneSync>, stop: CancelToken) -> BeforeOnline {
    push_first_on(sync, stop, earshot_proc::AwakeClock::system())
}

/// [`push_first`] on `clock` (tests).
#[must_use]
pub fn push_first_on(
    sync: &Arc<PhoneSync>,
    stop: CancelToken,
    clock: earshot_proc::AwakeClock,
) -> BeforeOnline {
    let sync = Arc::downgrade(sync);
    let clock = stoppable_clock(clock, stop.clone());
    Arc::new(move |services: &Services| {
        if stop.is_cancelled() {
            return;
        }
        if let Some(sync) = sync.upgrade() {
            let _ = sync.pass_after_cleanup_on(services, &clock);
        }
    })
}

/// `clock`, read a whole pass limit ahead once `stop` is cancelled: the bounded pass reads it
/// before every request and while it waits, so it gives its requests no more time and ends
/// itself (`PassOutcome::LimitReached`). It still never goes backwards.
#[must_use]
pub fn stoppable_clock(
    clock: earshot_proc::AwakeClock,
    stop: CancelToken,
) -> earshot_proc::AwakeClock {
    earshot_proc::AwakeClock::from_fn(move || {
        let now = clock.now();
        if stop.is_cancelled() {
            now.saturating_add(crate::phone_sync::AFTER_MEETING_LIMIT)
        } else {
            now
        }
    })
}

/// The phone's API key store: Android Keystore over JNI.
#[cfg(target_os = "android")]
#[must_use]
pub fn phone_keys() -> Arc<dyn ApiKeyVault> {
    Arc::new(earshot_keystore_android::android::keystore_api_keys())
}

/// Off Android there is no Keystore (a host build of the crate, which ships nothing): no key is
/// ever held, and a save is refused as unsupported. Exact, not a stand-in: no store exists here.
#[cfg(not(target_os = "android"))]
#[must_use]
pub fn phone_keys() -> Arc<dyn ApiKeyVault> {
    Arc::new(NoKeystore)
}

/// The key store of a build with no Keystore ([`phone_keys`] off Android).
#[cfg(not(target_os = "android"))]
#[derive(Debug, Clone, Copy)]
struct NoKeystore;

#[cfg(not(target_os = "android"))]
impl earshot_runtime::summary_settings::ApiKeyStore for NoKeystore {
    fn anthropic_key(
        &self,
    ) -> Result<Option<earshot_runtime::summary_settings::SavedKey>, ApiKeyError> {
        Ok(None)
    }
}

#[cfg(not(target_os = "android"))]
impl ApiKeyVault for NoKeystore {
    fn save(&self, _key: &str, _address: &str) -> Result<(), ApiKeyError> {
        Err(ApiKeyError::Unsupported)
    }
    fn has(&self) -> Result<bool, ApiKeyError> {
        Ok(false)
    }
    fn remove(&self) -> Result<(), ApiKeyError> {
        Ok(())
    }
}

/// The online services the phone can run (the endpoint's two providers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneService {
    /// The Anthropic API with the user's key.
    AnthropicApi,
    /// The user's own OpenAI-compatible server.
    OwnServer,
}

impl PhoneService {
    /// The runtime's service.
    #[must_use]
    pub fn service(self) -> Service {
        match self {
            Self::AnthropicApi => Service::AnthropicApi,
            Self::OwnServer => Service::OwnServer,
        }
    }

    /// The phone's service of `service`; `None` for Claude Code and Codex.
    #[must_use]
    pub fn of(service: Service) -> Option<Self> {
        match service {
            Service::AnthropicApi => Some(Self::AnthropicApi),
            Service::OwnServer => Some(Self::OwnServer),
            Service::ClaudeCode | Service::Codex => None,
        }
    }
}

/// Picks `service` as the one online service (`summary_order::set_online_service`: a provider
/// change clears the endpoint's address and model). Returns the order as stored.
///
/// # Errors
/// [`SummaryOrderError`]: nothing stored.
pub fn pick_service(
    services: &Services,
    service: PhoneService,
) -> Result<SummaryOrder, SummaryOrderError> {
    set_online_service(&mut services.store(), service.service())
}

/// The endpoint's address and model as the page types them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Endpoint {
    /// The address.
    pub url: String,
    /// The model name.
    pub model: String,
}

/// Why the phone's order was not stored.
#[derive(Debug)]
pub enum PhoneOrderError {
    /// A step the phone cannot run: the local model, Claude Code or Codex.
    NotOnPhone(OrderStep),
    /// The user's own server over plain http to this phone itself (localhost, 127/8, ::1):
    /// refused on the phone only (the owner, 2026-11-30), where loopback is the phone.
    PlainHttpToItself,
    /// The order's own refusal, or the store.
    Order(SummaryOrderError),
}

/// Stores the phone's order of `steps` (computers and the online service only), with the
/// endpoint's address and model when `endpoint` is given (checked by the desktop's rules, in the
/// same transaction). Returns the order as stored.
///
/// # Errors
/// [`PhoneOrderError::NotOnPhone`] for a step the phone cannot run; the order's own refusals.
pub fn set_order(
    services: &Services,
    steps: Vec<OrderStep>,
    endpoint: Option<Endpoint>,
) -> Result<SummaryOrder, PhoneOrderError> {
    if let Some(step) = steps.iter().copied().find(|s| {
        matches!(
            s,
            OrderStep::Writer(WriterStep::Local | WriterStep::ClaudeCode | WriterStep::Codex)
        )
    }) {
        return Err(PhoneOrderError::NotOnPhone(step));
    }
    let order = SummaryOrder::new(steps).map_err(PhoneOrderError::Order)?;
    let mut db = services.store();
    let settings = match endpoint {
        Some(Endpoint { url, model }) => {
            let (stored, _) = summary_settings(&db)
                .map_err(|e| PhoneOrderError::Order(SummaryOrderError::Store(e)))?;
            let settings = earshot_runtime::summary_settings::SummarySettings {
                url,
                model,
                ..stored
            };
            if plain_http_to_itself(&settings) {
                return Err(PhoneOrderError::PlainHttpToItself);
            }
            Some(settings)
        }
        None => None,
    };
    set_summary_order(&mut db, &order, settings.as_ref()).map_err(PhoneOrderError::Order)
}

/// Whether `settings` send to the user's own server over plain http on this phone itself
/// (`localhost`, IPv4 127/8, IPv6 `::1` and its IPv4-mapped forms, as `is_loopback_url` reads
/// them). The shared rule allows it (on a computer it is that computer); on the phone it is
/// refused at every save of the address (this is the only one). The Anthropic API is not
/// affected: its key over plain http only to itself stays allowed.
#[must_use]
pub fn plain_http_to_itself(settings: &earshot_runtime::summary_settings::SummarySettings) -> bool {
    if settings.provider != EndpointProvider::OpenAiCompatible {
        return false;
    }
    // Parsed once, as the address check and the client read it (T10.9b review).
    earshot_runtime::summary_settings::plain_http_to_loopback(&settings.url)
}

/// Why the API key was not stored, read or removed. Never holds the key.
#[derive(Debug)]
pub enum PhoneKeyError {
    /// The key's form, or the Keystore failing (fixed words).
    Key(ApiKeyError),
    /// The store.
    Store(RuntimeError),
}

impl From<ApiKeyError> for PhoneKeyError {
    fn from(e: ApiKeyError) -> Self {
        Self::Key(e)
    }
}

impl From<RuntimeError> for PhoneKeyError {
    fn from(e: RuntimeError) -> Self {
        Self::Store(e)
    }
}

/// Stores the Anthropic API key in `vault` after `summary_settings::checked_key` (replacing an
/// earlier one) as saved for the stored settings' Anthropic address, read once before the
/// save: the address goes into the key's own record (T10.10c), then the same address is
/// mirrored for the page (in that order, as the desktop: a failed write never binds an older
/// key to a new address). `key` is wiped before this returns.
///
/// # Errors
/// [`PhoneKeyError::Key`] for something that is not a key (nothing stored) or the Keystore
/// failing; store errors.
pub fn set_api_key(
    services: &Services,
    vault: &dyn ApiKeyVault,
    mut key: String,
) -> Result<(), PhoneKeyError> {
    let save = || -> Result<String, PhoneKeyError> {
        let (settings, _) = summary_settings(&services.store())?;
        let address = anthropic_key_address(&settings)?;
        vault.save(checked_key(&key)?, &address)?;
        Ok(address)
    };
    let saved = save();
    key.zeroize();
    let address = saved?;
    bind_address(&mut services.store(), &address)?;
    Ok(())
}

/// Whether `vault` holds a key saved for the stored settings' Anthropic address.
///
/// # Errors
/// The Keystore failing; store errors.
pub fn has_api_key(services: &Services, vault: &dyn ApiKeyVault) -> Result<bool, PhoneKeyError> {
    let (settings, bound) = {
        let db = services.store();
        let (settings, _) = summary_settings(&db)?;
        let bound = api_key_bound(&db, &settings)?;
        (settings, bound)
    };
    // What a summary would decide, the Keystore read with no store lock held (T10.10c).
    Ok(key_saved(&settings, bound, vault)?)
}

/// Removes the key from `vault` (no key is not an error), then the address it was saved for.
///
/// # Errors
/// The Keystore failing; store errors.
pub fn remove_api_key(services: &Services, vault: &dyn ApiKeyVault) -> Result<(), PhoneKeyError> {
    vault.remove()?;
    unbind_api_key(&mut services.store())?;
    Ok(())
}

/// The online service as the phone's page shows it: never the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OnlineView {
    /// The service picked, `None` for none or one the phone cannot run.
    pub service: Option<PhoneService>,
    /// Whether the service picked is Claude Code or Codex (the page says it cannot run here).
    pub agent_cli_picked: bool,
    /// The endpoint's address, empty when none.
    pub address: String,
    /// The endpoint's model, empty when none.
    pub model: String,
    /// Whether an Anthropic key is saved for this address.
    pub key_saved: bool,
    /// Whether Android Keystore could not say whether a key is saved (T10.9b: the page says
    /// so; `key_saved` is then false).
    pub key_unreadable: bool,
}

/// The phone's [`OnlineView`]. The Keystore failing is [`OnlineView::key_unreadable`], so the
/// rest of the page still shows (T10.9b).
///
/// # Errors
/// Store errors.
pub fn online_view(
    services: &Services,
    vault: &dyn ApiKeyVault,
) -> Result<OnlineView, PhoneKeyError> {
    let (key_saved, key_unreadable) = match has_api_key(services, vault) {
        Ok(saved) => (saved, false),
        Err(PhoneKeyError::Key(_)) => (false, true),
        Err(e @ PhoneKeyError::Store(_)) => return Err(e),
    };
    let db = services.store();
    let (pick, _) = online_service(&db)?;
    let (settings, _) = summary_settings(&db)?;
    Ok(OnlineView {
        service: pick.and_then(PhoneService::of),
        agent_cli_picked: matches!(pick, Some(Service::ClaudeCode | Service::Codex)),
        address: settings.url,
        model: settings.model,
        key_saved: key_saved && settings.provider == EndpointProvider::Anthropic,
        key_unreadable,
    })
}
