//! T10.8e2: the damage scans moved here from the desktop build without the engines and tell the
//! app's own event type, made from a [`DamageState`]; failures come back as [`DamageError`] for
//! each app to word. The gate's own tests moved here unchanged from the desktop's
//! `damage_tests.rs` (T10.8e2a review), so linux-check runs them; the tests that need the
//! desktop's routes and copy stay there. Names are invented; each test states its control.

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use earshot_runtime::sync::{MemoryVault, SyncHost, SyncVault, TickDamage};

use super::*;
use crate::testutil::{TempDir, services};

/// An app's own event, as the phone or the desktop would define it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AppEvent(bool);

impl From<DamageState> for AppEvent {
    fn from(s: DamageState) -> Self {
        Self(s.shown)
    }
}

/// The scans as an app holds them: with its own event.
type Scans = super::Scans<AppEvent>;

type Jobs = Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>;
type Events = Arc<Mutex<Vec<AppEvent>>>;

/// Scans over `svc` whose jobs are held for the test to run, its events recorded.
fn held_scans(svc: &Services) -> (Arc<Scans>, Jobs, Events) {
    let jobs: Jobs = Arc::default();
    let events: Events = Arc::default();
    let (j, e) = (Arc::clone(&jobs), Arc::clone(&events));
    let scans = Scans::new(
        svc.clone(),
        Arc::new(|| Duration::from_secs(1_000)),
        Arc::new(move |job| {
            j.lock().unwrap().push(job);
            true
        }),
        Arc::new(move |ev| e.lock().unwrap().push(ev)),
    );
    (scans, jobs, events)
}

fn run(jobs: &Jobs) {
    loop {
        let next = jobs.lock().unwrap().pop();
        match next {
            Some(job) => job(),
            None => return,
        }
    }
}

