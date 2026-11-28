//! The Speakers panel's shared commands (T10.2c): each runs the runtime's own edit over a
//! meeting stored the way the runtime stores it, and refusals keep their kinds and copy.

use earshot_core::identity::EntityId;
use earshot_core::model::MeetingRepo;
use earshot_runtime::RuntimeError;
use earshot_runtime::edit::{EditError, NameProblem};
use earshot_views_testkit::{call_meeting, store_recordings};

use super::*;
use crate::testutil::{Heard, TempDir, services};

/// The edit refusal inside `e`, or a panic naming what it was instead.
fn refusal(e: ViewError) -> EditRefusal {
    match e {
        ViewError::Runtime(RuntimeError::Edit(edit)) => edit_refusal(&edit),
        other => panic!("not an edit refusal: {other:?}"),
    }
}

fn kind(e: ViewError) -> &'static str {
    match refusal(e) {
        EditRefusal::Copy { kind, .. } => kind,
        other => panic!("no copy: {other:?}"),
    }
}

/// The name a speaker row shows now.
fn name_of(svc: &Services, meeting: EntityId, speaker: EntityId) -> (String, Option<EntityId>) {
    let mut db = svc.store();
    let (store, _) = db.parts();
    let row = store
        .speakers(meeting)
        .unwrap()
        .into_iter()
        .find(|s| s.id == speaker)
        .unwrap();
    (row.display_name.clone(), row.person_id)
}

#[test]
fn speakers_persons_lists_the_live_persons_and_reports_to_the_people_scope() {
    let dir = TempDir::new("speakers-persons");
    let svc = services(&dir);
    let f = call_meeting(&svc, 1);
    let heard = Heard::default();
    let list = persons(&svc, &heard).unwrap();
    let priya = list
        .persons
        .iter()
        .find(|p| p.id == f.priya_person.to_string())
        .unwrap();
    assert_eq!(
        (priya.name.as_str(), priya.is_me, priya.meetings),
        ("Priya Shah", false, 1)
    );
    assert_eq!(heard.0.borrow().as_slice(), [(DamageScope::People, 0)]);
}

#[test]
fn speakers_link_names_a_voice_after_a_new_or_an_existing_person() {
    let dir = TempDir::new("speakers-link");
    let svc = services(&dir);
    let f = call_meeting(&svc, 2);
    let new = link(
        &svc,
        f.meeting,
        f.unnamed,
        &LinkChoice::New {
            name: "Dana Kowal".into(),
        },
    )
    .unwrap();
    assert_eq!(new.taken_back, 0);
    let (name, person) = name_of(&svc, f.meeting, f.unnamed);
    assert_eq!(name, "Dana Kowal");
    assert_eq!(person.map(|p| p.to_string()), Some(new.person.clone()));
    // Linked to an existing person instead.
    let existing = link(
        &svc,
        f.meeting,
        f.unnamed,
        &LinkChoice::Existing {
            person: f.priya_person.to_string(),
        },
    )
    .unwrap();
    assert_eq!(existing.person, f.priya_person.to_string());
    assert_eq!(name_of(&svc, f.meeting, f.unnamed).0, "Priya Shah");
}

#[test]
fn speakers_link_refusals_keep_their_kinds() {
    let dir = TempDir::new("speakers-link-refused");
    let svc = services(&dir);
    let f = call_meeting(&svc, 3);
    let bad_id = link(
        &svc,
        f.meeting,
        f.unnamed,
        &LinkChoice::Existing {
            person: "nobody".into(),
        },
    )
    .unwrap_err();
    assert!(matches!(bad_id, ViewError::InvalidId));
    let empty = link(
        &svc,
        f.meeting,
        f.unnamed,
        &LinkChoice::New { name: " ".into() },
    );
    assert_eq!(kind(empty.unwrap_err()), "invalid_name");
    let gone = link(
        &svc,
        f.meeting,
        EntityId::from_bytes([4; 16]),
        &LinkChoice::New { name: "X".into() },
    );
    assert_eq!(kind(gone.unwrap_err()), "speaker_not_found");
}

