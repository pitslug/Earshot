//! T10.8vb: Rust decides whether the background sync work is enqueued, at the state changes
//! (`crate::background_work`), through a recording fake of the Kotlin seam. Every name holds
//! `sync`.

use std::sync::atomic::AtomicUsize;

use super::*;
use crate::background_work::tests::Recorded;
use crate::background_work::{CANCEL_METHOD, SCHEDULE_METHOD};
use crate::phone_shared::{Shared, background_pass};

/// How long a test waits for the store (a failing case only).
const STORE_WAIT: Duration = Duration::from_secs(30);

/// A recording seam attached to `sync`'s decisions.
fn recorded(sync: &PhoneSync) -> Arc<Recorded> {
    let seam = Arc::new(Recorded::default());
    sync.background_work().attach(Arc::clone(&seam) as _);
    seam
}

fn calls(seam: &Recorded) -> Vec<&'static str> {
    seam.0.lock().unwrap().clone()
}

/// The shared state over the store in `data`, opened as production opens it.
fn shared_over(data: PathBuf, sync: Arc<PhoneSync>) -> Shared {
    let opens = Arc::new(AtomicUsize::new(0));
    let root = data.clone();
    Shared::new(
        Arc::new(move || {
            opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            crate::opener(Ok(root.clone()), crate::RECOVER)
        }),
        Some(data),
        Some(sync),
        None,
        crate::spawn_named,
    )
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

/// The calls the store's open makes for `phone`'s state (its own store closed first, then opened
/// as production opens it, with a recording seam).
fn calls_at_open(phone: Phone) -> Vec<&'static str> {
    let Phone {
        svc,
        sync,
        vault: _vault,
        _dir: dir,
    } = phone;
    drop(svc);
    let sync = Arc::new(sync);
    let seam = recorded(&sync);
    let shared = shared_over(dir.0.join("data"), Arc::clone(&sync));
    shared.slot.services(STORE_WAIT).unwrap();
    calls(&seam)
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
/// The old race (T10.8vb review): a background pass that reads "off" never cancels anything, so
/// one that read off just before the phone joined cannot undo the join's schedule.
#[test]
fn sync_background_pass_that_reads_off_cancels_nothing() {
    let fresh = TempDir::new("background-race");
    let sync = phone_host_for_background();
    let seam = recorded(&sync);
    let shared = shared_over(fresh.0.join("data"), Arc::clone(&sync));
    let svc = shared.slot.services(STORE_WAIT).unwrap();
    let after_open = calls(&seam);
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
