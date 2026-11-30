//! T10.8p (docs/sync-spec.md section 19): a device is not sent back the rows its own pushes of
//! the tick were numbered with, against the real relay in process. Every name is invented; each
//! test states its control. Names hold `sync`, so `cargo test -p earshot-runtime sync` selects
//! them.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use earshot_core::identity::{EntityId, SyncMeta};
use earshot_core::voiceprint::Person;
use earshot_sync::wire::{B64, OwnRanges, PushRequest, WireRow};

use super::*;
use crate::testutil::meeting;

fn person(dev: &Device, name: &str) -> EntityId {
    let clock = Arc::clone(&dev.svc.clock);
    let mut db = dev.svc.store();
    let (store, hlc) = db.parts();
    let id = EntityId::generate(&*clock, &mut *crate::services::os_seeded_rng());
    store
        .put_person(Person {
            id,
            meta: SyncMeta::new(hlc, &*clock),
            display_name: name.into(),
            is_me: false,
            merged_into: None,
        })
        .unwrap();
    id
}

fn has_person(dev: &Device, id: EntityId) -> bool {
    dev.svc.store().person(id).unwrap().is_some()
}

/// A relay serving like every relay released before T10.8p: it ignores `mine`.
fn relay_ignoring_mine() -> TestRelay {
    let dir = TempDir::new("sync-relay-old");
    let server = RelayServer::open(&relay_config(&dir)).unwrap();
    server.ignore_own_ranges();
    TestRelay {
        relay: LocalRelay::start(server).unwrap(),
        _dir: dir,
    }
}

/// A copy of `dev`'s store as it is now, as a backup of its data folder holds it.
fn snapshot(dev: &Device, tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    let data = earshot_store::DataDir::new(dir.0.join("data"));
    data.create().unwrap();
    let from = earshot_store::DataDir::new(dev._dir.0.join("data")).db_path();
    let c = rusqlite::Connection::open(from).unwrap();
    c.execute(
        "VACUUM INTO ?1",
        [data.db_path().to_string_lossy().into_owned()],
    )
    .unwrap();
    dir
}

/// A device opened on the store `dir` holds, with `vault` (the same key and token) and a clock
/// at `now_ms`.
fn device_on(dir: TempDir, vault: &Arc<MemoryVault>, now_ms: u64) -> Device {
    let data = earshot_store::DataDir::new(dir.0.join("data"));
    let store = earshot_store::Store::open(&data.db_path()).unwrap();
    let clock = Arc::new(ManualClock::new(now_ms));
    let svc = Services::new(store, data, clock.clone()).unwrap();
    Device {
        svc,
        clock,
        vault: Arc::clone(vault),
        _dir: dir,
    }
}

/// Pushes one person row sealed with the key in `vault` under its token, straight to the relay
/// at `url`, as another store holding the same device id and token does. The row is not
/// written to `svc`'s store. Returns the person's id.
fn push_as_a_copy(svc: &Services, vault: &MemoryVault, url: &str, name: &str) -> EntityId {
    let secrets = vault.load().unwrap().unwrap();
    let keys = secrets.key.keys();
    let id = EntityId::generate(&*svc.clock, &mut *crate::services::os_seeded_rng());
    let row = {
        let mut db = svc.store();
        let (_, hlc) = db.parts();
        earshot_store::SyncedRow::Person(Person {
            id,
            meta: SyncMeta::new(hlc, &*svc.clock),
            display_name: name.into(),
            is_me: false,
            merged_into: None,
        })
    };
    let sealed = engine::seal_for_test(&keys, &row).unwrap();
    let wire = WireRow {
        key: B64(sealed.key.0.to_vec()),
        wall_ms: sealed.stamp.wall_ms,
        logical: sealed.stamp.logical,
        node: B64(sealed.stamp.node.as_uuid().as_bytes().to_vec()),
        body: B64(sealed.body),
    };
    let r = client::Relay::new(check_address(url).unwrap(), Arc::clone(&svc.clock))
        .unwrap()
        .push(
            &secrets.token,
            &PushRequest {
                format: earshot_sync::ENVELOPE_FORMAT,
                rows: vec![wire],
                seen_seq: None,
                epoch: None,
            },
        )
        .unwrap();
    assert_eq!(r.accepted, 1);
    id
}

