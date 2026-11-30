//! T10.9b: the phone's Summaries section through its command bodies, on a fresh store with a
//! fake key store (no relay: the computers offered are those in the order).

use std::path::PathBuf;
use std::sync::Mutex;

use earshot_keystore_android::ApiKeyVault;
use earshot_runtime::summary_order::run::{OutcomeWord, RunStepView, StepResult};
use earshot_runtime::summary_order::{OrderStep, Service, WriterStep, set_online_service};
use earshot_runtime::summary_settings::{ApiKey, ApiKeyError, ApiKeyStore, SavedKey};
use earshot_views::summary_order::{COPY, Here, StepContext, steps_text};

use super::*;

const KEY: &str = "sk-ant-an-invented-page-key-SECRET47";

/// The owner's words, 2026-11-30, pinned verbatim.
const INTRO: &str = "This phone doesn't write summaries itself. Tick who writes them, in order: your computers or an online service.";
const NOTHING: &str = "Nothing is chosen to write this phone's summaries.";
const NO_WRITER: &str = "No summary: choose who writes summaries in Settings, Summaries.";
const KEY_HINT: &str = "Kept in this phone's secure storage, never in Earshot's database. It is sent only to the Anthropic address above.";
const AGENT_CLI: &str = "Claude Code and Codex run only on a computer. Choose the Anthropic API or your own server to write summaries on this phone.";
const NOT_ON_PHONE: &str = "not on this phone";
const UNREADABLE: &str = "This phone's secure storage could not be read. Try again.";
const STOPPED: &str = "You stopped this summary and asked {device} to stop writing it.";
const SERVER_HINT: &str = "The server's API address without /chat/completions, for example http://192.168.1.10:8080/v1 for a server on your local network. Plain http only to the local network.";
const LOOPBACK: &str = "plain http is only allowed to the local network; use https";
const REMOTE: &str = "The meeting's transcript, title, speaker names and notes are sent to {host}. Nothing else leaves this phone.";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "earshot-android-summaries-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A key store in memory, each key with the address it was saved for (T10.10c's record);
/// `failing` makes every call fail as Android Keystore can.
#[derive(Default)]
struct Keys {
    key: Mutex<Option<(String, String)>>,
    failing: Mutex<bool>,
}

impl Keys {
    fn fail(&self) -> Result<(), ApiKeyError> {
        if *self.failing.lock().unwrap() {
            Err(ApiKeyError::Store("keystore said SECRET47 broke".into()))
        } else {
            Ok(())
        }
    }
}

impl ApiKeyStore for Keys {
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError> {
        self.fail()?;
        Ok(self
            .key
            .lock()
            .unwrap()
            .clone()
            .and_then(|(key, address)| ApiKey::new(key).map(|k| SavedKey::for_address(k, address))))
    }
}

impl ApiKeyVault for Keys {
    fn save(&self, key: &str, address: &str) -> Result<(), ApiKeyError> {
        self.fail()?;
        *self.key.lock().unwrap() = Some((key.trim().to_owned(), address.to_owned()));
        Ok(())
    }
    fn has(&self) -> Result<bool, ApiKeyError> {
        self.fail()?;
        Ok(self.key.lock().unwrap().is_some())
    }
    fn remove(&self) -> Result<(), ApiKeyError> {
        self.fail()?;
        *self.key.lock().unwrap() = None;
        Ok(())
    }
}

fn store(tag: &str) -> (TempDir, Services) {
    let dir = TempDir::new(tag);
    let svc = crate::open_services(&dir.0.join("data")).unwrap();
    (dir, svc)
}

const DESK: &str = "0190f1a2-0000-7000-8000-00000000d35c";

fn desk() -> StepChoice {
    StepChoice::Computer {
        device: DESK.to_owned(),
    }
}

fn endpoint(url: &str) -> Option<Endpoint> {
    Some(Endpoint {
        url: url.to_owned(),
        model: "invented-model".to_owned(),
    })
}

// The change commands as the app runs them (the section read again without listing), answering
// the section; a test that the answer can be `None` calls the module's own functions.

fn reread_with(keys: &Keys) -> impl Fn(&Services) -> Result<PhoneSummariesView, PhoneError> + '_ {
    move |s| super::reread(s, None, keys)
}

fn set_order(
    svc: &Services,
    _sync: Option<()>,
    keys: &Keys,
    steps: &[StepChoice],
    endpoint: Option<Endpoint>,
) -> Result<PhoneSummariesView, PhoneError> {
    super::set_order(svc, steps, endpoint, &reread_with(keys)).map(|v| v.expect("read again"))
}

