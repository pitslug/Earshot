//! T10.10a: the phone writes with the user's one online service, beside its computers, through
//! the production pieces: `phone_summaries::writers` (what its cleanup, recovery and offload host
//! ask with), its settings functions and the real `KeystoreApiKeys` over the fake Keystore. The
//! endpoint is the earshot-llm-replay mock (a dev edge only). Every name holds `sync`.

use earshot_core::model::{MeetingRepo, SummaryRequestRepo};
use earshot_keystore_android::{ApiKeyVault, KeystoreApiKeys};
use earshot_llm_replay::mock::{MockResponse, MockServer};
use earshot_runtime::summary_order::WriterStep;
use earshot_runtime::summary_order::run::{RunOutcome, StepResult};
use earshot_runtime::summary_settings::ApiKeyError;
use earshot_runtime::summary_step::{SkipReason, SummaryResult};

use super::*;
use crate::phone_summaries::{
    Endpoint, PhoneKeyError, PhoneOrderError, PhoneService, has_api_key, online_view, pick_service,
    remove_api_key, set_api_key, set_order,
};

const KEY: &str = "sk-ant-an-invented-phone-key-SECRET88";
const ENDPOINT: OrderStep = OrderStep::Writer(WriterStep::Endpoint);

/// The phone's real key store over the fake Keystore, empty.
pub(super) fn no_keys() -> Arc<dyn ApiKeyVault> {
    Arc::new(KeystoreApiKeys::new(
        Secrets::new(MemoryKeystore::default()),
    ))
}

fn summary_json(title: &str) -> String {
    serde_json::json!({
        "title": title,
        "tldr": "The team agreed to ship on Friday.",
        "enhanced_notes": [],
        "decisions": [],
        "action_items": [],
        "open_questions": [],
        "topics": ["release"],
    })
    .to_string()
}

fn openai(title: &str) -> MockResponse {
    MockResponse::completion(&summary_json(title), "stop")
}

fn anthropic(title: &str) -> MockResponse {
    MockResponse::anthropic_text(&summary_json(title), "end_turn")
}

/// What the phone's cleanup runs once its final pass is stored: the order asked with the
/// phone's own writers.
fn ask_online(phone: &Phone, keys: &Arc<dyn ApiKeyVault>, meeting: EntityId) -> RunOutcome {
    earshot_runtime::offload::ask_computers(
        &phone.svc,
        meeting,
        &crate::phone_summaries::writers(phone.sync.computers_only(), Arc::clone(keys), None),
        &CancelToken::new(),
    )
    .expect("a step to run")
}

/// The phone's page: `service` picked, the order `steps` with the endpoint at `url`. The mock
/// endpoint listens on this machine, and since T10.9b the phone's save refuses the user's own
/// server over plain http to itself (`PlainHttpToItself`): exactly that refusal is answered by
/// storing the same settings through the runtime, so these tests still run the stored order.
fn page(phone: &Phone, service: PhoneService, url: &str, steps: Vec<OrderStep>) {
    page_on(&phone.svc, service, url, steps);
}

/// [`page`] on the store `svc`.
fn page_on(svc: &Services, service: PhoneService, url: &str, steps: Vec<OrderStep>) {
    pick_service(svc, service).unwrap();
    let endpoint = Endpoint {
        url: url.to_owned(),
        model: "invented-model".to_owned(),
    };
    match set_order(svc, steps.clone(), Some(endpoint.clone())) {
        Ok(_) => {}
        Err(PhoneOrderError::PlainHttpToItself) => {
            assert_eq!(
                service,
                PhoneService::OwnServer,
                "only your own server is refused"
            );
            let mut db = svc.store();
            let (stored, _) = earshot_runtime::summary_settings::summary_settings(&db).unwrap();
            let settings = earshot_runtime::summary_settings::SummarySettings {
                url: endpoint.url,
                model: endpoint.model,
                ..stored
            };
            earshot_runtime::summary_order::set_summary_order(
                &mut db,
                &earshot_runtime::summary_order::SummaryOrder::new(steps).unwrap(),
                Some(&settings),
            )
            .unwrap();
        }
        Err(e) => panic!("{e:?}"),
    }
}

/// Every network entry of `run` went to `server`.
fn all_to(run: &RunOutcome, server: &MockServer) {
    let base = server.base_url();
    assert!(!run.network.is_empty());
    assert_eq!(run.network_dropped, 0);
    for e in &run.network {
        assert_eq!(
            (e.host.as_str(), e.port),
            (base.host_str().unwrap(), base.port().unwrap()),
            "{e:?}"
        );
    }
}

fn stored(run: &RunOutcome) -> bool {
    matches!(run.summary, SummaryResult::Stored { .. })
}