fn push_as_a_copy_of(dev: &Device, relay: &TestRelay, name: &str) -> EntityId {
    push_as_a_copy(&dev.svc, &dev.vault, &relay.relay.url(), name)
}

// ---- the rules, clock-free ----

#[test]
fn sync_own_rows_the_cursor_target_moves_past_own_rows_only_on_the_last_page() {
    // A last page of a pull that named its rows: to the vault's highest before the request.
    assert_eq!(
        engine::cursor_target(Some(7), false, true, Some(12)),
        Some(12)
    );
    assert_eq!(engine::cursor_target(None, false, true, Some(12)), Some(12));
    // Never below the page's own last row.
    assert_eq!(
        engine::cursor_target(Some(12), false, true, Some(12)),
        Some(12)
    );
    // Control: not the last page, nothing named, or no max_seq (a 0.4.2 relay): the last row.
    assert_eq!(
        engine::cursor_target(Some(7), true, true, Some(12)),
        Some(7)
    );
    assert_eq!(engine::cursor_target(None, true, true, Some(12)), None);
    assert_eq!(
        engine::cursor_target(Some(7), false, false, Some(12)),
        Some(7)
    );
    assert_eq!(engine::cursor_target(None, false, false, Some(12)), None);
    assert_eq!(engine::cursor_target(Some(7), false, true, None), Some(7));
}

#[test]
fn sync_own_rows_a_push_answer_gives_its_range_only_when_it_can_be_trusted() {
    let answer = |accepted, seq, max_seq| earshot_sync::wire::PushResponse {
        accepted,
        superseded: Vec::new(),
        seq,
        epoch: None,
        max_seq,
    };
    assert_eq!(
        engine::accepted_range(&answer(3, 10, Some(7))),
        Some((8, 10))
    );
    assert_eq!(engine::accepted_range(&answer(3, 10, None)), Some((8, 10)));
    // Nothing accepted, or numbers that do not add up: nothing.
    assert_eq!(engine::accepted_range(&answer(0, 10, Some(10))), None);
    assert_eq!(engine::accepted_range(&answer(11, 10, None)), None);
    // A row numbered at or below the vault's highest before the request: not this push's.
    assert_eq!(engine::accepted_range(&answer(3, 10, Some(8))), None);
}

#[test]
fn sync_own_rows_the_cursor_never_moves_backwards() {
    let dev = Device::new("sync-own-backwards");
    let set = |to: u64| {
        let c = Cursor {
            pull_seq: to,
            ..Cursor::default()
        };
        let mut db = dev.svc.store();
        local::set(
            &mut db,
            &DeviceRecord::SyncCursor.key(),
            &encode_cursor_record(&c),
        )
        .unwrap();
    };
    let at = || cursor_record(&dev.svc.store()).unwrap().pull_seq;
    // The record a page pulled after `after` would hold: the stored one, at `after`.
    let advance = |after: u64, to| {
        let mut from = cursor_record(&dev.svc.store()).unwrap();
        from.pull_seq = after;
        dev.svc
            .guarded_write(|w| advance_cursor(w, &from, to))
            .unwrap()
    };
    set(5);
    assert!(advance(5, 3), "still this pull's cursor");
    assert_eq!(at(), 5, "never backwards");
    assert!(advance(5, 5));
    assert_eq!(at(), 5);
    // Control: a reset meanwhile wins, and a move forward is written.
    assert!(!advance(4, 9));
    assert_eq!(at(), 5);
    assert!(advance(5, 9));
    assert_eq!(at(), 9);
}

// ---- through LocalRelay ----

