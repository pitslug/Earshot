//! T10.10a: the phone's one online service beside its computers (`offload_online.rs`), with the
//! asking tests' devices and relay. The endpoint is the earshot-llm-replay mock. Every name holds
//! `offload_online`.

use std::sync::atomic::{AtomicU32, Ordering};

use crate::offload::{AskWriters, ComputersAndOnline, phone_steps};
use crate::summary_order::run::{RunPlan, StepResult, run_summary_order};
use crate::summary_order::{Service, WriterStep, set_online_service};
use crate::summary_settings::{
    ApiKey, ApiKeyError, ApiKeyStore, EndpointProvider, SummarySettings, bind_api_key,
};
use crate::summary_step::SkipReason;

use super::*;

const KEY: &str = "sk-ant-an-invented-phone-key-SECRET77";
const ENDPOINT: OrderStep = OrderStep::Writer(WriterStep::Endpoint);

/// A key store that counts its reads and holds [`KEY`].
#[derive(Default)]
struct Keys(AtomicU32);

impl ApiKeyStore for Keys {
    fn anthropic_key(&self) -> Result<Option<ApiKey>, ApiKeyError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ApiKey::new(KEY))
    }
}

fn reads(keys: &Arc<Keys>) -> u32 {
    keys.0.load(Ordering::SeqCst)
}

fn writers(device: &Device, keys: &Arc<Keys>) -> ComputersAndOnline {
    ComputersAndOnline::new(
        ComputersOnly::new(device.vault(), None),
        Arc::clone(keys) as Arc<dyn ApiKeyStore + Send + Sync>,
    )
}

/// The endpoint picked as `service` at `url`, the order `steps`, as the phone's page stores them.
fn online(svc: &Services, service: Service, url: &str, steps: Vec<OrderStep>) {
    let mut db = svc.store();
    set_online_service(&mut db, service).unwrap();
    let settings = SummarySettings {
        provider: service.provider().unwrap(),
        url: url.to_owned(),
        model: "invented-model".into(),
        ..crate::summary_settings::summary_settings(&db).unwrap().0
    };
    set_summary_order(&mut db, &SummaryOrder::new(steps).unwrap(), Some(&settings)).unwrap();
}

fn anthropic_reply(title: &str) -> MockResponse {
    let summary = SummaryV1 {
        title: title.into(),
        tldr: "The team agreed to ship on Friday.".into(),
        enhanced_notes: vec![],
        decisions: vec![],
        action_items: vec![],
        open_questions: vec![],
        topics: vec!["release".into()],
    };
    MockResponse::anthropic_text(&serde_json::to_string(&summary).unwrap(), "end_turn")
}

/// Every audit entry of `run` went to `server`.
fn all_to(run: &RunOutcome, server: &MockServer) {
    let base = server.base_url();
    assert!(!run.network.is_empty());
    assert_eq!(run.network_dropped, 0, "the whole record");
    for e in &run.network {
        assert_eq!(
            (e.host.as_str(), e.port),
            (base.host_str().unwrap(), base.port().unwrap()),
            "{e:?}"
        );
    }
}

fn kept_local(svc: &Services, m: EntityId) {
    let mut db = svc.store();
    let mut row = db.meeting(m).unwrap().unwrap();
    row.summary_kept_local = true;
    db.put_meeting(row).unwrap();
}

// ---- what the path builds ----