fn damage_a_folder(dir: &TempDir, svc: &Services) {
    let id = earshot_runtime::folders::create(svc, "Invented folder").unwrap();
    let c = rusqlite::Connection::open(dir.0.join("data").join("earshot.db")).unwrap();
    let changed = c
        .execute(
            "UPDATE folder SET name = CAST(X'FF00FE' AS TEXT) WHERE id = ?1",
            rusqlite::params![id.as_uuid().as_bytes().to_vec()],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

/// A scan tells the app's own event: the banner shows once a damaged row is found. Control: the
/// same scan over a store with no damage tells a hidden banner.
#[test]
fn damage_scans_tell_the_apps_own_event() {
    for damaged in [true, false] {
        let dir = TempDir::new("damage-shared-event");
        let svc = services(&dir);
        if damaged {
            damage_a_folder(&dir, &svc);
        }
        let (scans, jobs, events) = held_scans(&svc);
        scans.scan_soon();
        run(&jobs);
        assert_eq!(*events.lock().unwrap(), [AppEvent(damaged)]);
        assert_eq!(
            scans
                .figures_for_test()
                .of_for_test(Scope::MeetingsAndFolders),
            u64::from(damaged)
        );
        assert_eq!(banner(&scans), Ok(damaged));
    }
}

/// Repair needs sync set up and on: with sync never set up it is refused as
/// [`DamageError::SyncOff`] for the app to word, and nothing starts, also with the sync setting on
/// and no vault key (the view's check, which the runtime's `start_repair` alone would pass).
/// Control: Details over the same store answers, saying Repair is not offered, and the runtime's
/// own rule then arms (the check above is what refused).
#[test]
fn damage_repair_with_sync_off_is_the_apps_to_word() {
    let dir = TempDir::new("damage-shared-sync-off");
    let svc = services(&dir);
    let (scans, jobs, _) = held_scans(&svc);
    let host = SyncHost::new(Arc::new(MemoryVault::default()));
    assert_eq!(repair(&scans, &host, |_| {}), Err(DamageError::SyncOff));
    assert!(
        earshot_runtime::sync::repair_progress(&svc)
            .unwrap()
            .is_none()
    );
    // The sync setting on but never set up (no key or token in the vault): the view's check
    // refuses it, though the runtime's own rule (sync on) would arm.
    earshot_runtime::sync::set_sync_on(&svc, true).unwrap();
    assert!(!crate::sync::view(&svc, &host).unwrap().set_up);
    assert_eq!(repair(&scans, &host, |_| {}), Err(DamageError::SyncOff));
    assert!(
        earshot_runtime::sync::repair_progress(&svc)
            .unwrap()
            .is_none()
    );
    let view = std::thread::scope(|s| {
        let h = s.spawn(|| details(&scans, &host));
        while !h.is_finished() {
            run(&jobs);
            std::thread::yield_now();
        }
        h.join().unwrap()
    })
    .unwrap();
    assert!(!view.sync_repairs);
    assert_eq!(view.repair, RepairView::Idle);
    assert_eq!(
        earshot_runtime::sync::start_repair(&svc).unwrap(),
        RepairStart::Started
    );
}

// ---- the gate and the scans (moved unchanged from the desktop's damage_tests.rs) ----

/// Requests within the debounce run one scan; a request during a scan runs one more after it,
/// after the debounce; a forced scan waits only for one running, then starts at once. Control: a
/// request after the debounce starts at once, and with no request nothing starts.
#[test]
fn damaged_gate_debounces_and_never_overlaps() {
    let t = |s: u64| Duration::from_secs(s);
    let mut g = Gate::default();
    assert_eq!(g.request(t(0)), Start::Now);
    assert_eq!(g.request(t(1)), Start::None, "one runs: one more after it");
    assert_eq!(
        g.finished(t(2)),
        Start::At(t(30)),
        "an unforced one more waits for the debounce"
    );
    assert_eq!(g.request(t(3)), Start::None, "already due");
    assert_eq!(g.due(t(30), t(30)), Start::Now);
    assert_eq!(g.finished(t(31)), Start::None, "nothing more asked");
    // Control: a request after the debounce starts at once.
    assert_eq!(g.request(t(61)), Start::Now);
    assert_eq!(g.finished(t(62)), Start::None);
    // A forced scan ignores the debounce but not a running scan...
    assert_eq!(g.force(t(63)), Start::Now);
    assert!(g.running_for_test());
    // ...and one forced while a scan runs starts the moment it ends, debounce or not (17.7).
    assert_eq!(g.force(t(64)), Start::None, "a forced scan never overlaps");
    assert_eq!(g.finished(t(65)), Start::Now);
    assert_eq!(g.finished(t(66)), Start::None);
}

/// Advisory 1: a waiter that asks for one more scan while the scan being started cannot start
/// (it arrives between the start and the refusal) is answered, never left waiting: both return
/// `internal`. Control: when the scan starts, both get answers.
#[test]
fn damaged_waiters_of_a_scan_that_cannot_start_all_return() {
    for refuse in [true, false] {
        let dir = TempDir::new("damaged-two-waiters");
        let svc = services(&dir);
        let jobs: Jobs = Arc::default();
        let j = Arc::clone(&jobs);
        let me: Arc<std::sync::OnceLock<Weak<Scans>>> = Arc::default();
        let me2 = Arc::clone(&me);
        let (tx, rx) = std::sync::mpsc::channel();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let scans = Scans::new(
            svc.clone(),
            Arc::new(|| Duration::from_secs(1_000)),
            Arc::new(move |job| {
                let first = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                if first {
                    // A second waiter arrives in the window between the start and the answer.
                    let scans = me2.get().and_then(Weak::upgrade).unwrap();
                    let tx = tx.clone();
                    let waiter = Arc::clone(&scans);
                    std::thread::spawn(move || {
                        let _ = tx.send(waiter.scan_and_wait().map(|_| ()));
                    });
                    while !scans.gate_for_test().again_for_test() {
                        std::thread::yield_now();
                    }
                    if refuse {
                        return false;
                    }
                }
                j.lock().unwrap().push(job);
                true
            }),
            Arc::new(|_| {}),
        );
        me.set(Arc::downgrade(&scans)).unwrap();
        let (first, second) = std::thread::scope(|s| {
            let first = s.spawn(|| scans.scan_and_wait().map(|_| ()));
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            let mut second = None;
            while second.is_none() || !first.is_finished() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "a waiter was left waiting"
                );
                let next = jobs.lock().unwrap().pop();
                if let Some(job) = next {
                    job();
                }
                if second.is_none() {
                    second = rx.try_recv().ok();
                }
                std::thread::yield_now();
            }
            (first.join().unwrap(), second.unwrap())
        });
        assert_eq!(first.is_err(), refuse, "{first:?}");
        assert_eq!(second.is_err(), refuse, "{second:?}");
        assert!(!scans.gate_for_test().running_for_test());
    }
}

/// Advisory 2: a due request whose sleeper cannot start drops only that request; a scan running
/// meanwhile keeps the gate (no second scan overlaps it). Control: the gate is free once that
/// scan finishes.
#[test]
fn damaged_a_sleeper_that_cannot_start_never_frees_a_running_scan() {
    let mut g = Gate::default();
    let t = |s: u64| Duration::from_secs(s);
    assert_eq!(g.request(t(0)), Start::Now);
    assert_eq!(g.finished(t(1)), Start::None);
    assert_eq!(g.request(t(2)), Start::At(t(30)));
    // A forced scan runs meanwhile, then the sleeper for 30 s fails to start.
    assert_eq!(g.force(t(3)), Start::Now);
    g.due_not_started(t(30));
    assert!(g.running_for_test(), "the running scan keeps the gate");
    assert_eq!(g.request(t(4)), Start::None, "no second scan overlaps it");
    assert_eq!(g.finished(t(5)), Start::At(t(33)));
}

