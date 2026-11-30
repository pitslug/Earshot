//! T10.8h2 (docs/sync-spec.md 6.2): a meeting recorded here that has no duration yet is not
//! sent. The outbox read and its count leave out the meeting row and every child row (tracks,
//! speakers, lines, notes, summaries, summary requests, voice samples), so another device first
//! hears of the meeting once its recording ends here. A tombstone, a meeting another device
//! recorded and a voice sample with no meeting are never held. Every name is invented.
//! `cargo test -p earshot-store sync`.

mod common;

use common::TempDir;
use earshot_core::asr::{MeetingTime, Segment};
use earshot_core::capture::TrackId;
use earshot_core::diar::{EmbeddingModelId, SpeakerRole};
use earshot_core::identity::{DeviceId, EntityId, HlcTimestamp, ManualClock, SyncMeta};
use earshot_core::model::{
    ClockDomain, Meeting, MeetingRepo, Note, RequestState, SegmentRow, Speaker, Summary,
    SummaryRequest, SummaryRequestRepo, Track, TranscriptPass,
};
use earshot_core::prompt::Template;
use earshot_core::summary::SummaryV1;
use earshot_core::voiceprint::{SampleRecord, VoiceprintRepo, VoiceprintSample};
use earshot_store::{Store, SyncKinds, SyncedRow};
use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::SeedableRng;

const THERE: DeviceId = DeviceId::from_bytes([0x22; 16]);
const T0: u64 = 1_800_000_000_000;

fn id(n: u8) -> EntityId {
    EntityId::from_bytes([0x01, 0x90, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, n, 1])
}

fn meta(wall_ms: u64, node: DeviceId) -> SyncMeta {
    let at = HlcTimestamp {
        wall_ms,
        logical: 0,
        node,
    };
    SyncMeta {
        created_at: at,
        updated_at: at,
        deleted: false,
        origin_device_id: node,
    }
}

fn meeting(n: u8, origin: DeviceId, duration_ms: Option<u64>) -> Meeting {
    Meeting {
        id: id(n),
        meta: meta(T0 + u64::from(n), origin),
        title: "Invented stand-up".into(),
        started_unix_ms: T0,
        utc_offset_minutes: 600,
        duration_ms,
        tags: Vec::new(),
        template: Template::General,
        folder_id: None,
        summary_kept_local: false,
    }
}

/// A store with its device id made, as every runtime store has.
fn open(dir: &TempDir) -> (Store, DeviceId) {
    let mut store = Store::open(&dir.path().join("earshot.db")).unwrap();
    let here = store
        .device_id(&ManualClock::new(T0), &mut ChaCha8Rng::seed_from_u64(7))
        .unwrap();
    (store, here)
}

/// The meeting `m` (with id `id(m)`) and one row of every child kind, ids `m + 1` to `m + 7`,
/// all stamped by `node`.
fn meeting_with_children(store: &mut Store, m: u8, node: DeviceId, duration: Option<u64>) {
    store.put_meeting(meeting(m, node, duration)).unwrap();
    let at = |k: u8| meta(T0 + 100 + u64::from(m) + u64::from(k), node);
    store
        .put_track(Track {
            id: id(m + 1),
            meta: at(1),
            meeting_id: id(m),
            kind: TrackId::Mic,
            device_name: None,
            clock_domain: ClockDomain::Replay,
        })
        .unwrap();
    store
        .put_speaker(Speaker {
            id: id(m + 2),
            meta: at(2),
            meeting_id: id(m),
            role: SpeakerRole::Me,
            display_name: "Me".into(),
            person_id: None,
            ignored: false,
        })
        .unwrap();
    store
        .put_note(Note {
            id: id(m + 3),
            meta: at(3),
            meeting_id: id(m),
            at: MeetingTime::from_millis(1_000),
            text: "Invented note".into(),
        })
        .unwrap();
    store
        .put_summary_request(SummaryRequest {
            id: id(m + 4),
            meta: at(4),
            meeting_id: id(m),
            asking_device: node,
            target_device: THERE,
            segment_count: 3,
            state: RequestState::Requested,
            reason: String::new(),
        })
        .unwrap();
    store
        .put_sample(
            VoiceprintSample::from_stored(SampleRecord {
                id: id(m + 5),
                meta: at(5),
                voiceprint_id: Some(id(200)),
                person_id: Some(id(201)),
                model: Some(EmbeddingModelId::new("invented-model")),
                vector: vec![1.0, 0.0],
                speech_ms: Some(5_000),
                meeting_id: Some(id(m)),
                speaker_id: Some(id(m + 2)),
            })
            .unwrap(),
        )
        .unwrap();
    store
        .put_segment(SegmentRow {
            meta: at(6),
            meeting_id: id(m),
            pass: TranscriptPass::Live,
            segment: Segment {
                id: id(m + 6),
                track: id(m + 1),
                start: MeetingTime::from_millis(1_000),
                end: MeetingTime::from_millis(2_000),
                text: "invented words".into(),
                words: Vec::new(),
                confidence: 0.9,
                speaker_id: None,
            },
            text_edited_at: None,
            pass_run: None,
        })
        .unwrap();
    store
        .put_summary(Summary {
            id: id(m + 7),
            meta: at(7),
            meeting_id: id(m),
            schema_version: 1,
            template: Template::General,
            model: None,
            summary: SummaryV1 {
                title: "Invented stand-up".into(),
                tldr: "Invented.".into(),
                enhanced_notes: vec![],
                decisions: vec![],
                action_items: vec![],
                open_questions: vec![],
                topics: vec![],
            },
        })
        .unwrap();
}

