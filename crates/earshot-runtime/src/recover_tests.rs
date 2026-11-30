//! Start-up recovery tests (temp data directories, fakes). Every name contains `recover`.

use std::sync::Arc;

use earshot_core::asr::CancelToken;
use earshot_core::model::{ClockDomain, Meeting, Stamp, TranscriptPass};
use earshot_core::prompt::Template;
use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;

use super::*;
use crate::MeetingActivity;
use crate::host::HostPost;
use crate::host::tests::fake_post;
use crate::post::tests::levels;
use crate::testutil::{T0, TempDir, services};

/// A meeting whose process died while recording: rows as a live session writes them at its
/// start (no duration), and each track's writer dropped unfinished after `audio`.
pub(crate) fn crashed(svc: &Services, audio: &[(TrackId, &[f32])], seed: u64) -> EntityId {
    let clock = Arc::clone(&svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let id = {
        let mut db = svc.store();
        let (store, hlc) = db.parts();
        let mut stamp = Stamp {
            clock: &*clock,
            hlc,
            rng: &mut rng,
        };
        let m = Meeting::new("", T0, 600, Template::General, &mut stamp);
        let tracks: Vec<Track> = audio
            .iter()
            .map(|(kind, _)| Track::new(m.id, *kind, None, ClockDomain::Replay, &mut stamp))
            .collect();
        let id = m.id;
        store.put_meeting(m).unwrap();
        for t in tracks {
            store.put_track(t).unwrap();
        }
        id
    };
    for (kind, samples) in audio {
        let mut w = svc.data.track_writer(id, *kind, 16_000).unwrap();
        w.write(samples).unwrap();
        drop(w); // killed: never finished
    }
    id
}

fn part(svc: &Services, meeting: EntityId, kind: TrackId) -> std::path::PathBuf {
    let mut p = svc
        .data
        .resolve(&earshot_store::DataDir::audio_rel(meeting, kind))
        .unwrap()
        .into_os_string();
    p.push(".part");
    p.into()
}

fn activity(svc: &Services, meeting: EntityId) -> MeetingActivity {
    svc.meeting_activity(meeting).unwrap().unwrap()
}

pub(crate) fn quiet(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.1 * (i as f32 * 0.05).sin()).collect()
}

#[test]
fn recover_gives_an_interrupted_meeting_its_audio_its_duration_and_one_notice() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    // The mic stopped three blocks in, the loopback five: the shorter one is what was saved.
    let (mic, them) = (quiet(4096 * 3 + 500), quiet(4096 * 5 + 10));
    let m = crashed(
        &svc,
        &[(TrackId::Mic, &mic), (TrackId::Reference, &them)],
        1,
    );
    assert_eq!(activity(&svc, m), MeetingActivity::Interrupted);

    let report = recover_interrupted(&svc);
    let saved_ms = 4096 * 3 * 1000 / 16_000;
    assert_eq!(
        report.recovered,
        [RecoveredMeeting {
            meeting: m,
            saved_ms
        }]
    );
    assert!(
        report.failed.is_empty() && report.skipped.is_empty() && report.nothing_saved.is_empty()
    );
    assert_eq!(activity(&svc, m), MeetingActivity::Unprocessed);
    let meeting = svc.store().meeting(m).unwrap().unwrap();
    assert_eq!(meeting.duration_ms, Some(saved_ms));
    let rows = svc.store().audio_files(m).unwrap();
    assert_eq!(rows.len(), 2);
    let mic_row = rows.iter().find(|f| f.path.ends_with("mic.flac")).unwrap();
    assert_eq!(mic_row.frames, 4096 * 3);
    assert_eq!(
        mic_row.aec_version.as_deref(),
        Some(crate::live::AEC_VERSION)
    );
    assert!(!part(&svc, m, TrackId::Mic).exists());
    // No retention clock: the audio is kept whatever the policy.
    assert_eq!(
        earshot_store::retention_clock(&svc.store(), m).unwrap(),
        earshot_store::RetentionClock::NotStarted
    );

    // Shown once.
    assert_eq!(
        take_notices(&svc).unwrap(),
        [RecoveryNotice {
            meeting: m,
            saved_ms
        }]
    );
    assert!(take_notices(&svc).unwrap().is_empty());
    // A second start finds nothing to do.
    assert_eq!(recover_interrupted(&svc), RecoveryReport::default());
}

