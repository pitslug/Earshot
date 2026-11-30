//! T10.8vb: Rust decides whether the background sync work is enqueued, at the state changes and
//! when the seam arrives (`crate::background_work`), through a recording fake of the Kotlin seam.
//! Every name holds `sync`.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::background_work::tests::Recorded;
use crate::background_work::{CANCEL_METHOD, SCHEDULE_METHOD, WorkSeam};
use crate::phone_shared::{OpenWith, Shared, background_pass};

/// How long a test waits for the store (a failing case only).
const STORE_WAIT: Duration = Duration::from_secs(30);

/// A recording seam attached to `sync`'s decisions.
fn recorded(sync: &PhoneSync) -> Arc<Recorded> {
    let seam = Arc::new(Recorded::default());
    assert!(sync.background_work().attach(Arc::clone(&seam) as _));
    seam
}

fn calls(seam: &Recorded) -> Vec<&'static str> {
    seam.0.lock().unwrap().clone()
}

/// Waits (bounded) until `seam` holds `n` calls: the open decides on a thread of its own.
fn calls_after(seam: &Recorded, n: usize) -> Vec<&'static str> {
    wait_for("the background work was never decided", || {
        calls(seam).len() >= n
    });
    calls(seam)
}

/// The production open of the store in `data`, counting the opens made in `opens`.
fn counted_open(data: PathBuf, opens: &Arc<AtomicUsize>) -> OpenWith {
    let opens = Arc::clone(opens);
    Arc::new(move || {
        opens.fetch_add(1, Ordering::SeqCst);
        crate::opener(Ok(data.clone()), crate::RECOVER)
    })
}

/// The shared state over the store in `data`, opened as production opens it; it opens once.
fn shared_over(data: PathBuf, sync: Arc<PhoneSync>) -> (Shared, Arc<AtomicUsize>) {
    let opens = Arc::new(AtomicUsize::new(0));
    let shared = Shared::new(
        counted_open(data.clone(), &opens),
        Some(data),
        Some(sync),
        None,
        crate::spawn_named,
    );
    (shared, opens)
}

#[test]
fn sync_background_work_is_scheduled_by_joining_and_cancelled_by_leaving() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone();
    let seam = recorded(&phone.sync);
    join(&phone.svc, &phone.sync, &url, computer.code()).unwrap();
    assert_eq!(calls(&seam), [SCHEDULE_METHOD], "joining schedules at once");
    remove(&phone.svc, &phone.sync).unwrap();
    assert_eq!(
        calls(&seam),
        [SCHEDULE_METHOD, CANCEL_METHOD],
        "leaving cancels"
    );
}

#[test]
fn sync_background_work_stays_scheduled_when_leaving_fails() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone();
    let seam = recorded(&phone.sync);
    join(&phone.svc, &phone.sync, &url, computer.code()).unwrap();
    drop(env);
    assert!(remove(&phone.svc, &phone.sync).is_err());
    // Still paired with sync on: the refresh after the failed removal schedules (KEEP) again.
    assert_eq!(calls(&seam), [SCHEDULE_METHOD, SCHEDULE_METHOD]);
}

/// `phone`'s store closed and a new process's sync host over the same paired vault (nothing
/// decided yet in it), with the data folder for a production open.
fn parts(phone: Phone) -> (Arc<PhoneSync>, TempDir) {
    let Phone {
        svc,
        sync,
        vault,
        _dir: dir,
    } = phone;
    drop(svc);
    drop(sync);
    let fresh = PhoneSync::with_timing(vault as Arc<dyn SyncVault>, quick());
    (Arc::new(fresh), dir)
}

/// The calls the store's open makes for `phone`'s state, the seam attached first.
fn calls_at_open(phone: Phone) -> Vec<&'static str> {
    let (sync, dir) = parts(phone);
    let seam = recorded(&sync);
    let (shared, opens) = shared_over(dir.0.join("data"), Arc::clone(&sync));
    shared.slot.services(STORE_WAIT).unwrap();
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    calls_after(&seam, 1)
}

#[test]
fn sync_background_work_follows_the_state_when_the_store_opens() {
    let env = relay();
    // Paired with sync on: the open schedules.
    let (_computer, paired) = joined_through(&env, None);
    assert_eq!(calls_at_open(paired), [SCHEDULE_METHOD]);
    // Paired with sync turned off (by any path): the open cancels.
    let other_env = relay();
    let (_other, off) = joined_through(&other_env, None);
    earshot_runtime::sync::set_sync_on(&off.svc, false).unwrap();
    assert_eq!(calls_at_open(off), [CANCEL_METHOD]);
    // Not paired: the open cancels.
    assert_eq!(calls_at_open(phone()), [CANCEL_METHOD]);
}

