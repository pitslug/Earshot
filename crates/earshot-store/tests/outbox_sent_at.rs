//! T10.9d: migration 12, when a summary request left the outbox, kept with its outbox row
//! (`cargo test -p earshot-store sent_at`). Every name is invented.

mod common;

use std::path::PathBuf;

use common::TempDir;
use earshot_core::identity::{DeviceId, EntityId, HlcTimestamp, ManualClock, SyncMeta};
use earshot_core::model::{Meeting, MeetingRepo, RequestState, SummaryRequest, SummaryRequestRepo};
use earshot_core::prompt::Template;
use earshot_store::{ApplyRules, Incoming, SCHEMA_VERSION, Store, SyncKinds, SyncedRow};

const ASKER: DeviceId = DeviceId::from_bytes([0x11; 16]);
const TARGET: DeviceId = DeviceId::from_bytes([0x22; 16]);
const T0: u64 = 1_800_000_000_000;

fn id(n: u8) -> EntityId {
    EntityId::from_bytes([0x01, 0x90, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, n, 3])
}

fn at(wall_ms: u64, node: DeviceId) -> HlcTimestamp {
    HlcTimestamp {
        wall_ms,
        logical: 0,
        node,
    }
}

fn meeting(n: u8) -> Meeting {
    let stamp = at(T0, ASKER);
    Meeting {
        id: id(n),
        meta: SyncMeta {
            created_at: stamp,
            updated_at: stamp,
            deleted: false,
            origin_device_id: ASKER,
        },
        title: "Invented planning".into(),
        started_unix_ms: T0,
        utc_offset_minutes: 600,
        duration_ms: Some(60_000),
        tags: Vec::new(),
        template: Template::General,
        folder_id: None,
        summary_kept_local: false,
    }
}

fn request(n: u8, state: RequestState, updated: HlcTimestamp) -> SummaryRequest {
    SummaryRequest {
        id: id(n),
        meta: SyncMeta {
            created_at: at(T0 + 1, ASKER),
            updated_at: updated,
            deleted: false,
            origin_device_id: ASKER,
        },
        meeting_id: id(5),
        target_device: TARGET,
        asking_device: ASKER,
        segment_count: 40,
        state,
        reason: String::new(),
    }
}

fn incoming(seq: u64, row: SyncedRow) -> Incoming {
    let stamp = row.meta().updated_at;
    let mut key = [0u8; 16];
    key.copy_from_slice(&row.id().as_uuid().as_bytes()[..]);
    key[0] ^= 0xFF;
    Incoming {
        key,
        seq,
        stamp,
        body: vec![0x5A; 32],
        entity: Some(row.table().into()),
        row: Some(row),
    }
}

/// A store on disk with a meeting (`id(5)`), the asker's device.
struct Env {
    store: Store,
    clock: ManualClock,
    path: PathBuf,
    _dir: TempDir,
}

fn env(name: &str) -> Env {
    let dir = TempDir::new(name);
    let path = dir.path().join("earshot.db");
    let mut store = Store::open(&path).unwrap();
    store.put_meeting(meeting(5)).unwrap();
    Env {
        store,
        clock: ManualClock::new(T0 + 60_000),
        path,
        _dir: dir,
    }
}

impl Env {
    fn apply(&mut self, page: &[Incoming]) -> earshot_store::Applied {
        let mut hlc = self.store.hlc(ASKER).unwrap();
        let rules = ApplyRules {
            kinds: SyncKinds::ALL,
            leased: &|_| false,
            now_ms: T0 + 60_000,
            after: None,
        };
        self.store
            .apply_remote(page, &rules, &mut hlc, &self.clock)
            .unwrap()
    }

