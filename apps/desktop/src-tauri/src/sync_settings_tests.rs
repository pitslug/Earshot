//! T11.3a: the Sync page's functions against the real relay, in process. Every name holds
//! `sync` (`cargo test -p earshot-desktop sync`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use earshot_runtime::sync::{MemoryVault, SyncProblem, SyncTiming, SyncVault, check_address};
use earshot_sync_server::{Config, LocalRelay, Relay};

use super::*;
use crate::testutil::{TempDir, services};

const SECRET: &str = "an-invented-setup-secret-for-tests";

fn table() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../../fixtures/ui/sync_copy_cases.json")).unwrap()
}

struct Env {
    relay: LocalRelay,
    _relay_dir: TempDir,
}

fn relay() -> Env {
    let dir = TempDir::new("sync-page-relay");
    let config = Config {
        setup_secret: SECRET.into(),
        data: dir.0.join("relay"),
        listen: "127.0.0.1:0".parse().unwrap(),
    };
    Env {
        relay: LocalRelay::start(Relay::open(&config).unwrap()).unwrap(),
        _relay_dir: dir,
    }
}

struct Computer {
    svc: Services,
    host: SyncHost,
    vault: Arc<MemoryVault>,
    _dir: TempDir,
}

fn computer(tag: &str) -> Computer {
    let dir = TempDir::new(tag);
    let svc = services(&dir);
    let vault = Arc::new(MemoryVault::default());
    let timing = SyncTiming {
        tick: Duration::from_millis(100),
        poll: Duration::from_millis(10),
        presence: Duration::from_millis(50),
    };
    let host = SyncHost::with_timing(Arc::clone(&vault) as Arc<dyn SyncVault>, timing);
    Computer {
        svc,
        host,
        vault,
        _dir: dir,
    }
}

/// Every string a secret could appear in, from what the page receives.
fn assert_holds_no_secret(json: &str, secrets: &[&str]) {
    for s in secrets {
        assert!(!json.contains(s), "a response carried a secret: {json}");
    }
}

/// The page's own refusal of an empty setup secret is the table's `secret_missing` (the problem
/// and command copy is pinned in earshot-views since T10.8b,
/// `sync_copy_matches_the_shared_table_for_every_problem`).
#[test]
fn sync_an_empty_setup_secret_is_refused_with_the_tables_copy() {
    let table = table();
    let empty = set_up(
        &computer("sync-copy").svc,
        &computer("sync-copy-2").host,
        "https://sync.example.com",
        "  ",
    )
    .unwrap_err();
    assert_eq!(
        Some(empty.message.as_str()),
        table["secret_missing"].as_str()
    );
}

#[test]
fn sync_address_refusals_match_the_shared_table() {
    for case in table()["address_cases"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let got = check_address(input).err().map(|r| r.copy());
        assert_eq!(got, case["copy"].as_str(), "{input:?}");
    }
}