#[test]
fn recover_never_touches_a_meeting_a_job_of_this_process_holds() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    let mic = quiet(4096 * 2);
    let m = crashed(&svc, &[(TrackId::Mic, &mic)], 2);
    let before = std::fs::read(part(&svc, m, TrackId::Mic)).unwrap();
    {
        let _recording = svc.lease_meeting_for(m, MeetingJob::Recording).unwrap();
        let report = recover_interrupted(&svc);
        assert_eq!(report.skipped, [m]);
        assert!(report.recovered.is_empty());
        assert_eq!(std::fs::read(part(&svc, m, TrackId::Mic)).unwrap(), before);
        assert_eq!(svc.store().meeting(m).unwrap().unwrap().duration_ms, None);
        assert!(take_notices(&svc).unwrap().is_empty());
    }
    // Once nothing holds it, the next start recovers it.
    assert_eq!(recover_interrupted(&svc).recovered.len(), 1);
}

#[test]
fn recover_leaves_a_meeting_with_no_whole_frame_interrupted_and_its_files_alone() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    // Less than one block: the writer never wrote a frame, only the placeholder header.
    let mic = quiet(1000);
    let m = crashed(&svc, &[(TrackId::Mic, &mic)], 3);
    let before = std::fs::read(part(&svc, m, TrackId::Mic)).unwrap();
    assert_eq!(before.len(), 42);
    let report = recover_interrupted(&svc);
    assert_eq!(report.nothing_saved, [m]);
    assert!(report.recovered.is_empty());
    assert_eq!(activity(&svc, m), MeetingActivity::Interrupted);
    assert_eq!(std::fs::read(part(&svc, m, TrackId::Mic)).unwrap(), before);
    assert!(svc.store().audio_files(m).unwrap().is_empty());
    assert!(take_notices(&svc).unwrap().is_empty());
}

#[test]
fn recover_skips_finished_and_deleted_meetings() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    let finished = crate::testutil::meeting(&svc, "Finished", 4);
    let mic = quiet(4096 * 2);
    let deleted = crashed(&svc, &[(TrackId::Mic, &mic)], 5);
    svc.delete_meeting(deleted).unwrap();
    let report = recover_interrupted(&svc);
    assert_eq!(report, RecoveryReport::default());
    assert_eq!(
        svc.store().meeting(finished).unwrap().unwrap().duration_ms,
        Some(60_000)
    );
}

#[test]
fn recover_drops_a_notice_whose_meeting_was_deleted() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    let mic = quiet(4096 * 2);
    let m = crashed(&svc, &[(TrackId::Mic, &mic)], 6);
    assert_eq!(recover_interrupted(&svc).recovered.len(), 1);
    svc.delete_meeting(m).unwrap();
    // Deletion sweeps the notice itself; a crash between the tombstone and the sweep would
    // leave it, so it is written back: the meeting check alone must drop it.
    crate::local::set(&mut svc.store(), &notice_key(m), &encode_notice(4096)).unwrap();
    assert!(take_notices(&svc).unwrap().is_empty());
    assert!(
        svc.store()
            .local_value(notice_key(m).as_str())
            .unwrap()
            .is_none()
    );
}