/// An order of the online service alone (the user's own server) writes the summary on the phone:
/// one request, to that address only, with no API key though one is saved.
#[test]
fn sync_phone_online_writes_with_its_own_server_and_sends_only_there() {
    let phone = phone();
    let keys = no_keys();
    let server = MockServer::start(vec![openai("Written on the phone")]).unwrap();
    page(
        &phone,
        PhoneService::OwnServer,
        server.endpoint().as_str(),
        vec![ENDPOINT],
    );
    set_api_key(&phone.svc, &*keys, KEY.to_owned()).unwrap();
    let f = earshot_views_testkit::call_meeting(&phone.svc, 91);
    let run = ask_online(&phone, &keys, f.meeting);
    assert!(stored(&run), "{:?}", run.summary);
    all_to(&run, &server);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].header("x-api-key"), None);
    assert_eq!(reqs[0].header("authorization"), None);
    assert!(run.handovers.is_empty());
}

/// The Anthropic key is saved in the Keystore for one address and sent as `x-api-key` there; once
/// the address changes it is never read or sent (no summary, the existing no-key reason) until it
/// is saved again.
#[test]
fn sync_phone_online_key_goes_to_anthropic_at_its_saved_address_only() {
    let phone = phone();
    let keys = no_keys();
    let first = MockServer::start(vec![anthropic("Written through Anthropic")]).unwrap();
    page(
        &phone,
        PhoneService::AnthropicApi,
        first.base_url().as_str(),
        vec![ENDPOINT],
    );
    assert!(!has_api_key(&phone.svc, &*keys).unwrap());
    set_api_key(&phone.svc, &*keys, format!("  {KEY}\n")).unwrap();
    assert!(has_api_key(&phone.svc, &*keys).unwrap());
    let f = earshot_views_testkit::call_meeting(&phone.svc, 92);
    let run = ask_online(&phone, &keys, f.meeting);
    assert!(stored(&run), "{:?}", run.summary);
    all_to(&run, &first);
    assert_eq!(first.requests()[0].header("x-api-key"), Some(KEY));
    // Another address: the key is not for it.
    let second = MockServer::start(vec![anthropic("Written after saving again")]).unwrap();
    page(
        &phone,
        PhoneService::AnthropicApi,
        second.base_url().as_str(),
        vec![ENDPOINT],
    );
    assert!(!has_api_key(&phone.svc, &*keys).unwrap());
    let g = earshot_views_testkit::call_meeting(&phone.svc, 93);
    let run = ask_online(&phone, &keys, g.meeting);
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
    assert!(run.network.is_empty() && second.requests().is_empty());
    // Saved again for this address: sent there (a new meeting: the first one's run asked once).
    set_api_key(&phone.svc, &*keys, KEY.to_owned()).unwrap();
    let h = earshot_views_testkit::call_meeting(&phone.svc, 94);
    assert!(stored(&ask_online(&phone, &keys, h.meeting)));
    assert_eq!(second.requests()[0].header("x-api-key"), Some(KEY));
    // Removed: nothing is saved for any address.
    remove_api_key(&phone.svc, &*keys).unwrap();
    assert!(!has_api_key(&phone.svc, &*keys).unwrap());
}

/// Claude Code or Codex picked (only through another path: the phone's page cannot pick them):
/// refused as not installed, nothing sent, nothing handed over. The phone's own settings refuse
/// those steps and the local model.
#[test]
fn sync_phone_online_refuses_an_agent_cli_and_sends_nothing() {
    for (service, step) in [
        (
            earshot_runtime::summary_order::Service::ClaudeCode,
            WriterStep::ClaudeCode,
        ),
        (
            earshot_runtime::summary_order::Service::Codex,
            WriterStep::Codex,
        ),
    ] {
        let phone = phone();
        let keys = no_keys();
        earshot_runtime::summary_order::set_online_service(&mut phone.svc.store(), service)
            .unwrap();
        order_of(&phone.svc, vec![OrderStep::Writer(step)]);
        let f = earshot_views_testkit::call_meeting(&phone.svc, 95);
        let run = ask_online(&phone, &keys, f.meeting);
        assert!(
            matches!(
                &run.summary,
                SummaryResult::Skipped {
                    reason: SkipReason::ClaudeCodeUnavailable(_) | SkipReason::CodexUnavailable(_)
                }
            ),
            "{:?}",
            run.summary
        );
        assert!(run.network.is_empty() && run.handovers.is_empty());
        assert!(online_view(&phone.svc, &*keys).unwrap().agent_cli_picked);
        for refused in [OrderStep::Writer(step), OrderStep::LOCAL] {
            assert!(matches!(
                set_order(&phone.svc, vec![refused], None),
                Err(PhoneOrderError::NotOnPhone(s)) if s == refused
            ));
        }
    }
}