    /// The `sync_sent` rows, read past the store's own rule (a second connection).
    fn raw_sent(&self) -> Vec<(String, Vec<u8>, i64)> {
        let c = rusqlite::Connection::open(&self.path).unwrap();
        let mut st = c
            .prepare("SELECT tbl, id, sent_ms FROM sync_sent ORDER BY tbl, id")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Whether `id` waits in the outbox, read past the store (a second connection).
    fn queued(&self, id: EntityId) -> bool {
        queued_in(&rusqlite::Connection::open(&self.path).unwrap(), id)
    }

    fn send(&mut self, r: &SummaryRequest, sent_ms: u64) {
        assert_eq!(
            self.store
                .outbox_sent(&[("summary_request", r.id, r.meta.updated_at)], sent_ms)
                .unwrap(),
            1
        );
    }
}

fn queued_in(c: &rusqlite::Connection, id: EntityId) -> bool {
    c.query_row(
        "SELECT count(*) FROM sync_outbox WHERE tbl = 'summary_request' AND id = ?1",
        [&id.as_uuid().as_bytes()[..]],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
        == 1
}

/// A schema-11 database (the committed fixture: one request still queued, one already sent)
/// gains the empty `sync_sent` table and its trigger and queues nothing. The queued request
/// reads no sent-at; the sent one, with no reading from before the migration, gets the first
/// step's time, written once.
#[test]
fn store_sent_at_schema_v11_database_gains_the_sent_table() {
    let dir = TempDir::new("sent-at-v11");
    let path = dir.path().join("earshot.db");
    let outbox_before: i64 = {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(include_str!("data/schema_v11.sql"))
            .unwrap();
        let v: u32 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 11, "the fixture is a schema-11 database");
        c.query_row("SELECT count(*) FROM sync_outbox", [], |r| r.get(0))
            .unwrap()
    };
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    const { assert!(SCHEMA_VERSION >= 12) };
    assert_eq!(
        store.outbox_len().unwrap(),
        u64::try_from(outbox_before).unwrap(),
        "the migration queues nothing"
    );
    let request = |n: u8| {
        EntityId::from_bytes([
            0x01, 0x90, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0xA0, n,
        ])
    };
    assert_eq!(store.summary_requests().unwrap().len(), 2);
    let c = rusqlite::Connection::open(&path).unwrap();
    assert!(queued_in(&c, request(1)));
    assert!(!queued_in(&c, request(2)));
    let rows: i64 = c
        .query_row("SELECT count(*) FROM sync_sent", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0, "no backfill");
    assert_eq!(
        store.summary_request_sent_at(request(1), 500).unwrap(),
        None
    );
    assert_eq!(
        store.summary_request_sent_at(request(2), 500).unwrap(),
        Some(500)
    );
    assert_eq!(
        store.summary_request_sent_at(request(2), 900).unwrap(),
        Some(500),
        "written once"
    );
    // The queued one was not given a reading by asking.
    let rows: i64 = c
        .query_row("SELECT count(*) FROM sync_sent", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

/// The send records the device time it was given, in its own transaction; every way the row is
/// queued again forgets it in the same statement (a local write, a vault reset's re-queue, a
/// join's), so no reading older than the row's last trip outlives a re-queue; a failed push
/// (no `outbox_sent`) records nothing. Only summary requests are recorded.
#[test]
fn store_sent_at_is_recorded_by_the_send_and_forgotten_by_every_requeue() {
    let mut e = env("sent-at-requeue");
    let mut r = request(1, RequestState::Requested, at(T0 + 10, ASKER));
    e.store.put_summary_request(r.clone()).unwrap();
    assert_eq!(e.store.summary_request_sent_at(r.id, 100).unwrap(), None);
    // A failed push leaves it queued, with no reading.
    assert!(e.raw_sent().is_empty());
    e.send(&r, 200);
    assert_eq!(
        e.store.summary_request_sent_at(r.id, 900).unwrap(),
        Some(200)
    );
    // Other tables' sends record nothing.
    let m = e.store.meeting(id(5)).unwrap().unwrap();
    e.store
        .outbox_sent(&[("meeting", m.id, m.meta.updated_at)], 250)
        .unwrap();
    assert_eq!(e.raw_sent().len(), 1, "only the request");

    // A local write queues it again: the reading goes with that statement.
    r.meta.updated_at = at(T0 + 20, ASKER);
    e.store.put_summary_request(r.clone()).unwrap();
    assert!(e.raw_sent().is_empty(), "a local write");
    assert_eq!(e.store.summary_request_sent_at(r.id, 900).unwrap(), None);
    e.send(&r, 300);
    assert_eq!(
        e.store.summary_request_sent_at(r.id, 900).unwrap(),
        Some(300)
    );

    // A vault reset's re-queue.
    e.store
        .transaction(|tx| tx.queue_every_row().map(|_| ()))
        .unwrap();
    assert!(e.raw_sent().is_empty(), "a vault reset");
    assert_eq!(e.store.summary_request_sent_at(r.id, 900).unwrap(), None);
    e.send(&r, 400);
    assert_eq!(
        e.store.summary_request_sent_at(r.id, 900).unwrap(),
        Some(400)
    );

    // A join's re-queue.
    let mut hlc = e.store.hlc(ASKER).unwrap();
    e.store.queue_everything(&mut hlc, &e.clock).unwrap();
    assert!(e.raw_sent().is_empty(), "a join");
    assert_eq!(e.store.summary_request_sent_at(r.id, 900).unwrap(), None);
}

/// A pulled copy written over a request that was out of the outbox (the helper's claim) queues
/// and forgets the row in one savepoint, which is no trip to the relay: the sent-at stays. Over
/// a copy still waiting to be sent (queued again since its send) nothing is kept: the next
/// reading of the still-open request is the step's own time.
#[test]
fn store_sent_at_survives_a_pulled_copy_of_a_sent_request_only() {
    let mut e = env("sent-at-pulled");
    let mine = request(1, RequestState::Requested, at(T0 + 10, ASKER));
    e.store.put_summary_request(mine.clone()).unwrap();
    e.send(&mine, 200);
    let claimed = request(1, RequestState::Claimed, at(T0 + 20, TARGET));
    let applied = e.apply(&[incoming(1, SyncedRow::SummaryRequest(claimed.clone()))]);
    assert_eq!(applied.written, 1, "{applied:?}");
    assert_eq!(e.store.summary_request(mine.id).unwrap(), Some(claimed));
    assert!(!e.queued(mine.id));
    assert_eq!(
        e.store.summary_request_sent_at(mine.id, 900).unwrap(),
        Some(200),
        "the claim kept when it was sent"
    );

    // Queued again (a reset), then replaced by a pulled copy before it is sent.
    e.store
        .transaction(|tx| tx.queue_every_row().map(|_| ()))
        .unwrap();
    let again = request(1, RequestState::Claimed, at(T0 + 30, TARGET));
    e.apply(&[incoming(2, SyncedRow::SummaryRequest(again))]);
    assert!(!e.queued(mine.id));
    assert_eq!(
        e.store.summary_request_sent_at(mine.id, 900).unwrap(),
        Some(900),
        "no older reading comes back"
    );
}

/// The table holds open requests only: a request that closes (pulled or written here) or is
/// tombstoned by its meeting's deletion loses its reading in that same write, and a closed
/// request out of the outbox is given none by the read. The controls: the open request keeps
/// its reading until then.
#[test]
fn store_sent_at_is_forgotten_when_the_request_closes_or_its_meeting_is_deleted() {
    let mut e = env("sent-at-closed");
    let open = request(1, RequestState::Requested, at(T0 + 10, ASKER));
    e.store.put_summary_request(open.clone()).unwrap();
    e.send(&open, 200);
    assert_eq!(e.raw_sent().len(), 1, "the control: open, sent");
    // A pulled decline closes it.
    let declined = request(1, RequestState::Declined, at(T0 + 20, TARGET));
    e.apply(&[incoming(1, SyncedRow::SummaryRequest(declined))]);
    assert!(!e.queued(open.id));
    assert!(e.raw_sent().is_empty(), "closed by a pulled decline");
    assert_eq!(e.store.summary_request_sent_at(open.id, 900).unwrap(), None);
    assert!(
        e.raw_sent().is_empty(),
        "a closed request is given no reading"
    );

    // A withdrawal written here, then sent: no reading either.
    let other = SummaryRequest {
        id: id(2),
        ..request(2, RequestState::Requested, at(T0 + 30, ASKER))
    };
    e.store.put_summary_request(other.clone()).unwrap();
    e.send(&other, 300);
    assert_eq!(e.raw_sent().len(), 1, "the control: open, sent");
    let mut withdrawn = other.clone();
    withdrawn.state = RequestState::Withdrawn;
    withdrawn.meta.updated_at = at(T0 + 40, ASKER);
    e.store.put_summary_request(withdrawn.clone()).unwrap();
    e.send(&withdrawn, 400);
    assert!(e.raw_sent().is_empty(), "a withdrawal sent records nothing");

    // A meeting deletion forgets its requests' readings through the `meeting_sent_deleted`
    // trigger (the request rows themselves are left as they are).
    let third = request(3, RequestState::Requested, at(T0 + 50, ASKER));
    e.store.put_summary_request(third.clone()).unwrap();
    e.send(&third, 500);
    assert_eq!(
        e.store.summary_request_sent_at(third.id, 900).unwrap(),
        Some(500),
        "the control"
    );
    let mut hlc = e.store.hlc(ASKER).unwrap();
    let data = earshot_store::DataDir::new(e.path.parent().unwrap().join("data"));
    e.store
        .delete_meeting(&data, id(5), &mut hlc, &e.clock, &mut |_: &str| true)
        .unwrap();
    assert!(e.raw_sent().is_empty(), "deleted with its meeting");
    assert_eq!(
        e.store.summary_request_sent_at(third.id, 900).unwrap(),
        None
    );
}