#[test]
fn sync_set_up_join_and_remove_through_the_page_carry_no_secret() {
    let env = relay();
    let a = computer("sync-page-a");
    let b = computer("sync-page-b");
    let url = env.relay.url();

    let before = view(&a.svc, &a.host).unwrap();
    assert!(!before.set_up && !before.on && !before.running);
    assert_eq!(before.address, None);

    let first = set_up(&a.svc, &a.host, &url, SECRET).unwrap();
    assert!(first.set_up && first.on && first.running, "{first:?}");
    assert_eq!(first.address.as_deref(), Some(url.as_str()));

    let code = offer_code(&a.svc, &a.host).unwrap();
    assert!(code.expires_in_s > 0);
    let joined = join(&b.svc, &b.host, &url, &code.code).unwrap();
    assert!(joined.set_up && joined.running);

    // The code is used: joining with it again is refused, with fixed copy.
    let c = computer("sync-page-c");
    let again = join(&c.svc, &c.host, &url, &code.code).unwrap_err();
    assert_eq!(again.message, problem_copy(SyncProblem::NoSlot));

    // Both threads reach the server; the device list names this computer first.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let v = view(&b.svc, &b.host).unwrap();
        if v.last_success_unix_ms.is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the joined computer never synced"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let list = devices(&b.svc, &b.host).unwrap();
    assert_eq!(list.len(), 2);
    assert!(list[0].this_device);
    // The other computer is listed by the name in its presence, online.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let list = devices(&b.svc, &b.host).unwrap();
        let other = list.iter().find(|d| !d.this_device).unwrap();
        if other.online {
            assert_eq!(
                other.name.as_deref(),
                Some(earshot_runtime::sync::computer_name().as_str())
            );
            assert!(!other.recording);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the other computer never showed online"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // No response holds the key, the token, the setup secret, or the code once used.
    let key_hex: String = a
        .vault
        .load()
        .unwrap()
        .unwrap()
        .key
        .as_bytes()
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect();
    let token = a.vault.load().unwrap().unwrap().token.as_str().to_owned();
    let responses = [
        serde_json::to_string(&first).unwrap(),
        serde_json::to_string(&joined).unwrap(),
        serde_json::to_string(&list).unwrap(),
        serde_json::to_string(&view(&a.svc, &a.host).unwrap()).unwrap(),
        serde_json::to_string(&again).unwrap(),
    ];
    for json in &responses {
        assert_holds_no_secret(json, &[SECRET, &token, &key_hex, &code.code]);
    }

    // Off stops the thread and keeps everything; on starts it again.
    let off = set_on(&b.svc, &b.host, false).unwrap();
    assert!(off.set_up && !off.on && !off.running);
    let on = set_on(&b.svc, &b.host, true).unwrap();
    assert!(on.on && on.running);
    let vp = set_voiceprints(&b.svc, &b.host, true).unwrap();
    assert!(vp.voiceprints);
    // Dictionary sync is on by default once sync is on (T11.3e), and turns off and on.
    assert!(vp.dictionary);
    let dict = set_dictionary(&b.svc, &b.host, false).unwrap();
    assert!(!dict.dictionary && dict.voiceprints);
    assert!(set_dictionary(&b.svc, &b.host, true).unwrap().dictionary);

    // Removing it stops the thread and forgets the key, token and address.
    let gone = remove(&b.svc, &b.host).unwrap();
    assert!(
        !gone.set_up && !gone.running && gone.address.is_none(),
        "{gone:?}"
    );
    assert!(
        !gone.voiceprints,
        "joining again asks for voiceprint sync afresh"
    );
    assert!(!b.vault.has().unwrap());
}

/// T10.8l: the page's join goes through the checked join. A computer that is set up is refused
/// with the table's `already_set_up` before anything is sent (the code it was given still works
/// on another computer), keeps its own vault and starts no thread; a computer that is not set
/// up joins and starts syncing.
#[test]
fn sync_a_join_on_a_computer_that_is_set_up_is_refused_and_sends_nothing() {
    let table = table();
    assert_eq!(Some(ALREADY_SET_UP_COPY), table["already_set_up"].as_str());
    let env = relay();
    let a = computer("sync-rejoin-a");
    let b = computer("sync-rejoin-b");
    let c = computer("sync-rejoin-c");
    let url = env.relay.url();
    set_up(&a.svc, &a.host, &url, SECRET).unwrap();
    let joined = join(
        &b.svc,
        &b.host,
        &url,
        &offer_code(&a.svc, &a.host).unwrap().code,
    )
    .unwrap();
    assert!(joined.set_up && joined.running, "{joined:?}");
    // With its thread stopped, so a thread the refusal started would show.
    b.host.stop_thread_and_wait();
    assert!(!b.host.running());
    let token = b.vault.load().unwrap().unwrap().token.as_str().to_owned();

    let fresh = offer_code(&a.svc, &a.host).unwrap().code;
    let again = join(&b.svc, &b.host, &url, &fresh).unwrap_err();
    assert_eq!(
        (again.kind.as_str(), again.message.as_str()),
        (ALREADY_SET_UP_KIND, ALREADY_SET_UP_COPY)
    );
    assert!(!b.host.running(), "a refused join starts no thread");
    assert_eq!(
        b.vault.load().unwrap().unwrap().token.as_str(),
        token,
        "the vault is the one it joined with"
    );
    let json = serde_json::to_string(&again).unwrap();
    assert_holds_no_secret(&json, &[&fresh, &url, &token]);

    // Nothing was sent: the relay still holds the code for another computer.
    let other = join(&c.svc, &c.host, &url, &fresh).unwrap();
    assert!(other.set_up && other.running, "{other:?}");
    assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 3);

    // What the copy says to do works: remove it from sync, then join again with a new code.
    let gone = remove(&b.svc, &b.host).unwrap();
    assert!(!gone.set_up, "{gone:?}");
    let back = join(
        &b.svc,
        &b.host,
        &url,
        &offer_code(&a.svc, &a.host).unwrap().code,
    )
    .unwrap();
    assert!(back.set_up && back.running, "{back:?}");
    assert!(b.host.running());
    assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 3);
    a.host.stop_thread_and_wait();
    b.host.stop_thread_and_wait();
    c.host.stop_thread_and_wait();
}

