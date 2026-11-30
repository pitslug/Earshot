//! The phone's one online service beside its computers (T10.10a, PLAN D19 and D26): a named path
//! of its own, beside T10.9a's [`ComputersOnly`], which it never loosens.
//!
//! - [`ComputersAndOnline`] is the order's writers on a device that writes no summary with a
//!   model of its own: a computer step goes through [`ComputersOnly`] (the bounded peer lookup,
//!   [`super::choose_device_within`]); the endpoint step builds the one service it may, the
//!   user's endpoint (an OpenAI-compatible server or the Anthropic API), and only while it is the
//!   one online service picked ([`crate::summary_order::is_the_pick`]); the address rule, the
//!   key's binding to its address and the provider are the desktop's own
//!   ([`crate::summary_settings::key_need`], [`crate::summary_settings::endpoint_with_key`],
//!   [`crate::summary::endpoint_config`] through [`SummaryService::new`], whose one client
//!   allowlists exactly that address). Claude Code and Codex cannot run on Android: each is
//!   refused as not installed (their existing reasons, so the run moves on and the run note needs
//!   no new copy), and nothing is probed or started. The local model is never built (not chosen).
//! - [`phone_steps`] is the steps such a device runs: the order's computer steps and its online
//!   writer, in the order's order. An order of the local model alone runs nothing, as T10.9a.
//!
//! The endpoint step (T10.10a review):
//! - runs its hook first ([`ComputersAndOnline::before_online`]: the phone's bounded push, so a
//!   finished meeting's rows reach the user's other devices before the summary's requests),
//!   before it reads anything, so a change to the pick, address or key during the push is
//!   honoured;
//! - then reads the pick, the settings and whether a key is needed under the store lock, reads
//!   the key with the lock free (the Keystore is a JNI call) and, when it read a key, checks
//!   under the lock again that the pick, the settings and the key's binding are unchanged; any
//!   change refuses the step as not chosen (nothing is sent, the run moves on). The key is sent
//!   only to the address its own record names ([`endpoint_with_key`], PLAN T10.10c): the record
//!   holds the key and the address it was saved for together, so a change that returns to the
//!   same settings during the key read (A, B, then A again) cannot pair the settings read with
//!   a key saved for B; such a key is refused as no key, as on the desktop;
//! - gives every request of the summary, repairs and merges included, at most
//!   [`ONLINE_SUMMARY_LIMIT`] of time awake in all, counted from the build; a request with none
//!   left is not sent (`NetError::TimeUp`), so the step fails with a word that moves on.
//!
//! A meeting kept on its device never reaches the endpoint: the run drops every remote writer of
//! a kept meeting before it is tried (`SummaryOrder::for_meeting`, recorded as skipped kept
//! local), the run refuses a remote writer that is left ([`RuntimeError::SummaryKeptLocal`]),
//! and the service refuses to send a kept meeting anywhere ([`SummaryService::summarize`]).
//!
//! The online step writes the summary on this device, inside the cleanup's ask
//! ([`super::ask_computers`]: once per meeting, [`crate::summary_order::run::RunStart::OrderOnce`]),
//! with or without sync: it needs no other device. Pinned by `offload_online_builds_only_the_endpoint`
//! and the scan of this file (`offload_online_names_no_other_writer`).

use std::sync::Arc;
use std::time::Duration;

use earshot_core::identity::DeviceId;

use super::asking::{sealed, time_left};
use super::{AskWriters, ComputersOnly, OffloadChoice};
use crate::Services;
use crate::summary::SummaryService;
use crate::summary_order::run::{Built, StepWriters};
use crate::summary_order::{OrderStep, SummaryOrder, WriterStep};
use crate::summary_settings::{
    ApiKeyStore, EndpointSetup, KeyNeed, SummarySettings, endpoint_with_key, key_need,
    summary_settings,
};
use crate::summary_step::{PreparedSummary, SkipReason};

/// The most time awake every request of one online summary may take in all (a judgement: a
/// one-hour meeting is about 15k tokens of transcript, one request to a hosted model or a
/// two-level map and merge on a slow own server, each request also bounded by earshot-llm's own
/// 300 s, with the repair rounds; 15 minutes leaves room for that and still frees the phone's
/// summary step on an endpoint that keeps answering slowly).
pub const ONLINE_SUMMARY_LIMIT: Duration = Duration::from_secs(15 * 60);

/// What runs before the online step's requests (module docs).
pub type BeforeOnline = Arc<dyn Fn(&Services) + Send + Sync>;

/// The order's writers of the phone (module docs).
#[derive(Clone)]
pub struct ComputersAndOnline {
    computers: ComputersOnly,
    keys: Arc<dyn ApiKeyStore + Send + Sync>,
    before: Option<BeforeOnline>,
    clock: earshot_proc::AwakeClock,
    limit: Duration,
}

impl sealed::Sealed for ComputersAndOnline {}

/// What the endpoint step read under the store lock.
struct Read {
    settings: SummarySettings,
    need: KeyNeed,
}

impl ComputersAndOnline {
    /// Computer steps through `computers`; the endpoint with the Anthropic key in `keys`, read
    /// only when its step is tried.
    #[must_use]
    pub fn new(computers: ComputersOnly, keys: Arc<dyn ApiKeyStore + Send + Sync>) -> Self {
        Self {
            computers,
            keys,
            before: None,
            clock: earshot_proc::AwakeClock::system(),
            limit: ONLINE_SUMMARY_LIMIT,
        }
    }

