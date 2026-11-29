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
    assert_eq!(kind(me.unwrap_err()), "me_is_the_user");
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

/// Every arm of [`edit_refusal`], kind and words, written out (the words both apps said before
/// T10.2c moved the table here): a reworded or re-kinded arm fails.
#[test]
fn speakers_edit_refusals_are_fixed_copy_or_each_apps_own() {
    use earshot_runtime::edit::TextProblem;
    let id = EntityId::from_bytes([1; 16]);
    let c = |kind: &'static str, message: &'static str| EditRefusal::Copy { kind, message };
    let table: Vec<(EditError, EditRefusal)> = vec![
        (
            EditError::MeetingNotFound(id),
            c("meeting_not_found", "This meeting no longer exists."),
        ),
        (
            EditError::SpeakerNotFound(id),
            c(
                "speaker_not_found",
                "This speaker is no longer in the meeting.",
            ),
        ),
        (
            EditError::PersonNotFound(id),
            c("person_not_found", "This person no longer exists."),
        ),
        (
            EditError::InvalidName(NameProblem::Empty),
            c("invalid_name", "Enter a name."),
        ),
        (
            EditError::InvalidName(NameProblem::TooLong),
            c("invalid_name", "Names can be up to 100 characters long."),
        ),
        (
            EditError::InvalidName(NameProblem::ControlCharacter),
            c("invalid_name", "Names cannot contain line breaks or tabs."),
        ),
        (
            EditError::SameSpeaker(id),
            c("same_speaker", "A speaker cannot be merged into itself."),
        ),
        (
            EditError::MergeAwayMe(id),
            c(
                "merge_away_me",
                "Your own row cannot be merged away. Give the other voice your name to merge it into your row instead.",
            ),
        ),
        (
            EditError::NoPerson(id),
            c("no_person", "Name this voice or link it to a person first."),
        ),
        (
            EditError::MeVoice(id),
            c(
                "me_voice",
                "Your own voice is set up in Settings, not from a meeting.",
            ),
        ),
        (
            EditError::NotTheUser(id),
            c("not_the_user", "Only your own row can be linked to you."),
        ),
        (
            EditError::MeIsTheUser(id),
            c("me_is_the_user", "Your own row can only be linked to you."),
        ),
        (
            EditError::PersonIsTheUser(id),
            c(
                "person_is_the_user",
                "You cannot be removed. Your name and voice are set above.",
            ),
        ),
        (EditError::PersonUnreadable(id), EditRefusal::Damaged),
        (
            EditError::NotInRoom(id),
            c(
                "not_in_room",
                "Only a voice in an in-room meeting can be marked as you. In a call, your voice comes from your microphone.",
            ),
        ),
        (
            EditError::MeetingHasMe(id),
            c(
                "meeting_has_me",
                "One voice in this meeting is already you. Choose \"This isn't me\" on it first.",
            ),
        ),
        (
            EditError::NotMe(id),
            c("not_me", "This voice is not marked as you."),
        ),
        (
            EditError::RecognisedMe(id),
            c(
                "recognised_me",
                "Earshot recognised your voice here from your voiceprint. To change this, forget your voice in Settings, People, then choose \"This isn't me\".",
            ),
        ),
        (
            EditError::NotNamedAfterUser(id),
            c(
                "not_named_after_user",
                "Only a person with your name can be merged into you.",
            ),
        ),
        (
            EditError::NoPreviousSummary,
            c("no_previous_summary", "There is no previous summary."),
        ),
        (
            EditError::PreviousSummaryStale,
            c(
                "previous_summary_stale",
                "The previous summary refers to a transcript that has been replaced. Re-summarise instead.",
            ),
        ),
        (
            EditError::FolderNotFound(id),
            c("folder_not_found", "This folder no longer exists."),
        ),
        (
            EditError::FolderNameTaken(id),
            c("folder_name_taken", "Another folder already has this name."),
        ),
        (EditError::FolderBlockedByDamage(id), EditRefusal::Damaged),
        (EditError::RenameBlockedByDamage(id), EditRefusal::Damaged),
        (
            EditError::MeetingRecording(id),
            c(
                "meeting_recording",
                "A meeting can be moved to a folder once it has finished recording.",
            ),
        ),
        (
            EditError::InvalidTitle(TextProblem::Empty),
            EditRefusal::Internal,
        ),
        (
            EditError::InvalidTitle(TextProblem::TooLong),
            c("invalid_title", "Titles can be up to 200 characters long."),
        ),
        (
            EditError::InvalidTitle(TextProblem::ControlCharacter),
            c(
                "invalid_title",
                "Titles cannot contain line breaks or tabs.",
            ),
        ),
        (
            EditError::InvalidText(TextProblem::Empty),
            c(
                "invalid_text",
                "Enter the words of this line. A line cannot be left empty.",
            ),
        ),
        (
            EditError::InvalidText(TextProblem::TooLong),
            c("invalid_text", "A line can be up to 5,000 characters long."),
        ),
        (
            EditError::InvalidText(TextProblem::ControlCharacter),
            c("invalid_text", "A line cannot contain line breaks or tabs."),
        ),
        (
            EditError::SegmentNotFound(id),
            c(
                "segment_not_found",
                "This line is no longer in the transcript. It may have been transcribed again.",
            ),
        ),
        (
            EditError::DraftTranscript(id),
            c(
                "draft_transcript",
                "The words can be corrected once the final transcript is ready.",
            ),
        ),
        (
            EditError::SummaryNotCurrent(id),
            c(
                "summary_changed",
                "The summary changed while you were editing it. Check the new text and edit again.",
            ),
        ),
        (
            EditError::SummaryItemNotFound,
            c(
                "summary_changed",
                "The summary changed while you were editing it. Check the new text and edit again.",
            ),
        ),
        (
            EditError::InvalidSummaryText(TextProblem::Empty),
            c(
                "invalid_summary_text",
                "Enter some words. Only a due date can be left empty.",
            ),
        ),
        (
            EditError::InvalidSummaryText(TextProblem::TooLong),
            c(
                "invalid_summary_text",
                "This text is too long for the summary.",
            ),
        ),
        (
            EditError::InvalidSummaryText(TextProblem::ControlCharacter),
            c(
                "invalid_summary_text",
                "Summary text cannot contain line breaks or tabs.",
            ),
        ),
        (
            EditError::NotUnnamed(id),
            c(
                "not_unnamed",
                "Only a voice that needs a name can be ignored.",
            ),
        ),
        (
            EditError::WordNotFound(id),
            c(
                "word_not_found",
                "This word is no longer in the line. The line may have been edited.",
            ),
        ),
        (
            EditError::WordNotListed,
            c(
                "word_not_listed",
                "That word is not in your dictionary or among the people you saved.",
            ),
        ),
        (
            EditError::NoWordChoice(id),
            c(
                "no_word_choice",
                "There is nothing to put back for this word. The line may have been edited.",
            ),
        ),
        (
            EditError::MeetingStillWorking(id),
            c(
                "meeting_still_working",
                "Earshot is still working on this meeting, and that work keeps the summary on this computer. Allow the summary writer once it has finished.",
            ),
        ),
        (
            EditError::UnfinishedElsewhere(id),
            c(
                "meeting_unfinished_elsewhere",
                "Recorded on another device; it has not finished there yet.",
            ),
        ),
        (
            EditError::UserRow(id),
            c(
                "user_row",
                "This voice is you. Only a voice named as someone else can be put back as an unnamed speaker.",
            ),
        ),
        (
            EditError::SpeakerNotOnTrack(id),
            c(
                "speaker_not_on_track",
                "That speaker is no longer on this side of the meeting. Open the menu again.",
            ),
        ),
        (
            EditError::SplitNeedsWordTimes(id),
            c(
                "split_needs_word_times",
                "This line was edited, so Earshot no longer knows where its words fall. Split it before editing its words.",
            ),
        ),
        (
            EditError::SplitOutOfRange(id),
            c(
                "split_out_of_range",
                "Choose a word inside the line to split before.",
            ),
        ),
    ];
    for (e, want) in &table {
        assert_eq!(edit_refusal(e), *want, "{e:?}");
    }
    // Every variant is in the table (one entry per variant at least).
    let variants: std::collections::BTreeSet<String> = table
        .iter()
        .map(|(e, _)| format!("{e:?}").split('(').next().unwrap().to_owned())
        .collect();
    // 41 since T10.8h's `UnfinishedElsewhere`.
    assert_eq!(variants.len(), 41);
}