/// The path builds only the endpoint, and only while it is the pick: Claude Code and Codex are
/// refused as not installed and the local model is not chosen, with no key read. The control:
/// the same writers build the endpoint, reading the key once for Anthropic.
#[test]
fn offload_online_builds_only_the_endpoint() {
    let a = Device::new("offload-online-builds");
    let keys = Arc::new(Keys::default());
    let w = writers(&a, &keys);
    online(
        &a.svc,
        Service::AnthropicApi,
        "https://api.anthropic.com",
        vec![ENDPOINT],
    );
    {
        let mut db = a.svc.store();
        let (settings, _) = crate::summary_settings::summary_settings(&db).unwrap();
        bind_api_key(&mut db, &settings).unwrap();
    }
    for (step, refused) in [
        (
            WriterStep::ClaudeCode,
            SkipReason::ClaudeCodeUnavailable(earshot_llm::ClaudeCodeError::NotInstalled),
        ),
        (
            WriterStep::Codex,
            SkipReason::CodexUnavailable(earshot_llm::CodexError::NotInstalled),
        ),
        (WriterStep::Local, SkipReason::NotChosen),
    ] {
        match w.writer(&a.svc, step) {
            Built::Skip(r) => assert_eq!(r, refused, "{step:?}"),
            Built::Service(_) | Built::Stop(_) => panic!("{step:?} was built or stopped"),
        }
    }
    assert_eq!(reads(&keys), 0, "no key read for a refused step");
    let Built::Service(prepared) = w.writer(&a.svc, WriterStep::Endpoint) else {
        panic!("the endpoint is built");
    };
    assert_eq!(prepared.service.model(), "invented-model");
    assert!(!format!("{prepared:?} {w:?}").contains("SECRET77"));
    assert_eq!(reads(&keys), 1);
    // Not the pick: the endpoint is not built and no key is read.
    set_online_service(&mut a.svc.store(), Service::ClaudeCode).unwrap();
    assert!(matches!(
        w.writer(&a.svc, WriterStep::Endpoint),
        Built::Skip(SkipReason::NotChosen)
    ));
    assert_eq!(reads(&keys), 1);
    // The steps it runs: computers and the online writer, never the local model.
    let desk = OrderStep::Computer(DeviceId::from_bytes([9; 16]));
    let order = SummaryOrder::new(vec![OrderStep::LOCAL, desk, ENDPOINT]).unwrap();
    assert_eq!(w.steps(&order).unwrap().steps(), [desk, ENDPOINT]);
    assert_eq!(phone_steps(&order).unwrap().steps(), [desk, ENDPOINT]);
    assert!(phone_steps(&SummaryOrder::new(vec![OrderStep::LOCAL]).unwrap()).is_none());
    // The control: T10.9a's writers keep the computer only.
    assert_eq!(
        ComputersOnly::new(a.vault(), None)
            .steps(&order)
            .unwrap()
            .steps(),
        [desk]
    );
}

/// What `offload_online.rs` must not name: every other writer's setup.
const OTHER_WRITERS: &[&str] = &[
    "SettingsWriters",
    "summary_from_settings",
    "summary_for_writer",
    "prepare_summary",
    "SummaryService::claude_code",
    "SummaryService::codex",
    "SummaryService::local",
    // Written split: the summary tests pin every file that names it whole (the worker only).
    concat!("own_model_", "endpoint"),
    "HelperWriter",
    "local_summary",
    "LlmClient",
    "ClaudeCli",
    "CodexCli",
    "with_writers",
];

fn other_writers_in(text: &str) -> Vec<&'static str> {
    let code = crate::local::tests::without_test_items(text);
    OTHER_WRITERS
        .iter()
        .copied()
        .filter(|n| code.contains(n))
        .collect()
}

/// The scan of this path's file: it builds one service, the endpoint's, and names no other
/// writer. Controls: each name planted in shipped code is found (after each kind of test-only
/// item too), and the scan reads the right file.
#[test]
fn offload_online_names_no_other_writer() {
    let text = include_str!("offload_online.rs");
    assert!(
        other_writers_in(text).is_empty(),
        "{:?}",
        other_writers_in(text)
    );
    let code = crate::local::tests::without_test_items(text);
    assert_eq!(code.matches("SummaryService::new(").count(), 1);
    assert!(text.contains("impl StepWriters for ComputersAndOnline"));
    for planted in OTHER_WRITERS {
        let line = format!("let w = {planted}(x);");
        assert_eq!(
            other_writers_in(&format!("fn f() {{\n    {line}\n}}\n")),
            [*planted]
        );
        for after in crate::local::tests::after_test_items(&line) {
            assert!(other_writers_in(&after).contains(planted), "{after}");
        }
    }
}

// ---- runs ----