    /// These writers with `before` run once the endpoint step is set up, before its first
    /// request (the phone: its bounded push of the finished meeting's rows).
    #[must_use]
    pub fn before_online(mut self, before: BeforeOnline) -> Self {
        self.before = Some(before);
        self
    }

    /// These writers with the online summary bounded by `limit` on `clock` (tests move a hand
    /// clock).
    #[must_use]
    pub fn bounded_by(mut self, limit: Duration, clock: earshot_proc::AwakeClock) -> Self {
        self.limit = limit;
        self.clock = clock;
        self
    }

    /// The pick, the settings and the key need, read under one store lock; `Err` is the step.
    fn read(services: &Services) -> Result<Read, Built> {
        let db = services.store();
        match crate::summary_order::is_the_pick(&db, WriterStep::Endpoint) {
            Ok(true) => {}
            Ok(false) => return Err(Built::Skip(SkipReason::NotChosen)),
            Err(e) => return Err(Built::Stop(e)),
        }
        let settings = summary_settings(&db).map_err(Built::Stop)?.0;
        let need = key_need(&db, &settings).map_err(Built::Stop)?;
        Ok(Read { settings, need })
    }

    /// The endpoint step: the one service this path builds.
    fn endpoint(&self, services: &Services) -> Built {
        // The push first (it can take up to its own limit): what it waits through is then read
        // below, right before the first request, so a change made meanwhile is honoured.
        if let Some(before) = &self.before {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| before(services)));
        }
        let read = match Self::read(services) {
            Ok(read) => read,
            Err(step) => return step,
        };
        // The key is read with the store lock free.
        let mut config = match endpoint_with_key(&read.settings, read.need, &*self.keys) {
            EndpointSetup::Config(config) => config,
            EndpointSetup::NoKey(e) => return Built::Skip(SkipReason::NoApiKey(e)),
        };
        if read.need == KeyNeed::Bound {
            // What the key was read for must still hold: the same pick, settings and binding.
            match Self::read(services) {
                Ok(again) if again.settings == read.settings && again.need == KeyNeed::Bound => {}
                Ok(_) => return Built::Skip(SkipReason::NotChosen),
                Err(step) => return step,
            }
        }
        config.time_left = Some(time_left(self.limit, &self.clock));
        match SummaryService::new(&config, Arc::clone(&services.clock)) {
            Ok(service) => Built::Service(Box::new(PreparedSummary::off_this_computer(service))),
            Err(e) => Built::Stop(e),
        }
    }
}

impl std::fmt::Debug for ComputersAndOnline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputersAndOnline")
            .field("computers", &self.computers)
            .field("before", &self.before.is_some())
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl StepWriters for ComputersAndOnline {
    fn writer(&self, services: &Services, step: WriterStep) -> Built {
        match step {
            WriterStep::Endpoint => self.endpoint(services),
            WriterStep::ClaudeCode => Built::Skip(SkipReason::ClaudeCodeUnavailable(
                earshot_llm::ClaudeCodeError::NotInstalled,
            )),
            WriterStep::Codex => Built::Skip(SkipReason::CodexUnavailable(
                earshot_llm::CodexError::NotInstalled,
            )),
            WriterStep::Local => Built::Skip(SkipReason::NotChosen),
        }
    }

    fn computer(&self, services: &Services, device: DeviceId) -> OffloadChoice {
        self.computers.computer(services, device)
    }

    /// The relay out of reach, or the endpoint out of reach while the relay is too, holds the
    /// run (T10.9c).
    fn holds_when_offline(&self) -> bool {
        true
    }

    fn relay_unreachable(&self, services: &Services, within: Option<Duration>) -> bool {
        self.computers.relay_unreachable(services, within)
    }
}

impl AskWriters for ComputersAndOnline {
    fn steps(&self, order: &SummaryOrder) -> Option<SummaryOrder> {
        phone_steps(order)
    }

    /// Computers, and the endpoint only while it is the pick and set up (its key read when one
    /// is needed, its address passing the endpoint rule): nothing is built or sent.
    fn could_run(&self, services: &Services, step: OrderStep) -> bool {
        match step {
            OrderStep::Computer(_) => true,
            OrderStep::Writer(WriterStep::Endpoint) => self.endpoint_ready(services),
            OrderStep::Writer(_) => false,
        }
    }
}

impl ComputersAndOnline {
    /// Whether the endpoint step would build its service now (the pick, the settings, a key
    /// where one is needed, an address the endpoint rule accepts), without the push before it.
    fn endpoint_ready(&self, services: &Services) -> bool {
        let Ok(read) = Self::read(services) else {
            return false;
        };
        match endpoint_with_key(&read.settings, read.need, &*self.keys) {
            EndpointSetup::Config(config) => crate::summary::summary_allowlist(&config).is_ok(),
            EndpointSetup::NoKey(_) => false,
        }
    }
}

/// The steps of `order` a device with [`ComputersAndOnline`] runs (module docs); `None` when it
/// holds none.
#[must_use]
pub fn phone_steps(order: &SummaryOrder) -> Option<SummaryOrder> {
    let steps: Vec<OrderStep> = order
        .steps()
        .iter()
        .copied()
        .filter(|s| match s {
            OrderStep::Computer(_) => true,
            OrderStep::Writer(w) => w.is_online(),
        })
        .collect();
    if steps.is_empty() {
        return None;
    }
    SummaryOrder::new(steps).ok()
}
