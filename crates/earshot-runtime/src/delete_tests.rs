//! Meeting deletion tests (temp data directory and vault). Every name contains `delete`.

use earshot_core::asr::FakeTranscriber;
use earshot_core::asr::Transcriber;
use earshot_core::capture::TrackId;
use earshot_core::export::ExportOptions;
use earshot_core::identity::DeviceId;
use earshot_core::model::{AudioFileRepo, ExportRepo, TranscriptPass};
use earshot_store::{AudioProvenance, DataDir};
use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;

use super::*;
use crate::local::{LocalKey, MeetingRecord};
use crate::testutil::{TempDir, meeting, services};

/// A key of `record` for `meeting`, built by the production key builder of that record.
/// Exhaustive: a new kind of meeting record must be added here, and is then checked below.
fn production_key(record: MeetingRecord, meeting: EntityId, device: DeviceId) -> LocalKey {
    match record {
        MeetingRecord::LiveStretches => crate::stretches::record_key(meeting, TrackId::Mic),
        MeetingRecord::LiveSpeakers => crate::speakers::record_key(meeting, TrackId::Reference),
        MeetingRecord::EchoLocks => crate::echo::locks_key(meeting),
        MeetingRecord::EchoReport => crate::echo::report_key(meeting, TranscriptPass::Final),
        MeetingRecord::PassBackend => {
            crate::backends::pass_key(meeting, TranscriptPass::Live, Some(TrackId::Mic))
        }
        MeetingRecord::ExportFingerprint => crate::export::fingerprint_key(device, meeting),
        MeetingRecord::SpeakerIdentities => crate::identities::record_key(meeting),
        MeetingRecord::LiveSummaries => crate::live_summaries::record_key(meeting),
        MeetingRecord::SummaryHandovers => crate::claude_code::record_key(meeting),
        MeetingRecord::AudioRetention => crate::retention::clock_key(meeting),
        MeetingRecord::KeptLocal => crate::keep_local::record_key(meeting),
        MeetingRecord::WordChoices => crate::word_choices::record_key(meeting),
        MeetingRecord::RecoveredRecording => crate::recover::notice_key(meeting),
        MeetingRecord::SummaryEdits => crate::summary_edits::record_key(meeting),
        MeetingRecord::VoiceprintMe => crate::identities::voiceprint_me_key(meeting),
        MeetingRecord::SummaryRun => crate::summary_order::run::record_key(meeting),
        MeetingRecord::UnknownLines => crate::unknown_lines::record_key(meeting),
        MeetingRecord::SummarySeen => crate::summary_seen::record_key(meeting),
        MeetingRecord::SummaryNames => crate::summary_names::record_key(meeting),
    }
}

fn needle(seed: u8) -> Vec<u8> {
    (0..24u8)
        .map(|i| seed ^ i.wrapping_mul(41) ^ 0x5A)
        .collect()
}

fn on_disk(db: &std::path::Path, needle: &[u8]) -> bool {
    ["", "-wal", "-journal"].iter().any(|suffix| {
        std::fs::read(format!("{}{suffix}", db.display()))
            .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle))
    })
}

/// Writes a record of every kind for `meeting` (each value carries `needle`).
fn records_of(svc: &Services, meeting: EntityId, needle: &[u8]) -> Vec<LocalKey> {
    let mut db = svc.store();
    let device = db.device();
    MeetingRecord::ALL
        .iter()
        .map(|&r| {
            let key = production_key(r, meeting, device);
            let mut value = b"record:".to_vec();
            value.extend_from_slice(needle);
            crate::local::set(&mut db, &key, &value).unwrap();
            key
        })
        .collect()
}

fn mic_audio(svc: &Services, meeting: EntityId) -> std::path::PathBuf {
    let mut db = svc.store();
    let track = db
        .tracks(meeting)
        .unwrap()
        .into_iter()
        .find(|t| t.kind == TrackId::Mic)
        .unwrap();
    let mut w = svc
        .data
        .track_writer(meeting, TrackId::Mic, 16_000)
        .unwrap();
    w.write(&[0.2; 320]).unwrap();
    let prov = AudioProvenance {
        pipeline_version: "p".into(),
        aec_version: None,
    };
    let clock = Arc::clone(&svc.clock);
    db.finalize_track_audio(
        w,
        &svc.data,
        &track,
        prov,
        &*clock,
        // Distinct seeds per meeting: ids from one seed and clock collide.
        &mut ChaCha8Rng::seed_from_u64(u64::from(meeting.as_uuid().as_bytes()[15])),
    )
    .unwrap();
    svc.data
        .resolve(&DataDir::audio_rel(meeting, TrackId::Mic))
        .unwrap()
}