/// T10.8l review: a set up on a computer that is set up is refused with the same copy before
/// anything is sent, keeps its vault and starts no thread; the vault it has still works.
#[test]
fn sync_a_set_up_on_a_computer_that_is_set_up_is_refused_and_sends_nothing() {
    let env = relay();
    let a = computer("sync-reset-a");
    let url = env.relay.url();
    set_up(&a.svc, &a.host, &url, SECRET).unwrap();
    a.host.stop_thread_and_wait();
    let before = a.vault.load().unwrap().unwrap();
    let token = before.token.as_str().to_owned();
    let key = before.key.as_bytes().to_vec();

    let again = set_up(&a.svc, &a.host, &url, SECRET).unwrap_err();
    assert_eq!(
        (again.kind.as_str(), again.message.as_str()),
        (ALREADY_SET_UP_KIND, ALREADY_SET_UP_COPY)
    );
    assert!(!a.host.running(), "a refused set up starts no thread");
    let after = a.vault.load().unwrap().unwrap();
    assert_eq!(after.token.as_str(), token, "the token is the one it had");
    assert_eq!(
        after.key.as_bytes().to_vec(),
        key,
        "the key is the one it had"
    );
    assert_holds_no_secret(&serde_json::to_string(&again).unwrap(), &[SECRET, &token]);
    // The relay still answers to that token: nothing replaced it.
    let list = devices(&a.svc, &a.host).unwrap();
    assert_eq!(list.len(), 1);
    assert!(list[0].this_device);
}

/// T10.8l review: a set up racing a join on one computer keeps one vault. The join goes to a
/// relay another computer set up, the set up to a second relay; whichever runs first wins and
/// the other is refused as set up. A join that lost sent nothing (its code still works); a set
/// up that lost left the second relay free for a first device.
#[test]
fn sync_a_set_up_racing_a_join_pairs_once() {
    let joined_relay = relay();
    let fresh_relay = relay();
    let a = computer("sync-race-a");
    let c = Arc::new(computer("sync-race-c"));
    let join_url = joined_relay.relay.url();
    let set_up_url = fresh_relay.relay.url();
    set_up(&a.svc, &a.host, &join_url, SECRET).unwrap();
    let code = offer_code(&a.svc, &a.host).unwrap().code;

    let start = Arc::new(std::sync::Barrier::new(2));
    let joining = {
        let (c, url, code, start) = (
            Arc::clone(&c),
            join_url.clone(),
            code.clone(),
            Arc::clone(&start),
        );
        std::thread::spawn(move || {
            start.wait();
            join(&c.svc, &c.host, &url, &code).map(|v| v.set_up)
        })
    };
    let setting_up = {
        let (c, url, start) = (Arc::clone(&c), set_up_url.clone(), Arc::clone(&start));
        std::thread::spawn(move || {
            start.wait();
            set_up(&c.svc, &c.host, &url, SECRET).map(|v| v.set_up)
        })
    };
    let joined = joining.join().unwrap();
    let set = setting_up.join().unwrap();
    let refused = |r: &Result<bool, IpcError>| {
        r.as_ref()
            .err()
            .is_some_and(|e| e.kind == ALREADY_SET_UP_KIND && e.message == ALREADY_SET_UP_COPY)
    };
    let shown = view(&c.svc, &c.host).unwrap();
    if matches!(joined, Ok(true)) {
        assert!(refused(&set), "{set:?}");
        assert_eq!(shown.address.as_deref(), Some(join_url.as_str()));
        assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 2);
        // The second relay never heard of it: another computer is its first device.
        let d = computer("sync-race-d");
        assert!(set_up(&d.svc, &d.host, &set_up_url, SECRET).unwrap().set_up);
        assert_eq!(devices(&d.svc, &d.host).unwrap().len(), 1);
        d.host.stop_thread_and_wait();
    } else {
        assert!(
            matches!(set, Ok(true)),
            "one went through: {joined:?} {set:?}"
        );
        assert!(refused(&joined), "{joined:?}");
        assert_eq!(shown.address.as_deref(), Some(set_up_url.as_str()));
        assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 1);
        // The join sent nothing: its code still works for another computer.
        let d = computer("sync-race-d");
        assert!(join(&d.svc, &d.host, &join_url, &code).unwrap().set_up);
        d.host.stop_thread_and_wait();
    }
    a.host.stop_thread_and_wait();
    c.host.stop_thread_and_wait();
}