/// Save links the voice whatever remembering does: the unnamed voice has no voice stored on
/// this device (no `speaker-identities` entry), so nothing is remembered; Priya's stored voice
/// is from a speaker model with no voiceprint threshold, so nothing is remembered either.
#[test]
fn speakers_save_voice_links_and_says_what_remembering_did() {
    let dir = TempDir::new("speakers-save");
    let svc = services(&dir);
    let f = call_meeting(&svc, 4);
    let saved = save_voice(
        &svc,
        f.meeting,
        f.unnamed,
        &LinkChoice::New {
            name: "Dana Kowal".into(),
        },
    )
    .unwrap();
    assert_eq!(saved.outcome, RememberOutcome::NoStoredVoice);
    assert!(!saved.moved);
    assert_eq!(name_of(&svc, f.meeting, f.unnamed).0, "Dana Kowal");
    let priya = save_voice(
        &svc,
        f.meeting,
        f.priya,
        &LinkChoice::Existing {
            person: f.priya_person.to_string(),
        },
    )
    .unwrap();
    assert_eq!(priya.outcome, RememberOutcome::Unsupported);
    // The user's own row is never saved here.
    let me = save_voice(
        &svc,
        f.meeting,
        f.me,
        &LinkChoice::New { name: "Me".into() },
    );
    assert!(matches!(refusal(me.unwrap_err()), EditRefusal::Copy { .. }));
}

#[test]
fn speakers_not_this_person_unlinks_and_refuses_the_users_row() {
    let dir = TempDir::new("speakers-not");
    let svc = services(&dir);
    let f = call_meeting(&svc, 5);
    let done = not_this_person(&svc, f.meeting, f.priya).unwrap();
    assert_eq!(done.taken_back, 0);
    assert!(!done.saved_before_samples);
    assert_eq!(name_of(&svc, f.meeting, f.priya).1, None);
    assert_eq!(
        kind(not_this_person(&svc, f.meeting, f.me).unwrap_err()),
        "user_row"
    );
}

#[test]
fn speakers_sample_is_none_without_audio_and_the_longest_line_with_it() {
    let dir = TempDir::new("speakers-sample");
    let svc = services(&dir);
    let f = call_meeting(&svc, 6);
    assert_eq!(speaker_sample(&svc, f.meeting, f.priya).unwrap(), None);
    assert_eq!(
        kind(speaker_sample(&svc, f.meeting, EntityId::from_bytes([4; 16])).unwrap_err()),
        "speaker_not_found"
    );
    let far = store_recordings(&svc, f.meeting, 7);
    // Priya's one line runs from 6.0 s to 6.9 s on the far end.
    let want = base64(&sample_wav(16_000, &far[96_000..110_400]).unwrap());
    assert_eq!(
        speaker_sample(&svc, f.meeting, f.priya).unwrap(),
        Some(want)
    );
}

#[test]
fn speakers_sample_wav_refuses_a_zero_rate_as_internal() {
    assert!(matches!(
        sample_wav(0, &[1, 2]).unwrap_err(),
        ViewError::Runtime(RuntimeError::Internal(_))
    ));
    assert_eq!(base64(b"foobar"), "Zm9vYmFy");
}

#[test]
fn speakers_edit_refusals_are_fixed_copy_or_each_apps_own() {
    let id = EntityId::from_bytes([1; 16]);
    assert_eq!(
        edit_refusal(&EditError::InvalidName(NameProblem::Empty)),
        EditRefusal::Copy {
            kind: "invalid_name",
            message: "Enter a name."
        }
    );
    assert_eq!(
        edit_refusal(&EditError::MeetingNotFound(id)),
        EditRefusal::Copy {
            kind: MEETING_NOT_FOUND_KIND,
            message: MEETING_NOT_FOUND_COPY
        }
    );
    assert_eq!(
        edit_refusal(&EditError::PersonUnreadable(id)),
        EditRefusal::Damaged
    );
}