/// T10.4n: the phone's way of showing a notice once: read without deleting, and deleted only
/// when its screen has drawn it, so a notice the screen never drew is not lost.
#[test]
fn recover_notices_are_kept_until_marked_shown() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    let (first, second) = (quiet(4096 * 2), quiet(4096 * 3));
    let a = crashed(&svc, &[(TrackId::Mic, &first)], 7);
    let b = crashed(&svc, &[(TrackId::Mic, &second)], 8);
    let report = recover_interrupted(&svc);
    assert_eq!(report.recovered.len(), 2);
    let mut expected: Vec<RecoveryNotice> = report
        .recovered
        .iter()
        .map(|r| RecoveryNotice {
            meeting: r.meeting,
            saved_ms: r.saved_ms,
        })
        .collect();
    expected.sort_by_key(|n| n.meeting);
    // Reading changes nothing: asked twice, the same notices.
    assert_eq!(pending_notices(&svc).unwrap(), expected);
    assert_eq!(pending_notices(&svc).unwrap(), expected);
    // Shown: that one is gone, the other stays.
    notice_shown(&svc, a).unwrap();
    let left: Vec<RecoveryNotice> = expected
        .iter()
        .copied()
        .filter(|n| n.meeting == b)
        .collect();
    assert_eq!(pending_notices(&svc).unwrap(), left);
    assert!(
        svc.store()
            .local_value(notice_key(a).as_str())
            .unwrap()
            .is_none()
    );
    // Marking again, or a meeting with no notice, is nothing.
    notice_shown(&svc, a).unwrap();
    notice_shown(&svc, EntityId::from_bytes([9; 16])).unwrap();
    assert_eq!(pending_notices(&svc).unwrap(), left);
    // The desktop's take still hands over what is left, once.
    assert_eq!(take_notices(&svc).unwrap(), left);
    assert!(pending_notices(&svc).unwrap().is_empty());
}

/// A notice whose meeting was deleted, or that this version cannot read, is never shown.
#[test]
fn recover_pending_notices_leave_out_deleted_meetings_and_unreadable_records() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    let mic = quiet(4096 * 2);
    let m = crashed(&svc, &[(TrackId::Mic, &mic)], 9);
    let kept = crashed(&svc, &[(TrackId::Mic, &mic)], 10);
    let bad = crashed(&svc, &[(TrackId::Mic, &mic)], 11);
    assert_eq!(recover_interrupted(&svc).recovered.len(), 3);
    let before = pending_notices(&svc).unwrap();
    assert_eq!(before.len(), 3);
    svc.delete_meeting(m).unwrap();
    // Deletion sweeps the notice itself; a crash between the tombstone and the sweep would
    // leave it, so it is written back: the meeting check alone must leave it out.
    crate::local::set(&mut svc.store(), &notice_key(m), &encode_notice(4096)).unwrap();
    crate::local::set(&mut svc.store(), &notice_key(bad), b"not a notice").unwrap();
    let after = pending_notices(&svc).unwrap();
    let live: Vec<RecoveryNotice> = before.into_iter().filter(|n| n.meeting == kept).collect();
    assert_eq!(after, live);
    assert!(after.iter().all(|n| n.meeting != m));
    // Neither holds anything to show, so both records are gone; the live one stays.
    for gone in [m, bad] {
        assert!(
            svc.store()
                .local_value(notice_key(gone).as_str())
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(pending_notices(&svc).unwrap(), live);
}

#[test]
fn recover_then_retranscribe_gives_a_final_transcript() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    // The level scene the final-pass fakes know (host tests), cut by a crash after 19 s.
    let mic = levels(20_000, &[(0.1, 1_000, 6_000)], 70);
    let them = levels(20_000, &[(0.4, 7_000, 12_000), (0.7, 13_000, 18_000)], 80);
    let m = crashed(
        &svc,
        &[(TrackId::Mic, &mic), (TrackId::Reference, &them)],
        7,
    );
    assert_eq!(recover_interrupted(&svc).recovered.len(), 1);
    let cancel = CancelToken::new();
    let done = crate::edit::retranscribe_with(&svc, m, &cancel, fake_post, &mut |_| {}).unwrap();
    assert!(done.missing_tracks.is_empty(), "{:?}", done.missing_tracks);
    assert!(matches!(done.post, HostPost::Done(_)), "{:?}", done.post);
    let finals =
        earshot_core::model::live_segments(&**svc.store(), m, TranscriptPass::Final).unwrap();
    assert!(!finals.is_empty());
    assert_eq!(activity(&svc, m), MeetingActivity::Ready);
}

