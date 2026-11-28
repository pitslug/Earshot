//! The meeting list builder (moved from the desktop's `ipc_tests`, T10.2b1a; the tests of the
//! command and of the desktop's damage scans stay there).

use std::sync::Arc;

use earshot_core::asr::{BackendInfo, BackendKind};
use earshot_core::identity::{Clock, EntityId};
use earshot_core::model::{Meeting, MeetingRepo, Stamp, TranscriptPass};
use earshot_core::prompt::Template;
use earshot_runtime::{MeetingJob, Services};
use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;

use super::*;
use crate::testutil::{Heard, T0, TempDir, services};

/// The list with its damage reports heard by nothing (the tests of the reports are below).
fn meeting_list(svc: &Services) -> Result<MeetingListView, ViewError> {
    super::meeting_list(svc, &Heard::default())
}

/// A meeting row written the way the runtime writes one (`live::start_live`): stamped
/// with the services' clock and HLC under the store lock. Distinct seeds per call.
fn meeting(
    svc: &Services,
    title: &str,
    started: u64,
    duration: Option<u64>,
    seed: u64,
) -> EntityId {
    let clock: Arc<dyn Clock + Send + Sync> = Arc::clone(&svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut db = svc.store();
    let (store, hlc) = db.parts();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    let mut m = Meeting::new(title, started, 600, Template::General, &mut stamp);
    m.duration_ms = duration;
    let id = m.id;
    store.put_meeting(m).unwrap();
    id
}

/// Records that the final pass ran on `meeting` (what makes a meeting without speech
/// `Ready`).
fn final_pass_ran(svc: &Services, meeting: EntityId) {
    let mut db = svc.store();
    earshot_runtime::pass_backend::record_pass_backend(
        &mut db,
        meeting,
        TranscriptPass::Final,
        None,
        &BackendInfo {
            kind: BackendKind::Cpu,
            device: "cpu".into(),
            model: "ggml-base.en".into(),
        },
    )
    .unwrap();
}

#[test]
fn list_meetings_returns_live_meetings_newest_first_without_deleted_ones() {
    let dir = TempDir::new("list");
    let svc = services(&dir);
    let old = meeting(&svc, "Budget review", T0, Some(1_800_000), 1);
    let gone = meeting(&svc, "Deleted", T0 + 60_000, Some(60_000), 2);
    let new = meeting(&svc, "Design sync", T0 + 3_600_000, None, 3);
    let mid = meeting(&svc, "", T0 + 1_800_000, Some(900_000), 4);
    svc.delete_meeting(gone).unwrap();

    let list = meeting_list(&svc).unwrap().meetings;
    let ids: Vec<String> = list.iter().map(|m| m.id.clone()).collect();
    assert_eq!(ids, [new.to_string(), mid.to_string(), old.to_string()]);
    assert_eq!(list[0].title, "Design sync");
    assert_eq!(
        list[0].started_at_ms,
        i64::try_from(T0 + 3_600_000).unwrap()
    );
    assert_eq!(list[0].duration_ms, None);
    assert_eq!(list[1].title, "");
    assert_eq!(list[1].duration_ms, Some(900_000));
}

#[test]
fn list_meetings_states_follow_the_runtime_activity() {
    let dir = TempDir::new("states");
    let svc = services(&dir);
    let recording = meeting(&svc, "Recording", T0 + 5_000, None, 11);
    let processing = meeting(&svc, "Processing", T0 + 4_000, Some(60_000), 12);
    let _interrupted = meeting(&svc, "Interrupted", T0 + 3_000, None, 13);
    let _unprocessed = meeting(&svc, "Unprocessed", T0 + 2_000, Some(60_000), 14);
    let ready = meeting(&svc, "Ready", T0 + 1_000, Some(60_000), 15);
    final_pass_ran(&svc, ready);
    let _rec = svc
        .lease_meeting_for(recording, MeetingJob::Recording)
        .unwrap();
    let _proc = svc
        .lease_meeting_for(processing, MeetingJob::Processing)
        .unwrap();

    let states: Vec<(String, MeetingState)> = meeting_list(&svc)
        .unwrap()
        .meetings
        .into_iter()
        .map(|m| (m.title, m.state))
        .collect();
    let want = [
        ("Recording", MeetingState::Recording),
        ("Processing", MeetingState::Processing),
        ("Interrupted", MeetingState::Interrupted),
        ("Unprocessed", MeetingState::Unprocessed),
        ("Ready", MeetingState::Ready),
    ];
    assert_eq!(states, want.map(|(t, s)| (t.to_owned(), s)).to_vec());
    // The leases are this process's: once dropped the meetings read from their rows.
    drop(_rec);
    drop(_proc);
    let after: Vec<MeetingState> = meeting_list(&svc)
        .unwrap()
        .meetings
        .into_iter()
        .map(|m| m.state)
        .collect();
    assert_eq!(
        after[..2],
        [MeetingState::Interrupted, MeetingState::Unprocessed]
    );
}

/// Adds a mic track to `meeting` and one segment of `pass` on it, tombstoned when `gone`.
fn segment(svc: &Services, meeting: EntityId, pass: TranscriptPass, gone: bool, seed: u64) {
    use earshot_core::asr::{MeetingTime, Segment, Word};
    use earshot_core::capture::TrackId;
    use earshot_core::model::{ClockDomain, MeetingRepo, SegmentRow, Track};
    let clock: Arc<dyn Clock + Send + Sync> = Arc::clone(&svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut db = svc.store();
    let (store, hlc) = db.parts();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    let track = Track::new(meeting, TrackId::Mic, None, ClockDomain::Replay, &mut stamp);
    store.put_track(track.clone()).unwrap();
    let s = Segment::from_words(
        EntityId::generate(stamp.clock, &mut *stamp.rng),
        track.id,
        vec![Word::new("hello", 0, 400, 0.9)],
        MeetingTime::ZERO,
    );
    let mut row = SegmentRow::new(meeting, pass, s, &mut *stamp.hlc, stamp.clock);
    if gone {
        row.meta.mark_deleted(&mut *stamp.hlc, stamp.clock);
    }
    store.put_segment(row).unwrap();
}

#[test]
fn list_meetings_final_transcript_answer_equals_loading_the_segments() {
    // T9.24a: the list asks the store whether a live Final segment exists instead of loading
    // every segment. Its states must equal the rule it replaced (`live_segments` of the Final
    // pass non-empty, or the final pass recorded as run).
    let dir = TempDir::new("final-exists");
    let svc = services(&dir);
    let fin = meeting(&svc, "Final", T0 + 6_000, Some(60_000), 31);
    segment(&svc, fin, TranscriptPass::Final, false, 41);
    let draft = meeting(&svc, "Draft", T0 + 5_000, Some(60_000), 32);
    segment(&svc, draft, TranscriptPass::Live, false, 42);
    let empty = meeting(&svc, "Empty", T0 + 4_000, Some(60_000), 33);
    let tomb = meeting(&svc, "Tombstoned final", T0 + 3_000, Some(60_000), 34);
    segment(&svc, tomb, TranscriptPass::Final, true, 43);
    let both = meeting(&svc, "Draft and final", T0 + 2_000, Some(60_000), 35);
    segment(&svc, both, TranscriptPass::Live, false, 44);
    segment(&svc, both, TranscriptPass::Final, false, 45);
    let silent = meeting(&svc, "Final pass, no speech", T0 + 1_000, Some(60_000), 36);
    final_pass_ran(&svc, silent);

    let list = meeting_list(&svc).unwrap().meetings;
    let states: Vec<(&str, MeetingState)> =
        list.iter().map(|m| (m.title.as_str(), m.state)).collect();
    assert_eq!(
        states,
        [
            ("Final", MeetingState::Ready),
            ("Draft", MeetingState::Unprocessed),
            ("Empty", MeetingState::Unprocessed),
            ("Tombstoned final", MeetingState::Unprocessed),
            ("Draft and final", MeetingState::Ready),
            ("Final pass, no speech", MeetingState::Ready),
        ]
    );
    // The replaced rule, computed from the loaded segments, gives the same answer.
    let db = svc.store();
    for (item, id) in list.iter().zip([fin, draft, empty, tomb, both, silent]) {
        let old_ready = !earshot_core::model::live_segments(&**db, id, TranscriptPass::Final)
            .unwrap()
            .is_empty()
            || earshot_runtime::pass_backend::pass_backend(&db, id, TranscriptPass::Final, None)
                .unwrap()
                .is_some();
        let old = if old_ready {
            MeetingState::Ready
        } else {
            MeetingState::Unprocessed
        };
        assert_eq!(item.state, old, "{}", item.title);
    }
}

/// Stores a new current summary of `meeting` (tombstoning the one before, as a re-summary does).
fn summary(svc: &Services, meeting: EntityId, seed: u64) -> EntityId {
    use earshot_core::model::{MeetingRepo, Summary};
    let clock: Arc<dyn Clock + Send + Sync> = Arc::clone(&svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut db = svc.store();
    let (store, hlc) = db.parts();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    for mut old in store.summaries(meeting).unwrap() {
        if !old.meta.deleted {
            old.meta.mark_deleted(stamp.hlc, stamp.clock);
            store.put_summary(old).unwrap();
        }
    }
    let body = earshot_core::summary::SummaryV1 {
        title: "Plan".into(),
        tldr: "Agreed.".into(),
        enhanced_notes: Vec::new(),
        decisions: Vec::new(),
        action_items: Vec::new(),
        open_questions: Vec::new(),
        topics: Vec::new(),
    };
    let s = Summary::new(meeting, Template::General, None, body, &mut stamp);
    let id = s.id;
    store.put_summary(s).unwrap();
    id
}

#[test]
fn list_meetings_marks_a_summary_this_device_has_not_opened() {
    use earshot_runtime::summary_seen::{mark_existing_once, mark_seen};
    let dir = TempDir::new("list-new-summary");
    let svc = services(&dir);
    let old = meeting(&svc, "Before the upgrade", T0, Some(60_000), 51);
    summary(&svc, old, 61);
    // The first start of this version marks what was already there as seen.
    assert_eq!(mark_existing_once(&svc).unwrap(), 1);
    let fresh = meeting(&svc, "Summarised", T0 + 60_000, Some(60_000), 52);
    meeting(&svc, "No summary", T0 + 120_000, Some(60_000), 53);
    let first = summary(&svc, fresh, 62);
    let new = |svc: &Services| -> Vec<(String, bool)> {
        meeting_list(svc)
            .unwrap()
            .meetings
            .into_iter()
            .map(|m| (m.title, m.new_summary))
            .collect()
    };
    let want = |fresh_new: bool| {
        vec![
            ("No summary".to_owned(), false),
            ("Summarised".to_owned(), fresh_new),
            ("Before the upgrade".to_owned(), false),
        ]
    };
    assert_eq!(new(&svc), want(true));
    // Opened in the detail: the mark goes.
    assert!(mark_seen(&svc, fresh, first).unwrap());
    assert_eq!(new(&svc), want(false));
    // A re-summary is a new row: new again.
    summary(&svc, fresh, 63);
    assert_eq!(new(&svc), want(true));
}

/// T14.13: the list is one read of the store: each meeting's folder is resolved as
/// `folders::meeting_folders` resolves it, and its other columns are as before.
#[test]
fn list_meetings_resolves_folders_as_the_runtime_does_in_the_same_read() {
    let dir = TempDir::new("ipc-list-folders");
    let svc = services(&dir);
    let filed = meeting(&svc, "Filed", T0, Some(60_000), 1);
    let loose = meeting(&svc, "Loose", T0 + 1, Some(60_000), 2);
    let dangling = meeting(&svc, "Dangling", T0 + 2, Some(60_000), 3);
    let folder = earshot_runtime::folders::create(&svc, "Planning").unwrap();
    earshot_runtime::folders::move_meeting(&svc, filed, Some(folder)).unwrap();
    // A folder id naming nothing (sync may deliver a meeting before its folder).
    {
        let mut db = svc.store();
        let mut m = db.meeting(dangling).unwrap().unwrap();
        m.folder_id = Some(loose);
        db.put_meeting(m).unwrap();
    }
    let by_runtime = earshot_runtime::folders::meeting_folders(&svc).unwrap();
    let list = meeting_list(&svc).unwrap().meetings;
    assert_eq!(list.len(), 3);
    // Newest first, as before.
    let titles: Vec<&str> = list.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(titles, ["Dangling", "Loose", "Filed"]);
    for item in &list {
        let id: EntityId = item.id.parse().unwrap();
        assert_eq!(
            item.folder_id,
            by_runtime.get(&id).map(ToString::to_string),
            "{}",
            item.title
        );
    }
    let folder_of = |title: &str| {
        list.iter()
            .find(|m| m.title == title)
            .unwrap()
            .folder_id
            .clone()
    };
    assert_eq!(folder_of("Filed"), Some(folder.to_string()));
    assert_eq!(folder_of("Loose"), None);
    assert_eq!(
        folder_of("Dangling"),
        None,
        "an unknown folder reads as none"
    );
}

#[test]
fn list_meetings_of_an_empty_store_is_empty() {
    let dir = TempDir::new("empty");
    assert_eq!(meeting_list(&services(&dir)).unwrap().meetings, []);
}

/// Damages one row by SQL: `table`'s text `column` of `id` becomes bytes that are not UTF-8.
fn damage(dir: &TempDir, table: &str, column: &str, id: EntityId) {
    let c = rusqlite::Connection::open(dir.0.join("data").join("earshot.db")).unwrap();
    let changed = c
        .execute(
            &format!("UPDATE {table} SET {column} = CAST(X'FF00FE' AS TEXT) WHERE id = ?1"),
            rusqlite::params![id.as_uuid().as_bytes().to_vec()],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

/// T10.2b1a: the list reports what it read past to the caller's [`DamageReport`], by the scope
/// the desktop's scans compare with: a damaged meeting row and a damaged folder row count
/// together under meetings and folders, and are left out of the list. Control: with no damage
/// every report is zero.
#[test]
fn list_meetings_reports_damaged_rows_to_the_callers_seam() {
    for damaged in [true, false] {
        let dir = TempDir::new("list-seam");
        let svc = services(&dir);
        let kept = meeting(&svc, "Invented planning", T0, Some(60_000), 101);
        let broken = meeting(&svc, "Invented review", T0 + 60_000, Some(60_000), 102);
        let folder = earshot_runtime::folders::create(&svc, "Invented folder").unwrap();
        if damaged {
            damage(&dir, "meeting", "title", broken);
            damage(&dir, "folder", "name", folder);
        }
        let heard = Heard::default();
        let view = super::meeting_list(&svc, &heard).unwrap();
        let ids: Vec<String> = view.meetings.iter().map(|m| m.id.clone()).collect();
        let mut want = Vec::new();
        if !damaged {
            want.push(broken.to_string());
        }
        want.push(kept.to_string());
        assert_eq!(ids, want);
        let expected = if damaged {
            vec![(DamageScope::MeetingsAndFolders, 2)]
        } else {
            Vec::new()
        };
        assert_eq!(heard.nonzero(), expected);
        // Both scopes are always reported, so a scan can compare each with its figure.
        let scopes: Vec<DamageScope> = heard.0.borrow().iter().map(|r| r.0).collect();
        assert_eq!(
            scopes,
            [DamageScope::MeetingsAndFolders, DamageScope::Total]
        );
    }
}

/// With no meeting listed, a damaged folder row is still read and reported.
#[test]
fn list_meetings_with_no_meeting_still_reports_a_damaged_folder() {
    let dir = TempDir::new("list-seam-empty");
    let svc = services(&dir);
    let folder = earshot_runtime::folders::create(&svc, "Invented folder").unwrap();
    damage(&dir, "folder", "name", folder);
    let heard = Heard::default();
    assert!(
        super::meeting_list(&svc, &heard)
            .unwrap()
            .meetings
            .is_empty()
    );
    assert_eq!(heard.nonzero(), [(DamageScope::MeetingsAndFolders, 1)]);
}