fn pick(
    svc: &Services,
    _sync: Option<()>,
    keys: &Keys,
    service: ServiceChoice,
) -> Result<PhoneSummariesView, PhoneError> {
    super::pick(svc, service, &reread_with(keys)).map(|v| v.expect("read again"))
}

fn save_key(
    svc: &Services,
    _sync: Option<()>,
    keys: &Keys,
    key: String,
) -> Result<PhoneSummariesView, PhoneError> {
    super::save_key(svc, keys, key, &reread_with(keys)).map(|v| v.expect("read again"))
}

fn remove_key(
    svc: &Services,
    _sync: Option<()>,
    keys: &Keys,
) -> Result<PhoneSummariesView, PhoneError> {
    super::remove_key(svc, keys, &reread_with(keys)).map(|v| v.expect("read again"))
}

/// The keys `value` holds at its top level, sorted.
fn keys_of(value: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

#[test]
fn summaries_page_copy_is_the_owners_words() {
    let p = &COPY.phone;
    assert_eq!(p.intro, INTRO);
    assert_eq!(p.nothing_chosen, NOTHING);
    assert_eq!(p.no_writer, NO_WRITER);
    assert_eq!(p.key_hint, KEY_HINT);
    assert_eq!(p.agent_cli, AGENT_CLI);
    assert_eq!(p.not_on_this_phone, NOT_ON_PHONE);
    assert_eq!(p.key_unreadable, UNREADABLE);
    assert_eq!(p.stopped_note, STOPPED);
    assert_eq!(p.server_hint, SERVER_HINT);
    assert_eq!(p.remote_warning, REMOTE);
    assert_eq!(p.loopback_http, LOOPBACK);
    assert_eq!(key_unreadable(), UNREADABLE);
    assert_eq!(agent_cli(), AGENT_CLI);
}

/// A fresh phone: nothing chosen, no service, no key; the shapes are the desktop's (key names
/// of `StepView`, `OnlineRowView` and `StepChoice` in the shared bindings).
#[test]
fn summaries_page_starts_empty_in_the_desktops_shapes() {
    let (_dir, svc) = store("empty");
    let keys = Keys::default();
    let view = page(&svc, None, &keys).unwrap();
    assert!(view.steps.is_empty());
    assert!(view.offered.is_empty());
    assert_eq!(view.online.service, None);
    assert_eq!(
        view.online.reason.as_deref(),
        Some(COPY.page.choose_service.as_str())
    );
    assert!(!view.key_saved);
    assert_eq!(view.key_problem, None);
    assert_eq!(view.agent_cli_note, None);
    assert_eq!(view.anthropic_url, "https://api.anthropic.com");

    let bindings = include_str!("../../../../packages/ui/src/ipc/bindings.ts");
    let fields = |name: &str| -> Vec<String> {
        let body = bindings
            .split_once(&format!("export type {name} = {{"))
            .and_then(|(_, rest)| rest.split_once("\n}"))
            .map(|(b, _)| b)
            .unwrap();
        body.lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('/') && !l.starts_with('*'))
            .filter_map(|l| l.split_once(':').map(|(k, _)| k.to_owned()))
            .collect::<Vec<_>>()
    };
    let fields = |name: &str| {
        let mut f = fields(name);
        f.sort();
        f
    };
    let online = serde_json::to_value(&view.online).unwrap();
    assert_eq!(keys_of(&online), fields("OnlineRowView"));
    let shown = serde_json::to_value(step_view(
        OrderStep::Computer(device_id(DESK).unwrap()),
        &StepContext::of(&Default::default(), Default::default()),
    ))
    .unwrap();
    assert_eq!(keys_of(&shown), fields("StepView"));
    assert_eq!(shown["step"]["kind"], "Computer");
    assert_eq!(shown["step"]["device"], DESK);
    assert_eq!(
        serde_json::to_value(StepChoice::Endpoint).unwrap()["kind"],
        "Endpoint"
    );
    assert_eq!(
        serde_json::to_value(ServiceChoice::OwnServer).unwrap(),
        "OwnServer"
    );
}

