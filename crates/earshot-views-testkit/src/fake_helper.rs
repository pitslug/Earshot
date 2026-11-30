//! A computer that writes summaries for the user's other devices (T10.9a), for the phone's tests:
//! it offers summaries, sends its presence, and on each step claims what is asked of it and
//! writes it through the ordinary helper path with a mock endpoint (or declines a meeting kept on
//! its device, having no local model). The phone's own files name no offload or client type
//! (their network scan), so the helper's side lives here.

use std::sync::{Arc, Mutex};

use earshot_core::asr::CancelToken;
use earshot_core::identity::{DeviceId, EntityId};
use earshot_core::model::{SummaryRequest, SummaryRequestRepo};
use earshot_core::summary::SummaryV1;
use earshot_llm_replay::mock::{MockResponse, MockServer};
use earshot_runtime::Services;
use earshot_runtime::keep_local::SummaryPrivacy;
use earshot_runtime::meeting_queue::{MeetingQueue, SummaryHold};
use earshot_runtime::offload::{
    ContinueAnswer, HelperOutcome, HelperWriter, Offload, OffloadHost, WriteHere, reason,
    write_for_request,
};
use earshot_runtime::summary::{SummaryConfig, SummaryService};
use earshot_runtime::sync::{SyncClient, SyncVault, set_offer_summaries};

/// What the helper's host was handed.
#[derive(Default)]
struct Handed(Mutex<Vec<SummaryRequest>>);

impl OffloadHost for Handed {
    fn continue_run(&self, _job: WriteHere) -> ContinueAnswer {
        ContinueAnswer::Settled
    }
    fn write_for(&self, request: SummaryRequest) {
        self.0.lock().unwrap().push(request);
    }
    fn writing(&self) -> Vec<EntityId> {
        Vec::new()
    }
    fn cancel_writing(&self, _request: EntityId) {}
}

/// The helper computer (module docs).
pub struct FakeHelper {
    svc: Services,
    client: SyncClient,
    offload: Offload,
    server: MockServer,
}

impl FakeHelper {
    /// The helper over `svc`, paired through `vault`: it offers summaries, is named `name`, and
    /// writes summaries titled `title`. Its presence is sent once here.
    #[must_use]
    pub fn new(svc: &Services, vault: Arc<dyn SyncVault>, name: &str, title: &str) -> Self {
        set_offer_summaries(svc, true).unwrap();
        earshot_runtime::sync::set_device_name(svc, name).unwrap();
        let client = SyncClient::new(svc.clone(), vault).unwrap();
        client.send_presence(false).unwrap();
        let summary = SummaryV1 {
            title: title.into(),
            tldr: "The team agreed to ship on Friday.".into(),
            enhanced_notes: vec![],
            decisions: vec![],
            action_items: vec![],
            open_questions: vec![],
            topics: vec!["release".into()],
        };
        let reply = MockResponse::completion(&serde_json::to_string(&summary).unwrap(), "stop");
        Self {
            svc: svc.clone(),
            client,
            offload: Offload::new(),
            server: MockServer::start(vec![reply]).unwrap(),
        }
    }

    /// One sync tick (twice: rows that came before their parent are applied by the second).
    pub fn sync(&self) {
        self.client.tick().unwrap();
        self.client.tick().unwrap();
    }

    /// One offload step: claims what is asked of this computer, then writes each request it is
    /// handed (a kept-local meeting is declined `kept_local_no_model`). The outcomes in order, as
    /// words: `done`, `declined <reason>`, `not claimed` or `cancelled`.
    pub fn step(&self) -> Vec<String> {
        let handed = Handed::default();
        self.offload.step(&self.svc, &mut || None, &handed).unwrap();
        let requests = handed.0.lock().unwrap().clone();
        requests
            .iter()
            .map(|r| {
                write_for_request(
                    &self.svc,
                    &MeetingQueue::new(),
                    r,
                    &|privacy| match privacy {
                        SummaryPrivacy::KeptLocal => {
                            HelperWriter::Decline(reason::KEPT_LOCAL_NO_MODEL)
                        }
                        SummaryPrivacy::Writer => HelperWriter::Write(
                            Box::new(
                                SummaryService::new(
                                    &SummaryConfig::new(
                                        self.server.endpoint().as_str(),
                                        "test-model",
                                    ),
                                    self.svc.clock.clone(),
                                )
                                .unwrap(),
                            ),
                            SummaryHold::OffThisComputer,
                        ),
                    },
                    &CancelToken::new(),
                )
            })
            .map(|o| match o {
                HelperOutcome::Done { .. } => "done".to_owned(),
                HelperOutcome::Declined(word) => format!("declined {word}"),
                HelperOutcome::NotClaimed => "not claimed".to_owned(),
                HelperOutcome::Cancelled => "cancelled".to_owned(),
            })
            .collect()
    }

    /// How many summaries its endpoint was asked for.
    #[must_use]
    pub fn written(&self) -> usize {
        self.server.requests().len()
    }

    /// This computer asks `target` to write `meeting`'s summary (a request the phone must
    /// decline).
    #[must_use]
    pub fn ask(&self, meeting: EntityId, target: DeviceId) -> EntityId {
        earshot_runtime::offload::ask(&self.svc, meeting, target)
            .unwrap()
            .unwrap()
    }

    /// Whether request `id` has arrived here.
    #[must_use]
    pub fn request_seen(&self, id: EntityId) -> bool {
        self.svc.store().summary_request(id).unwrap().is_some()
    }

    /// The state word and reason of request `id` here.
    #[must_use]
    pub fn request(&self, id: EntityId) -> (String, String) {
        let r = self.svc.store().summary_request(id).unwrap().unwrap();
        (r.state.name().to_owned(), r.reason)
    }
}