/// The seam arriving after the store opened (the screen: Tauri's setup opens the store before
/// `MainActivity.onCreate` reaches `BackgroundSync.start`) reads the state afresh and schedules a
/// paired phone with sync on.
#[test]
fn sync_background_work_is_decided_when_the_seam_arrives_after_the_open() {
    let env = relay();
    let (_computer, paired) = joined_through(&env, None);
    let (sync, dir) = parts(paired);
    let (shared, opens) = shared_over(dir.0.join("data"), Arc::clone(&sync));
    shared.slot.services(STORE_WAIT).unwrap();
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    // The open's own decision found no seam and called nothing; wait until it has read.
    wait_for("the open never read the state", || {
        sync.background_work().after_attach().is_some()
    });
    let seam = recorded(&sync);
    assert!(calls(&seam).is_empty());
    assert_eq!(sync.background_work().after_attach(), Some(true));
    assert_eq!(calls(&seam), [SCHEDULE_METHOD]);
}

/// A seam whose schedule waits on a gate, telling a channel it was entered.
struct Gated {
    entered: Mutex<std::sync::mpsc::Sender<()>>,
    gate: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl WorkSeam for Gated {
    fn schedule(&self) -> bool {
        let _ = self.entered.lock().unwrap().send(());
        let _ = self.gate.lock().unwrap().recv();
        true
    }
    fn cancel(&self) -> bool {
        true
    }
}

/// The store is in its slot while the decision after the open is still stuck in the seam (a
/// Keystore or JNI call that stalls never leaves the store opening for the screen).
#[test]
fn sync_background_work_never_holds_the_store_open() {
    let env = relay();
    let (_computer, paired) = joined_through(&env, None);
    let (sync, dir) = parts(paired);
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    assert!(sync.background_work().attach(Arc::new(Gated {
        entered: Mutex::new(entered_tx),
        gate: Mutex::new(gate),
    })));
    let (shared, _opens) = shared_over(dir.0.join("data"), Arc::clone(&sync));
    entered
        .recv_timeout(STORE_WAIT)
        .expect("the open's decision reached the seam");
    // The decision is held in the seam now; the store is already in its slot.
    assert!(shared.slot.services(STORE_WAIT).is_ok());
    release.send(()).unwrap();
}

/// A failed open opened again by the next entry decides again too.
#[test]
fn sync_background_work_is_decided_by_a_reopen() {
    let fresh = TempDir::new("background-reopen");
    let sync = phone_host_for_background();
    let seam = recorded(&sync);
    let opens = Arc::new(AtomicUsize::new(0));
    let fail_first = Arc::new(AtomicUsize::new(0));
    let production = counted_open(fresh.0.join("data"), &opens);
    let open: OpenWith = {
        let fail_first = Arc::clone(&fail_first);
        Arc::new(move || {
            if fail_first.fetch_add(1, Ordering::SeqCst) == 0 {
                Box::new(|| Err(crate::data_folder_error(None)))
            } else {
                production()
            }
        })
    };
    let shared = Shared::new(
        open,
        Some(fresh.0.join("data")),
        Some(Arc::clone(&sync)),
        None,
        crate::spawn_named,
    );
    assert!(shared.slot.services(STORE_WAIT).is_err());
    assert!(calls(&seam).is_empty(), "a failed open decides nothing");
    assert!(shared.reopen_if_failed());
    shared.slot.services(STORE_WAIT).unwrap();
    assert_eq!(
        opens.load(Ordering::SeqCst),
        1,
        "the second open is the production one"
    );
    assert_eq!(fail_first.load(Ordering::SeqCst), 2);
    assert_eq!(
        calls_after(&seam, 1),
        [CANCEL_METHOD],
        "unpaired: the reopen cancels"
    );
}

/// The old race (T10.8vb review): a background pass that reads "off" never cancels anything, so
/// one that read off just before the phone joined cannot undo the join's schedule.
#[test]
fn sync_background_pass_that_reads_off_cancels_nothing() {
    let fresh = TempDir::new("background-race");
    let sync = phone_host_for_background();
    let seam = recorded(&sync);
    let (shared, opens) = shared_over(fresh.0.join("data"), Arc::clone(&sync));
    let svc = shared.slot.services(STORE_WAIT).unwrap();
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    let after_open = calls_after(&seam, 1);
    assert_eq!(after_open, [CANCEL_METHOD]);
    assert_eq!(background_pass(&shared, STORE_WAIT), Background::Off);
    assert_eq!(calls(&seam), after_open, "the pass made no call");
    // Joining then schedules, and a pass reading off from before the join changes nothing.
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    join(&svc, &sync, &url, computer.code()).unwrap();
    assert_eq!(calls(&seam), [CANCEL_METHOD, SCHEDULE_METHOD]);
    let cleaning = crate::finish_meeting::Cleaning::default();
    let _ = sync.pass_in_background(&svc, &cleaning);
    assert_eq!(
        calls(&seam).last(),
        Some(&SCHEDULE_METHOD),
        "the last call is the join's schedule"
    );
    sync.close(CLOSE_WAIT);
}

/// A phone host over a fresh fake Keystore (not paired).
fn phone_host_for_background() -> Arc<PhoneSync> {
    let vault = Arc::new(KeystoreVault::new(Secrets::new(MemoryKeystore::default())));
    Arc::new(PhoneSync::with_timing(vault as Arc<dyn SyncVault>, quick()))
}
