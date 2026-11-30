//! The phone's one online service beside its computers (T10.10a, PLAN D19 and D26): a named path
//! of its own, beside T10.9a's [`ComputersOnly`], which it never loosens.
//!
//! - [`ComputersAndOnline`] is the order's writers on a device that writes no summary with a
//!   model of its own: a computer step goes through [`ComputersOnly`] (the bounded peer lookup,
//!   [`super::choose_device_within`]); the endpoint step builds the one service it may, the
//!   user's endpoint (an OpenAI-compatible server or the Anthropic API), and only while it is the
//!   one online service picked ([`crate::summary_order::is_the_pick`]); the address rule, the
//!   key's binding to its address and the provider are the desktop's own
//!   ([`crate::summary_settings::endpoint_setup`], [`crate::summary::endpoint_config`] through
//!   [`SummaryService::new`], whose one client allowlists exactly that address). Claude Code and
//!   Codex cannot run on Android: each is refused as not installed (their existing reasons, so
//!   the run moves on and the run note needs no new copy), and nothing is probed or started. The
//!   local model is never built (not chosen).
//! - [`phone_steps`] is the steps such a device runs: the order's computer steps and its online
//!   writer, in the order's order. An order of the local model alone runs nothing, as T10.9a.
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

use earshot_core::identity::DeviceId;

use super::{AskWriters, ComputersOnly, OffloadChoice};
use crate::Services;
use crate::summary::SummaryService;
use crate::summary_order::run::{Built, StepWriters};
use crate::summary_order::{OrderStep, SummaryOrder, WriterStep};
use crate::summary_settings::{ApiKeyStore, EndpointSetup, endpoint_setup, summary_settings};
use crate::summary_step::{PreparedSummary, SkipReason};

/// The order's writers of the phone (module docs).
#[derive(Clone)]
pub struct ComputersAndOnline {
    computers: ComputersOnly,
    keys: Arc<dyn ApiKeyStore + Send + Sync>,
}

impl ComputersAndOnline {
    /// Computer steps through `computers`; the endpoint with the Anthropic key in `keys`, read
    /// only when its step is tried.
    #[must_use]
    pub fn new(computers: ComputersOnly, keys: Arc<dyn ApiKeyStore + Send + Sync>) -> Self {
        Self { computers, keys }
    }

    /// The endpoint step: the one service this path builds.
    fn endpoint(&self, services: &Services) -> Built {
        let config = {
            let db = services.store();
            match crate::summary_order::is_the_pick(&db, WriterStep::Endpoint) {
                Ok(true) => {}
                Ok(false) => return Built::Skip(SkipReason::NotChosen),
                Err(e) => return Built::Stop(e),
            }
            let settings = match summary_settings(&db) {
                Ok((settings, _)) => settings,
                Err(e) => return Built::Stop(e),
            };
            match endpoint_setup(&db, &settings, &*self.keys) {
                Ok(EndpointSetup::Config(config)) => config,
                Ok(EndpointSetup::NoKey(e)) => return Built::Skip(SkipReason::NoApiKey(e)),
                Err(e) => return Built::Stop(e),
            }
        };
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
}

impl AskWriters for ComputersAndOnline {
    fn steps(&self, order: &SummaryOrder) -> Option<SummaryOrder> {
        phone_steps(order)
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