/// Advisory 3: a due request taken over by a forced scan is stale: its sleeper starts nothing.
/// Control: a due that was not taken over starts its scan.
#[test]
fn damaged_a_stale_due_starts_nothing() {
    let t = |s: u64| Duration::from_secs(s);
    let mut g = Gate::default();
    assert_eq!(g.request(t(0)), Start::Now);
    assert_eq!(g.finished(t(1)), Start::None);
    assert_eq!(g.request(t(2)), Start::At(t(30)));
    // A forced scan starts in its place and takes the due over.
    assert_eq!(g.force(t(3)), Start::Now);
    assert_eq!(g.finished(t(4)), Start::None);
    assert_eq!(g.due(t(30), t(30)), Start::None, "stale");
    // Control: a due nothing took over starts its scan.
    assert_eq!(g.request(t(5)), Start::At(t(33)));
    assert_eq!(g.due(t(33), t(33)), Start::Now);
}

/// Sync set up (a key and token in the vault) and on, as a paired device has it.
fn sync_set_up(svc: &Services) -> SyncHost {
    let vault = Arc::new(MemoryVault::default());
    vault
        .save(
            &earshot_runtime::sync::VaultKey::generate().unwrap(),
            &earshot_runtime::sync::DeviceToken::new("an-invented-token".into()),
        )
        .unwrap();
    earshot_runtime::sync::set_sync_on(svc, true).unwrap();
    SyncHost::new(vault)
}

/// B2 (moved from the desktop's damage tests in T10.8e2b, over the runtime's host): a scan
/// already running when the Repair ends is not the closing scan; the closing one is the next to
/// start. Control: the closing scan, once it runs, closes it with what is left.
#[test]
fn damaged_a_scan_in_flight_when_a_repair_ends_does_not_close_it() {
    let dir = TempDir::new("damaged-closing-in-flight");
    let svc = services(&dir);
    let m = earshot_views_testkit::call_meeting(&svc, 47).meeting;
    let (scans, jobs, _) = held_scans(&svc);
    let sync = sync_set_up(&svc);
    repair(&scans, &sync, |_| {}).unwrap();
    // A scan starts (held) while the meeting row is damaged.
    let c = rusqlite::Connection::open(dir.0.join("data").join("earshot.db")).unwrap();
    let changed = c
        .execute(
            "UPDATE meeting SET template = 'invented-word' WHERE id = ?1",
            rusqlite::params![m.as_uuid().as_bytes().to_vec()],
        )
        .unwrap();
    assert_eq!(changed, 1);
    scans.scan_soon();
    assert_eq!(jobs.lock().unwrap().len(), 1, "the scan is in flight");
    // The Repair ends while that scan is still in flight.
    svc.store()
        .delete_local_value(earshot_runtime::sync::DAMAGE_REPAIR_KEY)
        .unwrap();
    scans.heard_tick(&TickDamage {
        damaged: 0,
        repair_ended: true,
    });
    // Run only the scan that started before the end: it does not close the Repair.
    let first = jobs.lock().unwrap().remove(0);
    first();
    assert_eq!(scans.repair_view(&sync), RepairView::Idle);
    // The closing scan, forced, starts at once after it and closes it with what is left.
    run(&jobs);
    assert_eq!(
        scans.repair_view(&sync),
        RepairView::Done {
            left: DamageCountsView {
                meetings: 1,
                ..DamageCountsView::default()
            }
        }
    );
}

/// Repair's tick (the app's way of asking its sync thread for a tick) runs exactly once, after
/// the Repair started, and never on a refusal. Controls: sync off (refused `SyncOff`) and a
/// second press while it runs (refused `Busy`) leave the count where it was.
#[test]
fn damage_repair_ticks_once_after_it_starts_and_never_on_a_refusal() {
    let dir = TempDir::new("damage-shared-tick");
    let svc = services(&dir);
    let (scans, _, _) = held_scans(&svc);
    let ticks = std::cell::Cell::new(0);
    let off = SyncHost::new(Arc::new(MemoryVault::default()));
    assert_eq!(
        repair(&scans, &off, |_| ticks.set(ticks.get() + 1)),
        Err(DamageError::SyncOff)
    );
    assert_eq!(ticks.get(), 0, "no tick on SyncOff");
    let sync = sync_set_up(&svc);
    repair(&scans, &sync, |_| {
        // The tick follows the start: the Repair is armed when it runs.
        assert!(
            earshot_runtime::sync::repair_progress(&svc)
                .unwrap()
                .is_some()
        );
        ticks.set(ticks.get() + 1);
    })
    .unwrap();
    assert_eq!(ticks.get(), 1);
    assert_eq!(
        repair(&scans, &sync, |_| ticks.set(ticks.get() + 1)),
        Err(DamageError::Busy)
    );
    assert_eq!(ticks.get(), 1, "no tick on Busy");
}