/// Sets `meeting`'s duration as the end of a session does.
fn set_duration(svc: &Services, meeting: EntityId, ms: u64) {
    let clock = Arc::clone(&svc.clock);
    let mut db = svc.store();
    let mut m = db.meeting(meeting).unwrap().unwrap();
    let (store, hlc) = db.parts();
    m.duration_ms = Some(ms);
    m.meta.touch(hlc, &*clock);
    store.put_meeting(m).unwrap();
}

#[test]
fn recover_finishes_a_leftover_track_of_a_meeting_that_has_its_duration() {
    // The session saved the recording (duration set, the mic's row written) but the loopback's
    // file was left unfinished (its finish panicked, or its rename failed): the next start
    // finishes it and writes its row, and the duration the session set is kept.
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    let (mic, them) = (quiet(4096 * 4), quiet(4096 * 3 + 7));
    let m = crashed(
        &svc,
        &[(TrackId::Mic, &mic), (TrackId::Reference, &them)],
        8,
    );
    // Only the loopback is left: finish the mic as the session did.
    let first = recover_interrupted(&svc);
    assert_eq!(first.recovered.len(), 1);
    let _ = take_notices(&svc).unwrap();
    let mic_row = svc
        .store()
        .audio_files(m)
        .unwrap()
        .into_iter()
        .find(|f| f.path.ends_with("mic.flac"))
        .unwrap();
    {
        let mut db = svc.store();
        let tx_rows: Vec<_> = db.audio_files(m).unwrap();
        for row in tx_rows.into_iter().filter(|f| f.id != mic_row.id) {
            let path = svc.data.resolve(&row.path).unwrap();
            let mut part = path.clone().into_os_string();
            part.push(".part");
            std::fs::rename(&path, &part).unwrap();
            db.delete_audio_file(row.id).unwrap();
        }
    }
    set_duration(&svc, m, 9_999);
    assert!(part(&svc, m, TrackId::Reference).exists());

    let report = recover_interrupted(&svc);
    assert_eq!(report.leftovers_finished, [m], "{report:?}");
    assert!(report.recovered.is_empty() && report.failed.is_empty());
    let rows = svc.store().audio_files(m).unwrap();
    assert_eq!(rows.len(), 2);
    let them_row = rows
        .iter()
        .find(|f| f.path.ends_with("loopback.flac"))
        .unwrap();
    assert_eq!(them_row.frames, 4096 * 3);
    assert!(!part(&svc, m, TrackId::Reference).exists());
    assert_eq!(
        svc.store().meeting(m).unwrap().unwrap().duration_ms,
        Some(9_999),
        "the session's duration is kept"
    );
    assert!(take_notices(&svc).unwrap().is_empty(), "no recovery notice");
    // A second start finds nothing to do.
    assert_eq!(recover_interrupted(&svc), RecoveryReport::default());
}

#[test]
fn recover_never_adopts_an_empty_finished_file() {
    // A finished file with no frame and no row: never given a row (it would leave the
    // meeting Interrupted with a row), so each start ends the same way.
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    let m = crashed(&svc, &[(TrackId::Mic, &[])], 9);
    let _ = std::fs::remove_file(part(&svc, m, TrackId::Mic));
    svc.data
        .track_writer(m, TrackId::Mic, 16_000)
        .unwrap()
        .finish()
        .unwrap();
    for _ in 0..2 {
        let report = recover_interrupted(&svc);
        assert_eq!(report.nothing_saved, [m], "{report:?}");
        assert!(report.recovered.is_empty() && report.failed.is_empty());
        assert!(svc.store().audio_files(m).unwrap().is_empty());
        assert_eq!(activity(&svc, m), MeetingActivity::Interrupted);
    }
}

