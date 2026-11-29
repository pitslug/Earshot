//! The Speakers panel's commands, shared by the desktop and the phone (T10.2c, the owner
//! 2026-11-28: "I will need at least speaker identification on the phone"): the persons the
//! name fields offer, linking and saving a voice, "Not <name>", a voice's play sample, and the
//! words of an edit refusal. Each runs the runtime's own edit (`earshot_runtime::edit`) and
//! turns its answer into the IPC types; each app maps [`ViewError`] and [`EditRefusal`] to its
//! own error.

use earshot_core::audio::{SampleRate, WavFormat, i16_to_f32, write_wav};
use earshot_core::identity::EntityId;
use earshot_runtime::edit::{
    self, EditError, NameProblem, PersonChoice, PersonInfo, Remembered, TextProblem,
};
use earshot_runtime::{RuntimeError, Services};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::detail::{
    RECOGNISED_ME_COPY, SAMPLE_MAX_MS, SPEAKER_NOT_ON_TRACK_COPY, SPLIT_NEEDS_WORD_TIMES_COPY,
    SPLIT_OUT_OF_RANGE_COPY,
};
use crate::{DamageReport, DamageScope, MEETING_NOT_FOUND_COPY, MEETING_NOT_FOUND_KIND, ViewError};

/// A saved person the Speakers panel offers for a voice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct PersonItem {
    /// Person id (hyphenated UUID).
    pub id: String,
    /// Their name.
    pub name: String,
    /// A voiceprint is stored for them.
    pub has_voiceprint: bool,
    /// The user.
    pub is_me: bool,
    /// How many meetings they are in (T12.80: persons with one name are told apart by it).
    pub meetings: u32,
}

impl PersonItem {
    /// The item of a runtime person.
    #[must_use]
    pub fn of(p: &PersonInfo) -> Self {
        Self {
            id: p.id.to_string(),
            name: p.name.clone(),
            has_voiceprint: p.has_voiceprint,
            is_me: p.is_me,
            meetings: p.meetings,
        }
    }
}

/// The People page's list (T14.57, docs/sync-spec.md 16.7): the persons. A damaged row on this
/// computer is left out and reported to the damage scans (T14.65, 17.3). Never names a damaged
/// row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct PersonListView {
    /// The persons listed, by name.
    pub persons: Vec<PersonItem>,
}

/// Who a speaker is linked to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind")]
pub enum LinkChoice {
    /// An existing person.
    Existing {
        /// Person id.
        person: String,
    },
    /// A new person with this name.
    New {
        /// The name.
        name: String,
    },
}

/// What remembering a saved voice did (T12.19).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum RememberOutcome {
    /// Added to the person's voiceprint.
    Remembered,
    /// Not enough speech for a new voiceprint.
    NotEnoughSpeech,
    /// No stored voice for this speaker.
    NoStoredVoice,
    /// No stored voice for this speaker here because another device recorded the meeting
    /// (T10.8f, `MeetingDetail::recorded_elsewhere`): its final pass stored the voices there.
    RecordedElsewhere,
    /// Already remembered.
    AlreadyRemembered,
    /// This meeting's earlier sample of the voice was replaced by the new one.
    Replaced,
    /// The speaker model cannot match voiceprints.
    Unsupported,
}

impl RememberOutcome {
    fn of(r: &Remembered) -> Self {
        match r {
            Remembered::Enrolled { .. } => Self::Remembered,
            Remembered::Replaced { .. } => Self::Replaced,
            Remembered::NotEnoughSpeech { .. } => Self::NotEnoughSpeech,
            Remembered::NoStoredVoice => Self::NoStoredVoice,
            Remembered::AlreadySaved => Self::AlreadyRemembered,
            Remembered::Uncalibrated { .. } => Self::Unsupported,
        }
    }
}

/// What "Save" on a voice did (T12.19).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SavedVoiceResult {
    /// The person the voice is linked to (hyphenated UUID).
    pub person: String,
    /// What remembering its voice did.
    pub outcome: RememberOutcome,
    /// Voice samples of this meeting's voice taken back from the person it was linked to
    /// before (and a replaced earlier sample).
    pub taken_back: u32,
    /// The save moved the voice's sample from the person it was saved for before.
    pub moved: bool,
}

/// What "Not <name>" did (T12.77b7): counts and a flag only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct NotThisPersonResult {
    /// Voice samples of this meeting's voice taken back.
    pub taken_back: u32,
    /// The voice was saved before samples existed, so it stays in the person's saved voice.
    pub saved_before_samples: bool,
}

/// What linking a speaker did (T12.77b7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct LinkResult {
    /// The person the speaker is linked to (hyphenated UUID).
    pub person: String,
    /// Voice samples of this meeting's voice taken back from the person it was linked to.
    pub taken_back: u32,
}