/// The echo is gone: a tick that pushes pulls none of its own rows, and its cursor still ends
/// at the vault's highest row. Control: against a relay that ignores `mine` the same tick pulls
/// back every row it pushed, as before T10.8p.
#[test]
fn sync_own_rows_a_push_tick_pulls_none_of_its_own_rows() {
    for ignoring in [false, true] {
        let relay = if ignoring {
            relay_ignoring_mine()
        } else {
            relay()
        };
        let (a, b) = pair(&relay);
        let (ca, cb) = (a.client(), b.client());
        meeting(&a.svc, "Invented Brackenfold review", 3);
        let r = ca.tick().unwrap();
        assert!(r.pushed > 0, "{r:?}");
        let want = if ignoring { r.pushed } else { 0 };
        assert_eq!(r.pulled, want, "ignoring {ignoring}: {r:?}");
        let c = stored_cursor(&a);
        assert_eq!(c.pull_seq, c.seen(), "the cursor is at the vault's highest");
        assert_eq!(r.written, 0, "{r:?}");
        // The other device gets everything, and the two hold the same rows.
        let rb = cb.tick().unwrap();
        assert_eq!(rb.pulled, r.pushed, "{rb:?}");
        assert_eq!(a.rows(), b.rows());
        // Nothing more comes back to A on later ticks either.
        let quiet = ca.tick().unwrap();
        assert_eq!((quiet.pulled, quiet.pushed), (0, 0), "{quiet:?}");
        assert_only_the_relay(&ca, &relay);
    }
}

/// Three devices, edits on each, ticked in both orders: identical rows, as before T10.8p.
#[test]
fn sync_own_rows_three_devices_converge_in_both_push_orders() {
    for reversed in [false, true] {
        let relay = relay();
        let (a, b) = pair(&relay);
        let c = Device::new("sync-own-c");
        let offer = offer_pairing_code(&a.svc, a.vault()).unwrap();
        join_with_code(&c.svc, &*c.vault, &relay.relay.url(), offer.code()).unwrap();
        let shared = meeting(&a.svc, "Invented Hollowmere plan", 5);
        meeting(&b.svc, "Invented Saltbridge review", 6);
        meeting(&c.svc, "Invented Ferncastle sync", 7);
        let devices = [&a, &b, &c];
        let clients: Vec<SyncClient> = devices.iter().map(|d| d.client()).collect();
        let mut order: Vec<usize> = vec![0, 1, 2];
        if reversed {
            order.reverse();
        }
        let round = || {
            for &i in &order {
                clients[i].tick().unwrap();
            }
        };
        round();
        round();
        for (k, &i) in order.iter().enumerate() {
            devices[i].clock.advance_ms(1_000 * (k as u64 + 1));
            devices[i].rename(shared, &format!("Invented Hollowmere plan {k}"));
        }
        round();
        round();
        assert_eq!(a.rows(), b.rows(), "reversed {reversed}");
        assert_eq!(b.rows(), c.rows(), "reversed {reversed}");
        let last = format!("Invented Hollowmere plan {}", order.len() - 1);
        assert_eq!(a.title(shared).as_deref(), Some(last.as_str()));
    }
}

/// A row another device commits after the page's transaction is numbered above the cursor the
/// last page moved to, so it is pulled on the next tick. Control: the move itself happened (the
/// cursor passed this device's own rows to the vault's highest at the time of the page).
#[test]
fn sync_own_rows_a_row_committed_after_the_page_is_pulled_next_tick() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let cb = b.client();
    cb.tick().unwrap();
    let fired = Arc::new(AtomicBool::new(false));
    let late = Arc::new(std::sync::Mutex::new(None));
    let ca = {
        let (fired, late) = (Arc::clone(&fired), Arc::clone(&late));
        let b_svc = b.svc.clone();
        let b_vault = b.vault();
        a.client().with_before_extra_push(Arc::new(move || {
            if fired.swap(true, Ordering::SeqCst) {
                return;
            }
            let id = meeting(&b_svc, "Invented Larkspur notes", 9);
            SyncClient::new(b_svc.clone(), Arc::clone(&b_vault))
                .unwrap()
                .tick()
                .unwrap();
            *late.lock().unwrap() = Some(id);
        }))
    };
    meeting(&a.svc, "Invented Thornwick review", 8);
    let r = ca.tick().unwrap();
    assert!(fired.load(Ordering::SeqCst));
    assert_eq!(r.pulled, 0, "{r:?}");
    let c = stored_cursor(&a);
    assert!(c.pull_seq > 0, "moved past its own rows: {c:?}");
    let late = late.lock().unwrap().expect("B pushed");
    assert_eq!(a.title(late), None, "not yet here");
    let r = ca.tick().unwrap();
    assert!(r.pulled > 0, "{r:?}");
    assert_eq!(
        a.title(late).as_deref(),
        Some("Invented Larkspur notes"),
        "pulled on the next tick"
    );
    assert_eq!(a.rows(), b.rows());
}