/// Ticking a computer and the online service in order: stored as ticked, labelled as on the
/// desktop, the computer listed though the relay was not asked.
#[test]
fn summaries_page_ticks_computers_and_the_online_service_in_order() {
    let (_dir, svc) = store("order");
    let keys = Keys::default();
    let picked = pick(&svc, None, &keys, ServiceChoice::OwnServer).unwrap();
    assert_eq!(picked.online.service, Some(ServiceChoice::OwnServer));
    assert_eq!(
        picked.online.reason.as_deref(),
        Some(COPY.page.not_set_up.as_str())
    );
    assert_eq!(picked.online.step, None);
    let view = set_order(
        &svc,
        None,
        &keys,
        &[desk(), StepChoice::Endpoint],
        endpoint("https://models.example.test/v1"),
    )
    .unwrap();
    let steps: Vec<_> = view.steps.iter().map(|s| s.step.clone()).collect();
    assert_eq!(steps, [desk(), StepChoice::Endpoint]);
    assert_eq!(view.steps[1].label, "Model server (models.example.test)");
    assert_eq!(view.online.step, Some(StepChoice::Endpoint));
    assert_eq!(view.online.reason, None);
    assert_eq!(view.endpoint.url, "https://models.example.test/v1");
    assert_eq!(view.endpoint.provider, ProviderChoice::OpenAiCompatible);
    assert_eq!(view.offered.len(), 1);
    assert_eq!(view.offered[0].step, desk());
    // Unticking everything: nothing chosen.
    let none = set_order(&svc, None, &keys, &[], None).unwrap();
    assert!(none.steps.is_empty());
}

/// Steps the phone cannot run are refused in fixed copy, nothing stored.
#[test]
fn summaries_page_refuses_steps_the_phone_cannot_run() {
    let (_dir, svc) = store("refused");
    let keys = Keys::default();
    for step in [StepChoice::ClaudeCode, StepChoice::Codex] {
        let e = set_order(&svc, None, &keys, &[step], None).unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str()),
            (INVALID_KIND, AGENT_CLI)
        );
    }
    let e = set_order(&svc, None, &keys, &[StepChoice::Local], None).unwrap_err();
    assert_eq!(e.message, crate::CHANGE_FAILED_COPY);
    let e = set_order(
        &svc,
        None,
        &keys,
        &[StepChoice::Computer {
            device: "not an id".into(),
        }],
        None,
    )
    .unwrap_err();
    assert_eq!(e.kind, crate::INVALID_ID_KIND);
    // Too many steps: the desktop's refusal.
    let many: Vec<StepChoice> = (0..4)
        .map(|i| StepChoice::Computer {
            device: format!("0190f1a2-0000-7000-8000-00000000d35{i}"),
        })
        .collect();
    let e = set_order(&svc, None, &keys, &many, None).unwrap_err();
    assert_eq!(e.message, COPY.refusals["too_many_steps"]);
    assert!(
        page(&svc, None, &keys).unwrap().steps.is_empty(),
        "nothing stored"
    );
}

/// A stored pick of Claude Code or Codex: the page says it runs only on a computer, and the row
/// shows no service.
#[test]
fn summaries_page_says_an_agent_cli_pick_runs_only_on_a_computer() {
    let (_dir, svc) = store("agent");
    let keys = Keys::default();
    set_online_service(&mut svc.store(), Service::ClaudeCode).unwrap();
    let view = page(&svc, None, &keys).unwrap();
    assert_eq!(view.agent_cli_note.as_deref(), Some(AGENT_CLI));
    assert_eq!(view.online.service, None);
    // Picking a service the phone runs clears it.
    let view = pick(&svc, None, &keys, ServiceChoice::AnthropicApi).unwrap();
    assert_eq!(view.agent_cli_note, None);
    assert_eq!(
        view.online.label.as_deref(),
        Some(COPY.steps.endpoint_anthropic.as_str())
    );
}

/// The key is saved, said to be saved and removed; it never appears in a view or an error.
#[test]
fn summaries_page_key_is_saved_and_removed_and_never_shown() {
    let (_dir, svc) = store("key");
    let keys = Keys::default();
    pick(&svc, None, &keys, ServiceChoice::AnthropicApi).unwrap();
    set_order(
        &svc,
        None,
        &keys,
        &[StepChoice::Endpoint],
        endpoint("https://api.anthropic.com"),
    )
    .unwrap();
    let saved = save_key(&svc, None, &keys, KEY.to_owned()).unwrap();
    assert!(saved.key_saved);
    let json = serde_json::to_string(&saved).unwrap();
    assert!(!json.contains("SECRET47"), "{json}");
    // A paste that is not a key: refused in the runtime's words, never quoting it.
    let e = save_key(&svc, None, &keys, format!("{KEY} and more")).unwrap_err();
    assert_eq!(e.kind, INVALID_KIND);
    let text = serde_json::to_string(&e).unwrap();
    assert!(
        !text.contains("SECRET47") && !text.contains("and more"),
        "{text}"
    );
    let removed = remove_key(&svc, None, &keys).unwrap();
    assert!(!removed.key_saved);
}

