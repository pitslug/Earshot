//! Meeting detail builder tests (T7.3; moved from the desktop's `detail_tests`, T10.2b1b): the
//! mapping from a store written the way the runtime writes it. The tests of the commands and
//! edits behind the page, and of their refusals as user copy, stay in the desktop.

use std::collections::BTreeMap;
use std::sync::Arc;

use earshot_core::asr::{MeetingTime, Segment, Word};
use earshot_core::capture::TrackId;
use earshot_core::diar::{EmbeddingModelId, SpeakerRole};
use earshot_core::identity::{Clock, EntityId};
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

use super::*;
use crate::testutil::{Heard, T0, TempDir, services};

/// The detail with no computers known and its damage reports heard by nothing (the tests of
/// both seams are at the end).
fn meeting_detail(svc: &Services, meeting: EntityId) -> Result<MeetingDetail, ViewError> {
    super::meeting_detail(svc, meeting, BTreeMap::new(), &Heard::default())
}
/// A meeting as the runtime stores it.
struct Fixture {
    meeting: EntityId,
    me: EntityId,
    priya: EntityId,
    unnamed: EntityId,
    priya_person: EntityId,
    /// Final segments in meeting order.
    segments: Vec<EntityId>,
}

fn words(text: &str, start: u64, gap: u64) -> Vec<Word> {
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
fn call_meeting(svc: &Services, seed: u64) -> Fixture {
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
fn put_summary(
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
        // The shipped default summary model's id (`summary_model::DEFAULT_SUMMARY_MODEL`, which
        // needs the engines).
        Some("qwen3.5-9b-q4_k_m".into()),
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

fn card(d: &MeetingDetail, id: EntityId) -> &SpeakerCard {
    d.speakers.iter().find(|s| s.id == id.to_string()).unwrap()
}

#[test]
fn detail_maps_header_transcript_speakers_and_resolves_citations() {
    let dir = TempDir::new("detail-map");
    let svc = services(&dir);
    let f = call_meeting(&svc, 1);
    put_summary(
        &svc,
        f.meeting,
        vec![f.segments[0]],
        vec![f.segments[2]],
        false,
        2,
    );

    let d = meeting_detail(&svc, f.meeting).unwrap();
    assert_eq!(d.id, f.meeting.to_string());
    assert_eq!(d.state, MeetingState::Ready, "final segments are stored");
    assert_eq!(d.header.title, "Vendor review");
    assert_eq!(d.header.mode, CaptureMode::Call);
    assert_eq!(d.header.transcript, Some(TranscriptKind::Final));
    // The writer by its display name, never the manifest id (T12.43).
    assert_eq!(d.header.summary_writer.as_deref(), Some("Qwen 3.5 9B"));
    assert!(!d.header.summary_edited);
    assert_eq!(d.header.duration_ms, Some(60_000));

    // Transcript rows in meeting order with speaker names and tracks.
    let rows: Vec<(&str, RowTrack, &str)> = d
        .transcript
        .iter()
        .map(|r| (r.speaker.as_str(), r.track, r.text.as_str()))
        .collect();
    assert_eq!(rows[0], ("Me", RowTrack::You, "shall we split the order"));
    assert_eq!(rows[1].0, "Speaker 2");
    assert_eq!(rows[1].1, RowTrack::Them);
    assert_eq!(
        rows[2],
        ("Priya Shah", RowTrack::Them, "yes that works for us")
    );
    assert_eq!(d.transcript[3].start_ms, 8_000);
    let ids: Vec<String> = d.transcript.iter().map(|r| r.segment_id.clone()).collect();
    assert_eq!(
        ids,
        f.segments
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );

    // Citations point at transcript rows.
    let s = d.summary.as_ref().unwrap();
    assert_eq!(s.tldr, "The order is split.");
    assert_eq!(
        s.decisions[0].citations,
        [Citation {
            segment_id: f.segments[0].to_string(),
            row: Some(0)
        }]
    );
    assert_eq!(s.actions[0].owner, "Priya Shah");
    assert_eq!(s.actions[0].due.as_deref(), Some("Friday"));
    assert_eq!(s.actions[0].citations[0].row, Some(2));
    assert_eq!(s.open_questions, ["Who pays for freight?"]);
    assert!(!d.summary_stale);
    assert!(!d.can_undo_summary, "no previous summary");

    // Speakers: who needs a name, where they came from, talk share, sample line.
    let me = card(&d, f.me);
    assert_eq!(me.kind, SpeakerKind::Me);
    assert_eq!(me.source, SpeakerSource::Mic);
    assert!(!me.needs_name);
    let priya = card(&d, f.priya);
    assert_eq!(priya.source, SpeakerSource::Voiceprint);
    assert_eq!(
        priya.person,
        Some(PersonRef {
            id: f.priya_person.to_string(),
            name: "Priya Shah".into(),
            has_voiceprint: false,
        })
    );
    assert!(!priya.needs_name);
    let unnamed = card(&d, f.unnamed);
    assert_eq!(unnamed.source, SpeakerSource::FarEnd);
    assert!(unnamed.needs_name);
    assert!(unnamed.person.is_none());
    assert!(unnamed.sample_line.ends_with("..."));
    assert!(unnamed.sample_line.chars().count() <= SAMPLE_LINE_CHARS + 3);
    assert!(unnamed.sample_line.starts_with("we could split the order"));
    assert_eq!(priya.sample_line, "yes that works for us");
    let total: u32 = d.speakers.iter().map(|s| s.share_percent).sum();
    assert!(
        (99..=101).contains(&total),
        "shares sum to about 100: {total}"
    );
    assert!(me.share_percent > priya.share_percent);
}

#[test]
fn detail_share_of_talk_time_follows_segment_lengths() {
    let dir = TempDir::new("detail-share");
    let svc = services(&dir);
    let f = call_meeting(&svc, 3);
    let d = meeting_detail(&svc, f.meeting).unwrap();
    let view = MeetingView::load(&**svc.store(), f.meeting)
        .unwrap()
        .unwrap();
    let len = |id: EntityId| -> u64 {
        view.segments
            .iter()
            .filter(|s| s.speaker_id == Some(id))
            .map(|s| s.end.as_millis() - s.start.as_millis())
            .sum()
    };
    let total = len(f.me) + len(f.priya) + len(f.unnamed);
    for id in [f.me, f.priya, f.unnamed] {
        let want = u32::try_from((len(id) * 100 + total / 2) / total).unwrap();
        assert_eq!(card(&d, id).share_percent, want);
    }
}

#[test]
fn detail_lists_only_speakers_with_a_line_in_the_transcript() {
    // A speaker row no segment refers to (a voice no word went to, from a final pass
    // before T7.3b) is not shown: it has no line, no sample and nothing to name.
    let dir = TempDir::new("detail-wordless");
    let svc = services(&dir);
    let f = call_meeting(&svc, 4);
    let wordless = {
        let clock: Arc<dyn Clock + Send + Sync> = Arc::clone(&svc.clock);
        let mut rng = ChaCha8Rng::seed_from_u64(44);
        let mut db = svc.store();
        let (store, hlc) = db.parts();
        let mut stamp = Stamp {
            clock: &*clock,
            hlc,
            rng: &mut rng,
        };
        let s = Speaker::new(
            f.meeting,
            SpeakerRole::Remote,
            "Speaker 3",
            None,
            &mut stamp,
        );
        store.put_speaker(s.clone()).unwrap();
        s.id
    };
    let d = meeting_detail(&svc, f.meeting).unwrap();
    let ids: Vec<String> = d.speakers.iter().map(|s| s.id.clone()).collect();
    let want: Vec<String> = [f.me, f.priya, f.unnamed]
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(ids, want);
    assert!(!ids.contains(&wordless.to_string()));
    assert_eq!(d.speakers.iter().filter(|s| s.needs_name).count(), 1);
}

#[test]
fn detail_a_summary_citing_a_replaced_segment_is_stale_and_shows_it_unavailable() {
    let dir = TempDir::new("detail-stale");
    let svc = services(&dir);
    let f = call_meeting(&svc, 4);
    let gone = EntityId::from_bytes([7; 16]);
    put_summary(&svc, f.meeting, vec![f.segments[1], gone], vec![], false, 5);
    let d = meeting_detail(&svc, f.meeting).unwrap();
    let c = &d.summary.as_ref().unwrap().decisions[0].citations;
    assert_eq!(c[0].row, Some(1));
    assert_eq!(c[1].segment_id, gone.to_string());
    assert_eq!(c[1].row, None);
    assert!(d.summary_stale);
    // A previous summary that cites only current segments can be restored.
    assert!(!d.can_undo_summary);
}

#[test]
fn detail_can_undo_only_with_a_restorable_previous_summary() {
    let dir = TempDir::new("detail-undo");
    let svc = services(&dir);
    let f = call_meeting(&svc, 6);
    put_summary(&svc, f.meeting, vec![f.segments[0]], vec![], true, 7);
    put_summary(&svc, f.meeting, vec![f.segments[1]], vec![], false, 8);
    assert!(meeting_detail(&svc, f.meeting).unwrap().can_undo_summary);

    let g = call_meeting(&svc, 9);
    put_summary(
        &svc,
        g.meeting,
        vec![EntityId::from_bytes([3; 16])],
        vec![],
        true,
        10,
    );
    put_summary(&svc, g.meeting, vec![g.segments[1]], vec![], false, 11);
    assert!(
        !meeting_detail(&svc, g.meeting).unwrap().can_undo_summary,
        "the previous summary cites a replaced transcript"
    );
}

#[test]
fn detail_an_edited_voiceprint_name_is_no_longer_a_voiceprint_match() {
    let dir = TempDir::new("detail-edited");
    let svc = services(&dir);
    let f = call_meeting(&svc, 12);
    edit::rename_speaker(&svc, f.meeting, f.priya, "Priya S").unwrap();
    let d = meeting_detail(&svc, f.meeting).unwrap();
    assert_eq!(card(&d, f.priya).source, SpeakerSource::FarEnd);
    assert_eq!(card(&d, f.priya).name, "Priya S");
    assert_eq!(d.transcript[2].speaker, "Priya S");
}

#[test]
fn detail_an_ignored_voice_keeps_its_label_and_no_longer_needs_a_name() {
    let dir = TempDir::new("detail-ignore");
    let svc = services(&dir);
    let f = call_meeting(&svc, 60);
    // T12.93 changed this test: the choice lives on the synced row, so a voice with no stored
    // voice (no identity entry, as on a computer that did not record the meeting) is offered
    // Ignore too, and the old `no_stored_voice` refusal is gone.
    let d = meeting_detail(&svc, f.meeting).unwrap();
    let c = card(&d, f.unnamed);
    assert!(c.can_ignore && !c.ignored && c.needs_name);
    // "Me" and a named voice are not offered Ignore.
    assert!(!card(&d, f.me).can_ignore);
    assert!(!card(&d, f.priya).can_ignore);

    edit::ignore_speaker(&svc, f.meeting, f.unnamed).unwrap();
    let d = meeting_detail(&svc, f.meeting).unwrap();
    let c = card(&d, f.unnamed);
    assert!(c.ignored && !c.needs_name);
    assert_eq!(c.name, "Speaker 2");
    assert_eq!(d.transcript[1].speaker, "Speaker 2", "the label stays");
    assert!(d.speakers.iter().all(|s| !s.needs_name));

    edit::unignore_speaker(&svc, f.meeting, f.unnamed).unwrap();
    let c = card(&meeting_detail(&svc, f.meeting).unwrap(), f.unnamed).clone();
    assert!(!c.ignored && c.needs_name);
}

#[test]
fn detail_lists_claude_code_and_codex_handovers_and_reads_meetings_without_them() {
    use earshot_runtime::claude_code::{HandoverCli, HandoverEntry, HandoverKind, encode};
    let dir = TempDir::new("detail-handovers");
    let svc = services(&dir);
    let f = call_meeting(&svc, 3);
    // A meeting from before T7.4ga (no record) reads fine.
    assert!(
        meeting_detail(&svc, f.meeting)
            .unwrap()
            .handovers
            .is_empty()
    );
    let entries = [
        HandoverEntry {
            at_unix_ms: 1_793_000_000_000,
            characters: 5324,
            cli: HandoverCli::ClaudeCode,
            outcome: HandoverKind::SignInExpired,
        },
        HandoverEntry {
            at_unix_ms: 1_793_000_060_000,
            characters: 5400,
            cli: HandoverCli::ClaudeCode,
            outcome: HandoverKind::Answered,
        },
        HandoverEntry {
            at_unix_ms: 1_793_000_120_000,
            characters: 5500,
            cli: HandoverCli::Codex,
            outcome: HandoverKind::AccessDenied,
        },
    ];
    svc.store()
        .set_local_value(
            &format!("summary-handovers/{}", f.meeting),
            &encode(&entries),
        )
        .unwrap();
    let d = meeting_detail(&svc, f.meeting).unwrap();
    assert_eq!(
        d.handovers,
        [
            HandoverItem {
                cli: "claude_code".into(),
                at_ms: 1_793_000_000_000,
                characters: 5324,
                outcome: "sign_in_expired".into(),
            },
            HandoverItem {
                cli: "claude_code".into(),
                at_ms: 1_793_000_060_000,
                characters: 5400,
                outcome: "answered".into(),
            },
            HandoverItem {
                cli: "codex".into(),
                at_ms: 1_793_000_120_000,
                characters: 5500,
                outcome: "access_denied".into(),
            },
        ]
    );
    // A record this version cannot read shows nothing, never an error.
    svc.store()
        .set_local_value(
            &format!("summary-handovers/{}", f.meeting),
            b"\x09\x00\x00\x00{}",
        )
        .unwrap();
    assert!(
        meeting_detail(&svc, f.meeting)
            .unwrap()
            .handovers
            .is_empty()
    );
}

/// T10.2b1b: an unknown meeting is [`ViewError::NotFound`] and reports no damage.
#[test]
fn detail_an_unknown_meeting_is_not_found_and_reports_nothing() {
    let dir = TempDir::new("detail-unknown");
    let svc = services(&dir);
    let heard = Heard::default();
    let e = super::meeting_detail(&svc, EntityId::from_bytes([1; 16]), BTreeMap::new(), &heard);
    assert!(matches!(e, Err(ViewError::NotFound)), "{e:?}");
    assert_eq!(heard.nonzero(), []);
}

/// T10.2b1b: a meeting page that meets a line that does not read reports the meeting's damaged
/// parts to the caller's seam, under that meeting's scope. Control: the same meeting with no
/// damage reads and reports nothing.
#[test]
fn detail_a_damaged_meeting_reports_its_parts_under_its_own_scope() {
    for damaged in [true, false] {
        let dir = TempDir::new("detail-damaged");
        let svc = services(&dir);
        let f = call_meeting(&svc, 61);
        if damaged {
            let c = rusqlite::Connection::open(dir.0.join("data").join("earshot.db")).unwrap();
            let changed = c
                .execute(
                    "UPDATE segment SET text = CAST(X'FF00FE' AS TEXT) WHERE id = ?1",
                    rusqlite::params![f.segments[1].as_uuid().as_bytes().to_vec()],
                )
                .unwrap();
            assert_eq!(changed, 1);
        }
        let heard = Heard::default();
        let read = super::meeting_detail(&svc, f.meeting, BTreeMap::new(), &heard);
        assert_eq!(read.is_err(), damaged);
        let reports = heard.nonzero();
        if damaged {
            assert_eq!(reports.len(), 1, "{reports:?}");
            assert_eq!(reports[0].0, DamageScope::Meeting(f.meeting));
            assert!(reports[0].1 >= 1);
        } else {
            assert_eq!(reports, []);
        }
    }
}