/// A pull that stops at its page limit with `more` true leaves the cursor at its last row, not
/// the vault's highest, and this device's own rows it did not reach come back on later ticks.
#[test]
fn sync_own_rows_a_pull_cut_at_its_page_limit_leaves_the_cursor_at_its_last_row() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let cb = b.client();
    // Rows of B's, then A's own, all after A's cursor.
    let theirs = meeting(&b.svc, "Invented Gorsebrook review", 11);
    let pushed_b = cb.tick().unwrap().pushed;
    assert!(pushed_b > 2);
    let ca = a.client().with_pull_pages(1, 2);
    let mine = meeting(&a.svc, "Invented Wychford plan", 12);
    let r = ca.tick().unwrap();
    assert!(r.pushed > 0);
    assert_eq!(r.pulled, 2, "one page of two: {r:?}");
    assert!(!r.pull_complete);
    let c = stored_cursor(&a);
    assert_eq!(
        c.pull_seq, 2,
        "the page's last row, not the vault's highest"
    );
    assert!(c.seen() > c.pull_seq);
    // Later ticks push nothing, so they name nothing: B's rest and A's own rows come back.
    let mut later = 0;
    for _ in 0..50 {
        let r = ca.tick().unwrap();
        later += r.pulled;
        if r.pull_complete {
            break;
        }
    }
    assert_eq!(later, pushed_b - 2 + r.pushed, "B's rest and every own row");
    assert!(a.title(theirs).is_some() && a.title(mine).is_some());
    cb.tick().unwrap();
    assert_eq!(a.rows(), b.rows());
    let c = stored_cursor(&a);
    assert_eq!(c.pull_seq, c.seen());
}

/// A client naming its rows to a relay that ignores the name (any relay before T10.8p) is sent
/// every row, its own included, and ends with its cursor at the vault's highest.
#[test]
fn sync_own_rows_a_relay_that_ignores_the_ranges_still_gives_every_row() {
    let relay = relay_ignoring_mine();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    meeting(&b.svc, "Invented Oakhurst review", 13);
    let pushed_b = cb.tick().unwrap().pushed;
    meeting(&a.svc, "Invented Penhallow plan", 14);
    let r = ca.tick().unwrap();
    assert!(!ca.own_ranges_for_test().is_empty(), "it named them");
    assert_eq!(r.pulled, pushed_b + r.pushed, "{r:?}");
    let c = stored_cursor(&a);
    assert_eq!(c.pull_seq, c.seen());
    cb.tick().unwrap();
    assert_eq!(a.rows(), b.rows());
}