/// An order of the online service alone writes the summary on this device: one request, to the
/// endpoint only, no API key sent to an OpenAI-compatible server (a key is saved). The control:
/// T10.9a's writers ask nothing for the same order.
#[test]
fn offload_online_an_online_order_writes_the_summary_here() {
    let a = Device::new("offload-online-writes");
    let server = MockServer::start(vec![reply("Written on the phone")]).unwrap();
    online(
        &a.svc,
        Service::OwnServer,
        server.endpoint().as_str(),
        vec![ENDPOINT],
    );
    let keys = Arc::new(Keys::default());
    let m = meeting(&a.svc, "", 81);
    assert!(
        ask_computers(
            &a.svc,
            m,
            &ComputersOnly::new(a.vault(), None),
            &CancelToken::new()
        )
        .is_none()
    );
    let run = ask_computers(&a.svc, m, &writers(&a, &keys), &CancelToken::new()).unwrap();
    assert!(
        matches!(run.summary, SummaryResult::Stored { .. }),
        "{:?}",
        run.summary
    );
    all_to(&run, &server);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].header("x-api-key"), None);
    assert_eq!(
        reads(&keys),
        0,
        "no key read for an OpenAI-compatible server"
    );
    assert_eq!(a.live_summaries(m), 1);
    assert!(a.requests().is_empty(), "no computer was asked");
    assert_eq!(run.steps[0].result, StepResult::Wrote);
    // Once per meeting: a second ask finds the summary and runs nothing.
    assert!(ask_computers(&a.svc, m, &writers(&a, &keys), &CancelToken::new()).is_none());
    assert_eq!(server.requests().len(), 1);
}

/// The Anthropic key goes as `x-api-key` to the address it was saved for, and to no other: a key
/// saved for one address is never read or sent when the address changes (no summary, the
/// existing no-key reason).
#[test]
fn offload_online_the_key_goes_only_to_the_address_it_was_saved_for() {
    let a = Device::new("offload-online-key");
    let first = MockServer::start(vec![anthropic_reply("Written through Anthropic")]).unwrap();
    online(
        &a.svc,
        Service::AnthropicApi,
        first.base_url().as_str(),
        vec![ENDPOINT],
    );
    {
        let mut db = a.svc.store();
        let (settings, _) = crate::summary_settings::summary_settings(&db).unwrap();
        bind_api_key(&mut db, &settings).unwrap();
    }
    let keys = Arc::new(Keys::default());
    let m = meeting(&a.svc, "", 82);
    let run = ask_computers(&a.svc, m, &writers(&a, &keys), &CancelToken::new()).unwrap();
    assert!(
        matches!(run.summary, SummaryResult::Stored { .. }),
        "{:?}",
        run.summary
    );
    all_to(&run, &first);
    let reqs = first.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].header("x-api-key"), Some(KEY));
    assert!(!format!("{:?}", run.network).contains("SECRET77"));
    // Another address, the key not saved again: nothing is read or sent.
    let second = MockServer::start(vec![anthropic_reply("Never written")]).unwrap();
    online(
        &a.svc,
        Service::AnthropicApi,
        second.base_url().as_str(),
        vec![ENDPOINT],
    );
    let m2 = meeting(&a.svc, "", 83);
    let run = ask_computers(&a.svc, m2, &writers(&a, &keys), &CancelToken::new()).unwrap();
    assert!(
        matches!(
            run.summary,
            SummaryResult::Skipped {
                reason: SkipReason::NoApiKey(ApiKeyError::Missing)
            }
        ),
        "{:?}",
        run.summary
    );
    assert!(run.network.is_empty());
    assert!(second.requests().is_empty());
    assert_eq!(reads(&keys), 1, "the key was read for its own address only");
}

/// Claude Code or Codex picked: refused as not installed, the run moves on, nothing is sent and
/// no CLI is handed anything.
#[test]
fn offload_online_an_agent_cli_pick_is_refused_and_sends_nothing() {
    for (service, step) in [
        (Service::ClaudeCode, WriterStep::ClaudeCode),
        (Service::Codex, WriterStep::Codex),
    ] {
        let a = Device::new("offload-online-cli");
        set_online_service(&mut a.svc.store(), service).unwrap();
        order_of(&a.svc, vec![OrderStep::Writer(step)]);
        let keys = Arc::new(Keys::default());
        let m = meeting(&a.svc, "", 84);
        let run = ask_computers(&a.svc, m, &writers(&a, &keys), &CancelToken::new()).unwrap();
        assert!(
            matches!(
                &run.summary,
                SummaryResult::Skipped {
                    reason: SkipReason::ClaudeCodeUnavailable(
                        earshot_llm::ClaudeCodeError::NotInstalled
                    ) | SkipReason::CodexUnavailable(earshot_llm::CodexError::NotInstalled)
                }
            ),
            "{:?}",
            run.summary
        );
        assert!(run.network.is_empty() && run.handovers.is_empty());
        assert_eq!(
            run.steps[0].result,
            StepResult::Moved(OutcomeWord::NotInstalled)
        );
        assert_eq!(reads(&keys), 0);
        assert_eq!(a.live_summaries(m), 0);
    }
}

