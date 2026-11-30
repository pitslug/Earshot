//! The tick's own stop rules, against the real relay in process (T10.8g review). Every name
//! holds `sync` (`cargo test -p earshot-runtime --lib sync`).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use earshot_sync_server::{Config, LocalRelay, Relay};

use super::*;
use crate::sync::{MemoryVault, RepairStart, RepairStep, repair_step, start_repair};
use crate::testutil::TempDir;

const SECRET: &str = "an-invented-setup-secret-for-tests";

/// A relay and a device set up as its vault's first device, with one meeting queued.
struct Set {
    _relay: LocalRelay,
    svc: Services,
    vault: Arc<MemoryVault>,
    _dirs: (TempDir, TempDir),
}

fn set_up(tag: &str) -> Set {
    let relay_dir = TempDir::new(&format!("{tag}-relay"));
    let relay = LocalRelay::start(
        Relay::open(&Config {
            setup_secret: SECRET.into(),
            data: relay_dir.0.join("relay"),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .unwrap(),
    )
    .unwrap();
    let dir = TempDir::new(tag);
    let (svc, _clock) = crate::testutil::services(&dir);
    let vault = Arc::new(MemoryVault::default());
    crate::sync::set_up_first_device(&svc, &*vault, &relay.url(), SECRET).unwrap();
    queue_a_meeting(&svc);
    Set {
        _relay: relay,
        svc,
        vault,
        _dirs: (relay_dir, dir),
    }
}

fn queue_a_meeting(svc: &Services) {
    use earshot_core::model::{Meeting, MeetingRepo, Stamp};
    use earshot_core::prompt::Template;
    use rand_chacha::ChaCha8Rng;
    use rand_core::SeedableRng;
    let clock = Arc::clone(&svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(97);
    let mut db = svc.store();
    let (store, hlc) = db.parts();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    let mut m = Meeting::new(
        "Invented engine meeting",
        1_800_000_000_000,
        600,
        Template::General,
        &mut stamp,
    );
    // A finished meeting: one recorded here without a duration is not sent (T10.8h2).
    m.duration_ms = Some(60_000);
    store.put_meeting(m).unwrap();
}

fn client_of(set: &Set) -> SyncClient {
    SyncClient::new(
        set.svc.clone(),
        Arc::clone(&set.vault) as Arc<dyn SyncVault>,
    )
    .unwrap()
}

/// The ids queued to send.
fn queued(svc: &Services) -> Vec<EntityId> {
    let kinds = sync_settings(&svc.store()).unwrap().kinds();
    svc.guarded_read()
        .read()
        .outbox_page_only(PUSH_PAGE, &[], kinds, None)
        .unwrap()
        .rows
        .iter()
        .map(SyncedRow::id)
        .collect()
}

/// One sealed batch of the first queued row, as the push builds it.
fn one_batch(
    set: &Set,
) -> (
    Vec<(&'static str, EntityId, WireRow)>,
    crate::sync::DeviceToken,
) {
    let secrets = set.vault.load().unwrap().unwrap();
    let keys = secrets.key.keys();
    let kinds = sync_settings(&set.svc.store()).unwrap().kinds();
    let page = set
        .svc
        .guarded_read()
        .read()
        .outbox_page_only(1, &[], kinds, None)
        .unwrap();
    let row = page.rows.first().expect("a queued row");
    let sealed = seal(&keys, row).unwrap();
    (
        vec![(row.table(), row.id(), wire_row(sealed))],
        secrets.token,
    )
}

/// The per-send check: a stopped client sends no batch, even one already built (the only guard
/// for a stop between batches of one page; a stop that still leaves time has no request limit
/// to catch it), and the batch's row stays queued.
#[test]
fn sync_a_stopped_client_sends_no_batch_and_its_row_stays_queued() {
    let set = set_up("sync-engine-send");
    let client = client_of(&set);
    let (batch, token) = one_batch(&set);
    let id = batch[0].1;
    client.stop_flag().store(true, Ordering::SeqCst);
    let mut sent = Vec::new();
    let mut report = TickReport::default();
    let outcome = client.send(&token, batch, &mut sent, &mut report);
    assert!(outcome.is_ok(), "{outcome:?}");
    assert!(
        client.audit_log().entries().is_empty(),
        "no request was made"
    );
    assert!(sent.is_empty());
    assert_eq!(report.pushed, 0);
    assert!(queued(&set.svc).contains(&id), "the row is still queued");
    // The control: the same batch from a client not stopped goes out.
    let (batch, token) = one_batch(&set);
    let going = client_of(&set);
    going
        .send(&token, batch, &mut Vec::new(), &mut TickReport::default())
        .unwrap();
    assert_eq!(going.audit_log().entries().len(), 1);
    assert!(!queued(&set.svc).contains(&id), "the control sent it");
}

/// A tick stopped after its last page (its pull read the relay to the end) ends no Repair: only a
/// tick that completed may. The control: the same tick not stopped ends it.
#[test]
fn sync_a_tick_stopped_after_its_last_page_ends_no_repair() {
    let set = set_up("sync-engine-repair");
    assert_eq!(start_repair(&set.svc).unwrap(), RepairStart::Started);
    let client = client_of(&set);
    let stop = client.stop_flag();
    let client =
        client.with_before_extra_push(Arc::new(move || stop.store(true, Ordering::SeqCst)));
    let report = client.tick().unwrap();
    assert!(report.pull_complete, "the pull read the relay to its end");
    assert!(!report.repair_ended);
    assert_eq!(
        repair_step(&set.svc).unwrap(),
        Some(RepairStep::Reading),
        "the stopped tick left the Repair running"
    );
    // The control.
    let report = client_of(&set).tick().unwrap();
    assert!(report.repair_ended);
    assert_eq!(repair_step(&set.svc).unwrap(), None);
}
