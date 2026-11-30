//! T10.10a: the phone's one online service beside its computers (`offload_online.rs`), with the
//! asking tests' devices and relay. The endpoint is the earshot-llm-replay mock. Every name holds
//! `offload_online`.

use std::sync::atomic::{AtomicU32, Ordering};

use crate::offload::{AskWriters, ComputersAndOnline, phone_steps};
use crate::summary_order::run::{RunPlan, StepResult, run_summary_order};
use crate::summary_order::{Service, WriterStep, set_online_service};
use crate::summary_settings::{
    ApiKey, ApiKeyError, ApiKeyStore, EndpointProvider, SavedKey, SummarySettings, bind_api_key,
};
use crate::summary_step::SkipReason;

use super::*;

const KEY: &str = "sk-ant-an-invented-phone-key-SECRET77";
const ENDPOINT: OrderStep = OrderStep::Writer(WriterStep::Endpoint);

/// A key store that counts its reads and holds [`KEY`].
#[derive(Default)]
struct Keys(AtomicU32);

impl ApiKeyStore for Keys {
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ApiKey::new(KEY).map(SavedKey::unaddressed))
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
    assert_eq!(reqs[0].header("authorization"), None);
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

/// An order of a computer then the online service (T10.9c): a computer that is offline (asleep)
/// is asked all the same, and its request left open for ten minutes; unclaimed by then it is
/// withdrawn and the run moves on to the service, which writes. Until then the service is not
/// called.
#[test]
fn offload_online_moves_from_an_unclaimed_computer_to_the_online_service() {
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
    // The desk goes to sleep: it is asked all the same.
    b.client().send_presence(true).unwrap();
    let m = meeting(&a.svc, "", 88);
    let run = ask_computers(&a.svc, m, &writers(&a, &keys), &CancelToken::new()).unwrap();
    let SummaryResult::Offloaded {
        request, device, ..
    } = run.summary
    else {
        panic!("{:?}", run.summary);
    };
    assert_eq!(device, b.id());
    let svc = a.svc.clone();
    let host = AskingHost::new(
        Arc::new(move || Some(svc.clone())),
        writers(&a, &keys),
        inline,
    );
    // The request reaches the relay: its window starts.
    a.client().tick().unwrap();
    a.step(&host);
    a.clock
        .advance_ms(crate::offload::ASKING_CLAIM_WITHIN_MS - 1);
    assert_eq!(a.step(&host).withdrawn, 0);
    assert!(server.requests().is_empty(), "the service waits");
    a.clock.advance_ms(1);
    let before = inline_runs();
    let r = a.step(&host);
    assert_eq!((r.withdrawn, r.written_here), (1, 1), "{r:?}");
    assert_eq!(inline_runs(), before + 1);
    assert_eq!(a.request(request).state, RequestState::Withdrawn);
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert_eq!(ended.outcome_of(0), Some(OutcomeWord::NoReply));
    assert_eq!(ended.writer, Some(1), "the service wrote it");
    assert_eq!(server.requests().len(), 1);
    assert_eq!(a.live_summaries(m), 1);
}

/// A key store that holds no key.
struct NoKeys;

impl ApiKeyStore for NoKeys {
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError> {
        Ok(None)
    }
}

/// The review's first finding: a computer followed only by an online step this phone cannot run
/// (the Anthropic API with no key saved) is the last step, held seven days, not ten minutes. The
/// control: with the step usable (the own server, no key needed) it is not, and the ten minutes
/// move the run on.
#[test]
fn offload_online_a_computer_before_an_unusable_online_step_is_the_last() {
    for usable in [false, true] {
        let relay = relay();
        let (a, b) = pair(&relay);
        let server = MockServer::start(vec![reply("Written after the desk")]).unwrap();
        let (service, url) = if usable {
            (Service::OwnServer, server.endpoint().to_string())
        } else {
            (Service::AnthropicApi, server.base_url().to_string())
        };
        online(
            &a.svc,
            service,
            &url,
            vec![OrderStep::Computer(b.id()), ENDPOINT],
        );
        let keys: Arc<dyn ApiKeyStore + Send + Sync> = Arc::new(NoKeys);
        let phone = ComputersAndOnline::new(ComputersOnly::new(a.vault(), None), Arc::clone(&keys));
        assert_eq!(phone.could_run(&a.svc, ENDPOINT), usable);
        let m = meeting(&a.svc, "", 112);
        let run = ask_computers(&a.svc, m, &phone, &CancelToken::new()).unwrap();
        let SummaryResult::Offloaded { request, .. } = run.summary else {
            panic!("{:?}", run.summary);
        };
        let svc = a.svc.clone();
        let host = AskingHost::new(Arc::new(move || Some(svc.clone())), phone, inline);
        a.client().tick().unwrap();
        a.step(&host);
        a.clock.advance_ms(crate::offload::ASKING_CLAIM_WITHIN_MS);
        let r = a.step(&host);
        assert_eq!(r.withdrawn, usize::from(usable), "usable {usable}: {r:?}");
        let withdrawn = a.request(request).state == RequestState::Withdrawn;
        assert_eq!(withdrawn, usable, "usable {usable}");
    }
}

