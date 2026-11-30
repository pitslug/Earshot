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
    assert!(
        b.svc.store().tracks(live).unwrap().is_empty()
            && b.svc.store().segments(live).unwrap().is_empty()
            && b.svc.store().speakers(live).unwrap().is_empty(),
        "nor any child row"
    );
    assert!(a.svc.store().outbox_len().unwrap() > 0, "its rows wait");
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
