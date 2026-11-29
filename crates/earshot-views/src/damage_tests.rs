//! T10.8e2: the damage scans moved here from the desktop build without the engines and tell the
//! app's own event type, made from a [`DamageState`]; failures come back as [`DamageError`] for
//! each app to word. The gate's rules stay pinned by the desktop's `damage_tests.rs`, unchanged.
//! Names are invented; each test states its control.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use earshot_runtime::sync::{MemoryVault, SyncHost};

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

type Jobs = Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>;
type Events = Arc<Mutex<Vec<AppEvent>>>;

/// Scans over `svc` whose jobs are held for the test to run, its events recorded.
fn held_scans(svc: &Services) -> (Arc<Scans<AppEvent>>, Jobs, Events) {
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

/// Repair needs sync on (the runtime's `start_repair` rule): with sync never set up it is
/// refused as [`DamageError::SyncOff`] for the app to word, and nothing starts. Control: Details
/// over the same store answers, saying Repair is not offered.
#[test]
fn damage_repair_with_sync_off_is_the_apps_to_word() {
    let dir = TempDir::new("damage-shared-sync-off");
    let svc = services(&dir);
    let (scans, jobs, _) = held_scans(&svc);
    let host = SyncHost::new(Arc::new(MemoryVault::default()));
    assert_eq!(repair(&scans, &host), Err(DamageError::SyncOff));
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
}