/// A meeting kept on the phone never calls the endpoint. The control: the same order on a meeting
/// that is not kept sends one request.
#[test]
fn sync_phone_online_kept_meeting_never_calls_the_endpoint() {
    let phone = phone();
    let keys = no_keys();
    let server = MockServer::start(vec![openai("Written for the open meeting")]).unwrap();
    page(
        &phone,
        PhoneService::OwnServer,
        server.endpoint().as_str(),
        vec![ENDPOINT],
    );
    let kept = earshot_views_testkit::call_meeting(&phone.svc, 96).meeting;
    {
        let mut db = phone.svc.store();
        let mut row = db.meeting(kept).unwrap().unwrap();
        row.summary_kept_local = true;
        db.put_meeting(row).unwrap();
    }
    let run = ask_online(&phone, &keys, kept);
    assert!(!stored(&run));
    assert!(run.network.is_empty() && server.requests().is_empty());
    let open = earshot_views_testkit::call_meeting(&phone.svc, 97).meeting;
    assert!(stored(&ask_online(&phone, &keys, open)));
    assert_eq!(server.requests().len(), 1);
}

/// A computer then the online service: with the computer offline the phone moves on at once
/// (T10.9c's ten minutes are not built yet) and writes with the service. The control: once the
/// computer is online it is asked and the service is not called.
#[test]
fn sync_phone_online_moves_on_from_an_offline_computer() {
    let (_env, computer, phone) = joined(quick());
    let keys = no_keys();
    let desk = id_of(&computer.svc);
    let server = MockServer::start(vec![openai("Written after the desk")]).unwrap();
    page(
        &phone,
        PhoneService::OwnServer,
        server.endpoint().as_str(),
        vec![OrderStep::Computer(desk), ENDPOINT],
    );
    // The desk has said nothing of itself: offline.
    let f = earshot_views_testkit::call_meeting(&phone.svc, 98);
    let run = ask_online(&phone, &keys, f.meeting);
    assert!(stored(&run), "{:?}", run.summary);
    assert!(matches!(run.steps[0].result, StepResult::Moved(_)));
    assert_eq!(run.steps[1].result, StepResult::Wrote);
    all_to(&run, &server);
    // The control: the desk offers to write and is online, so it is asked.
    let _helper = helper_of(&computer);
    let g = earshot_views_testkit::call_meeting(&phone.svc, 99);
    let run = ask_online(&phone, &keys, g.meeting);
    assert_eq!(run.steps[0].result, StepResult::Asked);
    assert!(run.network.is_empty());
    assert_eq!(server.requests().len(), 1);
}

/// The key never appears in a view, an error or a writer's debug text; a refused key's reason
/// never quotes it.
#[test]
fn sync_phone_online_key_never_appears_in_a_view_or_an_error() {
    let phone = phone();
    let keys = no_keys();
    page(
        &phone,
        PhoneService::AnthropicApi,
        "https://api.anthropic.com",
        vec![ENDPOINT],
    );
    set_api_key(&phone.svc, &*keys, KEY.to_owned()).unwrap();
    let view = online_view(&phone.svc, &*keys).unwrap();
    assert!(view.key_saved);
    assert_eq!(view.service, Some(PhoneService::AnthropicApi));
    let json = serde_json::to_string(&view).unwrap();
    assert_holds_no_secret(&json, &[KEY, "SECRET88"]);
    let writers =
        crate::phone_summaries::writers(phone.sync.computers_only(), Arc::clone(&keys), None);
    assert_holds_no_secret(&format!("{writers:?}"), &["SECRET88"]);
    let pasted = format!("{KEY} and more");
    let refused = set_api_key(&phone.svc, &*keys, pasted).unwrap_err();
    let PhoneKeyError::Key(e) = &refused else {
        panic!("{refused:?}");
    };
    assert_holds_no_secret(&format!("{e} {refused:?}"), &["SECRET88", "and more"]);
    // The refused paste stored nothing: the saved key is still there.
    assert!(online_view(&phone.svc, &*keys).unwrap().key_saved);
}

