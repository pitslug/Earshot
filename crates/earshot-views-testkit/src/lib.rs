//! Test support for the meeting views, never shipped (T10.2b1b): a meeting written the way the
//! runtime writes it, shared by the tests of earshot-views, the desktop and the phone. A
//! dev-dependency only: the ci `net` step fails if a shipped crate depends on it normally
//! (`net_guard::TEST_SUPPORT_PACKAGES`). Also a loopback proxy a test can shut
//! ([`gate_proxy::GateProxy`], T10.8g), so the phone's tests name no socket type themselves, and a
//! computer that writes summaries for the phone ([`fake_helper::FakeHelper`], T10.9a).

pub mod fake_helper;
pub mod gate_proxy;

use std::sync::Arc;

use earshot_core::asr::{MeetingTime, Segment, Word};
use earshot_core::capture::TrackId;
use earshot_core::diar::{EmbeddingModelId, SpeakerRole};
use earshot_core::identity::{Clock, DeviceId, EntityId};
use earshot_core::model::{
    ClockDomain, Meeting, MeetingRepo, SegmentRow, Speaker, Stamp, Summary, Track, TranscriptPass,
};
use earshot_core::prompt::Template;
use earshot_core::summary::{ActionItem, Decision, SummaryV1};
use earshot_core::voiceprint::{Person, VoiceprintRepo};
use earshot_runtime::Services;
use earshot_runtime::identities::{IdentityRecord, encode};
use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;

/// The clock of test services (2026-10-15 05:00 UTC).
pub const T0: u64 = 1_792_294_800_000;

/// The model a fixture summary was written by: the shipped default summary model's id
/// (`earshot_runtime::summary_model::DEFAULT_SUMMARY_MODEL`, which needs the engines; the
/// desktop's tests pin the two equal).
pub const SUMMARY_MODEL: &str = "qwen3.5-9b-q4_k_m";

/// A meeting as the runtime stores it.
pub struct Fixture {
    /// The meeting.
    pub meeting: EntityId,
    /// Its "Me" speaker row.
    pub me: EntityId,
    /// The far-end speaker the final pass named from a voiceprint.
    pub priya: EntityId,
    /// The far-end speaker with no name.
    pub unnamed: EntityId,
    /// The person priya is linked to.
    pub priya_person: EntityId,
    /// Final segments in meeting order.
    pub segments: Vec<EntityId>,
}

/// Words of `text` from `start` (ms), one every `gap` ms.
pub fn words(text: &str, start: u64, gap: u64) -> Vec<Word> {
    text.split(' ')
        .enumerate()
        .map(|(i, w)| {
            let at = start + gap * i as u64;
            Word::new(w, at, at + gap - 100, 0.9)
        })
        .collect()
}