/// The second advisory: the user's server off while the phone is online is a writer failure that
/// moves on, never a hold that loops. Endpoint first: the computer is asked next. Computer
/// first: after its ten minutes the endpoint fails and the run ends; later passes ask nothing,
/// so the requests stay bounded.
#[test]
fn offload_online_an_endpoint_down_while_the_phone_is_online_moves_on() {
    let closed_port = || {
        let free = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        free.local_addr().unwrap().port()
    };
    let keys = Arc::new(Keys::default());
    // Endpoint, then the computer.
    let relay_one = relay();
    let (a, b) = pair(&relay_one);
    let url = format!("http://127.0.0.1:{}/v1", closed_port());
    online(
        &a.svc,
        Service::OwnServer,
        &url,
        vec![ENDPOINT, OrderStep::Computer(b.id())],
    );
    let m = meeting(&a.svc, "", 117);
    let run = ask_computers(&a.svc, m, &writers(&a, &keys), &CancelToken::new()).unwrap();
    assert!(!run.not_reached);
    assert_eq!(run.steps[0].result, StepResult::Moved(OutcomeWord::Failed));
    assert!(
        matches!(run.summary, SummaryResult::Offloaded { device, .. } if device == b.id()),
        "{:?}",
        run.summary
    );
    // The computer, then the endpoint.
    let relay_two = relay();
    let (a, b) = pair(&relay_two);
    let url = format!("http://127.0.0.1:{}/v1", closed_port());
    online(
        &a.svc,
        Service::OwnServer,
        &url,
        vec![OrderStep::Computer(b.id()), ENDPOINT],
    );
    let m = meeting(&a.svc, "", 118);
    mark_ask_pending(&a.svc, m).unwrap();
    assert_eq!(
        ask_pending(&a.svc, &writers(&a, &keys), &CancelToken::new())
            .unwrap()
            .asked,
        1
    );
    let host = crate::sync::SyncHost::new(a.vault());
    let svc = a.svc.clone();
    host.set_offload_host(Arc::new(AskingHost::new(
        Arc::new(move || Some(svc.clone())),
        writers(&a, &keys),
        inline,
    )));
    let pass = |host: &crate::sync::SyncHost| {
        host.pass_offloading_within(
            &a.svc,
            Duration::from_secs(120),
            &earshot_proc::HandClock::default().awake(),
        )
    };
    let _ = pass(&host);
    a.clock.advance_ms(crate::offload::ASKING_CLAIM_WITHIN_MS);
    let _ = pass(&host);
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert_eq!(ended.outcome_of(1), Some(OutcomeWord::Failed));
    assert!(!ask_is_pending(&a.svc, m).unwrap());
    for _ in 0..3 {
        a.clock.advance_ms(crate::offload::ASKING_CLAIM_WITHIN_MS);
        let _ = pass(&host);
    }
    assert_eq!(a.requests().len(), 1, "no loop");
}

