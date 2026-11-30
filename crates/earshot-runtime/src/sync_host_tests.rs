//! The host's sync thread against the real relay, in process (T11.3a; moved from the desktop's
//! Sync page tests with [`SyncHost`] in T10.8b). Every name holds `sync`
//! (`cargo test -p earshot-runtime sync`).
//!
//! The desktop's page functions these tests called before the move are the runtime calls they
//! wrapped ([`set_up`], [`set_on`], [`devices`], [`remove`] below), so each test reads as it did.

use std::sync::Arc;
use std::time::{Duration, Instant};

use earshot_sync_server::{Config, LocalRelay, Relay};

use super::*;
use crate::sync::{MemoryVault, SyncChanges};
use crate::testutil::TempDir;

const SECRET: &str = "an-invented-setup-secret-for-tests";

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
    let (svc, _clock) = crate::testutil::services(&dir);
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

/// The desktop's `set_up` page function: set up as the first device, then start.
fn set_up(svc: &Services, host: &SyncHost, address: &str, secret: &str) -> Result<(), SyncProblem> {
    crate::sync::set_up_first_device(svc, &*host.vault(), address, secret)?;
    host.start_if_on(svc);
    Ok(())
}

/// The desktop's `set_on` page function: store the switch, then start or stop.
fn set_on(svc: &Services, host: &SyncHost, on: bool) -> Result<(), SyncProblem> {
    crate::sync::set_sync_on(svc, on)?;
    if on {
        host.start_if_on(svc);
    } else {
        host.stop_soon();
    }
    Ok(())
}

/// The desktop's `devices` page function, without its views.
fn devices(svc: &Services, host: &SyncHost) -> Result<Vec<SyncDevice>, SyncProblem> {
    host.list_devices(svc)
}

/// The desktop's `remove` page function.
fn remove(svc: &Services, host: &SyncHost) -> Result<(), SyncProblem> {
    host.remove_this_device(svc)
}

/// The desktop's window event for what a tick changed, as JSON: ids only.
fn event_json(c: &SyncChanges) -> String {
    serde_json::json!({
        "meetings": c.meetings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "people": c.people,
    })
    .to_string()
}

#[test]
fn sync_host_starts_only_when_on_and_set_up() {
    let env = relay();
    let a = computer("sync-host");
    a.host.start_if_on(&a.svc);
    assert!(!a.host.running(), "nothing set up: no thread");
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    assert!(a.host.running());
    // A fresh host over the same data (the app starting again) starts it from the settings.
    let again = SyncHost::with_timing(
        Arc::clone(&a.vault) as Arc<dyn SyncVault>,
        SyncTiming::default(),
    );
    again.start_if_on(&a.svc);
    assert!(again.running());
    again.stop_thread_and_wait();
    assert!(!again.running());
    // Sync now starts a thread that should run and does not.
    again.sync_now(&a.svc);
    assert!(again.running());
    again.stop_thread_and_wait();
    crate::sync::set_sync_on(&a.svc, false).unwrap();
    again.start_if_on(&a.svc);
    assert!(!again.running(), "turned off: no thread at the next start");
    a.host.stop_thread_and_wait();
}

/// T10.8d review: a removal that fails carries on syncing only if it was syncing. A host whose
/// thread ran starts it again; a host that never started one (the phone before T10.8e) starts
/// none, though sync is on and the device is set up.
#[test]
fn sync_host_a_failed_removal_restarts_only_a_thread_that_was_running() {
    let env = relay();
    let url = env.relay.url();
    let syncing = computer("sync-host-remove-fails-running");
    set_up(&syncing.svc, &syncing.host, &url, SECRET).unwrap();
    assert!(syncing.host.running());
    // Its own relay: a relay holds one vault, and each sets one up as its first device.
    let other = relay();
    let idle = computer("sync-host-remove-fails-idle");
    crate::sync::set_up_first_device(&idle.svc, &*idle.vault, &other.relay.url(), SECRET).unwrap();
    assert!(crate::sync::sync_settings(&idle.svc.store()).unwrap().on);
    assert!(!idle.host.running());
    // The relay goes away: neither removal can tell it, so neither removes anything.
    drop(env);
    drop(other);
    assert_eq!(
        remove(&syncing.svc, &syncing.host),
        Err(SyncProblem::Unreachable)
    );
    assert!(syncing.host.running(), "it was syncing: it carries on");
    assert_eq!(remove(&idle.svc, &idle.host), Err(SyncProblem::Unreachable));
    assert!(!idle.host.running(), "it was not syncing: nothing starts");
    assert!(idle.vault.has().unwrap(), "still set up");
    syncing.host.stop_thread_and_wait();
}

/// T14.45 review: a thread that was turned off may still be finishing; it is told it has been
/// replaced only when a new thread really starts, which then owns what it had left to do.
#[test]
fn sync_host_tells_a_turned_off_thread_when_a_new_one_takes_its_place() {
    let env = relay();
    let a = computer("sync-host-superseded");
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    assert!(a.host.retired_for_test().is_empty());
    // Turned off: the thread is remembered, not yet replaced.
    set_on(&a.svc, &a.host, false).unwrap();
    let off = a.host.retired_for_test();
    assert_eq!(off.len(), 1);
    assert!(!off[0].is_superseded());
    // A start that starts nothing (sync is still off) leaves it at its work.
    a.host.start_if_on(&a.svc);
    assert!(!a.host.running());
    assert!(!off[0].is_superseded());
    assert_eq!(a.host.retired_for_test().len(), 1);
    // Turned on, but no thread can be started: nothing runs, so nothing has taken its place.
    // It is still at its work and still remembered (the review's failure path: told too
    // early, nobody would own what it had left to hand back until the next start).
    a.host.refuse_start_for_test(true);
    set_on(&a.svc, &a.host, true).unwrap();
    assert!(!a.host.running(), "the thread could not be started");
    assert!(!off[0].is_superseded());
    assert_eq!(a.host.retired_for_test().len(), 1);
    // The next start gets its thread: a new thread runs, and the old one has been told.
    a.host.refuse_start_for_test(false);
    a.host.start_if_on(&a.svc);
    assert!(a.host.running());
    assert!(off[0].is_superseded());
    assert!(a.host.retired_for_test().is_empty());
    a.host.stop_thread_and_wait();
}