/// The finished meeting's rows reach the computer before the online summary answers: with the
/// production hook (`push_first`, the bounded pass after a meeting) the computer holds the
/// meeting while the endpoint is still answering; the control without it does not.
#[test]
fn sync_phone_online_rows_reach_the_computer_before_a_slow_summary() {
    let (_env, computer, phone) = joined(quick());
    let helper = helper_of(&computer);
    let keys = no_keys();
    let (got_tx, got_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let go_rx = std::sync::Mutex::new(go_rx);
    let got_tx = std::sync::Mutex::new(got_tx);
    let server = MockServer::start_with(move |_| {
        let _ = got_tx.lock().unwrap().send(());
        let _ = go_rx.lock().unwrap().recv_timeout(Duration::from_secs(120));
        openai("Written slowly")
    })
    .unwrap();
    page(
        &phone,
        PhoneService::OwnServer,
        server.endpoint().as_str(),
        vec![ENDPOINT],
    );
    // A host of the phone's own vault for the hook (the fixture holds its host by value).
    let pusher = Arc::new(PhoneSync::new(
        Arc::clone(&phone.vault) as Arc<dyn SyncVault>
    ));
    for (seed, first) in [(111, false), (112, true)] {
        let f = earshot_views_testkit::call_meeting(&phone.svc, seed);
        let before = first.then(|| crate::phone_summaries::push_first(&pusher, CancelToken::new()));
        let writers =
            crate::phone_summaries::writers(phone.sync.computers_only(), Arc::clone(&keys), before);
        let svc = phone.svc.clone();
        let meeting = f.meeting;
        let asking = std::thread::spawn(move || {
            earshot_runtime::offload::ask_computers(&svc, meeting, &writers, &CancelToken::new())
        });
        got_rx
            .recv_timeout(Duration::from_secs(120))
            .expect("the endpoint was asked");
        helper.sync();
        let there = computer.svc.store().meeting(f.meeting).unwrap().is_some();
        // Released before judging, so a failure never leaves the endpoint waiting.
        go_tx.send(()).unwrap();
        assert_eq!(
            there, first,
            "rows on the computer while the summary waits: {seed}"
        );
        let run = asking.join().unwrap().expect("a step to run");
        assert!(stored(&run), "{:?}", run.summary);
    }
}

/// Start-up recovery is stopped by the app's exit: with the exit's token cancelled it asks
/// nothing and the meeting stays pending; the control asks it.
#[test]
fn sync_phone_online_start_up_recovery_stops_with_the_app() {
    let (_env, computer, phone) = joined(quick());
    let _helper = helper_of(&computer);
    let desk = id_of(&computer.svc);
    let f = earshot_views_testkit::call_meeting(&phone.svc, 113);
    order_of(&phone.svc, vec![OrderStep::Computer(desk)]);
    earshot_runtime::offload::mark_ask_pending(&phone.svc, f.meeting).unwrap();
    let slot = Arc::new(crate::StoreSlot::default());
    slot.fill(Ok(phone.svc.clone()));
    let recover = |stop: CancelToken| {
        crate::start_ask_recovery(
            &slot,
            crate::phone_summaries::writers(phone.sync.computers_only(), no_keys(), None),
            stop,
            run_inline,
        )
    };
    let exited = CancelToken::new();
    exited.cancel();
    assert!(recover(exited));
    assert!(phone.svc.store().summary_requests().unwrap().is_empty());
    assert!(earshot_runtime::offload::ask_is_pending(&phone.svc, f.meeting).unwrap());
    assert!(recover(CancelToken::new()));
    let _ = the_request(&phone);
    assert!(!earshot_runtime::offload::ask_is_pending(&phone.svc, f.meeting).unwrap());
}

/// The push before the online step stops with the app: a pass waiting on a relay that never
/// answers ends soon after the exit's token is cancelled, well inside the pass's own 60 s
/// limit; and once cancelled no pass starts.
#[test]
fn sync_phone_online_push_stops_with_the_app() {
    let (env, _computer, phone) = joined(quick());
    let url = env.relay.url();
    let addr = url
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_owned();
    drop(env);
    // The relay's address again, now a listener that accepts and never answers.
    let hole = std::net::TcpListener::bind(&addr).expect("the relay's port again");
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in hole.incoming().flatten() {
            held.push(stream);
            let _ = seen_tx.send(());
        }
    });
    let pusher = Arc::new(PhoneSync::new(
        Arc::clone(&phone.vault) as Arc<dyn SyncVault>
    ));
    // Cancelled first: nothing starts.
    let stopped = CancelToken::new();
    stopped.cancel();
    crate::phone_summaries::push_first(&pusher, stopped)(&phone.svc);
    assert!(seen_rx.try_recv().is_err(), "no pass started");
    // Cancelled while the pass waits on the relay.
    let stop = CancelToken::new();
    let hook = crate::phone_summaries::push_first(&pusher, stop.clone());
    let svc = phone.svc.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        hook(&svc);
        let _ = done_tx.send(());
    });
    seen_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the pass reached the relay's address");
    assert!(done_rx.try_recv().is_err(), "the pass is still waiting");
    stop.cancel();
    done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the pass ended once the app stopped");
}

/// The stoppable clock never goes backwards and reads a whole pass limit ahead once stopped.
#[test]
fn sync_phone_online_stoppable_clock_jumps_ahead_once_stopped() {
    let hand = earshot_proc::HandClock::default();
    let stop = CancelToken::new();
    let clock = crate::phone_summaries::stoppable_clock(hand.awake(), stop.clone());
    hand.advance(Duration::from_secs(5));
    assert_eq!(clock.now(), Duration::from_secs(5));
    stop.cancel();
    assert_eq!(
        clock.now(),
        Duration::from_secs(5) + crate::phone_sync::AFTER_MEETING_LIMIT
    );
}