/// Ruling 2 for the online step: a connection that could not be made while the phone itself is
/// offline (its relay out of reach too) neither ends the run as a failure nor moves it on; the
/// ask stays pending, and the next pass, with the relay and the endpoint back, writes. (The
/// endpoint down while the relay answers moves on:
/// `offload_online_an_endpoint_down_while_the_phone_is_online_moves_on`.)
#[test]
fn offload_online_a_connection_never_made_is_asked_again_at_the_next_pass() {
    let relay = relay();
    let (a, _b) = pair(&relay);
    let port = {
        let free = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        free.local_addr().unwrap().port()
    };
    let url = format!("http://127.0.0.1:{port}/v1");
    online(&a.svc, Service::OwnServer, &url, vec![ENDPOINT]);
    let keys = Arc::new(Keys::default());
    let m = meeting(&a.svc, "", 113);
    mark_ask_pending(&a.svc, m).unwrap();
    let mut relay = Restartable::of(relay);
    relay.down();
    let done = ask_pending(&a.svc, &writers(&a, &keys), &CancelToken::new()).unwrap();
    assert_eq!(done.kept, 1, "{done:?}");
    assert!(ask_is_pending(&a.svc, m).unwrap());
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert!(ended.outcomes.is_empty(), "no step moved on: {ended:?}");
    assert_eq!(a.live_summaries(m), 0);
    // The phone and the endpoint are back; the next pass asks again and the service writes.
    relay.up();
    let server = MockServer::start_on(port, vec![reply("Written once back")]).unwrap();
    let host = crate::sync::SyncHost::new(a.vault());
    let svc = a.svc.clone();
    host.set_offload_host(Arc::new(AskingHost::new(
        Arc::new(move || Some(svc.clone())),
        writers(&a, &keys),
        inline,
    )));
    let _ = host.pass_offloading_within(
        &a.svc,
        Duration::from_secs(120),
        &earshot_proc::HandClock::default().awake(),
    );
    assert_eq!(server.requests().len(), 1);
    assert_eq!(a.live_summaries(m), 1);
    assert!(!ask_is_pending(&a.svc, m).unwrap());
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

// ---- the review's findings ----

/// `impl <trait> for` occurrences of `name` in `text`, each as the type after `for`.
fn impls_of(text: &str, name: &str) -> Vec<String> {
    let needle = format!("{name} for ");
    text.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .filter_map(|l| {
            let at = l.find(&needle)?;
            l[..at].contains("impl").then(|| {
                l[at + needle.len()..]
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
        })
        .collect()
}

/// `AskWriters` is sealed: in the whole workspace exactly `ComputersOnly` (in the asking path)
/// and `ComputersAndOnline` (in the online path) implement it and its seal. Controls: the scan
/// finds a plain, a path-qualified and a generic impl, and skips a comment.
#[test]
fn offload_online_ask_writers_has_exactly_two_impls() {
    use std::path::{Path, PathBuf};
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                if !p
                    .file_name()
                    .is_some_and(|n| n == "target" || n == "node_modules")
                {
                    walk(&p, out);
                }
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for dir in ["crates", "apps", "xtask"] {
        walk(&repo.join(dir), &mut files);
    }
    assert!(files.len() > 100, "found too few files: {}", files.len());
    let (trait_name, seal) = (concat!("Ask", "Writers"), concat!("sealed::", "Sea", "led"));
    let mut found: Vec<(String, String, String)> = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        for name in [trait_name, seal] {
            for ty in impls_of(&text, name) {
                found.push((name.to_owned(), file.clone(), ty));
            }
        }
    }
    found.sort();
    let want = |name: &str, file: &str, ty: &str| (name.to_owned(), file.to_owned(), ty.to_owned());
    assert_eq!(
        found,
        [
            want(trait_name, "offload_asking.rs", "ComputersOnly"),
            want(trait_name, "offload_online.rs", "ComputersAndOnline"),
            want(seal, "offload_asking.rs", "ComputersOnly"),
            want(seal, "offload_online.rs", "ComputersAndOnline"),
        ]
    );
    // Controls.
    for (line, ty) in [
        (format!("impl {trait_name} for Mine {{}}"), "Mine"),
        (
            format!("impl crate::offload::{trait_name} for Theirs {{"),
            "Theirs",
        ),
        (format!("impl<T> {trait_name} for Wrap<T> {{"), "Wrap"),
    ] {
        assert_eq!(impls_of(&line, trait_name), [ty], "{line}");
    }
    assert!(impls_of(&format!("// impl {trait_name} for Mine"), trait_name).is_empty());
}

/// A key store that runs its hook while the key is read, then answers [`KEY`].
struct HookKeys(Box<dyn Fn() + Send + Sync>);

impl ApiKeyStore for HookKeys {
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError> {
        (self.0)();
        Ok(ApiKey::new(KEY).map(SavedKey::unaddressed))
    }
}

/// Runs `f` on a thread, failing (not hanging) when it takes longer than a guard.
fn guarded<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(120))
        .expect("finished (a store lock held across the key read deadlocks)")
}