/// A restored data folder (an older copy of the store with its cursor record) gets back the
/// rows this device pushed after the copy was made, and the newer copy of a row it then writes
/// again with an older stamp (a later-stamp supersede: the relay's copy, this device's own,
/// comes back in the pull). Control: the rows were really missing from the copy.
#[test]
fn sync_own_rows_a_restored_store_gets_back_what_it_pushed_after_the_copy() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let ca = a.client();
    let kept = meeting(&a.svc, "Invented Ashcombe review", 21);
    ca.tick().unwrap();
    let copy_at = a.svc.clock.now_unix_ms();
    let copy = snapshot(&a, "sync-own-restore");
    // After the copy: a rename and a new meeting, both pushed.
    a.clock.advance_ms(60_000);
    a.rename(kept, "Invented Ashcombe review, renamed");
    let later = meeting(&a.svc, "Invented Rookwood plan", 22);
    ca.tick().unwrap();
    // The folder is put back to the copy.
    let restored = device_on(copy, &a.vault, copy_at + 10);
    assert_eq!(restored.title(later), None, "control: the copy lacks it");
    assert_eq!(
        restored.title(kept).as_deref(),
        Some("Invented Ashcombe review")
    );
    // It writes the kept meeting again, stamped before the rename it no longer holds.
    restored.rename(kept, "Invented Ashcombe review, from the copy");
    // And one new row, so the tick names a range and its last page moves the cursor from the
    // copy's older value.
    let fresh = person(&restored, "Invented Fairholme");
    let older = stored_cursor(&restored).pull_seq;
    let cr = restored.client();
    let r = cr.tick().unwrap();
    assert!(r.superseded > 0, "the older copy was superseded: {r:?}");
    assert!(!cr.own_ranges_for_test().is_empty(), "it named its new row");
    let c = stored_cursor(&restored);
    assert!(
        c.pull_seq > older && c.pull_seq == c.seen(),
        "{older} -> {c:?}"
    );
    assert!(has_person(&restored, fresh));
    assert_eq!(
        restored.title(later).as_deref(),
        Some("Invented Rookwood plan"),
        "pushed after the copy, back again"
    );
    assert_eq!(
        restored.title(kept).as_deref(),
        Some("Invented Ashcombe review, renamed"),
        "the relay's newer copy came back"
    );
    b.client().tick().unwrap();
    assert_eq!(restored.rows(), b.rows());
}

/// Two stores holding one device id and token (a data folder copied to another computer) each
/// see the other's later pushes: each names only the numbers its own pushes were given.
#[test]
fn sync_own_rows_two_copies_of_one_device_id_see_each_others_pushes() {
    let relay = relay();
    let (a, b) = pair(&relay);
    a.client().tick().unwrap();
    let twin = device_on(
        snapshot(&a, "sync-own-twin"),
        &a.vault,
        a.svc.clock.now_unix_ms(),
    );
    let (ca, ct) = (a.client(), twin.client());
    let from_a = meeting(&a.svc, "Invented Calderwick review", 31);
    let from_twin = meeting(&twin.svc, "Invented Marlowe plan", 32);
    ca.tick().unwrap();
    ct.tick().unwrap();
    ca.tick().unwrap();
    assert_eq!(
        twin.title(from_a).as_deref(),
        Some("Invented Calderwick review")
    );
    assert_eq!(a.title(from_twin).as_deref(), Some("Invented Marlowe plan"));
    b.client().tick().unwrap();
    assert_eq!(a.rows(), b.rows());
    assert_eq!(twin.rows(), b.rows());
}

/// Copy A pushes a first request, a copy holding the same device id pushes one row, A pushes a
/// second request, all in one tick of A: A's two ranges are never merged across the copy's
/// row, so A is still sent it. Control: the ranges are the two pushes, one row apart.
#[test]
fn sync_own_rows_a_copys_row_between_two_pushes_of_a_tick_is_still_sent() {
    let relay = relay();
    let (a, _b) = pair(&relay);
    a.client().tick().unwrap();
    // More rows than one push page holds, so the tick pushes twice.
    for k in 0..205 {
        person(&a, &format!("Invented Person {k}"));
    }
    let sends = Arc::new(AtomicUsize::new(0));
    let between = Arc::new(std::sync::Mutex::new(None));
    let ca = {
        let (sends, between) = (Arc::clone(&sends), Arc::clone(&between));
        let relay_url = relay.relay.url();
        let svc = a.svc.clone();
        let vault = Arc::clone(&a.vault);
        a.client().with_after_send(Arc::new(move || {
            if sends.fetch_add(1, Ordering::SeqCst) == 0 {
                *between.lock().unwrap() =
                    Some(push_as_a_copy(&svc, &vault, &relay_url, "Invented Between"));
            }
        }))
    };
    let r = ca.tick().unwrap();
    assert_eq!(sends.load(Ordering::SeqCst), 2, "two push requests: {r:?}");
    let ranges = ca.own_ranges_for_test();
    let [(lo1, hi1), (lo2, hi2)] = ranges.ranges() else {
        panic!("two ranges: {ranges:?}")
    };
    assert_eq!(hi1 + 2, *lo2, "one row between: {ranges:?}");
    assert_eq!((hi1 - lo1 + 1) + (hi2 - lo2 + 1), r.pushed as u64);
    assert_eq!(r.pulled, 1, "the copy's row alone: {r:?}");
    let id = between.lock().unwrap().expect("the copy pushed");
    assert!(has_person(&a, id), "sent to A");
}