#[test]
fn delete_meeting_leaves_no_row_file_or_local_value_of_it() {
    let dir = TempDir::new("delete");
    let (svc, _clock) = services(&dir);
    let vault = dir.0.join("vault");
    std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
    // The title is the needle for row content (both meetings share their transcript text).
    let title = "Title-needle-c41d7e";
    let m = meeting(&svc, title, 1);
    let keep = meeting(&svc, "Keep me", 2);
    let audio = mic_audio(&svc, m);
    let kept_audio = mic_audio(&svc, keep);

    // The production writers run too (their keys are the same builders as below).
    crate::export::export_meeting(
        &svc,
        &vault,
        m,
        &ExportOptions::default(),
        &mut ChaCha8Rng::seed_from_u64(3),
    )
    .unwrap();
    crate::echo::record_echo_locks(&mut svc.store(), m, &[]).unwrap();
    crate::backends::record_pass_backend(
        &mut svc.store(),
        m,
        TranscriptPass::Final,
        None,
        &FakeTranscriber::scripted([]).backend_info(),
    )
    .unwrap();
    let mine = records_of(&svc, m, &needle(1));
    let theirs = records_of(&svc, keep, &needle(2));
    // A meeting whose session was withdrawn (tombstoned) without its records ever being
    // cleaned: they are swept by this deletion.
    let withdrawn = meeting(&svc, "Withdrawn", 3);
    let stale = records_of(&svc, withdrawn, &needle(3));
    {
        let clock = Arc::clone(&svc.clock);
        let mut db = svc.store();
        let mut row = db.meeting(withdrawn).unwrap().unwrap();
        let (store, hlc) = db.parts();
        row.meta.mark_deleted(hlc, &*clock);
        store.put_meeting(row).unwrap();
    }
    let device = svc.store().device();
    let note_count = || {
        std::fs::read_dir(vault.join("Meetings"))
            .unwrap()
            .flatten()
            .count()
    };
    assert_eq!(note_count(), 1);
    svc.store().checkpoint().unwrap();
    let db_path = svc.data.db_path();
    assert!(on_disk(&db_path, &needle(1)), "sanity");
    assert!(on_disk(&db_path, title.as_bytes()), "sanity");

    let reader = earshot_store::Store::open(&db_path).unwrap();
    let report = svc.delete_meeting(m).unwrap();
    assert_eq!(report.audio_files_deleted, 1);
    assert_eq!(report.export_records_removed, 1);
    assert_eq!(
        report.local_values_erased,
        mine.len() + 1 + stale.len(),
        "{report:?}"
    );

    let db = svc.store();
    // No local value of the deleted (or withdrawn) meeting remains; others stay.
    let left: Vec<String> = db
        .local_keys()
        .unwrap()
        .into_iter()
        .filter(|k| matches!(crate::local::meeting_of(k), Some(x) if x == m || x == withdrawn))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    for k in &theirs {
        assert!(db.local_value(k.as_str()).unwrap().is_some(), "{k:?}");
    }
    // No live row, no file, no export record; the vault note is the user's and stays.
    assert!(db.meeting(m).unwrap().unwrap().meta.deleted);
    assert!(db.tracks(m).unwrap().iter().all(|t| t.meta.deleted));
    assert!(db.speakers(m).unwrap().iter().all(|s| s.meta.deleted));
    assert!(db.segments(m).unwrap().iter().all(|s| s.meta.deleted));
    assert!(db.notes(m).unwrap().iter().all(|n| n.meta.deleted));
    assert!(db.audio_files(m).unwrap().is_empty());
    assert!(!audio.exists());
    assert!(kept_audio.exists());
    assert_eq!(db.export_record(m, device).unwrap(), None);
    assert!(!db.meeting(keep).unwrap().unwrap().meta.deleted);
    drop(db);
    assert_eq!(note_count(), 1, "the exported note is left alone");
    // Erased on disk too, with another connection open.
    for n in [1, 3] {
        assert!(
            !on_disk(&db_path, &needle(n)),
            "record bytes of meeting {n}"
        );
    }
    assert!(
        !on_disk(&db_path, title.as_bytes()),
        "the deleted meeting's title survived"
    );
    assert!(
        on_disk(&db_path, &needle(2)),
        "the kept meeting's records stay"
    );
    drop(svc);
    drop(reader);
}