/// The Anthropic key is read with the store lock free (the hook takes the lock: with it held
/// this would deadlock), and what it was read for is checked again: a change to the settings
/// during the read refuses the step as not chosen and sends nothing. The control: a read that
/// changes nothing writes, with the key.
#[test]
fn offload_online_the_key_is_read_unlocked_and_checked_again() {
    for change in [false, true] {
        let a = Device::new("offload-online-unlocked");
        let server = MockServer::start(vec![anthropic_reply("Written with the key")]).unwrap();
        online(
            &a.svc,
            Service::AnthropicApi,
            server.base_url().as_str(),
            vec![ENDPOINT],
        );
        {
            let mut db = a.svc.store();
            let (settings, _) = crate::summary_settings::summary_settings(&db).unwrap();
            bind_api_key(&mut db, &settings).unwrap();
        }
        let svc = a.svc.clone();
        let keys = HookKeys(Box::new(move || {
            let mut db = svc.store();
            if change {
                let (mut settings, _) = crate::summary_settings::summary_settings(&db).unwrap();
                settings.model = "another-invented-model".into();
                let (order, _) = crate::summary_order::summary_order(&db).unwrap();
                set_summary_order(&mut db, &order, Some(&settings)).unwrap();
            }
        }));
        let writers = ComputersAndOnline::new(
            ComputersOnly::new(a.vault(), None),
            Arc::new(keys) as Arc<dyn ApiKeyStore + Send + Sync>,
        );
        let m = meeting(&a.svc, "", 89);
        let svc = a.svc.clone();
        let run = guarded(move || ask_computers(&svc, m, &writers, &CancelToken::new()).unwrap());
        if change {
            assert!(
                matches!(
                    run.summary,
                    SummaryResult::Skipped {
                        reason: SkipReason::NotChosen
                    }
                ),
                "{:?}",
                run.summary
            );
            assert!(run.network.is_empty() && server.requests().is_empty());
        } else {
            assert!(
                matches!(run.summary, SummaryResult::Stored { .. }),
                "{:?}",
                run.summary
            );
            assert_eq!(server.requests()[0].header("x-api-key"), Some(KEY));
        }
    }
}

/// Every request of one online summary ends within the limit in all, counted on time awake: a
/// reply that needs a repair after the limit has passed sends no repair, and the step fails with
/// a word that moves on. The control: with time left the repair is sent.
#[test]
fn offload_online_every_request_ends_within_the_limit() {
    for over in [false, true] {
        let a = Device::new("offload-online-limit");
        let hand = earshot_proc::HandClock::default();
        let advance = hand.clone();
        let server = MockServer::start_with(move |_| {
            if over {
                advance.advance(crate::offload::ONLINE_SUMMARY_LIMIT);
            }
            MockResponse::completion("this is not a summary", "stop")
        })
        .unwrap();
        online(
            &a.svc,
            Service::OwnServer,
            server.endpoint().as_str(),
            vec![ENDPOINT],
        );
        let writers = writers(&a, &Arc::new(Keys::default()))
            .bounded_by(crate::offload::ONLINE_SUMMARY_LIMIT, hand.awake());
        let m = meeting(&a.svc, "", 90);
        let run = ask_computers(&a.svc, m, &writers, &CancelToken::new()).unwrap();
        assert!(!matches!(run.summary, SummaryResult::Stored { .. }));
        assert_eq!(run.steps[0].result, StepResult::Moved(OutcomeWord::Failed));
        if over {
            assert_eq!(server.requests().len(), 1, "no repair after the limit");
            assert!(
                matches!(
                    &run.summary,
                    SummaryResult::Failed {
                        error: RuntimeError::Llm(earshot_llm::LlmError::Net(
                            earshot_net::NetError::TimeUp
                        )),
                        ..
                    }
                ),
                "{:?}",
                run.summary
            );
        } else {
            assert!(server.requests().len() > 1, "the repair was sent");
        }
    }
}