#[test]
fn sync_removing_another_computer_from_its_row() {
    let env = relay();
    let a = computer("sync-other-a");
    let b = computer("sync-other-b");
    let url = env.relay.url();
    set_up(&a.svc, &a.host, &url, SECRET).unwrap();
    let code = offer_code(&a.svc, &a.host).unwrap();
    join(&b.svc, &b.host, &url, &code.code).unwrap();
    let list = devices(&a.svc, &a.host).unwrap();
    assert_eq!(list.len(), 2);
    let me = list.iter().find(|d| d.this_device).unwrap().id.clone();
    let other = list.iter().find(|d| !d.this_device).unwrap().id.clone();
    assert_eq!(other.len(), 36, "{other}");
    assert!(other.starts_with(&list[1].short_id));

    // This computer, or an id that is not one, is refused with fixed copy and nothing sent.
    for id in [me.as_str(), "", "not-an-id", &other[..30], "zz"] {
        let e = remove_other(&a.svc, &a.host, id).unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str()),
            ("invalid_setting", NOT_ANOTHER_DEVICE),
            "{id:?}"
        );
    }
    assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 2);

    // The other computer: gone from the list returned, and its thread stops on the answer it
    // gets next, saying this computer was removed.
    let left = remove_other(&a.svc, &a.host, &other.to_uppercase())
        .unwrap()
        .devices
        .unwrap();
    assert_eq!(left.len(), 1);
    assert!(left[0].this_device);
    b.host.nudge();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let v = view(&b.svc, &b.host).unwrap();
        if v.stopped {
            assert_eq!(
                v.problem.as_deref(),
                Some(problem_copy(SyncProblem::UnknownDevice))
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the removed computer never stopped: {v:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // It can no longer remove the first one: it hears that it was removed.
    let e = remove_other(&b.svc, &b.host, &me).unwrap_err();
    assert_eq!(e.message, command_copy(SyncProblem::UnknownDevice));
    assert!(view(&a.svc, &a.host).unwrap().set_up);
    a.host.stop_thread_and_wait();
    b.host.stop_thread_and_wait();
}

#[test]
fn sync_removing_another_computer_is_a_success_when_the_list_then_fails() {
    let env = relay();
    let a = computer("sync-other-list-a");
    let b = computer("sync-other-list-b");
    let url = env.relay.url();
    set_up(&a.svc, &a.host, &url, SECRET).unwrap();
    let code = offer_code(&a.svc, &a.host).unwrap();
    join(&b.svc, &b.host, &url, &code.code).unwrap();
    let other = devices(&a.svc, &a.host)
        .unwrap()
        .into_iter()
        .find(|d| !d.this_device)
        .unwrap()
        .id;
    // The revoke happened; the list read after it fails: still a success, with no list.
    let done = remove_other_then(&a.svc, &a.host, &other, || {
        Err(sync_error(SyncProblem::Unreachable))
    })
    .unwrap();
    assert_eq!(done, SyncRemovedView { devices: None });
    let left = devices(&a.svc, &a.host).unwrap();
    assert_eq!(left.len(), 1, "the removal happened");
    // A refused revoke is still an error, and the list is never read.
    let e = remove_other_then(&b.svc, &b.host, &a_id(&a), || -> Result<_, IpcError> {
        panic!("no list after a refused removal")
    })
    .unwrap_err();
    assert_eq!(e.message, command_copy(SyncProblem::UnknownDevice));
    a.host.stop_thread_and_wait();
    b.host.stop_thread_and_wait();
}

fn a_id(c: &Computer) -> String {
    c.svc.store().device().to_string()
}

#[test]
fn sync_page_refusals_are_fixed_copy_and_store_nothing() {
    let env = relay();
    let a = computer("sync-page-refuse");
    let bad = set_up(
        &a.svc,
        &a.host,
        &env.relay.url(),
        "not-the-secret-at-all-here",
    )
    .unwrap_err();
    assert_eq!(bad.kind, SYNC_ERROR_KIND);
    assert_eq!(bad.message, problem_copy(SyncProblem::BadSecret));
    // A server that is down: the refusal says what to do, not that Earshot will retry.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let down = set_up(&a.svc, &a.host, &format!("http://127.0.0.1:{port}"), SECRET).unwrap_err();
    assert_eq!(down.message, command_copy(SyncProblem::Unreachable));
    let addr = set_up(&a.svc, &a.host, "http://sync.example.com", SECRET).unwrap_err();
    assert_eq!(addr.kind, "invalid_setting");
    let code = join(&a.svc, &a.host, &env.relay.url(), "nope").unwrap_err();
    assert_eq!(code.message, problem_copy(SyncProblem::BadCode));
    let v = view(&a.svc, &a.host).unwrap();
    assert!(!v.set_up && !v.running && v.address.is_none());
    assert!(!a.vault.has().unwrap());
}

#[test]
fn sync_event_carries_meeting_ids_only() {
    let id = earshot_core::identity::EntityId::from_bytes([7; 16]);
    let e = sync_event(&SyncChanges {
        meetings: vec![id],
        people: false,
    });
    let json = serde_json::to_value(&e).unwrap();
    assert_eq!(
        json,
        serde_json::json!({ "meetings": [id.to_string()], "people": false })
    );
    // A change outside any meeting (people, folders) still says something, naming none.
    let people = serde_json::to_value(sync_event(&SyncChanges {
        meetings: vec![],
        people: true,
    }))
    .unwrap();
    assert_eq!(
        people,
        serde_json::json!({ "meetings": [], "people": true })
    );
}

/// A meeting with a title, made on `svc`'s device.
fn titled_meeting(svc: &Services, title: &str) -> earshot_core::identity::EntityId {
    use earshot_core::model::{Meeting, MeetingRepo, Stamp};
    use earshot_core::prompt::Template;
    use rand_chacha::ChaCha8Rng;
    use rand_core::SeedableRng;
    let clock = Arc::clone(&svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(81);
    let mut db = svc.store();
    let (store, hlc) = db.parts();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    let mut m = Meeting::new(title, 1_800_000_000_000, 600, Template::General, &mut stamp);
    m.duration_ms = Some(60_000);
    let id = m.id;
    store.put_meeting(m).unwrap();
    id
}

#[test]
fn sync_host_tells_the_window_which_meetings_a_tick_changed() {
    let env = relay();
    let a = computer("sync-changes-a");
    let b = computer("sync-changes-b");
    let heard: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&heard);
    b.host.set_change_listener(Arc::new(move |c: &SyncChanges| {
        sink.lock()
            .unwrap()
            .push(serde_json::to_string(&sync_event(c)).unwrap());
    }));
    let url = env.relay.url();
    set_up(&a.svc, &a.host, &url, SECRET).unwrap();
    let code = offer_code(&a.svc, &a.host).unwrap();
    join(&b.svc, &b.host, &url, &code.code).unwrap();

    let title = "An invented planning meeting";
    let m = titled_meeting(&a.svc, title);
    a.host.nudge();
    let want = serde_json::json!({ "meetings": [m.to_string()], "people": false }).to_string();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if heard.lock().unwrap().contains(&want) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "never told: {:?}",
            heard.lock().unwrap()
        );
        b.host.nudge();
        std::thread::sleep(Duration::from_millis(20));
    }
    // Every event is ids only: no title, ever.
    for e in heard.lock().unwrap().iter() {
        assert!(!e.contains(title), "{e}");
        let v: serde_json::Value = serde_json::from_str(e).unwrap();
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["meetings", "people"], "{e}");
    }
    a.host.stop_thread_and_wait();
    b.host.stop_thread_and_wait();
}