#[test]
fn delete_meeting_is_refused_while_a_job_holds_it() {
    let dir = TempDir::new("delete-busy");
    let (svc, _clock) = services(&dir);
    let m = meeting(&svc, "Busy", 1);
    let lease = svc.lease_meeting(m).unwrap();
    let second = svc.lease_meeting(m).unwrap();
    let err = svc.delete_meeting(m).unwrap_err();
    assert!(
        matches!(err, RuntimeError::MeetingBusy(x) if x == m),
        "{err:?}"
    );
    assert!(err.is_retryable());
    drop(lease);
    assert!(
        matches!(svc.delete_meeting(m), Err(RuntimeError::MeetingBusy(_))),
        "every lease counts"
    );
    drop(second);
    assert!(!svc.store().meeting(m).unwrap().unwrap().meta.deleted);

    // While a deletion runs, no job can start on the meeting, and another deletion waits.
    let claim = svc.begin_deletion(m).unwrap();
    assert!(matches!(
        svc.lease_meeting(m),
        Err(RuntimeError::MeetingBusy(_))
    ));
    assert!(matches!(
        svc.delete_meeting(m),
        Err(RuntimeError::MeetingBusy(_))
    ));
    let other = meeting(&svc, "Other", 2);
    drop(svc.lease_meeting(other).unwrap());
    drop(claim);
    svc.delete_meeting(m).unwrap();
    assert!(svc.store().meeting(m).unwrap().unwrap().meta.deleted);
    // Deleting again is a clean no-op; an unknown meeting is an error.
    assert_eq!(svc.delete_meeting(m).unwrap(), Default::default());
    let ghost = EntityId::from_bytes([7; 16]);
    assert!(matches!(
        svc.delete_meeting(ghost),
        Err(RuntimeError::Store(earshot_store::StoreError::Repo(_)))
    ));
}

/// T14.26: a meeting with a segment row the store cannot read is still deleted, the row's text
/// erased with the rest.
#[test]
fn delete_meeting_with_a_segment_row_that_does_not_read() {
    let dir = TempDir::new("delete-damaged-row");
    let (svc, _clock) = services(&dir);
    let m = meeting(&svc, "Damaged", 1);
    let rows = svc.store().segments(m).unwrap();
    assert!(rows.len() >= 2);
    {
        let c = rusqlite::Connection::open(svc.data.db_path()).unwrap();
        let n = c
            .execute(
                "UPDATE segment SET words = 'not json' WHERE id = ?1",
                [rows[0].segment.id.as_uuid().as_bytes().to_vec()],
            )
            .unwrap();
        assert_eq!(n, 1);
    }
    assert!(svc.store().segments(m).is_err());
    svc.delete_meeting(m).unwrap();
    assert!(svc.store().meeting(m).unwrap().unwrap().meta.deleted);
    let rows = svc.store().segments(m).unwrap();
    assert!(
        rows.iter()
            .all(|r| r.meta.deleted && r.segment.text.is_empty() && r.segment.words.is_empty()),
        "every row erased, the damaged one included"
    );
}