/// A computer's hand-back goes on to the online step on the phone's host and writes there; once
/// the app's exit has cancelled the host's token no continuation starts (T10.8vc: the run keeps
/// waiting, for the next start's step to hand back) and nothing is sent; a kept meeting's
/// hand-back never reaches the endpoint.
#[test]
fn offload_online_a_hand_back_moves_on_to_the_online_service() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    let server = MockServer::start(vec![reply("Written after the hand-back")]).unwrap();
    online(
        &a.svc,
        Service::OwnServer,
        server.endpoint().as_str(),
        vec![OrderStep::Computer(b.id()), ENDPOINT],
    );
    let keys = Arc::new(Keys::default());
    let host = |stop: CancelToken| {
        let svc = a.svc.clone();
        AskingHost::new(
            Arc::new(move || Some(svc.clone())),
            writers(&a, &keys),
            inline,
        )
        .stopped_by(stop)
    };
    // `(seed, kept, stopped)`: the stopped one is last, so no later step hands its waiting run
    // back again with a live token.
    let mut written = 0;
    for (seed, kept, stopped) in [(102, true, false), (103, false, false), (101, false, true)] {
        let m = meeting(&a.svc, "", seed);
        if kept {
            kept_local(&a.svc, m);
        }
        let run = ask_computers(&a.svc, m, &writers(&a, &keys), &CancelToken::new()).unwrap();
        assert!(
            matches!(run.summary, SummaryResult::Offloaded { .. }),
            "{:?}",
            run.summary
        );
        sync(&ca, &cb);
        let word = if kept {
            reason::KEPT_LOCAL_NO_MODEL
        } else {
            reason::FAILED
        };
        assert_eq!(
            helper_writes(&b, &|_| HelperWriter::Decline(word)),
            HelperOutcome::Declined(word)
        );
        sync(&cb, &ca);
        let stop = CancelToken::new();
        if stopped {
            stop.cancel();
        }
        let before = inline_runs();
        a.step(&host(stop));
        if stopped {
            assert_eq!(inline_runs(), before, "no continuation started");
            assert!(
                matches!(run_view(&a.svc.store(), m), Ok(RunView::Waiting(_))),
                "the run still waits"
            );
        } else {
            assert_eq!(inline_runs(), before + 1, "handed back");
        }
        let wrote = !kept && !stopped;
        written += usize::from(wrote);
        assert_eq!(a.live_summaries(m), usize::from(wrote), "{seed}");
        assert_eq!(server.requests().len(), written, "{seed}");
    }
}

/// A change made during the push before the online step is honoured: the push runs before the
/// settings are read, so a new address is the one sent to, and a pick moved off the endpoint
/// refuses the step with nothing sent.
#[test]
fn offload_online_a_change_during_the_push_is_honoured() {
    let a = Device::new("offload-online-push-change");
    let keys = Arc::new(Keys::default());
    let old = MockServer::start(vec![reply("Never written")]).unwrap();
    let new = MockServer::start(vec![reply("Written at the new address")]).unwrap();
    online(
        &a.svc,
        Service::OwnServer,
        old.endpoint().as_str(),
        vec![ENDPOINT],
    );
    let url = new.endpoint().to_string();
    let moved = writers(&a, &keys).before_online(Arc::new(move |svc: &Services| {
        online(svc, Service::OwnServer, &url, vec![ENDPOINT]);
    }));
    let m = meeting(&a.svc, "", 91);
    let run = ask_computers(&a.svc, m, &moved, &CancelToken::new()).unwrap();
    assert!(
        matches!(run.summary, SummaryResult::Stored { .. }),
        "{:?}",
        run.summary
    );
    assert_eq!((old.requests().len(), new.requests().len()), (0, 1));
    // The pick moved to Claude Code during the push: refused, nothing sent anywhere.
    let unpicked = writers(&a, &keys).before_online(Arc::new(|svc: &Services| {
        set_online_service(&mut svc.store(), Service::ClaudeCode).unwrap();
    }));
    let m2 = meeting(&a.svc, "", 92);
    let run = ask_computers(&a.svc, m2, &unpicked, &CancelToken::new()).unwrap();
    assert!(!matches!(run.summary, SummaryResult::Stored { .. }));
    assert_eq!((old.requests().len(), new.requests().len()), (0, 1));
}