/// Start-up recovery waiting on a store that never opens ends once the process's exit is
/// cancelled (within one look of `phone_sync::STORE_LOOK`), and not before.
#[test]
fn sync_phone_online_recovery_waiting_for_the_store_stops_with_the_app() {
    let phone = phone();
    let slot = Arc::new(crate::StoreSlot::default());
    let stop = CancelToken::new();
    let writers = crate::phone_summaries::writers(phone.sync.computers_only(), no_keys(), None);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let waiting = stop.clone();
    std::thread::spawn(move || {
        let started = crate::start_ask_recovery(&slot, writers, waiting, run_inline);
        let _ = done_tx.send(started);
    });
    // The control: nothing ends it while the app runs.
    assert!(
        done_rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "the wait ended with the app running"
    );
    stop.cancel();
    let started = done_rx
        .recv_timeout(crate::phone_sync::STORE_LOOK + Duration::from_secs(10))
        .expect("the wait ended once the app stopped");
    assert!(started);
}

/// The shipped code of `text` (test items left out, comments and literals blanked), with all
/// white space removed.
fn squeezed_code(text: &str) -> String {
    crate::source_scan::blank(&crate::shipped_scan::shipped(text))
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// What makes [`Shared`]'s one exit token reach all three of its users: made once, then the
/// push before an online summary, the offload host's continuations and start-up recovery take it.
const ONE_EXIT: &[&str] = &[
    "letstop=CancelToken::new();",
    "push_first(sync,stop.clone())",
    "spawn,stop.clone(),);",
    "start_ask_recovery(&shared.slot,writers.clone(),shared.stop.clone(),spawn);",
];

/// Whether `shared` (squeezed `phone_shared.rs`) and `lib` (squeezed `lib.rs`) hand the one exit
/// token to every user: one token made, each user given a clone of it, the field kept, and the
/// screen's exit cancelling that same token.
fn one_exit_token(shared: &str, lib: &str) -> bool {
    shared.matches("CancelToken::new()").count() == 1
        && ONE_EXIT.iter().all(|w| shared.matches(w).count() == 1)
        && shared.contains("stop,writers,")
        && lib.matches("AppStop(shared.stop.clone())").count() == 1
        && lib.matches("stop.0.cancel();").count() == 1
}

/// A2 (T10.10a merge review): `Shared::new` makes one exit token and hands that same token to
/// the push, the offload host and recovery; the screen's exit cancels it. Controls: a second
/// token made, or any one user given a fresh token, is refused.
#[test]
fn sync_phone_online_one_exit_token_reaches_every_summary_run() {
    let shared = squeezed_code(include_str!("phone_shared.rs"));
    let lib = squeezed_code(include_str!("lib.rs"));
    assert!(one_exit_token(&shared, &lib));
    for user in &ONE_EXIT[1..] {
        let fresh = user
            .replace("shared.stop.clone()", "CancelToken::new()")
            .replace("stop.clone()", "CancelToken::new()");
        let changed = shared.replace(user, &fresh);
        assert_ne!(changed, shared, "{user}");
        assert!(!one_exit_token(&changed, &lib), "{user}");
    }
    let second = format!("{shared}letother=CancelToken::new();");
    assert!(!one_exit_token(&second, &lib));
    assert!(!one_exit_token(
        &shared,
        &lib.replace("stop.0.cancel();", "")
    ));
}

/// What [`ReadHook`] runs around one key read: before it, then after it.
type AroundRead = (Box<dyn FnOnce() + Send>, Box<dyn FnOnce() + Send>);

/// The phone's real key store with something run around its next key read.
struct ReadHook {
    inner: Arc<dyn ApiKeyVault>,
    around: std::sync::Mutex<Option<AroundRead>>,
}

impl earshot_runtime::summary_settings::ApiKeyStore for ReadHook {
    fn anthropic_key(
        &self,
    ) -> Result<Option<earshot_runtime::summary_settings::SavedKey>, ApiKeyError> {
        let around = self.around.lock().unwrap().take();
        let Some((before, after)) = around else {
            return self.inner.anthropic_key();
        };
        before();
        let read = self.inner.anthropic_key();
        after();
        read
    }
}

impl ApiKeyVault for ReadHook {
    fn save(&self, key: &str, address: &str) -> Result<(), ApiKeyError> {
        self.inner.save(key, address)
    }
    fn has(&self) -> Result<bool, ApiKeyError> {
        self.inner.has()
    }
    fn remove(&self) -> Result<(), ApiKeyError> {
        self.inner.remove()
    }
}

/// T10.10c, the A-B-A case on the phone's `ComputersAndOnline` path, through the real Keystore
/// store and the phone's own settings functions: the key is saved for A; while the online step
/// reads it, the address changes to B and a key is saved for B (the read returns that one), then
/// the address changes back to A and a key is saved for A again. The pick, the settings and the
/// binding the step checks again all read as before, but the record it read names B: nothing is
/// sent and the summary is skipped as having no key. The control: the same read with no change
/// sends the key saved for A.
#[test]
fn sync_phone_online_a_key_saved_for_another_address_during_the_read_is_not_sent() {
    for change in [true, false] {
        let phone = phone();
        let store = no_keys();
        let a = MockServer::start(vec![anthropic("Written at A")]).unwrap();
        let b = MockServer::start(vec![anthropic("Written at B")]).unwrap();
        let (a_url, b_url) = (a.base_url().to_string(), b.base_url().to_string());
        page(&phone, PhoneService::AnthropicApi, &a_url, vec![ENDPOINT]);
        set_api_key(&phone.svc, &*store, KEY.to_owned()).unwrap();
        let (svc, keys) = (phone.svc.clone(), Arc::clone(&store));
        let to = move |url: &str, key: &str| {
            pick_service(&svc, PhoneService::AnthropicApi).unwrap();
            set_order(
                &svc,
                vec![ENDPOINT],
                Some(Endpoint {
                    url: url.to_owned(),
                    model: "invented-model".to_owned(),
                }),
            )
            .unwrap();
            set_api_key(&svc, &*keys, key.to_owned()).unwrap();
        };
        let to_b = to.clone();
        let around: AroundRead = (
            Box::new(move || {
                if change {
                    to_b(&b_url, "sk-ant-an-invented-key-for-b-0123");
                }
            }),
            Box::new(move || {
                if change {
                    to(&a_url, "sk-ant-an-invented-key-for-a-0456");
                }
            }),
        );
        let hooked: Arc<dyn ApiKeyVault> = Arc::new(ReadHook {
            inner: Arc::clone(&store),
            around: std::sync::Mutex::new(Some(around)),
        });
        let f = earshot_views_testkit::call_meeting(&phone.svc, 95);
        let run = ask_online(&phone, &hooked, f.meeting);
        if change {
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
            assert!(a.requests().is_empty() && b.requests().is_empty());
        } else {
            assert!(stored(&run), "{:?}", run.summary);
            all_to(&run, &a);
            assert_eq!(a.requests()[0].header("x-api-key"), Some(KEY));
        }
    }
}

/// T10.10c review: a save whose mirror write failed leaves the Keystore record naming another
/// address than the mirror; at the mirror's address the page says no key is saved, as the
/// summary decides (nothing sent). The control: a record that names the mirror's address is
/// saved on the page and sent there.
#[test]
fn sync_phone_online_key_page_agrees_with_the_summary_on_a_stale_mirror() {
    for stale in [true, false] {
        let phone = phone();
        let keys = no_keys();
        let server = MockServer::start(vec![anthropic("Written at the mirror's address")]).unwrap();
        page(
            &phone,
            PhoneService::AnthropicApi,
            server.base_url().as_str(),
            vec![ENDPOINT],
        );
        let here =
            earshot_runtime::summary_settings::key_address(server.base_url().as_str()).unwrap();
        let record_for = if stale {
            "elsewhere.example.invalid:443".to_owned()
        } else {
            here.clone()
        };
        keys.save(KEY, &record_for).unwrap();
        earshot_runtime::summary_settings::bind_address(&mut phone.svc.store(), &here).unwrap();
        let saved = has_api_key(&phone.svc, &*keys).unwrap();
        let f = earshot_views_testkit::call_meeting(&phone.svc, 96);
        let run = ask_online(&phone, &keys, f.meeting);
        assert_eq!(saved, stored(&run), "the page and the summary agree");
        if stale {
            assert!(!saved);
            assert!(server.requests().is_empty());
        } else {
            assert!(saved, "{:?}", run.summary);
            assert_eq!(server.requests()[0].header("x-api-key"), Some(KEY));
        }
    }
}

// ---- T10.8vc: the background pass runs the offload step ----

/// How long a background run waits for the store in these tests (a failing case only).
const STORE_WAIT: Duration = Duration::from_secs(30);

/// A phone in its process's shared state (`phone_shared::Shared`, as `production` makes it: the
/// production opener with recovery first, its sync host with the offload host and the phone's
/// writers, every summary run stopped by the one exit token), threads started by `spawn`, joined
/// to a computer that offers summaries, with an order of that computer then the user's own server
/// at `server`, and one meeting asked of the computer by its cleanup and sent by a background run.
/// The computer then stops offering, declines it (`not_offered`) and sends the decline.
struct Declined {
    _env: Env,
    computer: Computer,
    _helper: FakeHelper,
    sync: Arc<PhoneSync>,
    shared: crate::phone_shared::Shared,
    svc: Services,
    meeting: EntityId,
    _dir: TempDir,
}

fn declined(seed: u64, spawn: crate::Spawn, server: &MockServer) -> Declined {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let helper = helper_of(&computer);
    let dir = TempDir::new("background-asks");
    let vault = Arc::new(KeystoreVault::new(Secrets::new(MemoryKeystore::default())));
    let sync = Arc::new(PhoneSync::with_timing(vault as Arc<dyn SyncVault>, quick()));
    let root = dir.0.join("data");
    let opened = root.clone();
    let shared = crate::phone_shared::Shared::new(
        Arc::new(move || crate::opener(Ok(opened.clone()), crate::RECOVER)),
        Some(root),
        Some(Arc::clone(&sync)),
        None,
        spawn,
    );
    let svc = shared.slot.services(STORE_WAIT).unwrap();
    join(&svc, &sync, &url, computer.code()).unwrap();
    let desk = id_of(&computer.svc);
    page_on(
        &svc,
        PhoneService::OwnServer,
        server.endpoint().as_str(),
        vec![OrderStep::Computer(desk), ENDPOINT],
    );
    let meeting = earshot_views_testkit::call_meeting(&svc, seed).meeting;
    let writers = shared.writers.clone().unwrap();
    let run = earshot_runtime::offload::ask_computers(&svc, meeting, &writers, &CancelToken::new())
        .expect("a step to run");
    assert_eq!(run.steps[0].result, StepResult::Asked);
    let request = svc.store().summary_requests().unwrap()[0].id;
    assert_eq!(
        crate::phone_shared::background_pass(&shared, STORE_WAIT),
        Background::Done
    );
    helper.sync();
    earshot_runtime::sync::set_offer_summaries(&computer.svc, false).unwrap();
    assert!(helper.step().is_empty(), "nothing claimed");
    helper.sync();
    assert_eq!(
        helper.request(request),
        ("declined".into(), "not_offered".into())
    );
    assert!(server.requests().is_empty(), "nothing written yet");
    Declined {
        _env: env,
        computer,
        _helper: helper,
        sync,
        shared,
        svc,
        meeting,
        _dir: dir,
    }
}

/// Whether `d`'s meeting holds a summary titled `title`.
fn summarised(d: &Declined, title: &str) -> bool {
    crate::meeting_detail(
        &d.svc,
        d.meeting,
        std::collections::BTreeMap::new(),
        &crate::phone_damage::PhoneDamage::default().reports(&d.svc),
    )
    .unwrap()
    .summary
    .is_some_and(|s| s.title == title)
}

/// How many continuations [`count_continuations`] started.
static CONTINUATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Production's spawn, counting the continuations it starts (one test only uses it).
fn count_continuations(name: &'static str, body: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    if name == "earshot-summary-continue" {
        CONTINUATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    crate::spawn_named(name, body)
}

/// The real exit path (T10.8vc review): once the process's exit token is cancelled (`exiting`,
/// after which the process ends: `sync_shared_exit_ends_the_process_at_the_pinned_tao_and_tauri`),
/// a background pass that pulls a computer's decline starts no continuation and asks no endpoint;
/// the run stays waiting for the next start to hand back. The control is the same pass with the
/// token live, which continues to the online service and writes the summary.
#[test]
fn sync_phone_background_pass_after_the_exit_token_is_cancelled_continues_nothing() {
    for cancelled in [true, false] {
        use earshot_runtime::summary_order::run::{RunView, run_view};
        let title = "Written while the app runs";
        let server = MockServer::start(vec![openai(title)]).unwrap();
        let d = declined(
            if cancelled { 131 } else { 135 },
            count_continuations,
            &server,
        );
        if cancelled {
            d.shared.stop.cancel();
        }
        let before = CONTINUATIONS.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            crate::phone_shared::background_pass(&d.shared, STORE_WAIT),
            Background::Done
        );
        if cancelled {
            assert_eq!(
                CONTINUATIONS.load(std::sync::atomic::Ordering::SeqCst),
                before,
                "no continuation started"
            );
            assert!(
                matches!(run_view(&d.svc.store(), d.meeting), Ok(RunView::Waiting(_))),
                "the run still waits, for the next start to hand back"
            );
            assert!(server.requests().is_empty(), "no endpoint request");
            assert!(!summarised(&d, title));
        } else {
            assert!(CONTINUATIONS.load(std::sync::atomic::Ordering::SeqCst) > before);
            wait_for("the continuation never wrote the summary", || {
                summarised(&d, title)
            });
            assert_eq!(server.requests().len(), 1);
        }
    }
}