/// Android Keystore failing: the page still shows, with the phone's words; a save says the same
/// and never carries the store's own text.
#[test]
fn summaries_page_keystore_failing_is_said_in_fixed_words() {
    let (_dir, svc) = store("keystore");
    let keys = Keys::default();
    *keys.failing.lock().unwrap() = true;
    let view = page(&svc, None, &keys).unwrap();
    assert_eq!(view.key_problem.as_deref(), Some(UNREADABLE));
    assert!(!view.key_saved);
    let e = save_key(&svc, None, &keys, KEY.to_owned()).unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str()),
        (API_KEY_KIND, UNREADABLE)
    );
    let e = remove_key(&svc, None, &keys).unwrap_err();
    assert_eq!(e.message, UNREADABLE);
    assert!(!serde_json::to_string(&e).unwrap().contains("SECRET47"));
}

/// The run note on the phone names a refused Claude Code or Codex step "not on this phone"; the
/// desktop keeps "not installed".
#[test]
fn summaries_run_note_says_not_on_this_phone_only_on_the_phone() {
    let views = [
        RunStepView {
            step: OrderStep::Writer(WriterStep::ClaudeCode),
            result: StepResult::Moved(OutcomeWord::NotInstalled),
        },
        RunStepView {
            step: OrderStep::Writer(WriterStep::Codex),
            result: StepResult::Moved(OutcomeWord::NotInstalled),
        },
    ];
    let cx = StepContext::of(&Default::default(), Default::default());
    assert_eq!(
        steps_text(&views, &cx.clone().on(Here::Phone)).unwrap(),
        "No summary. Claude Code: not on this phone; Codex: not on this phone."
    );
    assert_eq!(
        steps_text(&views, &cx).unwrap(),
        "No summary. Claude Code: not installed; Codex: not installed."
    );
}

/// T10.9c ruling: on the phone a one-step run whose computer left it (no reply) shows the
/// existing "No summary. {steps}." note; the desktop keeps its banner and no note (the control).
/// The same string is pinned in the UI suite (`PhoneSummaries.test.tsx`).
#[test]
fn summaries_run_note_of_one_computer_step_on_the_phone_says_no_summary() {
    let desk = earshot_core::identity::DeviceId::from_bytes([4; 16]);
    let views = [RunStepView {
        step: OrderStep::Computer(desk),
        result: StepResult::Moved(OutcomeWord::NoReply),
    }];
    let names = [(
        desk,
        earshot_views::summary_order::Named {
            name: Some("Invented desk".into()),
            writer: None,
            place: None,
        },
    )]
    .into();
    let cx = StepContext::of(&Default::default(), names);
    assert_eq!(
        steps_text(&views, &cx.clone().on(Here::Phone)).as_deref(),
        Some("No summary. Invented desk: no reply.")
    );
    assert_eq!(steps_text(&views, &cx), None, "the desktop: no note");
    // A step not tried (the phone was offline) is no account of a run that moved on.
    let untried = [RunStepView {
        step: OrderStep::Computer(desk),
        result: StepResult::NotTried,
    }];
    assert_eq!(steps_text(&untried, &cx.on(Here::Phone)), None);
}

/// A change already stored answers success even when reading the section again fails (AGENTS
/// T11.6c): `None`, never a refusal; the change is in the store.
#[test]
fn summaries_page_a_stored_change_never_answers_as_a_refusal() {
    let (_dir, svc) = store("stored");
    let keys = Keys::default();
    let failing = |_: &Services| -> Result<PhoneSummariesView, PhoneError> {
        Err(PhoneError::new("internal", crate::READ_FAILED_COPY, false))
    };
    assert_eq!(
        super::pick(&svc, ServiceChoice::AnthropicApi, &failing).unwrap(),
        None
    );
    assert_eq!(
        super::set_order(
            &svc,
            &[desk(), StepChoice::Endpoint],
            endpoint("https://api.anthropic.com"),
            &failing
        )
        .unwrap(),
        None
    );
    assert_eq!(
        super::save_key(&svc, &keys, KEY.to_owned(), &failing).unwrap(),
        None
    );
    let stored = page(&svc, None, &keys).unwrap();
    assert_eq!(stored.online.service, Some(ServiceChoice::AnthropicApi));
    assert_eq!(stored.steps.len(), 2);
    assert!(stored.key_saved);
    assert_eq!(super::remove_key(&svc, &keys, &failing).unwrap(), None);
    assert!(!page(&svc, None, &keys).unwrap().key_saved);
    // Control: a refusal is still a refusal, read or not.
    assert!(super::set_order(&svc, &[StepChoice::Codex], None, &failing).is_err());
}