/// A full cap: past `MAX_OWN_RANGES` the oldest range is dropped, and its rows come back from
/// the relay, never left out. Control: the ranges kept are left out.
#[test]
fn sync_own_rows_past_the_cap_the_oldest_range_comes_back() {
    let relay = relay();
    let (a, b) = pair(&relay);
    a.client().tick().unwrap();
    b.client().tick().unwrap();
    let cap = earshot_sync::wire::MAX_OWN_RANGES;
    // One more push of A's than the cap, a row of B's between each, as one tick would number
    // them; the ranges built by the client's own rule.
    let mut own = OwnRanges::new();
    let mut a_ids = Vec::new();
    for k in 0..=cap {
        let id = push_as_a_copy_of(&a, &relay, &format!("Invented Mine {k}"));
        let seq = stored_highest(&a, &relay);
        own.add(seq, seq);
        a_ids.push((id, seq));
        push_as_a_copy_of(&b, &relay, &format!("Invented Theirs {k}"));
    }
    assert_eq!(own.ranges().len(), cap);
    let (dropped_id, dropped_seq) = a_ids[0];
    assert_eq!(own.ranges()[0].0, a_ids[1].1, "the oldest went");
    let token = a.vault.load().unwrap().unwrap().token;
    let page = client::Relay::new(
        check_address(&relay.relay.url()).unwrap(),
        Arc::clone(&a.svc.clock),
    )
    .unwrap()
    .pull(&token, 0, 500, &Cursor::default(), Some(&own))
    .unwrap();
    let seqs: Vec<u64> = page.rows.iter().map(|r| r.seq).collect();
    assert!(seqs.contains(&dropped_seq), "{dropped_id:?} comes back");
    for (_, seq) in &a_ids[1..] {
        assert!(!seqs.contains(seq), "control: {seq} left out");
    }
}

/// The highest row number the relay holds, read with a pull from the start by `dev`.
fn stored_highest(dev: &Device, relay: &TestRelay) -> u64 {
    let token = dev.vault.load().unwrap().unwrap().token;
    client::Relay::new(
        check_address(&relay.relay.url()).unwrap(),
        Arc::clone(&dev.svc.clock),
    )
    .unwrap()
    .pull(&token, 0, 1, &Cursor::default(), None)
    .unwrap()
    .max_seq
    .unwrap()
}

/// The last page's move past this device's own rows goes through the compare with the record
/// the page was pulled under: a cursor rewound while the page was on the way refuses it, the
/// rewind stands and the pull is not reported complete. Control: without the rewind the same
/// tick moves the cursor to the vault's highest and is complete.
#[test]
fn sync_own_rows_a_cursor_rewound_under_the_last_page_refuses_the_move() {
    for rewind in [true, false] {
        let relay = relay();
        let (a, b) = pair(&relay);
        meeting(&b.svc, "Invented Elderfield review", 41);
        b.client().tick().unwrap();
        a.client().tick().unwrap();
        let before = stored_cursor(&a).pull_seq;
        assert!(before > 0, "a cursor to rewind from");
        let fired = Arc::new(AtomicBool::new(false));
        let ca = {
            let (fired, svc) = (Arc::clone(&fired), a.svc.clone());
            a.client().with_before_cursor_move(Arc::new(move || {
                if !rewind || fired.swap(true, Ordering::SeqCst) {
                    return;
                }
                let mut c = cursor_record(&svc.store()).unwrap();
                c.rewind();
                let mut db = svc.store();
                local::set(
                    &mut db,
                    &DeviceRecord::SyncCursor.key(),
                    &encode_cursor_record(&c),
                )
                .unwrap();
            }))
        };
        meeting(&a.svc, "Invented Moorgate plan", 42);
        let r = ca.tick().unwrap();
        assert!(r.pushed > 0 && r.pulled == 0, "{r:?}");
        let c = stored_cursor(&a);
        if rewind {
            assert!(fired.load(Ordering::SeqCst));
            assert!(!r.pull_complete, "{r:?}");
            assert_eq!(c.pull_seq, 0, "the rewind stands");
        } else {
            assert!(r.pull_complete, "{r:?}");
            assert!(c.pull_seq > before);
            assert_eq!(c.pull_seq, c.seen());
        }
    }
}

