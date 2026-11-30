//! T10.8h2 (docs/sync-spec.md 6.2): a meeting syncs only once its recording has ended. A
//! meeting recorded here with no duration (a recording, or one interrupted that recovery has
//! not finished) is not pushed, whatever this process's leases say; its rows stay queued and go
//! at the next push after its duration is written. Through the real relay (`LocalRelay`).
//! Every name and id is invented.

use earshot_core::capture::TrackId;

use super::*;
use crate::recover::tests::{crashed, quiet};

/// The meeting `m` as a session writes it while recording: its duration not yet written.
fn unfinished_here(dev: &Device, m: earshot_core::identity::EntityId) {
    set_duration(dev, m, None);
}

/// Writes `m`'s duration (or clears it), stamped as a session's save stamps it.
fn set_duration(dev: &Device, m: earshot_core::identity::EntityId, ms: Option<u64>) {
    let clock = Arc::clone(&dev.svc.clock);
    let mut db = dev.svc.store();
    let (store, hlc) = db.parts();
    let mut row = store.meeting(m).unwrap().unwrap();
    row.duration_ms = ms;
    row.meta.touch(hlc, &*clock);
    store.put_meeting(row).unwrap();
}

fn waiting(dev: &Device) -> u64 {
    sync_overview(&dev.svc, &*dev.vault).unwrap().waiting
}

/// A meeting recorded here with no duration and no lease (the lease filter alone would send
/// it): its rows stay queued, are not counted as waiting and are not pulled by the other
/// device; once the duration is written they go at the next push, whole. A finished meeting in
/// the same ticks goes at once (positive control).
#[test]
fn sync_unfinished_here_a_meeting_without_a_duration_reaches_no_other_device_until_it_has_one() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    let saved = meeting(&a.svc, "Invented review", 31);
    let live = meeting(&a.svc, "Invented stand-up", 32);
    unfinished_here(&a, live);
    assert!(
        a.svc.recording_meetings().is_empty(),
        "no lease: only the store rule holds it"
    );
    ca.tick().unwrap();
    cb.tick().unwrap();
    assert!(b.title(saved).is_some(), "the finished meeting went");
    assert!(
        b.svc.store().meeting(live).unwrap().is_none(),
        "nothing of the unfinished one, not even a row"
    );
    // A child row that went would be held `parent` on B (its meeting row did not), so B's
    // tables alone prove nothing: B holds nothing, and every row of the meeting is still queued
    // on A while nothing else is.
    assert_eq!(
        b.svc
            .store()
            .held_count(&earshot_store::HoldReason::ALL)
            .unwrap(),
        0,
        "nor any child row, applied or held"
    );
    let rows_of_live = {
        let db = a.svc.store();
        1 + db.tracks(live).unwrap().len()
            + db.speakers(live).unwrap().len()
            + db.segments(live).unwrap().len()
            + db.notes(live).unwrap().len()
            + db.summaries(live).unwrap().len()
    };
    assert!(
        rows_of_live > 5,
        "a meeting with lines, speakers and a note"
    );
    assert_eq!(
        a.svc.store().outbox_len().unwrap(),
        rows_of_live as u64,
        "every row of it waits, and only those"
    );
    assert_eq!(waiting(&a), 0, "and are not behind");
    // The recording ends: its duration is written, and the next push sends everything.
    a.clock.advance_ms(1_000);
    set_duration(&a, live, Some(45_000));
    assert!(waiting(&a) > 0);
    ca.tick().unwrap();
    cb.tick().unwrap();
    assert_eq!(b.title(live).as_deref(), Some("Invented stand-up"));
    assert_eq!(
        b.svc.store().meeting(live).unwrap().unwrap().duration_ms,
        Some(45_000)
    );
    assert_eq!(a.svc.store().outbox_len().unwrap(), 0);
    assert_eq!(a.rows(), b.rows());
}

/// An interrupted meeting (the process died while recording) is held until start-up recovery
/// gives it its duration, then goes at the next push.
#[test]
fn sync_unfinished_here_an_interrupted_meeting_arrives_after_recovery() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    let mic = quiet(4096 * 3 + 500);
    let m = crashed(&a.svc, &[(TrackId::Mic, &mic)], 33);
    ca.tick().unwrap();
    cb.tick().unwrap();
    assert!(
        b.svc.store().meeting(m).unwrap().is_none(),
        "held while interrupted"
    );
    let report = crate::recover::recover_interrupted(&a.svc);
    assert_eq!(report.recovered.len(), 1, "{report:?}");
    ca.tick().unwrap();
    cb.tick().unwrap();
    let there = b
        .svc
        .store()
        .meeting(m)
        .unwrap()
        .expect("arrived after recovery");
    assert_eq!(there.duration_ms, Some(4096 * 3 * 1000 / 16_000));
    assert_eq!(b.svc.store().tracks(m).unwrap().len(), 1);
}