fn ids(store: &Store) -> Vec<EntityId> {
    let mut got: Vec<EntityId> = store
        .outbox_page(1_000, &[], SyncKinds::ALL)
        .unwrap()
        .rows
        .iter()
        .map(SyncedRow::id)
        .collect();
    got.sort();
    got
}

fn of(ns: &[u8]) -> Vec<EntityId> {
    let mut v: Vec<EntityId> = ns.iter().map(|&n| id(n)).collect();
    v.sort();
    v
}

/// A meeting recorded here with no duration: neither it nor any child row is read for a push
/// or counted as waiting; once its duration is written every one of them is. Control in the
/// same store: a finished meeting recorded here is sent whole.
#[test]
fn store_sync_a_meeting_recorded_here_without_a_duration_is_not_sent() {
    let dir = TempDir::new("sync-unfinished-here");
    let (mut store, here) = open(&dir);
    meeting_with_children(&mut store, 10, here, None);
    meeting_with_children(&mut store, 20, here, Some(60_000));
    let finished = of(&[20, 21, 22, 23, 24, 25, 26, 27]);
    assert_eq!(ids(&store), finished, "only the finished meeting's rows");
    assert_eq!(store.outbox_len_except(&[], SyncKinds::ALL).unwrap(), 8);
    // Still queued, all of them.
    assert_eq!(store.outbox_len().unwrap(), 16);
    // The extra push's restriction (C1) keeps the hold.
    let set = of(&[10, 11, 15, 21]).into_iter().collect();
    let page = store
        .outbox_page_only(1_000, &[], SyncKinds::ALL, Some(&set))
        .unwrap();
    assert_eq!(
        page.rows.iter().map(SyncedRow::id).collect::<Vec<_>>(),
        [id(21)]
    );
    // The recording ends: its duration is written.
    let mut m = store.meeting(id(10)).unwrap().unwrap();
    m.duration_ms = Some(30_000);
    store.put_meeting(m).unwrap();
    assert_eq!(
        ids(&store),
        of(&[
            10, 11, 12, 13, 14, 15, 16, 17, 20, 21, 22, 23, 24, 25, 26, 27
        ])
    );
    assert_eq!(store.outbox_len_except(&[], SyncKinds::ALL).unwrap(), 16);
}

/// Never held: a meeting another device recorded with no duration here (rows older builds
/// pushed, T10.8h), a deleted meeting with no duration (its tombstones go), and a voice sample
/// with no meeting (a sample of "Your voice" beside a held meeting).
#[test]
fn store_sync_tombstones_other_devices_meetings_and_samples_without_a_meeting_are_not_held() {
    let dir = TempDir::new("sync-unfinished-not-held");
    let (mut store, here) = open(&dir);
    meeting_with_children(&mut store, 10, THERE, None);
    let mut gone = meeting(30, here, None);
    gone.meta.deleted = true;
    store.put_meeting(gone).unwrap();
    meeting_with_children(&mut store, 40, here, None);
    store
        .put_sample(
            VoiceprintSample::from_stored(SampleRecord {
                id: id(60),
                meta: meta(T0 + 600, here),
                voiceprint_id: Some(id(200)),
                person_id: Some(id(201)),
                model: Some(EmbeddingModelId::new("invented-model")),
                vector: vec![0.0, 1.0],
                speech_ms: Some(5_000),
                meeting_id: None,
                speaker_id: None,
            })
            .unwrap(),
        )
        .unwrap();
    let want = of(&[10, 11, 12, 13, 14, 15, 16, 17, 30, 60]);
    assert_eq!(ids(&store), want);
    assert_eq!(store.outbox_len_except(&[], SyncKinds::ALL).unwrap(), 10);
    // A meeting skipped by the caller's list (a recording) still leaves the meeting-less
    // sample alone.
    let page = store.outbox_page(1_000, &[id(10)], SyncKinds::ALL).unwrap();
    let mut got: Vec<EntityId> = page.rows.iter().map(SyncedRow::id).collect();
    got.sort();
    assert_eq!(got, of(&[30, 60]));
    assert_eq!(
        store.outbox_len_except(&[id(10)], SyncKinds::ALL).unwrap(),
        2
    );
}

/// A store whose device id was never made holds nothing (no meeting can name it).
#[test]
fn store_sync_without_a_device_id_nothing_is_held() {
    let dir = TempDir::new("sync-unfinished-no-device");
    let mut store = Store::open(&dir.path().join("earshot.db")).unwrap();
    store.put_meeting(meeting(10, THERE, None)).unwrap();
    assert_eq!(ids(&store), of(&[10]));
}