/// The section's shape is the shared table's, which the UI's tests read too.
#[test]
fn summaries_page_view_keys_are_the_shared_tables() {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/ui/phone_summaries_view_cases.json"
    ))
    .unwrap();
    let names = |key: &str| -> Vec<String> {
        let mut v: Vec<String> = table[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap().to_owned())
            .collect();
        v.sort();
        v
    };
    let (_dir, svc) = store("shape");
    let view = serde_json::to_value(page(&svc, None, &Keys::default()).unwrap()).unwrap();
    assert_eq!(keys_of(&view), names("keys"));
    assert_eq!(keys_of(&view["endpoint"]), names("endpoint_keys"));
}

/// The disclosure names the real host, also under the Anthropic API with an address of the
/// user's own (review advisory 1); a local-network address needs none.
#[test]
fn summaries_page_names_the_real_host_for_the_disclosure() {
    let (_dir, svc) = store("host");
    let keys = Keys::default();
    pick(&svc, None, &keys, ServiceChoice::AnthropicApi).unwrap();
    let view = set_order(
        &svc,
        None,
        &keys,
        &[StepChoice::Endpoint],
        endpoint("https://claude-gateway.example.test"),
    )
    .unwrap();
    assert_eq!(
        view.endpoint_host.as_deref(),
        Some("claude-gateway.example.test")
    );
    assert!(!view.endpoint_local);
    pick(&svc, None, &keys, ServiceChoice::OwnServer).unwrap();
    let local = set_order(
        &svc,
        None,
        &keys,
        &[StepChoice::Endpoint],
        endpoint("http://192.168.1.10:8080/v1"),
    )
    .unwrap();
    assert_eq!(local.endpoint_host.as_deref(), Some("192.168.1.10"));
    assert!(local.endpoint_local);
}

/// Your own server over plain http to the phone itself is refused (every form of loopback),
/// nothing stored; local-network and https addresses are accepted; the Anthropic API to the
/// phone itself over plain http stays allowed (the owner, 2026-11-30).
#[test]
fn summaries_page_refuses_plain_http_to_the_phone_itself() {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/ui/phone_summaries_view_cases.json"
    ))
    .unwrap();
    let list = |key: &str| -> Vec<String> {
        table["own_server_plain_http"][key]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    };
    let refused = list("refused");
    for form in ["localhost", "127.", "[::1]"] {
        assert!(
            refused.iter().any(|u| u.contains(form)),
            "{form} is covered"
        );
    }
    let (_dir, svc) = store("loopback");
    let keys = Keys::default();
    pick(&svc, None, &keys, ServiceChoice::OwnServer).unwrap();
    for url in &refused {
        let e = set_order(&svc, None, &keys, &[StepChoice::Endpoint], endpoint(url)).unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str()),
            (INVALID_KIND, LOOPBACK),
            "{url}"
        );
        assert!(
            page(&svc, None, &keys).unwrap().endpoint.url.is_empty(),
            "{url}: nothing stored"
        );
    }
    for url in list("accepted") {
        let view = set_order(&svc, None, &keys, &[StepChoice::Endpoint], endpoint(&url))
            .unwrap_or_else(|e| panic!("{url}: {e:?}"));
        assert_eq!(view.endpoint.url, url);
    }
    // The Anthropic API to the phone itself over plain http: allowed.
    pick(&svc, None, &keys, ServiceChoice::AnthropicApi).unwrap();
    let anthropic = set_order(
        &svc,
        None,
        &keys,
        &[StepChoice::Endpoint],
        endpoint("http://127.0.0.1:8080"),
    )
    .unwrap();
    assert_eq!(anthropic.endpoint.url, "http://127.0.0.1:8080");
}