#[test]
fn recover_removes_a_stale_part_beside_a_finished_file_with_its_row() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    let mic = quiet(4096 * 2);
    let m = crashed(&svc, &[(TrackId::Mic, &mic)], 10);
    // The part is turned into a finished file without a row, and a stale part sits beside it.
    let stale = std::fs::read(part(&svc, m, TrackId::Mic)).unwrap();
    assert_eq!(recover_interrupted(&svc).recovered.len(), 1);
    std::fs::write(part(&svc, m, TrackId::Mic), &stale).unwrap();
    let report = recover_interrupted(&svc);
    assert_eq!(report.leftovers_finished, [m], "{report:?}");
    assert!(!part(&svc, m, TrackId::Mic).exists());
    assert_eq!(svc.store().audio_files(m).unwrap().len(), 1);
    assert_eq!(recover_interrupted(&svc), RecoveryReport::default());
}

/// Makes `meeting` read as recorded by another device, as sync stores it: its Meeting row (the
/// rule's reading) and its Track rows created there.
fn from_another_device(svc: &Services, meeting: EntityId) {
    let mut db = svc.store();
    let (store, _) = db.parts();
    let mut m = store.meeting(meeting).unwrap().unwrap();
    m.meta.origin_device_id = earshot_core::identity::DeviceId::from_bytes([0x5a; 16]);
    store.put_meeting(m).unwrap();
    for mut t in store.tracks(meeting).unwrap() {
        t.meta.origin_device_id = earshot_core::identity::DeviceId::from_bytes([0x5a; 16]);
        store.put_track(t).unwrap();
    }
}

/// T10.8h: a meeting another device is recording (its rows synced in, no duration yet) is
/// that device's: recovery never touches it, not even a `.part` at its layout path (audio never
/// syncs, so none should be there), and it reads as not finished elsewhere, never Interrupted.
/// Positive control: the same meeting with its tracks created here is recovered.
#[test]
fn recover_never_touches_a_meeting_another_device_records() {
    let dir = TempDir::new("recover");
    let (svc, _) = services(&dir);
    let mic = quiet(4096 * 2);
    let m = crashed(&svc, &[(TrackId::Mic, &mic)], 20);
    from_another_device(&svc, m);
    let before = std::fs::read(part(&svc, m, TrackId::Mic)).unwrap();
    assert_eq!(activity(&svc, m), MeetingActivity::UnfinishedElsewhere);
    assert_eq!(recover_interrupted(&svc), RecoveryReport::default());
    assert_eq!(std::fs::read(part(&svc, m, TrackId::Mic)).unwrap(), before);
    assert_eq!(svc.store().meeting(m).unwrap().unwrap().duration_ms, None);
    assert!(svc.store().audio_files(m).unwrap().is_empty());
    assert!(take_notices(&svc).unwrap().is_empty());
    assert_eq!(activity(&svc, m), MeetingActivity::UnfinishedElsewhere);
    // The usual case: nothing of it on disk here. Still untouched.
    let bare = crashed(&svc, &[(TrackId::Mic, &[])], 21);
    std::fs::remove_file(part(&svc, bare, TrackId::Mic)).unwrap();
    from_another_device(&svc, bare);
    assert_eq!(recover_interrupted(&svc), RecoveryReport::default());
    assert_eq!(activity(&svc, bare), MeetingActivity::UnfinishedElsewhere);
    // Control: a meeting recorded here with the same leftovers is recovered.
    let here = crashed(&svc, &[(TrackId::Mic, &mic)], 22);
    assert_eq!(recover_interrupted(&svc).recovered.len(), 1);
    assert_eq!(activity(&svc, here), MeetingActivity::Unprocessed);
}