/// A count for an IPC result.
#[must_use]
pub fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The runtime's choice of a person for `choice`.
///
/// # Errors
/// [`ViewError::InvalidId`] for a person id that is not one.
pub fn person_choice(choice: &LinkChoice) -> Result<PersonChoice, ViewError> {
    Ok(match choice {
        LinkChoice::Existing { person } => {
            PersonChoice::Existing(person.parse().map_err(|_| ViewError::InvalidId)?)
        }
        LinkChoice::New { name } => PersonChoice::New { name: name.clone() },
    })
}

/// Every live person, for the Speakers panel's name fields; damaged rows left out are reported
/// to `damage` ([`DamageScope::People`]).
///
/// # Errors
/// Store errors.
pub fn persons(
    services: &Services,
    damage: &dyn DamageReport,
) -> Result<PersonListView, ViewError> {
    let list = edit::list_persons(services)?;
    damage.report(DamageScope::People, list.damaged_skipped);
    Ok(PersonListView {
        persons: list.iter().map(PersonItem::of).collect(),
    })
}

/// Links a speaker to a person (`edit::link_speaker`); returns the person's id and what was
/// taken back.
///
/// # Errors
/// [`ViewError::InvalidId`]; edit refusals (`RuntimeError::Edit`, [`edit_refusal`]); store
/// errors.
pub fn link(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
    choice: &LinkChoice,
) -> Result<LinkResult, ViewError> {
    let linked = edit::link_speaker(services, meeting, speaker, &person_choice(choice)?)?;
    Ok(LinkResult {
        person: linked.person.to_string(),
        taken_back: count(linked.took_back.taken_back),
    })
}

/// "Not <name>" on a named voice (T12.77, `edit::not_this_person`): what was taken back.
///
/// # Errors
/// Edit refusals ([`edit_refusal`]); `MeetingBusy` while the meeting is busy; store errors.
pub fn not_this_person(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
) -> Result<NotThisPersonResult, ViewError> {
    let done = edit::not_this_person(services, meeting, speaker)?;
    Ok(NotThisPersonResult {
        taken_back: count(done.took_back.taken_back),
        saved_before_samples: done.saved_before_samples,
    })
}

/// "Save" on a voice (T12.19, `edit::save_voice`): names it, links it and remembers it from the
/// voice the meeting's final pass stored on this device (its `speaker-identities` entry); with
/// none the link stands and the outcome says [`RememberOutcome::NoStoredVoice`], or
/// [`RememberOutcome::RecordedElsewhere`] for a meeting another device recorded (T10.8f).
///
/// # Errors
/// [`ViewError::InvalidId`]; edit refusals ([`edit_refusal`]); store and voiceprint errors.
pub fn save_voice(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
    choice: &LinkChoice,
) -> Result<SavedVoiceResult, ViewError> {
    let saved = edit::save_voice(services, meeting, speaker, &person_choice(choice)?)?;
    let outcome = saved_outcome(&saved.remembered, || {
        let db = services.store();
        crate::detail::recorded_elsewhere(&**db, db.device(), meeting)
    });
    Ok(SavedVoiceResult {
        person: saved.person.to_string(),
        outcome,
        taken_back: count(saved.took_back.taken_back),
        moved: saved.moved_from.is_some(),
    })
}

/// What Save answers for `remembered`, once the save is committed: `NoStoredVoice` becomes
/// `RecordedElsewhere` when `elsewhere` (read only then) says another device recorded the
/// meeting. A failed read answers `NoStoredVoice`, never an error: the save already happened
/// (the T11.6c rule).
fn saved_outcome(
    remembered: &Remembered,
    elsewhere: impl FnOnce() -> Result<bool, RuntimeError>,
) -> RememberOutcome {
    match RememberOutcome::of(remembered) {
        RememberOutcome::NoStoredVoice if elsewhere().unwrap_or(false) => {
            RememberOutcome::RecordedElsewhere
        }
        outcome => outcome,
    }
}

