//! Meeting detail builder tests (T7.3; moved from the desktop's `detail_tests`, T10.2b1b): the
//! mapping from a store written the way the runtime writes it. The tests of the commands and
//! edits behind the page, and of their refusals as user copy, stay in the desktop.

use std::collections::BTreeMap;
use std::sync::Arc;

use earshot_core::diar::SpeakerRole;
use earshot_core::identity::{Clock, EntityId};
use earshot_core::model::{MeetingRepo, Speaker, Stamp};
use earshot_runtime::Services;
use earshot_views_testkit::{
    call_meeting, put_summary, recorded_on_another_device, store_recordings,
};
use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;

use super::*;
use crate::testutil::{Heard, TempDir, services};

/// The detail with no computers known and its damage reports heard by nothing (the tests of
/// both seams are at the end).
fn meeting_detail(svc: &Services, meeting: EntityId) -> Result<MeetingDetail, ViewError> {
    super::meeting_detail(svc, meeting, BTreeMap::new(), &Heard::default())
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
            assert_eq!(reports[0].1, 1, "one damaged line");
        } else {
            assert_eq!(reports, []);
        }
    }
}

/// T10.2b1b: a meeting waiting for another computer's summary names that computer from the names
/// the app passes in, in the banner and in the header's "being written on" line. Control: with
/// no names it is "your other computer".
#[test]
fn detail_a_waiting_meeting_names_the_computer_from_the_given_names() {
    let dir = TempDir::new("detail-waiting");
    let svc = services(&dir);
    let f = call_meeting(&svc, 71);
    let desk = earshot_core::identity::DeviceId::from_bytes([5; 16]);
    let asked = earshot_runtime::offload::ask_for(&svc, f.meeting, desk)
        .unwrap()
        .unwrap();
    assert_eq!(asked.target, desk);
    let names = BTreeMap::from([(
        desk,
        crate::summary_order::Named {
            name: Some("Invented desk".into()),
            ..crate::summary_order::Named::default()
        },
    )]);
    let d = super::meeting_detail(&svc, f.meeting, names, &Heard::default()).unwrap();
    assert_eq!(
        d.waiting_for.as_deref(),
        Some(
            "Waiting for Invented desk to write the summary. If it does not answer, this computer \
             writes it."
        )
    );
    assert_eq!(d.waiting_device.as_deref(), Some("Invented desk"));
    let unnamed = meeting_detail(&svc, f.meeting).unwrap();
    assert_eq!(
        unnamed.waiting_device.as_deref(),
        Some(crate::offload::UNNAMED_INLINE)
    );
    assert!(
        unnamed
            .waiting_for
            .as_deref()
            .is_some_and(|w| w.starts_with("Waiting for your other computer to write"))
    );
}

/// The recorded-elsewhere table (`fixtures/ui/recorded_elsewhere_copy_cases.json`, T10.8f), read
/// by the UI's tests too.
fn recorded_elsewhere_cases() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../fixtures/ui/recorded_elsewhere_copy_cases.json"
    ))
    .unwrap()
}

/// A meeting set up as the table's `setup` names it, through what production stores.
fn recorded_elsewhere_setup(
    svc: &Services,
    setup: &str,
    seed: u64,
) -> earshot_views_testkit::Fixture {
    let f = call_meeting(svc, seed);
    match setup {
        "kept" => {
            store_recordings(svc, f.meeting, seed + 1);
        }
        "removed" => {
            store_recordings(svc, f.meeting, seed + 1);
            // As audio retention removes it (T7.4k): files and rows, everything else stays.
            let mut db = svc.store();
            let files = db.audio_files(f.meeting).unwrap();
            assert_eq!(files.len(), 2);
            earshot_store::remove_audio(&mut db, &svc.data, &files).unwrap();
        }
        "elsewhere" => recorded_on_another_device(svc, f.meeting),
        other => panic!("unknown setup {other}"),
    }
    f
}