/// Linking names the voice and stores no voice sample (only Save remembers a voice). The
/// positive control: Save of the same voice with a calibrated test threshold stores one.
#[test]
fn speakers_link_stores_no_voice_sample() {
    use earshot_core::capture::TrackId;
    use earshot_core::diar::{Embedding, EmbeddingModelId};
    use earshot_core::voiceprint::{EnrolmentConfig, VoiceprintRepo};
    use earshot_runtime::edit::PersonChoice;
    use earshot_runtime::identities::{SpeakerIdentity, StoredIdentities, decode, encode};
    use earshot_runtime::post::{ModelThresholds, PostConfig};
    let dir = TempDir::new("speakers-link-no-sample");
    let svc = services(&dir);
    let f = call_meeting(&svc, 8);
    // The unnamed voice's stored voice, as a final pass on this device would keep it.
    {
        let key = earshot_store::identities::record_key(f.meeting);
        let mut db = svc.store();
        let Some(StoredIdentities::Record(mut record)) =
            db.local_value(&key).unwrap().map(|b| decode(&b))
        else {
            panic!("the fixture has an identity record");
        };
        let (store, _) = db.parts();
        let row = store
            .speakers(f.meeting)
            .unwrap()
            .into_iter()
            .find(|s| s.id == f.unnamed)
            .unwrap();
        record.speakers.push(SpeakerIdentity {
            speaker: f.unnamed,
            track: TrackId::Reference,
            centroid: Embedding::new(EmbeddingModelId::new("test-embedder"), vec![0.0, 1.0]),
            given_name: row.display_name.clone(),
            given_person: None,
            given_stamp: Some(row.meta.updated_at),
            user_edited: false,
            enrolled: false,
            ignored: false,
            linked_before: Vec::new(),
        });
        // Test set-up only: production writes this record through the runtime's registry.
        db.set_local_value(&key, &encode(&record)).unwrap();
    }
    let samples = |svc: &Services| {
        let mut db = svc.store();
        let (store, _) = db.parts();
        store.samples_of_person(f.priya_person).unwrap().len()
    };
    let before = samples(&svc);
    let choice = LinkChoice::Existing {
        person: f.priya_person.to_string(),
    };
    link(&svc, f.meeting, f.unnamed, &choice).unwrap();
    assert_eq!(name_of(&svc, f.meeting, f.unnamed).1, Some(f.priya_person));
    assert_eq!(samples(&svc), before, "a link stores no voice sample");
    let calibrated = PostConfig {
        voiceprint_thresholds: ModelThresholds::new()
            .with(EmbeddingModelId::new("test-embedder"), 0.5),
        naming_thresholds: ModelThresholds::new().with(EmbeddingModelId::new("test-embedder"), 0.5),
        enrolment: EnrolmentConfig {
            min_new_speech: std::time::Duration::ZERO,
        },
        ..PostConfig::default()
    };
    earshot_runtime::edit::save_voice_with(
        &svc,
        f.meeting,
        f.unnamed,
        &PersonChoice::Existing(f.priya_person),
        &calibrated,
    )
    .unwrap();
    assert_eq!(samples(&svc), before + 1, "the control: Save stores one");
}

/// After the save has committed, a failed read of where the meeting was recorded answers
/// `NoStoredVoice`, never an error (T10.8f review, the T11.6c rule); the read happens only for
/// `NoStoredVoice`. Positive control: a read that says elsewhere answers `RecordedElsewhere`.
#[test]
fn speakers_save_outcome_falls_back_to_no_stored_voice_when_the_read_fails() {
    let failed = saved_outcome(&Remembered::NoStoredVoice, || {
        Err(RuntimeError::Internal("an injected store failure"))
    });
    assert_eq!(failed, RememberOutcome::NoStoredVoice);
    assert_eq!(
        saved_outcome(&Remembered::NoStoredVoice, || Ok(true)),
        RememberOutcome::RecordedElsewhere
    );
    assert_eq!(
        saved_outcome(&Remembered::NoStoredVoice, || Ok(false)),
        RememberOutcome::NoStoredVoice
    );
    let unread = saved_outcome(&Remembered::AlreadySaved, || {
        panic!("read only for NoStoredVoice")
    });
    assert_eq!(unread, RememberOutcome::AlreadyRemembered);
}