/// A push answer judged a changed vault records no range: the tick reads the vault from the
/// start next time, and this answer's numbers mean nothing in the history it starts over in.
/// The stored epoch is set to another vault's, so the push answer reads as a changed history.
/// Control: the same push without the changed epoch records its range.
#[test]
fn sync_own_rows_a_push_answer_judged_a_changed_vault_records_no_range() {
    for changed in [true, false] {
        let relay = relay();
        let (a, _b) = pair(&relay);
        let ca = a.client();
        ca.tick().unwrap();
        if changed {
            let mut c = stored_cursor(&a);
            assert!(c.epoch.is_some(), "an epoch to differ from");
            c.epoch = Some(B64(vec![0xEE; earshot_sync::wire::EPOCH_LEN]));
            let mut db = a.svc.store();
            local::set(
                &mut db,
                &DeviceRecord::SyncCursor.key(),
                &encode_cursor_record(&c),
            )
            .unwrap();
        }
        person(&a, "Invented Holloway");
        let r = ca.tick().unwrap();
        assert!(r.pushed > 0, "{r:?}");
        assert_eq!(r.vault_reset, changed, "{r:?}");
        assert_eq!(
            ca.own_ranges_for_test().is_empty(),
            changed,
            "changed {changed}: {:?}",
            ca.own_ranges_for_test()
        );
    }
}

/// A push the relay accepted whose answer never reached this device (the process ended first)
/// is not recorded: the rows stay queued, the next push of them is answered superseded, and the
/// pull brings the relay's copy back, as before T10.8p. Control: the copy really was on the
/// relay under this device's id before the tick.
#[test]
fn sync_own_rows_a_lost_push_answer_brings_its_rows_back() {
    let relay = relay();
    let (a, _b) = pair(&relay);
    let ca = a.client();
    ca.tick().unwrap();
    let id = person(&a, "Invented Pendry");
    // The push as the client makes it, its answer dropped: the row stays queued here.
    let row = earshot_store::SyncedRow::Person(a.svc.store().person(id).unwrap().unwrap());
    let secrets = a.vault.load().unwrap().unwrap();
    let sealed = engine::seal_for_test(&secrets.key.keys(), &row).unwrap();
    let wire = WireRow {
        key: B64(sealed.key.0.to_vec()),
        wall_ms: sealed.stamp.wall_ms,
        logical: sealed.stamp.logical,
        node: B64(sealed.stamp.node.as_uuid().as_bytes().to_vec()),
        body: B64(sealed.body),
    };
    let lost = client::Relay::new(
        check_address(&relay.relay.url()).unwrap(),
        Arc::clone(&a.svc.clock),
    )
    .unwrap()
    .push(
        &secrets.token,
        &PushRequest {
            format: earshot_sync::ENVELOPE_FORMAT,
            rows: vec![wire],
            seen_seq: None,
            epoch: None,
        },
    )
    .unwrap();
    assert_eq!(lost.accepted, 1, "control: on the relay");
    assert!(a.svc.store().outbox_len().unwrap() > 0, "still queued here");
    let r = ca.tick().unwrap();
    assert_eq!((r.pushed, r.superseded), (0, 1), "{r:?}");
    assert!(ca.own_ranges_for_test().is_empty(), "nothing was accepted");
    assert_eq!(r.pulled, 1, "the relay's copy comes back: {r:?}");
    assert_eq!(a.svc.store().outbox_len().unwrap(), 0);
}