/// T14.26: a meeting whose own row does not read is answered for a deletion (its leases still
/// count) and deleted, ending as a tombstone that reads and syncs.
#[test]
fn delete_meeting_whose_meeting_row_does_not_read() {
    let dir = TempDir::new("delete-damaged-meeting");
    let (svc, _clock) = services(&dir);
    let m = meeting(&svc, "Damaged", 1);
    {
        let c = rusqlite::Connection::open(svc.data.db_path()).unwrap();
        let n = c
            .execute(
                "UPDATE meeting SET template = 'bogus' WHERE id = ?1",
                [m.as_uuid().as_bytes().to_vec()],
            )
            .unwrap();
        assert_eq!(n, 1);
    }
    assert!(svc.meeting_activity(m).is_err(), "the row does not read");
    assert_eq!(
        svc.deletion_activity(m).unwrap(),
        Some(crate::MeetingActivity::Ready)
    );
    // A job's lease is in memory and still counts.
    let lease = svc
        .lease_meeting_for(m, crate::MeetingJob::Processing)
        .unwrap();
    assert_eq!(
        svc.deletion_activity(m).unwrap(),
        Some(crate::MeetingActivity::Processing)
    );
    assert!(matches!(
        svc.delete_meeting(m),
        Err(RuntimeError::MeetingBusy(_))
    ));
    drop(lease);
    svc.delete_meeting(m).unwrap();
    let row = svc.store().meeting(m).unwrap().unwrap();
    assert!(row.meta.deleted && row.title.is_empty(), "{row:?}");
    assert_eq!(svc.deletion_activity(m).unwrap(), None);
    assert_eq!(svc.meeting_activity(m).unwrap(), None);
}

#[test]
fn delete_meeting_keeps_records_of_a_deleted_meeting_a_job_still_holds() {
    let dir = TempDir::new("delete-held");
    let (svc, _clock) = services(&dir);
    let m = meeting(&svc, "Delete me", 1);
    let held = meeting(&svc, "Held", 2);
    let keys = records_of(&svc, held, &needle(4));
    {
        let clock = Arc::clone(&svc.clock);
        let mut db = svc.store();
        let mut row = db.meeting(held).unwrap().unwrap();
        let (store, hlc) = db.parts();
        row.meta.mark_deleted(hlc, &*clock);
        store.put_meeting(row).unwrap();
    }
    let lease = svc.lease_meeting(held).unwrap();
    svc.delete_meeting(m).unwrap();
    for k in &keys {
        assert!(
            svc.store().local_value(k.as_str()).unwrap().is_some(),
            "{k:?}"
        );
    }
    drop(lease);
    // The next deletion sweeps them.
    svc.delete_meeting(m).unwrap();
    for k in &keys {
        assert_eq!(svc.store().local_value(k.as_str()).unwrap(), None, "{k:?}");
    }
}

#[test]
fn delete_meeting_export_skips_a_meeting_being_deleted() {
    let dir = TempDir::new("delete-export");
    let (svc, _clock) = services(&dir);
    let vault = dir.0.join("vault");
    std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
    let m = meeting(&svc, "Being deleted", 1);
    let claim = svc.begin_deletion(m).unwrap();
    let err = crate::export::export_meeting(
        &svc,
        &vault,
        m,
        &ExportOptions::default(),
        &mut ChaCha8Rng::seed_from_u64(1),
    )
    .unwrap_err();
    assert!(matches!(err, RuntimeError::MeetingBusy(_)), "{err:?}");
    let all = crate::export::export_meetings(
        &svc,
        &vault,
        crate::export::ExportSelection::All,
        &ExportOptions::default(),
        &mut ChaCha8Rng::seed_from_u64(1),
    )
    .unwrap()
    .results;
    assert!(all.is_empty(), "{all:?}");
    drop(claim);
}

/// T10.8t: the rule over the vault's list, clock-free (ages in the relay's seconds). Each case
/// with its just-missed control: a device still registered is not removed; one last seen 6 days
/// ago is not a week, one second short of the limit is not, the limit itself is; unknown is
/// never a case; sync off is.
#[test]
fn delete_stuck_case_follows_the_rule_on_a_clock_free_seam() {
    let origin = DeviceId::from_bytes([0x5a; 16]);
    let other = DeviceId::from_bytes([0x11; 16]);
    let day = 24 * 60 * 60;
    let listed = |seen: u64| SyncFacts::Devices(vec![(other, 0), (origin, seen)]);
    assert_eq!(STUCK_AFTER_S, 7 * day);
    // Removed: not in a list that was read.
    assert_eq!(
        stuck_case(origin, &SyncFacts::Devices(vec![(other, 0)])),
        Some(StuckCase::Removed)
    );
    assert_eq!(
        stuck_case(origin, &listed(0)),
        None,
        "control: still registered"
    );
    // Not seen for a week.
    assert_eq!(
        stuck_case(origin, &listed(6 * day)),
        None,
        "control: 6 days"
    );
    assert_eq!(stuck_case(origin, &listed(STUCK_AFTER_S - 1)), None);
    assert_eq!(
        stuck_case(origin, &listed(STUCK_AFTER_S)),
        Some(StuckCase::NotSeen)
    );
    assert_eq!(
        stuck_case(origin, &listed(30 * day)),
        Some(StuckCase::NotSeen)
    );
    // Sync off or not set up; unknown never.
    assert_eq!(
        stuck_case(origin, &SyncFacts::Off),
        Some(StuckCase::SyncOff)
    );
    assert_eq!(stuck_case(origin, &SyncFacts::Unknown), None);
}