/// The stated limit (the coordinator, 2026-12-01): an interrupted meeting recovery cannot
/// finish (no whole frame of audio) stays held. Deleting it sends its tombstones: a deleted
/// meeting is never held, so the other device ends with the meeting deleted, never live.
#[test]
fn sync_unfinished_here_an_empty_interrupted_meeting_stays_held_until_it_is_deleted() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    let m = crashed(&a.svc, &[(TrackId::Mic, &quiet(1000))], 34);
    let report = crate::recover::recover_interrupted(&a.svc);
    assert_eq!(report.nothing_saved, [m]);
    ca.tick().unwrap();
    cb.tick().unwrap();
    assert!(b.svc.store().meeting(m).unwrap().is_none(), "still held");
    a.clock.advance_ms(1_000);
    a.svc.delete_meeting(m).unwrap();
    ca.tick().unwrap();
    cb.tick().unwrap();
    let there = b
        .svc
        .store()
        .meeting(m)
        .unwrap()
        .expect("the tombstone went");
    assert!(there.meta.deleted);
    assert_eq!(a.svc.store().outbox_len().unwrap(), 0);
}

/// A meeting another device recorded that has no duration here (rows an older build pushed
/// while recording, T10.8h) is never held: a change here to it still goes.
#[test]
fn sync_unfinished_here_a_meeting_recorded_elsewhere_is_never_held() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    let m = meeting(&a.svc, "Invented planning", 35);
    ca.tick().unwrap();
    cb.tick().unwrap();
    assert!(b.title(m).is_some());
    // On A it now reads as recorded elsewhere with no duration; a write here re-queues it.
    let before = crate::testutil::unfinished_elsewhere(&a.svc, m);
    assert_eq!(before.duration_ms, Some(60_000));
    a.clock.advance_ms(1_000);
    a.rename(m, "Invented planning, renamed");
    assert!(waiting(&a) > 0, "counted as waiting: not held");
    ca.tick().unwrap();
    cb.tick().unwrap();
    assert_eq!(b.title(m).as_deref(), Some("Invented planning, renamed"));
}

/// The end of a recording brings a push forward (T10.8h2 review): writing the duration adds no
/// outbox entry (the meeting row is already queued), so the thread also watches how many rows
/// a push would send. With the regular tick an hour away, the released rows still leave A
/// within the poll's debounce. Control: the same thread had nothing to send before the release
/// (its first tick left only the held rows queued).
#[test]
fn sync_unfinished_here_the_end_of_a_recording_brings_the_push_forward() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let live = meeting(&a.svc, "Invented stand-up", 36);
    unfinished_here(&a, live);
    let held = a.svc.store().outbox_len().unwrap();
    let thread = SyncThread::start(
        a.client(),
        SyncTiming {
            tick: Duration::from_secs(3600),
            poll: Duration::from_millis(10),
            presence: Duration::from_secs(3600),
        },
    )
    .unwrap();
    wait_for("the first tick", || {
        sync_status(&a.svc.store())
            .unwrap()
            .last_success_unix_ms
            .is_some()
    });
    assert_eq!(
        a.svc.store().outbox_len().unwrap(),
        held,
        "the first tick sent nothing of it"
    );
    a.clock.advance_ms(1_000);
    set_duration(&a, live, Some(45_000));
    wait_for(
        "the released rows were pushed before the next regular tick",
        || a.svc.store().outbox_len().unwrap() == 0,
    );
    thread.stop();
    b.client().tick().unwrap();
    assert_eq!(b.title(live).as_deref(), Some("Invented stand-up"));
}

/// Deleting a held meeting releases its tombstones early too (T10.8h2 re-review): the deletion
/// rewrites rows that are already queued, so the outbox's length may not change; the meeting
/// leaving the held list does.
#[test]
fn sync_unfinished_here_deleting_a_held_meeting_brings_the_push_forward() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let live = meeting(&a.svc, "Invented stand-up", 37);
    unfinished_here(&a, live);
    let held = a.svc.store().outbox_len().unwrap();
    let thread = SyncThread::start(
        a.client(),
        SyncTiming {
            tick: Duration::from_secs(3600),
            poll: Duration::from_millis(10),
            presence: Duration::from_secs(3600),
        },
    )
    .unwrap();
    wait_for("the first tick", || {
        sync_status(&a.svc.store())
            .unwrap()
            .last_success_unix_ms
            .is_some()
    });
    assert_eq!(a.svc.store().outbox_len().unwrap(), held);
    a.clock.advance_ms(1_000);
    a.svc.delete_meeting(live).unwrap();
    wait_for(
        "the tombstones were pushed before the next regular tick",
        || a.svc.store().outbox_len().unwrap() == 0,
    );
    thread.stop();
    b.client().tick().unwrap();
    assert!(b.svc.store().meeting(live).unwrap().unwrap().meta.deleted);
}