/// Review advisory 5: the empty last page of a pull that named this tick's rows, read from
/// cursor 0, while `Cursor::rewind` is made under it (a Repair or a switch turned on, from 0 to
/// 0 with the count bumped): the move to `max_seq` is refused by the compare and the pull is
/// not reported complete. Control: without the rewind the same tick is complete and the cursor
/// is at the vault's highest.
#[test]
fn sync_own_rows_an_empty_last_page_from_zero_with_a_rewind_under_it_is_not_complete() {
    for rewind in [true, false] {
        let relay = relay();
        let (a, _b) = pair(&relay);
        assert_eq!(stored_cursor(&a).pull_seq, 0, "from cursor 0");
        let fired = Arc::new(AtomicBool::new(false));
        let ca = {
            let (fired, svc) = (Arc::clone(&fired), a.svc.clone());
            a.client().with_after_pull(Arc::new(move || {
                if !rewind || fired.swap(true, Ordering::SeqCst) {
                    return;
                }
                let mut c = cursor_record(&svc.store()).unwrap();
                c.rewind();
                let mut db = svc.store();
                local::set(
                    &mut db,
                    &DeviceRecord::SyncCursor.key(),
                    &encode_cursor_record(&c),
                )
                .unwrap();
            }))
        };
        meeting(&a.svc, "Invented Kestrelford review", 43);
        let r = ca.tick().unwrap();
        assert!(r.pushed > 0 && r.pulled == 0, "an empty page: {r:?}");
        assert!(
            !ca.own_ranges_for_test().is_empty(),
            "the pull named its rows"
        );
        let c = stored_cursor(&a);
        if rewind {
            assert!(fired.load(Ordering::SeqCst));
            assert!(!r.pull_complete, "{r:?}");
            assert_eq!(c.pull_seq, 0, "the rewind stands");
        } else {
            assert!(r.pull_complete, "{r:?}");
            assert!(c.pull_seq > 0 && c.pull_seq == c.seen(), "{c:?}");
        }
    }
}

/// The stop drop (T10.8g) for a pull that named this tick's own rows: the client is stopped
/// while its named last page is on the way, so the page is not applied, the cursor does not
/// move (no jump to `max_seq`) and the pull is not complete. Control: without the stop the same
/// tick applies the page and ends complete with the cursor at the vault's highest.
#[test]
fn sync_own_rows_a_stop_under_a_named_last_page_applies_nothing_and_moves_nothing() {
    for stop in [true, false] {
        let relay = relay();
        let (a, b) = pair(&relay);
        let theirs = meeting(&b.svc, "Invented Wrenhaven review", 44);
        b.client().tick().unwrap();
        let before = stored_cursor(&a);
        let client = a.client();
        let flag = client.stop_flag();
        let fired = Arc::new(AtomicBool::new(false));
        let ca = {
            let fired = Arc::clone(&fired);
            client.with_after_pull(Arc::new(move || {
                if stop && !fired.swap(true, Ordering::SeqCst) {
                    flag.store(true, Ordering::SeqCst);
                }
            }))
        };
        meeting(&a.svc, "Invented Saltmarsh plan", 45);
        let (r, outcome) = ca.tick_reporting();
        outcome.unwrap();
        assert!(r.pushed > 0, "{r:?}");
        assert!(
            !ca.own_ranges_for_test().is_empty(),
            "the pull named its rows"
        );
        let c = stored_cursor(&a);
        if stop {
            assert!(fired.load(Ordering::SeqCst));
            assert_eq!((r.pulled, r.written), (0, 0), "not applied: {r:?}");
            assert!(!r.pull_complete, "{r:?}");
            assert_eq!(c.pull_seq, before.pull_seq, "no move, no jump to max_seq");
            assert_eq!(a.title(theirs), None);
        } else {
            assert!(r.pulled > 0 && r.pull_complete, "{r:?}");
            assert!(
                c.pull_seq > before.pull_seq && c.pull_seq == c.seen(),
                "{c:?}"
            );
            assert_eq!(
                a.title(theirs).as_deref(),
                Some("Invented Wrenhaven review")
            );
        }
    }
}