/// T14.45 (third review): a start that cannot get a thread leaves the running thread in
/// place. It is not told it was replaced and not stopped: it goes on syncing, and so goes on
/// owning the hand-backs of what this computer asked for. The next start that gets a thread
/// tells it, and only then.
#[test]
fn sync_host_keeps_the_running_thread_when_a_new_one_cannot_be_started() {
    let env = relay();
    let a = computer("sync-host-kept");
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    let running = a.host.running_superseder_for_test().expect("a thread runs");
    let synced = |what: &str| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while a.svc.store().outbox_len().unwrap() != 0 {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    synced("the first thread never synced");

    // A restart is asked for and no thread can be had.
    a.host.refuse_start_for_test(true);
    for _ in 0..2 {
        a.host.start_if_on(&a.svc);
        assert!(a.host.running(), "the thread in place is still there");
        assert!(!running.is_superseded(), "and was told nothing");
        assert!(a.host.retired_for_test().is_empty());
    }
    // It still does the work: a meeting recorded now is sent by it.
    titled_meeting(&a.svc, "Recorded while no thread could be started");
    assert!(a.svc.store().outbox_len().unwrap() > 0);
    synced("the thread left in place no longer syncs");
    assert!(!running.is_superseded());

    // The next start gets its thread: the old one is told, and the new one is in place.
    a.host.refuse_start_for_test(false);
    a.host.start_if_on(&a.svc);
    assert!(running.is_superseded());
    assert!(a.host.running());
    let next = a
        .host
        .running_superseder_for_test()
        .expect("the new thread");
    assert!(!next.is_superseded());
    titled_meeting(&a.svc, "Recorded after the restart");
    synced("the new thread never synced");
    a.host.stop_thread_and_wait();
}

/// T12.93: the one-off copy of legacy ignores runs at start only on a computer with no vault;
/// with a vault it waits for the sync thread's first completed pull, even with sync off.
#[test]
fn sync_host_copies_ignores_at_start_only_without_a_vault() {
    let env = relay();
    let lone = computer("sync-ignore-lone");
    assert!(lone.host.copy_ignores_without_vault(&lone.svc));
    assert!(crate::ignore_copy::copied(&lone.svc.store()).unwrap());

    let a = computer("sync-ignore-vault");
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    a.host.stop_thread_and_wait();
    crate::sync::set_sync_on(&a.svc, false).unwrap();
    assert!(
        !a.host.copy_ignores_without_vault(&a.svc),
        "a vault: wait for a pull"
    );
    assert!(!crate::ignore_copy::copied(&a.svc.store()).unwrap());
    // Turned on: the thread's first completed pull runs it.
    crate::sync::set_sync_on(&a.svc, true).unwrap();
    a.host.start_if_on(&a.svc);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !crate::ignore_copy::copied(&a.svc.store()).unwrap() {
        assert!(Instant::now() < deadline, "the copy never ran after a pull");
        std::thread::sleep(Duration::from_millis(10));
    }
    a.host.stop_thread_and_wait();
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

/// T14.50: the open Sync page asks for the computers every few seconds. No ask makes a client
/// of its own (each has its own HTTP client and runtime): with a sync thread in place the
/// thread's client is used, without one a single client is kept for the pages, and it never
/// outlives the address it was made for. (The Summaries page's list of computers asks through
/// the same [`SyncHost::list_devices`]; its own test stays in the desktop.)
#[test]
fn sync_devices_are_asked_through_the_threads_client_or_one_kept_for_the_pages() {
    let env = relay();
    let a = computer("sync-page-client");
    // Not set up: said before any client is made.
    let not_set_up = devices(&a.svc, &a.host).unwrap_err();
    assert_eq!(not_set_up, SyncProblem::Vault);
    assert_eq!(a.host.spares_made_for_test(), 0);
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    assert!(a.host.running());
    // A thread is in place: its client answers, ask after ask, beside its ticks.
    for _ in 0..5 {
        let list = devices(&a.svc, &a.host).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].this_device);
    }
    assert_eq!(
        a.host.spares_made_for_test(),
        0,
        "the thread's client was used"
    );
    // Turned off: no thread. The first ask makes the pages' client, the later ones use it.
    set_on(&a.svc, &a.host, false).unwrap();
    assert!(!a.host.running());
    for _ in 0..5 {
        assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 1);
    }
    assert_eq!(a.host.spares_made_for_test(), 1, "one client for five asks");
    // Turned on again: the thread's client again, and the pages' own is dropped with the start.
    set_on(&a.svc, &a.host, true).unwrap();
    assert!(a.host.running());
    assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 1);
    assert_eq!(a.host.spares_made_for_test(), 1);
    set_on(&a.svc, &a.host, false).unwrap();
    assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 1);
    assert_eq!(a.host.spares_made_for_test(), 2, "made anew after a start");
    // Removed: the pages' client goes with the address, and the list has nothing to ask.
    remove(&a.svc, &a.host).unwrap();
    let removed = devices(&a.svc, &a.host).unwrap_err();
    assert_eq!(removed, SyncProblem::Vault);
    assert_eq!(a.host.spares_made_for_test(), 2);
    // Set up again, at another relay, and off: the pages' client is the new address's.
    let other = relay();
    set_up(&a.svc, &a.host, &other.relay.url(), SECRET).unwrap();
    set_on(&a.svc, &a.host, false).unwrap();
    assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 1);
    assert_eq!(a.host.spares_made_for_test(), 3);
    a.host.stop_thread_and_wait();
}