/// A meeting kept on this device never reaches the endpoint: the step is dropped before it is
/// tried. The control: the same order on a meeting that is not kept sends one request.
#[test]
fn offload_online_a_kept_local_meeting_never_calls_the_endpoint() {
    let a = Device::new("offload-online-kept");
    let server = MockServer::start(vec![reply("Written for the open meeting")]).unwrap();
    online(
        &a.svc,
        Service::OwnServer,
        server.endpoint().as_str(),
        vec![ENDPOINT],
    );
    let keys = Arc::new(Keys::default());
    let kept = meeting(&a.svc, "", 85);
    kept_local(&a.svc, kept);
    let run = ask_computers(&a.svc, kept, &writers(&a, &keys), &CancelToken::new()).unwrap();
    assert!(server.requests().is_empty(), "{:?}", run.summary);
    assert!(run.network.is_empty());
    assert_eq!(
        run.steps[0].result,
        StepResult::Moved(OutcomeWord::SkippedKeptLocal)
    );
    assert_eq!(a.live_summaries(kept), 0);
    // A run that keeps the step anyway (a named run) is refused before anything is built.
    let named = run_summary_order(
        &a.svc,
        kept,
        crate::summary_order::run::RunStart::Named(ENDPOINT),
        &RunPlan {
            writers: &writers(&a, &keys),
            local_not_now: &|| false,
            order: None,
        },
        &CancelToken::new(),
    );
    assert!(
        matches!(
            named.summary,
            SummaryResult::Failed {
                error: RuntimeError::SummaryKeptLocal(_),
                ..
            }
        ),
        "{:?}",
        named.summary
    );
    assert!(server.requests().is_empty());
    let open = meeting(&a.svc, "", 86);
    let run = ask_computers(&a.svc, open, &writers(&a, &keys), &CancelToken::new()).unwrap();
    assert!(matches!(run.summary, SummaryResult::Stored { .. }));
    assert_eq!(server.requests().len(), 1);
}

/// An order of a computer then the online service moves on at once when the computer is
/// offline (T10.9c's ten minutes are not built yet) and writes with the service. The control: a
/// computer that is online is asked, and the service is not called.
#[test]
fn offload_online_moves_from_an_offline_computer_to_the_online_service() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let server = MockServer::start(vec![reply("Written after the desk")]).unwrap();
    online(
        &a.svc,
        Service::OwnServer,
        server.endpoint().as_str(),
        vec![OrderStep::Computer(b.id()), ENDPOINT],
    );
    let keys = Arc::new(Keys::default());
    // The control first: the desk is online and is asked.
    let asked = meeting(&a.svc, "", 87);
    let run = ask_computers(&a.svc, asked, &writers(&a, &keys), &CancelToken::new()).unwrap();
    assert!(
        matches!(run.summary, SummaryResult::Offloaded { device, .. } if device == b.id()),
        "{:?}",
        run.summary
    );
    assert!(server.requests().is_empty());
    // The desk goes away: the next meeting moves on to the service.
    b.client().send_presence(true).unwrap();
    let m = meeting(&a.svc, "", 88);
    let run = ask_computers(&a.svc, m, &writers(&a, &keys), &CancelToken::new()).unwrap();
    assert!(
        matches!(run.summary, SummaryResult::Stored { .. }),
        "{:?}",
        run.summary
    );
    assert!(matches!(run.steps[0].result, StepResult::Moved(_)));
    assert_eq!(run.steps[1].result, StepResult::Wrote);
    all_to(&run, &server);
    assert_eq!(server.requests().len(), 1);
    assert_eq!(a.live_summaries(m), 1);
}

/// The provider a stored setting names reaches the key rule: an OpenAI-compatible endpoint is
/// never given a key, even with one saved and bound (the control is the Anthropic test above).
#[test]
fn offload_online_an_openai_endpoint_gets_no_key() {
    let a = Device::new("offload-online-openai");
    let keys = Arc::new(Keys::default());
    online(
        &a.svc,
        Service::OwnServer,
        "https://models.example.invalid/v1",
        vec![ENDPOINT],
    );
    let mut db = a.svc.store();
    let (settings, _) = crate::summary_settings::summary_settings(&db).unwrap();
    assert_eq!(settings.provider, EndpointProvider::OpenAiCompatible);
    bind_api_key(&mut db, &settings).unwrap();
    drop(db);
    let Built::Service(_) = writers(&a, &keys).writer(&a.svc, WriterStep::Endpoint) else {
        panic!("built");
    };
    assert_eq!(reads(&keys), 0);
}