/// With sync turned off a background run passes nothing and runs no offload step: the declined
/// run is not handed back and nothing is written. The control: sync on again, the next run
/// hands it back and the summary is written. (Not paired: the runtime's
/// `sync_host_pass_offloading_runs_no_step_with_sync_off_or_unpaired`.)
#[test]
fn sync_phone_background_run_with_sync_off_runs_no_offload_step() {
    use earshot_runtime::summary_order::run::{RunView, run_view};
    let server = MockServer::start(vec![openai("Written once sync is on")]).unwrap();
    let d = declined(134, crate::spawn_named, &server);
    earshot_runtime::sync::set_sync_on(&d.svc, false).unwrap();
    assert_eq!(
        crate::phone_shared::background_pass(&d.shared, STORE_WAIT),
        Background::Off
    );
    assert!(!d.sync.passing());
    assert!(
        matches!(run_view(&d.svc.store(), d.meeting), Ok(RunView::Waiting(_))),
        "still waiting for the computer: nothing handed back"
    );
    assert!(server.requests().is_empty());
    earshot_runtime::sync::set_sync_on(&d.svc, true).unwrap();
    assert_eq!(
        crate::phone_shared::background_pass(&d.shared, STORE_WAIT),
        Background::Done
    );
    wait_for("the continuation never wrote the summary", || {
        summarised(&d, "Written once sync is on")
    });
}