/// The bytes of a 16-bit mono WAV file of `samples` at `rate_hz` (the core WAV writer).
///
/// # Errors
/// `RuntimeError::Internal` for a zero rate or a WAV writer failure.
pub fn sample_wav(rate_hz: u32, samples: &[i16]) -> Result<Vec<u8>, ViewError> {
    let rate = SampleRate::new(rate_hz).ok_or(RuntimeError::Internal("a sample rate of 0 Hz"))?;
    let audio: Vec<f32> = samples.iter().map(|&s| i16_to_f32(s)).collect();
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    write_wav(&mut out, rate, 1, &audio, WavFormat::Pcm16)
        .map_err(|_| RuntimeError::Internal("the sample could not be encoded"))?;
    Ok(out)
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding (RFC 4648 section 4).
#[must_use]
pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(BASE64[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The play-sample audio of a speaker as a base64 WAV file, from the meeting's own recording on
/// this device (audio never syncs); `None` when the audio is not here (or the speaker has no
/// segment with audio).
///
/// # Errors
/// Edit refusals; a recording that cannot be decoded; store errors.
pub fn speaker_sample(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
) -> Result<Option<String>, ViewError> {
    match edit::speaker_sample(services, meeting, speaker, SAMPLE_MAX_MS)? {
        None => Ok(None),
        Some(s) => Ok(Some(base64(&sample_wav(s.sample_rate_hz, &s.samples)?))),
    }
}

/// What an edit refusal says: fixed copy by kind, or a refusal each app words itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditRefusal {
    /// The kind and the words both apps say.
    Copy {
        /// The IPC error kind.
        kind: &'static str,
        /// The user copy.
        message: &'static str,
    },
    /// A damaged row caused it (docs/sync-spec.md 17.5): each app's own refusal line.
    Damaged,
    /// Never sent by the runtime: each app's internal-error copy.
    Internal,
}

/// The refusal of an edit to a meeting not finished on another device (T10.8h): the page's
/// words as a sentence, pinned to `fixtures/ui/unfinished_elsewhere_copy_cases.json` `refusal`.
pub const UNFINISHED_ELSEWHERE_REFUSAL: &str =
    "Recorded on another device; it has not finished there yet.";

/// The IPC kind of [`UNFINISHED_ELSEWHERE_REFUSAL`], shared with the desktop's delete refusal.
pub const UNFINISHED_ELSEWHERE_KIND: &str = "meeting_unfinished_elsewhere";

const fn copy(kind: &'static str, message: &'static str) -> EditRefusal {
    EditRefusal::Copy { kind, message }
}

/// Plain user copy for an edit refusal. Exhaustive: a new refusal needs its copy here.
#[must_use]
pub fn edit_refusal(e: &EditError) -> EditRefusal {
    match e {
        EditError::MeetingNotFound(_) => copy(MEETING_NOT_FOUND_KIND, MEETING_NOT_FOUND_COPY),
        EditError::SpeakerNotFound(_) => copy(
            "speaker_not_found",
            "This speaker is no longer in the meeting.",
        ),
        EditError::PersonNotFound(_) => copy("person_not_found", "This person no longer exists."),
        EditError::InvalidName(NameProblem::Empty) => copy("invalid_name", "Enter a name."),
        EditError::InvalidName(NameProblem::TooLong) => {
            copy("invalid_name", "Names can be up to 100 characters long.")
        }
        EditError::InvalidName(NameProblem::ControlCharacter) => {
            copy("invalid_name", "Names cannot contain line breaks or tabs.")
        }
        EditError::SameSpeaker(_) => {
            copy("same_speaker", "A speaker cannot be merged into itself.")
        }
        EditError::MergeAwayMe(_) => copy(
            "merge_away_me",
            "Your own row cannot be merged away. Give the other voice your name to merge it into your row instead.",
        ),
        EditError::NoPerson(_) => {
            copy("no_person", "Name this voice or link it to a person first.")
        }
        EditError::MeVoice(_) => copy(
            "me_voice",
            "Your own voice is set up in Settings, not from a meeting.",
        ),
        EditError::NotTheUser(_) => copy("not_the_user", "Only your own row can be linked to you."),
        EditError::MeIsTheUser(_) => {
            copy("me_is_the_user", "Your own row can only be linked to you.")
        }
        // T14.65 (docs/sync-spec.md 17.5): every refusal a damaged row causes shares one line.
        EditError::PersonUnreadable(_)
        | EditError::RenameBlockedByDamage(_)
        | EditError::FolderBlockedByDamage(_) => EditRefusal::Damaged,
        EditError::PersonIsTheUser(_) => copy(
            "person_is_the_user",
            "You cannot be removed. Your name and voice are set above.",
        ),
        EditError::NotInRoom(_) => copy(
            "not_in_room",
            "Only a voice in an in-room meeting can be marked as you. In a call, your voice comes \
             from your microphone.",
        ),
        EditError::MeetingHasMe(_) => copy(
            "meeting_has_me",
            "One voice in this meeting is already you. Choose \"This isn't me\" on it first.",
        ),
        EditError::NotMe(_) => copy("not_me", "This voice is not marked as you."),
        // T12.44.
        EditError::RecognisedMe(_) => copy("recognised_me", RECOGNISED_ME_COPY),
        EditError::NotNamedAfterUser(_) => copy(
            "not_named_after_user",
            "Only a person with your name can be merged into you.",
        ),
        EditError::NoPreviousSummary => {
            copy("no_previous_summary", "There is no previous summary.")
        }
        EditError::PreviousSummaryStale => copy(
            "previous_summary_stale",
            "The previous summary refers to a transcript that has been replaced. Re-summarise \
             instead.",
        ),
        // Folder refusals (T9.5b), shown by the folder screens (T9.5c).
        EditError::FolderNotFound(_) => copy("folder_not_found", "This folder no longer exists."),
        EditError::FolderNameTaken(_) => {
            copy("folder_name_taken", "Another folder already has this name.")
        }
        EditError::MeetingRecording(_) => copy(
            "meeting_recording",
            "A meeting can be moved to a folder once it has finished recording.",
        ),
        // Title and transcript text (T12.16).
        EditError::InvalidTitle(TextProblem::TooLong) => {
            copy("invalid_title", "Titles can be up to 200 characters long.")
        }
        EditError::InvalidTitle(TextProblem::ControlCharacter) => copy(
            "invalid_title",
            "Titles cannot contain line breaks or tabs.",
        ),
        // Never sent: an empty title is allowed (`edit::clean_title`), so no copy asks for one.
        EditError::InvalidTitle(TextProblem::Empty) => EditRefusal::Internal,
        EditError::InvalidText(TextProblem::Empty) => copy(
            "invalid_text",
            "Enter the words of this line. A line cannot be left empty.",
        ),
        EditError::InvalidText(TextProblem::TooLong) => {
            copy("invalid_text", "A line can be up to 5,000 characters long.")
        }
        EditError::InvalidText(TextProblem::ControlCharacter) => {
            copy("invalid_text", "A line cannot contain line breaks or tabs.")
        }
        EditError::SegmentNotFound(_) => copy(
            "segment_not_found",
            "This line is no longer in the transcript. It may have been transcribed again.",
        ),
        EditError::DraftTranscript(_) => copy(
            "draft_transcript",
            "The words can be corrected once the final transcript is ready.",
        ),
        EditError::SummaryNotCurrent(_) | EditError::SummaryItemNotFound => copy(
            "summary_changed",
            "The summary changed while you were editing it. Check the new text and edit again.",
        ),
        EditError::InvalidSummaryText(TextProblem::Empty) => copy(
            "invalid_summary_text",
            "Enter some words. Only a due date can be left empty.",
        ),
        EditError::InvalidSummaryText(TextProblem::TooLong) => copy(
            "invalid_summary_text",
            "This text is too long for the summary.",
        ),
        EditError::InvalidSummaryText(TextProblem::ControlCharacter) => copy(
            "invalid_summary_text",
            "Summary text cannot contain line breaks or tabs.",
        ),
        // The Speakers panel's Ignore (T12.19).
        EditError::NotUnnamed(_) => copy(
            "not_unnamed",
            "Only a voice that needs a name can be ignored.",
        ),
        // Suggested words (T12.15e).
        EditError::WordNotFound(_) => copy(
            "word_not_found",
            "This word is no longer in the line. The line may have been edited.",
        ),
        EditError::WordNotListed => copy(
            "word_not_listed",
            "That word is not in your dictionary or among the people you saved.",
        ),
        EditError::NoWordChoice(_) => copy(
            "no_word_choice",
            "There is nothing to put back for this word. The line may have been edited.",
        ),
        // T12.45: the summary writer of the work in progress was chosen when it started.
        EditError::MeetingStillWorking(_) => copy(
            "meeting_still_working",
            "Earshot is still working on this meeting, and that work keeps the summary on this \
             computer. Allow the summary writer once it has finished.",
        ),
        // T10.8h: locked as a recording here is.
        EditError::UnfinishedElsewhere(_) => {
            copy(UNFINISHED_ELSEWHERE_KIND, UNFINISHED_ELSEWHERE_REFUSAL)
        }
        // T12.77: "Not <name>" is for someone else's voice.
        EditError::UserRow(_) => copy(
            "user_row",
            "This voice is you. Only a voice named as someone else can be put back as an \
             unnamed speaker.",
        ),
        // T12.90: moving and splitting a line.
        EditError::SpeakerNotOnTrack(_) => copy("speaker_not_on_track", SPEAKER_NOT_ON_TRACK_COPY),
        EditError::SplitNeedsWordTimes(_) => {
            copy("split_needs_word_times", SPLIT_NEEDS_WORD_TIMES_COPY)
        }
        EditError::SplitOutOfRange(_) => copy("split_out_of_range", SPLIT_OUT_OF_RANGE_COPY),
    }
}

#[cfg(test)]
#[path = "speakers_tests.rs"]
mod tests;