/// Each case of the table through the real detail builder and Save: kept here, recorded here
/// and removed (retention), recorded on another device (T10.8f).
#[test]
fn detail_tells_recorded_elsewhere_apart_from_audio_kept_or_removed_here() {
    let table = recorded_elsewhere_cases();
    let cases = table["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 3);
    for (i, case) in cases.iter().enumerate() {
        let setup = case["setup"].as_str().unwrap();
        let dir = TempDir::new("detail-elsewhere");
        let svc = services(&dir);
        let f = recorded_elsewhere_setup(&svc, setup, 700 + 10 * i as u64);
        let d = meeting_detail(&svc, f.meeting).unwrap();
        assert_eq!(
            d.audio_kept,
            case["audio_kept"].as_bool().unwrap(),
            "{setup}"
        );
        assert_eq!(
            d.recorded_elsewhere,
            case["recorded_elsewhere"].as_bool().unwrap(),
            "{setup}"
        );
        // The rest of the meeting reads the same whichever device recorded it.
        assert_eq!(d.header.title, "Vendor review", "{setup}");
        assert_eq!(d.speakers.len(), 3, "{setup}");
        // Save on the voice with no stored voice here.
        let saved = crate::speakers::save_voice(
            &svc,
            f.meeting,
            f.unnamed,
            &crate::speakers::LinkChoice::New {
                name: "Dana Kowal".into(),
            },
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(saved.outcome).unwrap(),
            case["save_outcome"],
            "{setup}"
        );
    }
}

/// Sets the Meeting row's own origin and deleted flag, leaving its tracks alone.
fn set_meeting_row(svc: &Services, meeting: EntityId, origin: DeviceId, deleted: bool) {
    let mut db = svc.store();
    let (store, _) = db.parts();
    let mut row = store.meeting(meeting).unwrap().unwrap();
    row.meta.origin_device_id = origin;
    row.meta.deleted = deleted;
    store.put_meeting(row).unwrap();
}

/// The rule reads only `meeting`'s own row, with this device's id.
fn elsewhere(svc: &Services, meeting: EntityId) -> bool {
    let db = svc.store();
    recorded_elsewhere(&**db, db.device(), meeting).unwrap()
}

/// The Meeting row decides (T10.8f review): tracks created elsewhere under a meeting row from
/// here do not make it recorded elsewhere, and a meeting row from elsewhere whose tracks have not
/// arrived (held by sync, or none) does.
#[test]
fn detail_recorded_elsewhere_follows_the_meeting_row_not_its_tracks() {
    let dir = TempDir::new("detail-elsewhere-row");
    let svc = services(&dir);
    let f = call_meeting(&svc, 760);
    let here = svc.store().device();
    recorded_on_another_device(&svc, f.meeting);
    set_meeting_row(&svc, f.meeting, here, false);
    // Every track from elsewhere, the meeting row from here.
    assert!(!meeting_detail(&svc, f.meeting).unwrap().recorded_elsewhere);
    // Positive control: the meeting row from elsewhere.
    set_meeting_row(&svc, f.meeting, earshot_views_testkit::OTHER_DEVICE, false);
    assert!(meeting_detail(&svc, f.meeting).unwrap().recorded_elsewhere);

    // A meeting row from elsewhere with no track rows here yet.
    let g = call_meeting(&svc, 770);
    {
        let mut db = svc.store();
        let (store, _) = db.parts();
        for mut t in store.tracks(g.meeting).unwrap() {
            t.meta.deleted = true;
            store.put_track(t).unwrap();
        }
    }
    set_meeting_row(&svc, g.meeting, earshot_views_testkit::OTHER_DEVICE, false);
    assert!(elsewhere(&svc, g.meeting));
}

/// An unknown meeting, and a deleted one whatever its origin, are not recorded elsewhere.
/// Positive control: the same row live is.
#[test]
fn detail_recorded_elsewhere_is_false_for_an_unknown_or_deleted_meeting() {
    let dir = TempDir::new("detail-elsewhere-gone");
    let svc = services(&dir);
    assert!(!elsewhere(&svc, EntityId::from_bytes([7; 16])));
    let f = call_meeting(&svc, 780);
    set_meeting_row(&svc, f.meeting, earshot_views_testkit::OTHER_DEVICE, true);
    assert!(!elsewhere(&svc, f.meeting));
    set_meeting_row(&svc, f.meeting, earshot_views_testkit::OTHER_DEVICE, false);
    assert!(elsewhere(&svc, f.meeting));
}

/// The not-finished-elsewhere table (`fixtures/ui/unfinished_elsewhere_copy_cases.json`,
/// T10.8h), read by the UI's tests too.
fn unfinished_elsewhere_cases() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../fixtures/ui/unfinished_elsewhere_copy_cases.json"
    ))
    .unwrap()
}

/// Each case of the table through the real list and detail builders: a meeting not finished on
/// another device reads as not finished elsewhere, never Interrupted; once its duration arrives
/// it reads as today; a meeting recorded here with no duration is still Interrupted.
#[test]
fn detail_and_list_say_a_meeting_not_finished_on_another_device_is_unfinished_elsewhere() {
    // The refusal of an edit to it is the page's words as a sentence (T10.8h review).
    let copy = &unfinished_elsewhere_cases()["copy"];
    assert_eq!(
        copy["refusal"].as_str().unwrap(),
        crate::speakers::UNFINISHED_ELSEWHERE_REFUSAL
    );
    assert_eq!(
        format!("{}.", copy["page"].as_str().unwrap()),
        crate::speakers::UNFINISHED_ELSEWHERE_REFUSAL
    );
    let table = unfinished_elsewhere_cases();
    let cases = table["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 3);
    for (i, case) in cases.iter().enumerate() {
        let setup = case["setup"].as_str().unwrap();
        let dir = TempDir::new("detail-unfinished-elsewhere");
        let svc = services(&dir);
        let f = call_meeting(&svc, 800 + 10 * i as u64);
        let (elsewhere, ended) = match setup {
            "elsewhere" => (true, false),
            "elsewhere_ended" => (true, true),
            "here" => (false, false),
            other => panic!("unknown setup {other}"),
        };
        if elsewhere {
            recorded_on_another_device(&svc, f.meeting);
        }
        if !ended {
            let mut db = svc.store();
            let (store, _) = db.parts();
            let mut m = store.meeting(f.meeting).unwrap().unwrap();
            m.duration_ms = None;
            store.put_meeting(m).unwrap();
        }
        let want = &case["state"];
        let d = meeting_detail(&svc, f.meeting).unwrap();
        assert_eq!(serde_json::to_value(d.state).unwrap(), *want, "{setup}");
        let list = crate::list::meeting_list(&svc, &Heard::default()).unwrap();
        let row = list
            .meetings
            .iter()
            .find(|m| m.id == f.meeting.to_string())
            .unwrap();
        assert_eq!(serde_json::to_value(row.state).unwrap(), *want, "{setup}");
        // The length the UI's tests build the row's line from.
        assert_eq!(
            serde_json::to_value(row.duration_ms).unwrap(),
            case["duration_ms"],
            "{setup}"
        );
    }
}