/// T14.50 review: a page's client built while this computer is removed is not kept for the
/// address being left (the removal moves the pages' generation on). Control: built with nothing
/// in between, it is kept.
#[test]
fn sync_a_page_client_built_across_a_removal_is_not_kept() {
    let env = relay();
    let a = computer("sync-page-client-remove");
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    set_on(&a.svc, &a.host, false).unwrap();
    assert!(!a.host.running());
    // Control: nothing happens between building and keeping.
    a.host.on_spare_built_for_test(Box::new(|| {}));
    assert_eq!(devices(&a.svc, &a.host).unwrap().len(), 1);
    assert!(a.host.keeps_page_client_for_test(), "the control kept it");
    // A start drops it; the next ask is built while this computer is removed.
    set_on(&a.svc, &a.host, true).unwrap();
    set_on(&a.svc, &a.host, false).unwrap();
    assert!(!a.host.keeps_page_client_for_test());
    let made = a.host.spares_made_for_test();
    let (built_tx, built_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    a.host.on_spare_built_for_test(Box::new(move || {
        built_tx.send(()).unwrap();
        go_rx.recv_timeout(Duration::from_secs(60)).unwrap();
    }));
    std::thread::scope(|s| {
        let ask = s.spawn(|| devices(&a.svc, &a.host).map(|d| d.len()));
        built_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the ask never built a client");
        remove(&a.svc, &a.host).unwrap();
        go_tx.send(()).unwrap();
        // The ask's own answer does not matter: the address it asked is gone.
        let _ = ask.join().unwrap();
    });
    assert_eq!(a.host.spares_made_for_test(), made + 1, "the ask built one");
    assert!(
        !a.host.keeps_page_client_for_test(),
        "a client built across the removal was kept"
    );
    a.host.stop_thread_and_wait();
}

/// A speaker row of a new meeting linked to a person tombstoned here, as an earlier sync left
/// it (docs/sync-spec.md 7A.2, "The one-off removal repair"). Returns (meeting, speaker).
fn removal_leftover(
    svc: &Services,
) -> (
    earshot_core::identity::EntityId,
    earshot_core::identity::EntityId,
) {
    use earshot_core::diar::SpeakerRole;
    use earshot_core::identity::{EntityId, SyncMeta};
    use earshot_core::model::{MeetingRepo, Speaker, Stamp};
    use earshot_core::voiceprint::{Person, VoiceprintRepo};
    use rand_chacha::ChaCha8Rng;
    use rand_core::SeedableRng;
    let m = titled_meeting(svc, "An invented review");
    let clock = Arc::clone(&svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(82);
    let mut db = svc.store();
    let (store, hlc) = db.parts();
    let p = EntityId::from_bytes([0x6b; 16]);
    let mut tomb = SyncMeta::new(hlc, &*clock);
    tomb.deleted = true;
    store
        .put_person(Person {
            id: p,
            meta: tomb,
            display_name: String::new(),
            is_me: false,
            merged_into: None,
        })
        .unwrap();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    let s = Speaker::new(m, SpeakerRole::Remote, "Wren Invented", Some(p), &mut stamp);
    let id = s.id;
    store.put_speaker(s).unwrap();
    (m, id)
}

fn linked_person(
    svc: &Services,
    m: earshot_core::identity::EntityId,
    s: earshot_core::identity::EntityId,
) -> Option<earshot_core::identity::EntityId> {
    use earshot_core::model::MeetingRepo;
    svc.store()
        .speakers(m)
        .unwrap()
        .into_iter()
        .find(|r| r.id == s)
        .unwrap()
        .person_id
}

/// The window's events, as JSON, heard through the host's change listener.
fn listen(host: &SyncHost) -> Arc<std::sync::Mutex<Vec<String>>> {
    let heard: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&heard);
    host.set_change_listener(Arc::new(move |c: &SyncChanges| {
        sink.lock().unwrap().push(event_json(c));
    }));
    heard
}

/// T14.49e (docs/sync-spec.md 7A.11, "The removal repair's placement, races, erasure and
/// window"): the start-up runs the removal repair before the sync thread with sync off and on;
/// the repair itself mends the row (the thread does not exist yet), and its changed ids reach the
/// window as one `SyncEvent`, the first the window hears. A second start tells nothing.
#[test]
fn sync_host_start_up_runs_the_removal_repair_before_the_thread_with_sync_off_and_on() {
    // Sync off: no vault, no thread.
    let lone = computer("sync-repair-off");
    let heard = listen(&lone.host);
    let (m, s) = removal_leftover(&lone.svc);
    let r = lone.host.start_up(&lone.svc).expect("the repair ran");
    assert_eq!(r.speakers_unlinked, 1, "{r:?}");
    assert!(!lone.host.running());
    assert_eq!(linked_person(&lone.svc, m, s), None);
    let want = serde_json::json!({ "meetings": [m.to_string()], "people": true }).to_string();
    assert_eq!(*heard.lock().unwrap(), vec![want]);
    let again = lone.host.start_up(&lone.svc).expect("a second start");
    assert!(!again.ran, "{again:?}");
    assert_eq!(
        heard.lock().unwrap().len(),
        1,
        "a second start tells nothing"
    );

    // Sync on: the repair runs before the thread starts.
    let env = relay();
    let a = computer("sync-repair-on");
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    a.host.stop_thread_and_wait();
    let heard = listen(&a.host);
    let (m, s) = removal_leftover(&a.svc);
    let r = a.host.start_up(&a.svc).expect("the repair ran");
    assert_eq!(
        r.speakers_unlinked, 1,
        "the repair, not the thread, mended it: {r:?}"
    );
    assert!(a.host.running(), "and the thread started after it");
    assert_eq!(linked_person(&a.svc, m, s), None);
    let want = serde_json::json!({ "meetings": [m.to_string()], "people": true }).to_string();
    assert_eq!(heard.lock().unwrap().first(), Some(&want));
    a.host.stop_thread_and_wait();
}

/// T14.49f: a panic in the ignore copy or the removal repair never stops sync starting. Each
/// step panicking alone, then both, still starts the thread; a repair that panicked reads as not
/// run (`None`) and runs at the next start that lets it.
#[test]
fn sync_host_start_up_starts_sync_after_a_start_step_panics() {
    let env = relay();
    let a = computer("sync-start-step-panics");
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    a.host.stop_thread_and_wait();
    let (m, s) = removal_leftover(&a.svc);
    for steps in [
        START_COPY_PANICS,
        START_REPAIR_PANICS,
        START_COPY_PANICS | START_REPAIR_PANICS,
    ] {
        a.host.panic_in_start_steps_for_test(steps);
        let repaired = a.host.start_up(&a.svc);
        assert!(a.host.running(), "steps {steps}: the thread still started");
        a.host.stop_thread_and_wait();
        if steps & START_REPAIR_PANICS != 0 {
            assert!(repaired.is_none(), "steps {steps}: {repaired:?}");
        } else {
            assert!(repaired.is_some(), "steps {steps}: the repair ran");
        }
    }
    // The copy-only round ran the repair and mended the row; the control: with nothing
    // panicking a start runs and reports the repair as before.
    assert_eq!(linked_person(&a.svc, m, s), None);
    a.host.panic_in_start_steps_for_test(0);
    assert!(a.host.start_up(&a.svc).is_some());
    assert!(a.host.running());
    a.host.stop_thread_and_wait();
}

/// T14.49f: with sync off, a repair that panicked is tried again at the next start, which mends
/// the row and tells the window.
#[test]
fn sync_host_a_repair_that_panicked_runs_at_the_next_start() {
    let lone = computer("sync-repair-panics");
    let heard = listen(&lone.host);
    let (m, s) = removal_leftover(&lone.svc);
    lone.host.panic_in_start_steps_for_test(START_REPAIR_PANICS);
    assert!(lone.host.start_up(&lone.svc).is_none());
    assert_eq!(heard.lock().unwrap().len(), 0, "nothing told");
    lone.host.panic_in_start_steps_for_test(0);
    let r = lone.host.start_up(&lone.svc).expect("the repair ran");
    assert_eq!(r.speakers_unlinked, 1, "{r:?}");
    assert_eq!(linked_person(&lone.svc, m, s), None);
    assert_eq!(heard.lock().unwrap().len(), 1);
}

/// T10.8b: a presence listener set on the host is given to every thread it starts (the
/// desktop's cache of computer names, T14.50), and a host without one gives none. The thread
/// reads presence only while waiting for a claimed request, so this pins the wiring through the
/// client the thread holds.
#[test]
fn sync_host_gives_its_presence_listener_to_the_threads_it_starts() {
    let env = relay();
    let a = computer("sync-host-presence");
    set_up(&a.svc, &a.host, &env.relay.url(), SECRET).unwrap();
    let client = a.host.slot().as_ref().map(SyncThread::client).unwrap();
    assert!(!client.hears_presence(), "none set: none given");
    a.host
        .set_presence_listener(Arc::new(|_: &[crate::sync::Heard]| Vec::new()));
    a.host.start_if_on(&a.svc);
    let client = a.host.slot().as_ref().map(SyncThread::client).unwrap();
    assert!(
        client.hears_presence(),
        "the thread started after it has it"
    );
    a.host.stop_thread_and_wait();
}

// ---- scan pins (T10.8b review) ----
//
// Shipped files come from `local::tests::production_files` (module declarations not under
// `#[cfg(test)]`, followed from each crate's `lib.rs` and `main.rs`). Inside a file, comments
// and literals are blanked (`local::tests::blank`) and then only the item each `#[cfg(test)]`
// guards is dropped (`without_test_items`), never the rest of the file.

use crate::local::tests::{
    production_files, shipped_code, test_support_packages, workspace_members,
};

/// The workspace root (this crate is `crates/earshot-runtime`).
fn workspace_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// The two apps' crate folders.
const APPS: [&str; 2] = ["apps/desktop/src-tauri", "apps/android/src-tauri"];

/// The shipped files of every shipped crate (xtask and test-support crates left out) and both
/// apps, or of the apps alone.
fn shipped_files(apps_only: bool) -> Vec<std::path::PathBuf> {
    let root = workspace_root();
    let mut files = Vec::new();
    if !apps_only {
        let skip = test_support_packages(&root);
        for krate in workspace_members(&root)
            .iter()
            .filter(|m| m.as_str() != "xtask" && !skip.contains(m))
        {
            let dir = root.join("crates").join(krate);
            if dir.join("src").exists() {
                files.extend(production_files(&dir));
            }
        }
    }
    for app in APPS {
        files.extend(production_files(&root.join(app)));
    }
    files
}

/// Uses of `word` as a whole identifier in `code` not directly preceded by one of `not_after`.
fn uses_of(code: &str, word: &str, not_after: &[&str]) -> usize {
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let b = code.as_bytes();
    code.match_indices(word)
        .filter(|&(at, _)| {
            (at == 0 || !ident(b[at - 1]))
                && b.get(at + word.len()).is_none_or(|&c| !ident(c))
                && !not_after.iter().any(|p| code[..at].ends_with(p))
        })
        .count()
}

const STOP_AND_WAIT: &str = concat!("stop_thread_", "and_wait");
const REMOVE: &str = concat!("remove_this_", "device");

/// Uses of the host's test-only join in `text` (its declaration is not a use).
fn stop_and_wait_uses(text: &str) -> usize {
    uses_of(&shipped_code(text), STOP_AND_WAIT, &["fn "])
}

/// Uses of the free removal function in `text`: any naming of it, by path, imported or as a
/// value, except the host's method (`.remove_this_device`) and a declaration.
fn free_removal_uses(text: &str) -> usize {
    uses_of(&shipped_code(text), REMOVE, &[".", "fn "])
}

/// The shipped files of `files` whose shipped code `count` finds something in.
fn naming(files: &[std::path::PathBuf], count: impl Fn(&str) -> usize) -> Vec<String> {
    files
        .iter()
        .filter(|f| count(&std::fs::read_to_string(f).unwrap()) > 0)
        .map(|f| f.display().to_string())
        .collect()
}

/// The review of T10.8b: `SyncHost::stop_thread_and_wait` joins under the lifecycle lock and is
/// public only for the desktop's tests; no shipped source uses it.
#[test]
fn sync_host_stop_thread_and_wait_is_called_by_no_shipped_code() {
    let files = shipped_files(false);
    let found = naming(&files, stop_and_wait_uses);
    assert!(found.is_empty(), "shipped code uses it: {found:?}");
    // The scan reads the host's own file, past its early test items: the declaration is there.
    let host = files
        .iter()
        .find(|f| f.ends_with("crates/earshot-runtime/src/sync/host.rs"))
        .expect("the host's file is shipped");
    let code = shipped_code(&std::fs::read_to_string(host).unwrap());
    assert_eq!(uses_of(&code, STOP_AND_WAIT, &[]), 1, "the declaration");
}

/// The review of T10.8b: the apps remove this device only through
/// [`SyncHost::remove_this_device`], which stops the thread under the lifecycle lock first; the
/// free function stays for the worker.
#[test]
fn sync_apps_remove_this_device_only_through_the_host() {
    let files = shipped_files(true);
    let found = naming(&files, free_removal_uses);
    assert!(
        found.is_empty(),
        "an app removes without the host: {found:?}"
    );
    // The scan reads the desktop: its call through the host is there.
    let through_host: usize = files
        .iter()
        .map(|f| {
            let code = shipped_code(&std::fs::read_to_string(f).unwrap());
            // Every use minus the ones not after a `.`: the method calls.
            uses_of(&code, REMOVE, &[]) - uses_of(&code, REMOVE, &["."])
        })
        .sum();
    assert!(through_host > 0, "the desktop's call was not seen");
}

/// The scans read a whole shipped file: in the desktop's `main.rs`, whose early
/// `#[cfg(test)] mod ...;` lines once ended the read, the sync start thread far below them is
/// seen.
#[test]
fn sync_host_scans_read_past_an_early_test_module() {
    let main = workspace_root().join("apps/desktop/src-tauri/src/main.rs");
    let files = shipped_files(true);
    assert!(files.iter().any(|f| f == &main), "main.rs is shipped");
    let text = std::fs::read_to_string(&main).unwrap();
    let test_module = text
        .find("#[cfg(test)]")
        .expect("main.rs declares a test module");
    let code = shipped_code(&text);
    let late = code
        .find("sync_for_start")
        .expect("the sync start thread is read");
    assert!(late > test_module, "read past the test module");
}

/// The scans' own controls on made-up sources.
#[test]
fn sync_host_scan_pins_find_what_they_look_for() {
    let call = format!("host.{STOP_AND_WAIT}();");
    // A shipped call after an out-of-line test module.
    let after_mod = format!("#[cfg(test)]\nmod t;\nfn quit() {{\n    {call}\n}}\n");
    assert_eq!(stop_and_wait_uses(&after_mod), 1);
    // After an inline test module holding a call and a brace in a string: only the shipped
    // call counts.
    let after_inline = format!(
        "#[cfg(test)]\nmod t {{\n    fn x() {{\n        {call}\n        let s = \"}}\";\n    }}\n}}\nfn quit() {{\n    {call}\n}}\n"
    );
    assert_eq!(stop_and_wait_uses(&after_inline), 1);
    // A test-only field, initialiser or function, then shipped code.
    let after_field = format!(
        "struct S {{\n    #[cfg(test)]\n    x: u8,\n    y: u8,\n}}\nfn new() -> S {{\n    S {{\n        #[cfg(test)]\n        x: 0,\n        y: 1,\n    }}\n}}\n#[cfg(test)]\nfn t() {{\n    {call}\n}}\nfn quit() {{\n    {call}\n}}\n"
    );
    assert_eq!(stop_and_wait_uses(&after_field), 1);
    // A test-only last parameter or argument with no trailing comma ends at its list's closing
    // bracket: the body and the next statement are shipped.
    let last_param =
        format!("fn f(a: u8, #[cfg(test)] hook: Hook) -> u8 {{\n    {call}\n    a\n}}\n");
    assert_eq!(stop_and_wait_uses(&last_param), 1);
    let last_arg = format!("fn q() {{\n    g(a, #[cfg(test)] b);\n    {call}\n}}\n");
    assert_eq!(stop_and_wait_uses(&last_arg), 1);
    let last_in_array = format!("fn q() {{\n    let v = [a, #[cfg(test)] b];\n    {call}\n}}\n");
    assert_eq!(stop_and_wait_uses(&last_in_array), 1);
    // Comments, strings and the declaration are not uses; a function value is.
    assert_eq!(stop_and_wait_uses(&format!("// {call}\n")), 0);
    assert_eq!(stop_and_wait_uses(&format!("let s = \"{call}\";\n")), 0);
    assert_eq!(
        stop_and_wait_uses(&format!("    pub fn {STOP_AND_WAIT}(&self) {{}}\n")),
        0
    );
    assert_eq!(
        stop_and_wait_uses(&format!(
            "let f = threads.map(SyncHost::{STOP_AND_WAIT});\n"
        )),
        1
    );
    // The free removal function by path, imported, as an alias and as a value; not the method
    // or a declaration.
    for free in [
        format!("earshot_runtime::sync::{REMOVE}(&services, vault)?;"),
        format!("    {REMOVE}(services, host.vault())"),
        format!("use earshot_runtime::sync::{REMOVE} as leave;"),
        format!("let leave = sync::{REMOVE};"),
    ] {
        assert_eq!(free_removal_uses(&free), 1, "{free}");
    }
    assert_eq!(
        free_removal_uses(&format!("host.{REMOVE}(services).map_err(sync_error)?;")),
        0
    );
    assert_eq!(
        free_removal_uses(&format!("host\n    .{REMOVE}(services)")),
        0
    );
    assert_eq!(free_removal_uses(&format!("pub fn {REMOVE}(")), 0);
}

/// How many presence sends `client` made (its audit log).
fn presence_sends(client: &SyncClient) -> usize {
    client
        .audit_log()
        .entries()
        .iter()
        .filter(|e| e.method == "POST" && e.path.ends_with("v1/presence"))
        .count()
}

/// A host that tells each hand-back it is asked for down a channel and refuses it.
struct TellsHandBacks(std::sync::Mutex<std::sync::mpsc::Sender<()>>);

impl crate::offload::OffloadHost for TellsHandBacks {
    fn writing(&self) -> Vec<earshot_core::identity::EntityId> {
        Vec::new()
    }
    fn cancel_writing(&self, _request: earshot_core::identity::EntityId) {}
    fn continue_run(&self, _: crate::offload::WriteHere) -> crate::offload::ContinueAnswer {
        let _ = self.0.lock().unwrap().send(());
        crate::offload::ContinueAnswer::Refused
    }
    fn write_for(&self, _: earshot_core::model::SummaryRequest) {}
}

/// T10.8e review: the phone's screen leaving is a pause, not sync turned off. Its gone is said
/// once (by the host, before the pause) and a summary this device asked another for stays asked:
/// the paused thread sends no second gone and hands nothing back, though an offload host is
/// present. Turning sync off (the control) does both.
#[test]
fn sync_host_pause_says_gone_once_and_hands_nothing_back() {
    let env = relay();
    let a = computer("sync-host-pause");
    let helper = computer("sync-host-pause-helper");
    crate::sync::set_up_first_device(&a.svc, &*a.vault, &env.relay.url(), SECRET).unwrap();
    let m = crate::testutil::meeting(&a.svc, "Asked of another computer", 60);
    crate::offload::ask(&a.svc, m, helper.svc.store().device())
        .unwrap()
        .expect("the request was written");
    let (tx, handed) = std::sync::mpsc::channel();
    a.host
        .set_offload_host(Arc::new(TellsHandBacks(std::sync::Mutex::new(tx))));
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // Starts, announces itself, says gone (the phone's hide step), then pauses or turns off.
    let round = |pause: bool| -> (usize, Arc<SyncClient>) {
        a.host.start_if_on(&a.svc);
        let client = a.host.thread_client_for_test().expect("a thread runs");
        wait_for("never announced", &|| presence_sends(&client) > 0);
        a.host.say_gone_within(Duration::from_secs(10));
        let before = presence_sends(&client);
        if pause {
            a.host.pause();
        } else {
            a.host.stop_soon();
        }
        assert!(!a.host.running());
        (before, client)
    };
    let (before, client) = round(true);
    assert!(
        handed.recv_timeout(Duration::from_secs(2)).is_err(),
        "a pause hands nothing back"
    );
    assert_eq!(
        presence_sends(&client),
        before,
        "a pause says gone no second time"
    );
    // Remembered, as a thread turned off is: the next start supersedes it.
    let paused = a.host.retired_for_test();
    assert_eq!(paused.len(), 1);
    assert!(!paused[0].is_superseded());
    // The control: turning sync off says gone again and hands the request back. Its start
    // supersedes the paused thread.
    let (before, client) = round(false);
    assert!(paused[0].is_superseded());
    handed
        .recv_timeout(Duration::from_secs(30))
        .expect("turned off, the request is handed back");
    wait_for("turned off, gone is said again", &|| {
        presence_sends(&client) > before
    });
    // The turned-off thread is still handing back (refused); a start takes that over.
    a.host.start_if_on(&a.svc);
    a.host.stop_thread_and_wait();
}

/// T10.8e re-review: a pause or a stop tells the thread to stop on the calling thread, before it
/// returns, though the join runs later on a thread of its own (held here): from then on the
/// thread starts no tick, so a meeting made after the pause is never sent by it.
#[test]
fn sync_host_pause_and_stop_tell_the_thread_to_stop_before_they_return() {
    let env = relay();
    let a = computer("sync-host-stop-at-once");
    crate::sync::set_up_first_device(&a.svc, &*a.vault, &env.relay.url(), SECRET).unwrap();
    for (seed, pause) in [(71, true), (72, false)] {
        a.host.start_if_on(&a.svc);
        let running = a.host.running_superseder_for_test().expect("a thread runs");
        let deadline = Instant::now() + Duration::from_secs(30);
        while a.svc.store().outbox_len().unwrap() != 0 {
            assert!(Instant::now() < deadline, "the thread never synced");
            std::thread::sleep(Duration::from_millis(10));
        }
        a.host.hold_stops_for_test();
        if pause {
            a.host.pause();
        } else {
            a.host.stop_soon();
        }
        assert!(
            running.is_stopping(),
            "told to stop on the calling thread, before its join runs"
        );
        crate::testutil::meeting(&a.svc, "Made after the screen left", seed);
        let queued = a.svc.store().outbox_len().unwrap();
        assert!(queued > 0);
        // Ten of its polls and five of its ticks: it sends nothing.
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(
            a.svc.store().outbox_len().unwrap(),
            queued,
            "nothing went out"
        );
        a.host.release_stop_for_test();
    }
}

/// T10.8 lane review: a removal says gone before it stops the thread and asks the relay, so a
/// removal that then fails (the relay out of reach) leaves no device showing this one online.
/// The host that does not restart (the phone) runs nothing afterwards; the one that does (the
/// desktop) starts its thread again, which says online itself.
#[test]
fn sync_host_a_removal_says_gone_before_it_asks_the_relay() {
    for restart in [false, true] {
        let env = relay();
        let url = env.relay.url();
        let (a, b) = pair_for_pass(&url, "sync-host-remove-gone");
        // Waits for the gone however loaded the host is: what is under test is the order
        // (gone before the relay is asked), not the production wait's length.
        b.host
            .set_removal_gone_wait_for_test(Duration::from_secs(60));
        b.host.start_if_on(&b.svc);
        let b_device = b.svc.store().device();
        let b_online = move |a: &Computer| {
            devices(&a.svc, &a.host)
                .unwrap()
                .into_iter()
                .any(|d| d.device == b_device && d.online)
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while !b_online(&a) {
            assert!(
                Instant::now() < deadline,
                "the other device never saw it online"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // After the thread stopped and before the relay is asked: what the other device sees,
        // then the relay goes away so the removal fails.
        let seen = Arc::new(std::sync::Mutex::new(None));
        let seen_in_hook = Arc::clone(&seen);
        let mut env = Some(env);
        b.host.before_removal_request_for_test(Box::new(move || {
            *seen_in_hook.lock().unwrap() = Some(b_online(&a));
            drop(env.take());
        }));
        let removed = if restart {
            b.host.remove_this_device(&b.svc)
        } else {
            b.host.remove_this_device_no_restart(&b.svc)
        };
        assert_eq!(removed, Err(SyncProblem::Unreachable));
        assert_eq!(
            *seen.lock().unwrap(),
            Some(false),
            "the other device saw it gone before the relay was asked (restart {restart})"
        );
        assert_eq!(b.host.running(), restart, "restart {restart}");
        assert!(b.vault.has().unwrap(), "still set up");
        b.host.stop_thread_and_wait();
    }
}

/// The removal's production wait for its gone, pinned apart from the test above (which sets a
/// longer one so the order it checks does not depend on the host's load).
#[test]
fn sync_host_removal_gone_wait_is_one_and_a_half_seconds() {
    assert_eq!(REMOVAL_GONE_WAIT, Duration::from_millis(1500));
    let a = computer("sync-host-removal-wait");
    assert_eq!(a.host.removal_gone_wait(), REMOVAL_GONE_WAIT);
}

// ---- T10.8g: one bounded pass ----

/// The limit the pass tests give: never reached unless a test moves the hand clock.
const PASS_LIMIT: Duration = Duration::from_secs(60);

/// A computer set up on `url` and a second device joined to it, neither syncing.
fn pair_for_pass(url: &str, tag: &str) -> (Computer, Computer) {
    let a = computer(&format!("{tag}-a"));
    crate::sync::set_up_first_device(&a.svc, &*a.vault, url, SECRET).unwrap();
    let b = computer(&format!("{tag}-b"));
    let code = crate::sync::offer_pairing_code(&a.svc, Arc::clone(&a.vault) as Arc<dyn SyncVault>)
        .unwrap()
        .code()
        .to_owned();
    crate::sync::join_with_code(&b.svc, &*b.vault, url, &code).unwrap();
    (a, b)
}

/// Whether `svc` holds a live meeting `id`.
fn holds_meeting(svc: &Services, id: earshot_core::identity::EntityId) -> bool {
    use earshot_core::model::MeetingRepo;
    svc.store()
        .meeting(id)
        .ok()
        .flatten()
        .is_some_and(|m| !m.meta.deleted)
}

/// One tick on `c`'s own client: what the relay holds reaches `c`.
fn pull_once(c: &Computer) {
    SyncClient::new(c.svc.clone(), Arc::clone(&c.vault) as Arc<dyn SyncVault>)
        .unwrap()
        .tick()
        .unwrap();
}

/// `c`'s last sync that completed.
fn last_success(c: &Computer) -> Option<u64> {
    crate::sync::sync_status(&c.svc.store())
        .unwrap()
        .last_success_unix_ms
}

/// Joins `pass`, failing the test if it has not ended within a bound (a failing case only).
fn join_within<T>(pass: std::thread::ScopedJoinHandle<'_, T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !pass.is_finished() {
        assert!(Instant::now() < deadline, "the pass never returned");
        std::thread::sleep(Duration::from_millis(5));
    }
    pass.join().unwrap()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn sync_host_pass_pushes_a_finished_meeting_within_the_limit_and_leaves_no_thread() {
    let env = relay();
    let (a, b) = pair_for_pass(&env.relay.url(), "sync-pass-done");
    let made = titled_meeting(&b.svc, "Invented pass meeting");
    let clock = earshot_proc::HandClock::default();
    let outcome = b.host.pass_within(&b.svc, PASS_LIMIT, &clock.awake());
    assert_eq!(outcome, PassOutcome::Done(Ok(())));
    assert!(!b.host.running(), "a pass starts no thread");
    assert!(!b.host.passing());
    assert!(
        last_success(&b).is_some(),
        "a completed pass records its success"
    );
    pull_once(&a);
    assert!(holds_meeting(&a.svc, made), "the meeting went out");
}

#[test]
fn sync_host_pass_runs_nothing_with_sync_off_or_unpaired() {
    let env = relay();
    let clock = earshot_proc::HandClock::default();
    // Never set up.
    let lone = computer("sync-pass-unpaired");
    assert_eq!(
        lone.host.pass_within(&lone.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Off
    );
    assert!(!lone.host.passing());
    // Paired, sync turned off.
    let (a, b) = pair_for_pass(&env.relay.url(), "sync-pass-off");
    let made = titled_meeting(&b.svc, "Invented quiet meeting");
    crate::sync::set_sync_on(&b.svc, false).unwrap();
    assert_eq!(
        b.host.pass_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Off
    );
    assert!(!b.host.passing());
    pull_once(&a);
    assert!(!holds_meeting(&a.svc, made), "nothing went out");
}

/// The limit comes first: the pass is told to stop and returns at once, the tick sends nothing
/// after the window (it stops at its next page), and the next start sends the rest.
#[test]
fn sync_host_pass_past_its_limit_stops_and_the_next_start_finishes_it() {
    let env = relay();
    let (a, b) = pair_for_pass(&env.relay.url(), "sync-pass-limit");
    let made = titled_meeting(&b.svc, "Invented long pass meeting");
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let entered_tx = std::sync::Mutex::new(entered_tx);
    b.host.in_pass_tick_for_test(Arc::new(move || {
        let _ = entered_tx.lock().unwrap().send(());
        let _ = released
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
    }));
    let clock = earshot_proc::HandClock::default();
    let awake = clock.awake();
    let outcome = std::thread::scope(|s| {
        let pass = s.spawn(|| b.host.pass_within(&b.svc, PASS_LIMIT, &awake));
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        // Time asleep does not count: the pass is still waiting.
        clock.sleep(Duration::from_secs(120));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!pass.is_finished(), "a sleep counted against the limit");
        clock.advance(PASS_LIMIT);
        join_within(pass)
    });
    assert_eq!(outcome, PassOutcome::LimitReached);
    // The tick is still held inside: the pass returned without waiting for it.
    assert!(b.host.passing());
    release.send(()).unwrap();
    wait_until("the stopped pass never ended", || !b.host.passing());
    // Its tick sent nothing after the stop (it was stopped before its first request), and a tick
    // cut short records no success and no problem.
    assert_eq!(last_success(&b), None);
    assert_eq!(
        crate::sync::sync_status(&b.svc.store()).unwrap().problem,
        None
    );
    pull_once(&a);
    assert!(
        !holds_meeting(&a.svc, made),
        "nothing went out after the stop"
    );
    // The next time the app is open.
    b.host.start_if_on(&b.svc);
    wait_until("the next start never sent the meeting", || {
        pull_once(&a);
        holds_meeting(&a.svc, made)
    });
    b.host.stop_thread_and_wait();
}

/// No second client ticks beside a running thread: it is asked for a tick instead. A thread
/// started while a pass runs tells the pass to stop, and its own tick sends the meeting.
#[test]
fn sync_host_pass_never_runs_beside_a_running_thread() {
    let env = relay();
    let (a, b) = pair_for_pass(&env.relay.url(), "sync-pass-thread");
    b.host.start_if_on(&b.svc);
    assert!(b.host.running());
    let clock = earshot_proc::HandClock::default();
    assert_eq!(
        b.host.pass_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::ThreadRunning
    );
    assert!(!b.host.passing());
    b.host.stop_thread_and_wait();

    // A pass held inside its tick, then a thread started.
    let made = titled_meeting(&b.svc, "Invented handed-over meeting");
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let entered_tx = std::sync::Mutex::new(entered_tx);
    b.host.in_pass_tick_for_test(Arc::new(move || {
        let _ = entered_tx.lock().unwrap().send(());
        let _ = released
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
    }));
    let awake = clock.awake();
    let outcome = std::thread::scope(|s| {
        let pass = s.spawn(|| b.host.pass_within(&b.svc, PASS_LIMIT, &awake));
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        // A second pass meanwhile starts nothing.
        assert_eq!(
            b.host.pass_within(&b.svc, PASS_LIMIT, &clock.awake()),
            PassOutcome::AlreadyPassing
        );
        b.host.start_if_on(&b.svc);
        assert!(b.host.running());
        release.send(()).unwrap();
        pass.join().unwrap()
    });
    assert_eq!(outcome, PassOutcome::TakenOver);
    wait_until("the thread never sent the meeting", || {
        pull_once(&a);
        holds_meeting(&a.svc, made)
    });
    b.host.stop_thread_and_wait();
}

/// The negative control (AGENTS M14): the same limit read on a clock that counts time asleep
/// stops at a sleep, which the awake clock does not.
#[test]
fn sync_host_pass_limit_on_a_wall_clock_counts_a_sleep() {
    let env = relay();
    let (_a, b) = pair_for_pass(&env.relay.url(), "sync-pass-wall");
    titled_meeting(&b.svc, "Invented wall clock meeting");
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let entered_tx = std::sync::Mutex::new(entered_tx);
    b.host.in_pass_tick_for_test(Arc::new(move || {
        let _ = entered_tx.lock().unwrap().send(());
        let _ = released
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
    }));
    let clock = earshot_proc::HandClock::default();
    let wall = clock.wall();
    let outcome = std::thread::scope(|s| {
        let pass = s.spawn(|| b.host.pass_within(&b.svc, PASS_LIMIT, &wall));
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        clock.sleep(PASS_LIMIT);
        join_within(pass)
    });
    assert_eq!(outcome, PassOutcome::LimitReached);
    release.send(()).unwrap();
    wait_until("the stopped pass never ended", || !b.host.passing());
}

// ---- T10.8vc: a bounded pass that runs the offload step ----

/// An offload host that counts the steps' scans (every scan asks it what it writes first) and the
/// hand-backs it is given, refusing each, or with `starts` answering each started and then doing
/// nothing (a continuation that ended without settling).
#[derive(Default)]
struct CountsSteps {
    scans: std::sync::atomic::AtomicUsize,
    handed: std::sync::atomic::AtomicUsize,
    starts: bool,
}

impl CountsSteps {
    fn scans(&self) -> usize {
        self.scans.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn handed(&self) -> usize {
        self.handed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl crate::offload::OffloadHost for CountsSteps {
    fn writing(&self) -> Vec<earshot_core::identity::EntityId> {
        self.scans.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Vec::new()
    }
    fn cancel_writing(&self, _request: earshot_core::identity::EntityId) {}
    fn continue_run(&self, _: crate::offload::WriteHere) -> crate::offload::ContinueAnswer {
        self.handed
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.starts {
            crate::offload::ContinueAnswer::Started
        } else {
            crate::offload::ContinueAnswer::Refused
        }
    }
    fn write_for(&self, _: earshot_core::model::SummaryRequest) {}
}

/// `c`'s offload host, counting.
fn counting(c: &Computer) -> Arc<CountsSteps> {
    let host = Arc::new(CountsSteps::default());
    c.host
        .set_offload_host(Arc::clone(&host) as Arc<dyn crate::offload::OffloadHost>);
    host
}

/// The pass that offloads runs the step after its tick; the plain pass (the pass after a
/// meeting, the control) runs none, though the same host is set.
#[test]
fn sync_host_pass_offloading_runs_the_step_and_the_plain_pass_does_not() {
    let env = relay();
    let (_a, b) = pair_for_pass(&env.relay.url(), "sync-pass-step");
    let host = counting(&b);
    let clock = earshot_proc::HandClock::default();
    assert_eq!(
        b.host.pass_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    assert_eq!(host.scans(), 0, "the plain pass runs no step");
    assert_eq!(
        b.host
            .pass_offloading_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    assert_eq!(host.scans(), 1, "the pass that offloads stepped once");
    assert!(!b.host.passing() && !b.host.running());
}

/// Sync off, or this device not set up: the pass that offloads sends nothing and runs no step.
/// The control: the same device with sync on steps.
#[test]
fn sync_host_pass_offloading_runs_no_step_with_sync_off_or_unpaired() {
    let env = relay();
    let clock = earshot_proc::HandClock::default();
    let lone = computer("sync-pass-step-unpaired");
    let lone_host = counting(&lone);
    assert_eq!(
        lone.host
            .pass_offloading_within(&lone.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Off
    );
    assert_eq!(lone_host.scans(), 0);
    let (_a, b) = pair_for_pass(&env.relay.url(), "sync-pass-step-off");
    let host = counting(&b);
    crate::sync::set_sync_on(&b.svc, false).unwrap();
    assert_eq!(
        b.host
            .pass_offloading_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Off
    );
    assert_eq!(host.scans(), 0, "sync off: no step");
    crate::sync::set_sync_on(&b.svc, true).unwrap();
    assert_eq!(
        b.host
            .pass_offloading_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    assert_eq!(host.scans(), 1, "the control: sync on, it steps");
}

/// A pass told to stop during its tick (here sync turned off) runs no step: the step looks at the
/// stop under the step lock. The control is the test above, where the same pass steps.
#[test]
fn sync_host_pass_offloading_told_to_stop_runs_no_step() {
    let env = relay();
    let (_a, b) = pair_for_pass(&env.relay.url(), "sync-pass-step-stop");
    let host = counting(&b);
    let b = Arc::new(b);
    let in_tick = Arc::downgrade(&b);
    b.host.in_pass_tick_for_test(Arc::new(move || {
        if let Some(b) = in_tick.upgrade() {
            b.host.stop_soon();
        }
    }));
    let clock = earshot_proc::HandClock::default();
    assert_eq!(
        b.host
            .pass_offloading_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::TakenOver
    );
    assert_eq!(host.scans(), 0, "a stopped pass runs no step");
}

/// The order inside the pass: tick, then step. A computer's decline that reaches this device only
/// through the pass's own tick is handed back by the same pass's step (a step before the tick
/// would find nothing to hand back).
#[test]
fn sync_host_pass_offloading_hands_back_a_decline_it_pulled() {
    let env = relay();
    let (a, b) = pair_for_pass(&env.relay.url(), "sync-pass-step-decline");
    let host = counting(&b);
    let clock = earshot_proc::HandClock::default();
    let m = crate::testutil::meeting(&b.svc, "Asked of the other computer", 81);
    let request = crate::offload::ask(&b.svc, m, a.svc.store().device())
        .unwrap()
        .expect("the request was written");
    // The request goes out; the other device, offering nothing, declines it and sends that.
    assert_eq!(
        b.host.pass_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    pull_once(&a);
    crate::offload::Offload::new()
        .step(&a.svc, &mut || None, &CountsSteps::default())
        .unwrap();
    pull_once(&a);
    let declined = |svc: &Services| {
        use earshot_core::model::SummaryRequestRepo;
        svc.store()
            .summary_requests()
            .unwrap()
            .into_iter()
            .any(|r| r.id == request && r.state == earshot_core::model::RequestState::Declined)
    };
    assert!(declined(&a.svc), "the other device declined");
    assert!(!declined(&b.svc), "not yet heard here");
    assert_eq!(
        b.host
            .pass_offloading_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    assert!(declined(&b.svc), "the pass's tick pulled the decline");
    assert_eq!(host.handed(), 1, "the same pass's step handed the run back");
}

/// Each pass steps with an offload state of its own: a hand-back whose continuation answered
/// started and then ended without settling the run is handed again by the next pass (with one
/// state kept for the process it never would be, however long the phone stays in the
/// background).
#[test]
fn sync_host_pass_offloading_hands_an_unsettled_run_back_again_at_the_next_pass() {
    let env = relay();
    let (a, b) = pair_for_pass(&env.relay.url(), "sync-pass-step-again");
    let host = Arc::new(CountsSteps {
        starts: true,
        ..CountsSteps::default()
    });
    b.host
        .set_offload_host(Arc::clone(&host) as Arc<dyn crate::offload::OffloadHost>);
    let clock = earshot_proc::HandClock::default();
    let m = crate::testutil::meeting(&b.svc, "Handed back and left", 83);
    crate::offload::ask(&b.svc, m, a.svc.store().device())
        .unwrap()
        .expect("the request was written");
    assert_eq!(
        b.host.pass_within(&b.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    pull_once(&a);
    crate::offload::Offload::new()
        .step(&a.svc, &mut || None, &CountsSteps::default())
        .unwrap();
    pull_once(&a);
    for pass in 1..=2 {
        assert_eq!(
            b.host
                .pass_offloading_within(&b.svc, PASS_LIMIT, &clock.awake()),
            PassOutcome::Done(Ok(()))
        );
        assert_eq!(host.handed(), pass, "pass {pass} handed it back");
    }
}

/// What the step writes goes out in the same pass: a request this device is asked, pulled by the
/// pass's tick and declined by its step (it offers nothing), reaches the asker with no later
/// tick here.
#[test]
fn sync_host_pass_offloading_sends_what_its_step_wrote() {
    let env = relay();
    let (a, b) = pair_for_pass(&env.relay.url(), "sync-pass-step-send");
    let _host = counting(&a);
    let clock = earshot_proc::HandClock::default();
    let m = crate::testutil::meeting(&b.svc, "Asked of the first computer", 82);
    let request = crate::offload::ask(&b.svc, m, a.svc.store().device())
        .unwrap()
        .expect("the request was written");
    pull_once(&b);
    assert_eq!(
        a.host
            .pass_offloading_within(&a.svc, PASS_LIMIT, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    assert_eq!(
        a.svc.store().outbox_len().unwrap(),
        0,
        "nothing left to send"
    );
    pull_once(&b);
    use earshot_core::model::SummaryRequestRepo;
    let seen = b
        .svc
        .store()
        .summary_requests()
        .unwrap()
        .into_iter()
        .find(|r| r.id == request)
        .unwrap();
    assert_eq!(seen.state, earshot_core::model::RequestState::Declined);
}

/// The calls that keep a vault, by name: only the checked join and set up, which hold the
/// lifecycle lock, and the worker (a headless device with no host) may call them.
const VAULT_KEEPERS: [&str; 2] = ["set_up_first_device", "join_with_code"];

/// Where [`VAULT_KEEPERS`] may be called in shipped code (T10.8l review).
const VAULT_KEEPER_CALLERS: [&str; 2] = [
    "crates/earshot-runtime/src/sync/host.rs",
    "crates/earshot-worker/src/worker.rs",
];

/// The one other shipped naming of [`VAULT_KEEPERS`]: the sync module's re-export
/// (`pub use setup::{..}`), the path the worker imports them through. It calls nothing.
const VAULT_KEEPER_REEXPORT: &str = "crates/earshot-runtime/src/sync/mod.rs";

/// The uses of `name` in `code` (shipped code: comments and literals blanked, test items
/// dropped): any naming of it as a whole identifier, a call, a path or a value, except its
/// declaration (`fn name`).
fn vault_keeper_uses(code: &str, name: &str) -> usize {
    uses_of(code, name, &["fn "])
}

/// The control: the matcher, on what the scan reads, sees a call placed after each kind of
/// test-only item exactly once; it counts a function value and an argument, and not a
/// declaration, a doc link or a longer name.
#[test]
fn sync_vault_keeper_scan_finds_a_use_after_test_items() {
    for name in VAULT_KEEPERS {
        let line = format!("let x = super::{name}(a, b);");
        for planted in crate::local::tests::after_test_items(&line) {
            assert_eq!(
                vault_keeper_uses(&shipped_code(&planted), name),
                1,
                "{planted}"
            );
        }
        for value in [
            format!("let f = sync::{name};\n"),
            format!("let r = codes.map({name});\n"),
        ] {
            assert_eq!(vault_keeper_uses(&shipped_code(&value), name), 1, "{value}");
        }
        let not_uses = format!("pub fn {name}(\n/// [`{name}`] or {name}(..)\nmy_{name}(x)\n");
        assert_eq!(
            vault_keeper_uses(&shipped_code(&not_uses), name),
            0,
            "{name}"
        );
    }
}

/// The scan reads only the files the shared walker reaches (`production_files`: module
/// declarations followed from each crate's `lib.rs` and `main.rs`, none under `#[cfg(test)]`),
/// so it asserts that both apps' page files, where a direct call would be, were among them.
#[test]
fn sync_vault_keepers_are_called_only_by_the_checked_calls_and_the_worker() {
    let root = workspace_root();
    let files = shipped_files(false);
    let rel = |f: &std::path::Path| {
        f.strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    };
    let mut found = Vec::new();
    for file in &files {
        let code = shipped_code(&std::fs::read_to_string(file).unwrap());
        for name in VAULT_KEEPERS {
            if vault_keeper_uses(&code, name) > 0 {
                found.push(format!("{}: {name}", rel(file)));
            }
        }
    }
    found.sort();
    // The scan reads the allowed callers too: the host calls both, the module re-exports both
    // and the worker joins.
    assert_eq!(
        found,
        [
            format!("{}: join_with_code", VAULT_KEEPER_CALLERS[0]),
            format!("{}: set_up_first_device", VAULT_KEEPER_CALLERS[0]),
            format!("{VAULT_KEEPER_REEXPORT}: join_with_code"),
            format!("{VAULT_KEEPER_REEXPORT}: set_up_first_device"),
            format!("{}: join_with_code", VAULT_KEEPER_CALLERS[1]),
        ],
        "join and set up go through SyncHost::join_unless_set_up / set_up_unless_set_up"
    );
    // The re-export file names each exactly once (its `pub use`), so a call added there fails.
    let reexport = files
        .iter()
        .find(|f| rel(f) == VAULT_KEEPER_REEXPORT)
        .expect("the sync module is scanned");
    let code = shipped_code(&std::fs::read_to_string(reexport).unwrap());
    for name in VAULT_KEEPERS {
        assert_eq!(
            vault_keeper_uses(&code, name),
            1,
            "{VAULT_KEEPER_REEXPORT} names {name} once"
        );
    }
    // And it read the desktop's and the phone's page code, where a direct call would be.
    for page in [
        "apps/desktop/src-tauri/src/sync_settings.rs",
        "apps/android/src-tauri/src/phone_sync.rs",
    ] {
        assert!(files.iter().any(|f| rel(f) == page), "{page} not scanned");
    }
}