/// The phone's sync host, for the continuation hook ([`hold_the_pass`]).
static HELD_SYNC: Mutex<Option<Arc<PhoneSync>>> = Mutex::new(None);

/// Set by [`hold_the_pass`] when the continuation's push answered "already passing" while the
/// background pass was held in its step.
static PUSH_WAITED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the computer held the second meeting while the pass was held (what the pass's tick had
/// already sent).
static ROWS_BEFORE_PUSH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What [`hold_the_pass`] asks of the computer while it holds the pass.
type HeldCheck = Box<dyn Fn() -> bool + Send>;

/// The computer's look [`hold_the_pass`] runs.
static HELD_CHECK: Mutex<Option<HeldCheck>> = Mutex::new(None);

/// A spawn seam that, for a continuation (started by the background pass's step, on the pass's
/// own thread), starts it on a thread of its own and holds the pass there until the
/// continuation's push before the online step has answered "already passing" (bounded), noting
/// meanwhile whether the pass's tick had sent the rows. Every other thread starts as production's.
fn hold_the_pass(name: &'static str, body: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    crate::spawn_named(name, body)?;
    if name != "earshot-summary-continue" {
        return Ok(());
    }
    let Some(sync) = HELD_SYNC.lock().unwrap().clone() else {
        return Ok(());
    };
    if let Some(check) = HELD_CHECK.lock().unwrap().as_ref() {
        ROWS_BEFORE_PUSH.store(check(), std::sync::atomic::Ordering::SeqCst);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if sync.waited_for_pass() == 1 {
            PUSH_WAITED.store(true, std::sync::atomic::Ordering::SeqCst);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// T10.10a review: the online step's push (`push_first`) run by a continuation the background
/// pass's step started answers "already passing" (the pass is still on its way: its step has not
/// returned), and the background pass itself carried the rows: a meeting made before the pass is
/// on the computer before the push has sent anything. Then the order: the endpoint is asked only
/// after the background pass ended. The control, run as a mutation of the host's `pass_with`:
/// mark the pass ended (`ended_here.store(true, ..)`) right after its tick, before its step; the
/// push then passes itself at once, never waits, and this test fails.
#[test]
fn sync_phone_background_continuation_push_waits_for_the_pass_that_carried_the_rows() {
    let (asked_tx, asked_rx) = std::sync::mpsc::channel::<bool>();
    let asked_tx = Mutex::new(asked_tx);
    let passing_seen: Arc<Mutex<Option<Arc<PhoneSync>>>> = Arc::default();
    let seen = Arc::clone(&passing_seen);
    let server = MockServer::start_with(move |_| {
        let passing = seen.lock().unwrap().as_ref().is_some_and(|s| s.passing());
        let _ = asked_tx.lock().unwrap().send(passing);
        openai("Written after the pass")
    })
    .unwrap();
    let d = declined(132, hold_the_pass, &server);
    *passing_seen.lock().unwrap() = Some(Arc::clone(&d.sync));
    *HELD_SYNC.lock().unwrap() = Some(Arc::clone(&d.sync));
    // A meeting the phone made since its last pass: only this background pass can send it before
    // the continuation's push.
    let later = earshot_views_testkit::call_meeting(&d.svc, 133).meeting;
    let computer_svc = d.computer.svc.clone();
    let computer_vault = Arc::clone(&d.computer.vault) as Arc<dyn SyncVault>;
    *HELD_CHECK.lock().unwrap() = Some(Box::new(move || {
        // The computer pulls from the relay on a client of its own, not through the phone.
        FakeHelper::new(&computer_svc, Arc::clone(&computer_vault), "Desk", "Unused").sync();
        lists(&computer_svc, later)
    }));
    assert_eq!(d.sync.waited_for_pass(), 0);
    assert_eq!(
        crate::phone_shared::background_pass(&d.shared, STORE_WAIT),
        Background::Done
    );
    let passing_when_asked = asked_rx.recv_timeout(Duration::from_secs(60));
    *HELD_SYNC.lock().unwrap() = None;
    *HELD_CHECK.lock().unwrap() = None;
    let passing_when_asked = passing_when_asked.expect("the endpoint was asked");
    assert!(
        PUSH_WAITED.load(std::sync::atomic::Ordering::SeqCst),
        "the push answered already passing while the background pass was on its way"
    );
    assert_eq!(d.sync.waited_for_pass(), 1);
    assert!(
        ROWS_BEFORE_PUSH.load(std::sync::atomic::Ordering::SeqCst),
        "the background pass carried the rows before the push sent anything"
    );
    assert!(
        !passing_when_asked,
        "the endpoint was asked after the pass ended"
    );
    wait_for("the summary was never stored", || {
        summarised(&d, "Written after the pass")
    });
}