/// Two-track meeting: "Me" (mic), Priya (far end, linked to a person by the final pass's
/// voiceprint naming), "Speaker 2" (far end, unnamed). Talk time: Me 2 s, Priya 1 s,
/// Speaker 2 1 s.
pub fn call_meeting(svc: &Services, seed: u64) -> Fixture {
    let clock: Arc<dyn Clock + Send + Sync> = Arc::clone(&svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut db = svc.store();
    let (store, hlc) = db.parts();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    let mut m = Meeting::new("Vendor review", T0, 600, Template::General, &mut stamp);
    m.duration_ms = Some(60_000);
    let mic = Track::new(m.id, TrackId::Mic, None, ClockDomain::Replay, &mut stamp);
    let them = Track::new(
        m.id,
        TrackId::Reference,
        None,
        ClockDomain::Replay,
        &mut stamp,
    );
    let person = Person::new("Priya Shah", false, &mut stamp);
    let me = Speaker::new(m.id, SpeakerRole::Me, "Me", None, &mut stamp);
    let priya = Speaker::new(
        m.id,
        SpeakerRole::Remote,
        "Priya Shah",
        Some(person.id),
        &mut stamp,
    );
    let unnamed = Speaker::new(m.id, SpeakerRole::Remote, "Speaker 2", None, &mut stamp);
    let long = "we could split the order and air freight the seals so that commissioning \
                still lands before christmas this year";
    let lines = [
        (&mic, &me, "shall we split the order", 1_000, 200),
        (&them, &unnamed, long, 3_000, 50),
        (&them, &priya, "yes that works for us", 6_000, 200),
        (&mic, &me, "then lets confirm friday", 8_000, 250),
    ];
    store.put_meeting(m.clone()).unwrap();
    store.put_track(mic.clone()).unwrap();
    store.put_track(them.clone()).unwrap();
    store.put_person(person.clone()).unwrap();
    for s in [&me, &priya, &unnamed] {
        store.put_speaker(s.clone()).unwrap();
    }
    let mut ids = Vec::new();
    for (track, speaker, text, start, gap) in lines {
        let mut s = Segment::from_words(
            EntityId::generate(stamp.clock, &mut *stamp.rng),
            track.id,
            words(text, start, gap),
            MeetingTime::from_millis(start),
        );
        s.speaker_id = Some(speaker.id);
        ids.push(s.id);
        store
            .put_segment(SegmentRow::new(
                m.id,
                TranscriptPass::Final,
                s,
                stamp.hlc,
                stamp.clock,
            ))
            .unwrap();
    }
    // The final pass's identity record: it named Priya from her voiceprint.
    let priya_row = store
        .speakers(m.id)
        .unwrap()
        .into_iter()
        .find(|s| s.id == priya.id)
        .unwrap();
    let centroid =
        earshot_core::diar::Embedding::new(EmbeddingModelId::new("test-embedder"), vec![1.0, 0.0]);
    let record = IdentityRecord {
        speakers: vec![earshot_runtime::identities::SpeakerIdentity {
            speaker: priya.id,
            track: TrackId::Reference,
            centroid,
            given_name: "Priya Shah".into(),
            given_person: Some(person.id),
            given_stamp: Some(priya_row.meta.updated_at),
            user_edited: false,
            enrolled: false,
            ignored: false,
            linked_before: Vec::new(),
        }],
    };
    // Test set-up only: production writes this record through the runtime's registry.
    store
        .set_local_value(
            &earshot_store::identities::record_key(m.id),
            &encode(&record),
        )
        .unwrap();
    Fixture {
        meeting: m.id,
        me: me.id,
        priya: priya.id,
        unnamed: unnamed.id,
        priya_person: person.id,
        segments: ids,
    }
}

/// A summary row citing `cites` (decision) and `action` (action item); `deleted` stores it
/// as the previous summary.
pub fn put_summary(
    svc: &Services,
    meeting: EntityId,
    cites: Vec<EntityId>,
    action: Vec<EntityId>,
    deleted: bool,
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
    let body = SummaryV1 {
        title: "Vendor review: pumps".into(),
        tldr: "The order is split.".into(),
        enhanced_notes: Vec::new(),
        decisions: vec![Decision {
            text: "Split the pump order".into(),
            source_segment_ids: cites,
        }],
        action_items: vec![ActionItem {
            owner: "Priya Shah".into(),
            task: "Send the split-order quote".into(),
            due: Some("Friday".into()),
            source_segment_ids: action,
        }],
        open_questions: vec!["Who pays for freight?".into()],
        topics: Vec::new(),
    };
    let mut s = Summary::new(
        meeting,
        Template::General,
        Some(SUMMARY_MODEL.into()),
        body,
        &mut stamp,
    );
    if deleted {
        s.meta.mark_deleted(stamp.hlc, stamp.clock);
    }
    let id = s.id;
    store.put_summary(s).unwrap();
    id
}

/// The device [`recorded_on_another_device`] gives a meeting and its tracks.
pub const OTHER_DEVICE: DeviceId = DeviceId::from_bytes([0x5a; 16]);

/// Makes `meeting` read as recorded on another device (T10.8f), as sync leaves it: the
/// Meeting row's and every Track row's `origin_device_id` become [`OTHER_DEVICE`] (the
/// recording device creates them together), and nothing else changes (a synced meeting's
/// audio rows and files never reach this device).
pub fn recorded_on_another_device(svc: &Services, meeting: EntityId) {
    let mut db = svc.store();
    let (store, _) = db.parts();
    let mut row = store.meeting(meeting).unwrap().unwrap();
    row.meta.origin_device_id = OTHER_DEVICE;
    store.put_meeting(row).unwrap();
    for mut track in store.tracks(meeting).unwrap() {
        track.meta.origin_device_id = OTHER_DEVICE;
        store.put_track(track).unwrap();
    }
}

/// Stores a FLAC for each of `meeting`'s tracks: on the far end a pattern that differs from
/// sample to sample, on the mic silence, both 8 s at 16 kHz. Returns the far end's samples.
pub fn store_recordings(svc: &Services, meeting: EntityId, seed: u64) -> Vec<i16> {
    let far: Vec<i16> = (0..128_000)
        .map(|i: i32| ((i * 37) % 4_000 - 2_000) as i16)
        .collect();
    let clock: Arc<dyn Clock + Send + Sync> = Arc::clone(&svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut db = svc.store();
    let (store, _) = db.parts();
    for track in store.tracks(meeting).unwrap() {
        let samples: Vec<f32> = match track.kind {
            TrackId::Reference => far
                .iter()
                .map(|&s| earshot_core::audio::i16_to_f32(s))
                .collect(),
            _ => vec![0.0; far.len()],
        };
        let mut w = svc.data.track_writer(meeting, track.kind, 16_000).unwrap();
        w.write(&samples).unwrap();
        store
            .finalize_track_audio(
                w,
                &svc.data,
                &track,
                earshot_store::AudioProvenance {
                    pipeline_version: "test".into(),
                    aec_version: None,
                },
                &*clock,
                &mut rng,
            )
            .unwrap();
    }
    far
}