/// Whether `b` lists the other computer as online, within `limit`.
fn sync_other_online_within(b: &Computer, want: bool, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        let online = devices(&b.svc, &b.host)
            .unwrap()
            .iter()
            .find(|d| !d.this_device)
            .is_some_and(|d| d.online);
        if online == want {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// T14.50: the Summaries page's list of computers asks only when sync is on and set up, through
/// the host's [`earshot_runtime::sync::SyncHost::list_devices`] (whose one-client rule is pinned
/// in the runtime, `sync_devices_are_asked_through_the_threads_client_or_one_kept_for_the_pages`;
/// this part stayed with the desktop's page in T10.8b).
#[test]
fn sync_the_summaries_page_asks_for_the_computers_only_while_sync_is_on() {
    let env = relay();
    let a = computer("sync-helpers-page");
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    set_on(&a.svc, &a.host, false).unwrap();
    let helpers = crate::offload::helpers_view(&a.svc, &a.host).unwrap();
    assert!(!helpers.sync_ready, "sync is off: nothing is asked");
    set_on(&a.svc, &a.host, true).unwrap();
    assert!(a.host.running());
    assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 1);
    assert!(
        crate::offload::helpers_view(&a.svc, &a.host)
            .unwrap()
            .sync_ready
    );
    a.host.stop_thread_and_wait();
}

/// T10.8b: the app's host gives every thread it starts this app's cache of computer names
/// ([`crate::offload::hear_presence`]), as the host did before its lifecycle moved to the
/// runtime: pinned by the source, because the thread hears presence only while it waits for a
/// claimed request.
#[test]
fn sync_the_apps_host_hears_presence_through_the_name_cache() {
    let code = crate::shipped_scan::shipped(include_str!("sync_settings.rs"));
    let bodies = crate::shipped_scan::bodies(&code, "pub fn with_timing(", "\n    }\n");
    assert_eq!(bodies.len(), 1, "SyncHost::with_timing once");
    assert_eq!(presence_listeners(&bodies), 1, "{}", bodies[0]);
}

/// The line that gives a thread the app's cache of computer names.
const PRESENCE_LISTENER: &str =
    "host.set_presence_listener(Arc::new(crate::offload::hear_presence));";

/// How many times `bodies` set the app's presence listener.
fn presence_listeners(bodies: &[&str]) -> usize {
    bodies
        .iter()
        .map(|b| b.matches(PRESENCE_LISTENER).count())
        .sum()
}

/// The two thread scans, through their own matchers on what they read, see the listener and the
/// start-up call placed in a shipped function after each kind of test-only item, once (T10.8k).
#[test]
fn sync_thread_scans_find_shipped_code_after_test_items() {
    let line = format!("{PRESENCE_LISTENER} {START_UP_CALL};");
    for planted in crate::source_scan::after_test_items(&line) {
        let code = crate::shipped_scan::shipped(&planted);
        let bodies: Vec<&str> = ["fn t(", "fn shipped("]
            .iter()
            .flat_map(|s| crate::shipped_scan::bodies(&code, s, "\n}\n"))
            .collect();
        assert_eq!(
            (presence_listeners(&bodies), start_up_calls(&bodies)),
            (1, 1),
            "{planted}"
        );
    }
}

#[cfg(windows)]
#[test]
fn sync_sleep_says_gone_at_once_and_resume_says_online_again() {
    use crate::power_win::{PowerChange, handle};
    let env = relay();
    let a = computer("sync-sleep-a");
    let b = computer("sync-sleep-b");
    let url = env.relay.url();
    set_up(&a.svc, &a.host, &url, SECRET).unwrap();
    let code = offer_code(&a.svc, &a.host).unwrap();
    join(&b.svc, &b.host, &url, &code.code).unwrap();
    assert!(
        sync_other_online_within(&b, true, Duration::from_secs(60)),
        "the first computer never showed online"
    );
    // Suspend: the handler returns once gone is sent (or its wait ends), and the other
    // computer reads it offline at once, not after the 150 s online window (2 s allows for a
    // beat that crossed the suspend and the gone sent after it).
    handle(&a.host, PowerChange::Suspend);
    assert!(
        sync_other_online_within(&b, false, Duration::from_secs(2)),
        "a sleeping computer still reads online"
    );
    // It stays offline across several beat intervals: no beats while asleep.
    std::thread::sleep(Duration::from_millis(300));
    assert!(sync_other_online_within(&b, false, Duration::ZERO));
    handle(&a.host, PowerChange::Resume);
    assert!(
        sync_other_online_within(&b, true, Duration::from_secs(60)),
        "a resumed computer never said it was back"
    );
    a.host.stop_thread_and_wait();
    b.host.stop_thread_and_wait();
}

/// T14.49e: the app's `earshot-sync-start` thread runs exactly [`SyncHost::start_up`] (the
/// ignore copy, the removal repair, then the sync thread), unconditionally; nothing else in
/// `main.rs` starts sync or runs the repair.
#[test]
fn sync_host_start_up_is_what_the_sync_start_thread_runs() {
    // Shipped code only (T10.8k): a test's call is not the app's thread.
    let main = crate::shipped_scan::shipped(include_str!("main.rs"));
    let threads = crate::shipped_scan::bodies(&main, "\"earshot-sync-start\"", "});");
    assert_eq!(threads.len(), 1, "the sync start thread once");
    let body = threads[0];
    assert_eq!(start_up_calls(&threads), 1, "the thread runs start_up");
    assert!(!body.contains("if "), "unconditionally");
    for other in [
        "start_if_on(",
        "copy_ignores_without_vault(",
        "removal_repair(",
    ] {
        assert!(!main.contains(other), "main.rs calls {other} itself");
    }
    // The order inside `start_up`: a thread test cannot see it, because the new thread's first
    // tick comes after the repair either way, so its source is pinned.
    let host = crate::shipped_scan::shipped(include_str!(
        "../../../../crates/earshot-runtime/src/sync/host.rs"
    ));
    let start_ups = crate::shipped_scan::bodies(&host, "pub fn start_up(", "\n    }\n");
    assert_eq!(start_ups.len(), 1, "SyncHost::start_up once");
    let body = start_ups[0];
    let pos = |call: &str| {
        body.find(call)
            .unwrap_or_else(|| panic!("start_up calls {call}"))
    };
    assert!(
        pos("self.copy_ignores_without_vault(services)") < pos("self.repair_removals(services)")
            && pos("self.repair_removals(services)") < pos("self.start_if_on(services)"),
        "the ignore copy, then the removal repair, then the sync thread"
    );
    assert!(!body.contains("if "), "each unconditionally");
}

/// The call by which the sync start thread runs [`SyncHost::start_up`].
const START_UP_CALL: &str = "sync_for_start.start_up(&services)";

/// How many times `bodies` call [`START_UP_CALL`].
fn start_up_calls(bodies: &[&str]) -> usize {
    bodies
        .iter()
        .map(|b| b.matches(START_UP_CALL).count())
        .sum()
}

/// T10.8q re-review: a stored rename answers success with the stored name when the read after
/// the write fails (the phone's rule, shared through earshot-views); a read failing before the
/// write refuses and stores nothing (the control).
#[test]
fn sync_rename_answers_success_when_the_read_after_it_fails() {
    let a = computer("sync-rename-read");
    let reads = std::cell::Cell::new(0);
    let second_fails = || {
        reads.set(reads.get() + 1);
        if reads.get() == 1 {
            view(&a.svc, &a.host)
        } else {
            Err(sync_error(SyncProblem::Store))
        }
    };
    let saved = set_device_name_reading(&a.svc, " Invented laptop ", second_fails).unwrap();
    assert_eq!(reads.get(), 2, "read before and after the write");
    assert_eq!(saved.device_name, "Invented laptop");
    assert_eq!(
        view(&a.svc, &a.host).unwrap().device_name,
        "Invented laptop"
    );
    // Control: the first read failing refuses before anything is stored.
    let e = set_device_name_reading(&a.svc, "Invented other", || {
        Err(sync_error(SyncProblem::Store))
    })
    .unwrap_err();
    assert_eq!(e.message, command_copy(SyncProblem::Store));
    assert_eq!(
        view(&a.svc, &a.host).unwrap().device_name,
        "Invented laptop"
    );
}