/// T10.8t: what sync says, from the store, the vault and the relay's list. Sync off or no
/// secrets is Off without asking the relay; on and set up reads the list (each device and the
/// seconds since it last called the relay); a list that cannot be read is Unknown.
#[test]
fn delete_sync_facts_read_the_switch_the_vault_and_the_list() {
    use crate::sync::{MemoryVault, SyncDevice, SyncProblem, SyncVault};
    let dir = TempDir::new("delete-sync-facts");
    let (svc, _) = services(&dir);
    let vault = MemoryVault::default();
    let asked = std::cell::Cell::new(0);
    let never = || -> Result<Vec<SyncDevice>, SyncProblem> {
        asked.set(asked.get() + 1);
        Err(SyncProblem::Vault)
    };
    assert_eq!(
        sync_facts(&svc, &vault, never),
        SyncFacts::Off,
        "off by default"
    );
    crate::sync::set_sync_on(&svc, true).unwrap();
    assert_eq!(
        sync_facts(&svc, &vault, never),
        SyncFacts::Off,
        "on, not set up"
    );
    assert_eq!(asked.get(), 0, "the relay is not asked");
    vault
        .save(
            &crate::sync::VaultKey::from_bytes([7; 32]),
            &crate::sync::DeviceToken::new("invented-token".into()),
        )
        .unwrap();
    assert!(vault.has().unwrap());
    let origin = DeviceId::from_bytes([0x5a; 16]);
    let device = SyncDevice {
        device: origin,
        this_device: false,
        name: None,
        online: false,
        recording: false,
        offers_summaries: false,
        writer_kind: None,
        model_place: None,
        short_id: "5a5a5a5a".into(),
        joined_unix_s: 0,
        seen_s_ago: 99,
    };
    assert_eq!(
        sync_facts(&svc, &vault, || Ok(vec![device])),
        SyncFacts::Devices(vec![(origin, 99)])
    );
    assert_eq!(
        sync_facts(&svc, &vault, || Err(SyncProblem::Unreachable)),
        SyncFacts::Unknown
    );
    crate::sync::set_sync_on(&svc, false).unwrap();
    assert_eq!(
        sync_facts(&svc, &vault, never),
        SyncFacts::Off,
        "turned off"
    );
}

/// T10.8t: only a meeting not finished on another device has a case, by its recording device;
/// the facts are asked only for it.
#[test]
fn delete_stuck_deletion_asks_only_for_a_meeting_not_finished_elsewhere() {
    let dir = TempDir::new("delete-stuck");
    let (svc, _) = services(&dir);
    let here = meeting(&svc, "Here", 1);
    let asked = std::cell::Cell::new(0);
    let off = || {
        asked.set(asked.get() + 1);
        SyncFacts::Off
    };
    assert_eq!(svc.stuck_deletion(here, &off).unwrap(), None);
    assert_eq!(asked.get(), 0);
    let away = meeting(&svc, "Away", 2);
    crate::testutil::unfinished_elsewhere(&svc, away);
    assert_eq!(
        svc.stuck_deletion(away, &off).unwrap(),
        Some(StuckCase::SyncOff)
    );
    let removed = || SyncFacts::Devices(vec![]);
    assert_eq!(
        svc.stuck_deletion(away, &removed).unwrap(),
        Some(StuckCase::Removed)
    );
    let seen = || SyncFacts::Devices(vec![(crate::testutil::OTHER_DEVICE, 60)]);
    assert_eq!(svc.stuck_deletion(away, &seen).unwrap(), None, "control");
}
