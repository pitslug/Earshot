//! The meeting detail screen (T7.3): what one stored meeting shows ([`meeting_detail`]) and
//! the speaker edits, sample, export and deletion behind its commands.
//!
//! Everything is read from `earshot_runtime::view::MeetingView` (final transcript, else the
//! live draft) and changed only through `earshot_runtime::edit` and the runtime's export and
//! deletion. The store lock is held for each read only; nothing here holds it across FLAC
//! decoding or vault work (the runtime functions take it themselves).

use earshot_core::audio::{SampleRate, WavFormat, i16_to_f32, write_wav};
use earshot_core::identity::EntityId;
use earshot_runtime::edit::{
    self, EditError, NameProblem, PersonChoice, PersonInfo, Remembered, SummaryField, TextProblem,
};
use earshot_runtime::vocabulary;
use earshot_runtime::{Services, os_seeded_rng};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::ipc::IpcError;

// What the meeting detail shows and its builder, shared with the phone (T10.2b1b): one copy, in
// earshot-views. The edits behind the page's commands stay here.
pub use earshot_views::detail::*;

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
    fn of(p: &PersonInfo) -> Self {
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

/// What Remove did (T14.57): whether a damaged row was left as it is (`remove_damaged_note`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct PersonRemovedView {
    /// Some damaged row was left as it is.
    pub damaged: bool,
}

/// What Forget voice or Forget my voice did (T14.57): the count shown, and whether a damaged
/// row was left (`forget_damaged_note`) or, for Forget my voice, not all of the user's voice
/// may have been reached (`forget_my_voice_incomplete`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct VoicesForgottenView {
    /// Voiceprints and voice samples forgotten.
    pub forgotten: u32,
    /// Some damaged row was left as it is.
    pub damaged: bool,
    /// Forget my voice only: not all of the user's voice may have been forgotten.
    pub incomplete: bool,
}

impl VoicesForgottenView {
    /// The view of a runtime answer.
    #[must_use]
    pub fn of(f: edit::Forgot) -> Self {
        Self {
            forgotten: u32::try_from(f.voices).unwrap_or(u32::MAX),
            damaged: f.damaged > 0,
            incomplete: f.incomplete,
        }
    }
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

/// What "This is me" did (T12.77b7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct MarkedMeResult {
    /// The separate persons named after the user, offered to merge into the user (T12.44).
    pub offers: Vec<PersonItem>,
    /// Voice samples of this meeting's voice taken back from the person it was linked to.
    pub taken_back: u32,
}

/// What merging two speakers did (T12.77b7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct MergeResult {
    /// Voice samples of the merged-away voice taken back.
    pub samples_taken_back: u32,
}

/// A count for an IPC result.
fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Which text of a summary an edit changes (T12.16; `edit::SummaryField`). Indices count
/// from 0 in the order the summary shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind")]
pub enum SummaryFieldRef {
    /// The title.
    Title,
    /// The TL;DR.
    Tldr,
    /// A decision.
    Decision {
        /// Which.
        index: u32,
    },
    /// Who an action is for.
    ActionOwner {
        /// Which action.
        index: u32,
    },
    /// What an action is.
    ActionTask {
        /// Which action.
        index: u32,
    },
    /// When an action is due ("" removes it).
    ActionDue {
        /// Which action.
        index: u32,
    },
    /// A notes heading.
    NoteHeading {
        /// Which section.
        section: u32,
    },
    /// A notes bullet.
    NoteBullet {
        /// Which section.
        section: u32,
        /// Which bullet of it.
        bullet: u32,
    },
    /// An open question.
    OpenQuestion {
        /// Which.
        index: u32,
    },
}

impl SummaryFieldRef {
    /// The runtime's field.
    #[must_use]
    pub fn field(self) -> SummaryField {
        let at = |i: u32| usize::try_from(i).unwrap_or(usize::MAX);
        match self {
            Self::Title => SummaryField::Title,
            Self::Tldr => SummaryField::Tldr,
            Self::Decision { index } => SummaryField::Decision(at(index)),
            Self::ActionOwner { index } => SummaryField::ActionOwner(at(index)),
            Self::ActionTask { index } => SummaryField::ActionTask(at(index)),
            Self::ActionDue { index } => SummaryField::ActionDue(at(index)),
            Self::NoteHeading { section } => SummaryField::NoteHeading(at(section)),
            Self::NoteBullet { section, bullet } => {
                SummaryField::NoteBullet(at(section), at(bullet))
            }
            Self::OpenQuestion { index } => SummaryField::OpenQuestion(at(index)),
        }
    }
}

/// Where an export wrote the note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ExportDone {
    /// Vault-relative path of the note.
    pub note_path: String,
}

fn err(kind: &str, message: &str) -> IpcError {
    IpcError::new(kind, message)
}

/// Plain user copy for an edit refusal. Exhaustive: a new refusal needs its copy here.
#[must_use]
pub fn edit_error(e: &EditError) -> IpcError {
    match e {
        EditError::MeetingNotFound(_) => not_found(),
        EditError::SpeakerNotFound(_) => err(
            "speaker_not_found",
            "This speaker is no longer in the meeting.",
        ),
        EditError::PersonNotFound(_) => err("person_not_found", "This person no longer exists."),
        EditError::InvalidName(NameProblem::Empty) => err("invalid_name", "Enter a name."),
        EditError::InvalidName(NameProblem::TooLong) => {
            err("invalid_name", "Names can be up to 100 characters long.")
        }
        EditError::InvalidName(NameProblem::ControlCharacter) => {
            err("invalid_name", "Names cannot contain line breaks or tabs.")
        }
        EditError::SameSpeaker(_) => err("same_speaker", "A speaker cannot be merged into itself."),
        EditError::MergeAwayMe(_) => err(
            "merge_away_me",
            "Your own row cannot be merged away. Give the other voice your name to merge it into your row instead.",
        ),
        EditError::NoPerson(_) => err("no_person", "Name this voice or link it to a person first."),
        EditError::MeVoice(_) => err(
            "me_voice",
            "Your own voice is set up in Settings, not from a meeting.",
        ),
        EditError::NotTheUser(_) => err("not_the_user", "Only your own row can be linked to you."),
        EditError::MeIsTheUser(_) => {
            err("me_is_the_user", "Your own row can only be linked to you.")
        }
        // T14.65 (docs/sync-spec.md 17.5): every refusal a damaged row causes shares one line.
        EditError::PersonUnreadable(_) => crate::damage::refusal(),
        EditError::PersonIsTheUser(_) => err(
            "person_is_the_user",
            "You cannot be removed. Your name and voice are set above.",
        ),
        EditError::NotInRoom(_) => err(
            "not_in_room",
            "Only a voice in an in-room meeting can be marked as you. In a call, your voice comes \
             from your microphone.",
        ),
        EditError::MeetingHasMe(_) => err(
            "meeting_has_me",
            "One voice in this meeting is already you. Choose \"This isn't me\" on it first.",
        ),
        EditError::NotMe(_) => err("not_me", "This voice is not marked as you."),
        // T12.44.
        EditError::RecognisedMe(_) => err("recognised_me", RECOGNISED_ME_COPY),
        EditError::NotNamedAfterUser(_) => err(
            "not_named_after_user",
            "Only a person with your name can be merged into you.",
        ),
        EditError::NoPreviousSummary => err("no_previous_summary", "There is no previous summary."),
        EditError::PreviousSummaryStale => err(
            "previous_summary_stale",
            "The previous summary refers to a transcript that has been replaced. Re-summarise \
             instead.",
        ),
        // Folder refusals (T9.5b), shown by the folder screens (T9.5c).
        EditError::FolderNotFound(_) => err("folder_not_found", "This folder no longer exists."),
        EditError::FolderNameTaken(_) => {
            err("folder_name_taken", "Another folder already has this name.")
        }
        // T14.65 (docs/sync-spec.md 17.5): the one refusal line, kind `damaged`.
        EditError::RenameBlockedByDamage(_) | EditError::FolderBlockedByDamage(_) => {
            crate::damage::refusal()
        }
        EditError::MeetingRecording(_) => err(
            "meeting_recording",
            "A meeting can be moved to a folder once it has finished recording.",
        ),
        // Title and transcript text (T12.16).
        EditError::InvalidTitle(TextProblem::TooLong) => {
            err("invalid_title", "Titles can be up to 200 characters long.")
        }
        EditError::InvalidTitle(TextProblem::ControlCharacter) => err(
            "invalid_title",
            "Titles cannot contain line breaks or tabs.",
        ),
        // Never sent: an empty title is allowed (`edit::clean_title`), so no copy asks for one.
        EditError::InvalidTitle(TextProblem::Empty) => err("internal", crate::plain_text::INTERNAL),
        EditError::InvalidText(TextProblem::Empty) => err(
            "invalid_text",
            "Enter the words of this line. A line cannot be left empty.",
        ),
        EditError::InvalidText(TextProblem::TooLong) => {
            err("invalid_text", "A line can be up to 5,000 characters long.")
        }
        EditError::InvalidText(TextProblem::ControlCharacter) => {
            err("invalid_text", "A line cannot contain line breaks or tabs.")
        }
        EditError::SegmentNotFound(_) => err(
            "segment_not_found",
            "This line is no longer in the transcript. It may have been transcribed again.",
        ),
        EditError::DraftTranscript(_) => err(
            "draft_transcript",
            "The words can be corrected once the final transcript is ready.",
        ),
        EditError::SummaryNotCurrent(_) | EditError::SummaryItemNotFound => err(
            "summary_changed",
            "The summary changed while you were editing it. Check the new text and edit again.",
        ),
        EditError::InvalidSummaryText(TextProblem::Empty) => err(
            "invalid_summary_text",
            "Enter some words. Only a due date can be left empty.",
        ),
        EditError::InvalidSummaryText(TextProblem::TooLong) => err(
            "invalid_summary_text",
            "This text is too long for the summary.",
        ),
        EditError::InvalidSummaryText(TextProblem::ControlCharacter) => err(
            "invalid_summary_text",
            "Summary text cannot contain line breaks or tabs.",
        ),
        // The Speakers panel's Ignore (T12.19).
        EditError::NotUnnamed(_) => err(
            "not_unnamed",
            "Only a voice that needs a name can be ignored.",
        ),
        // Suggested words (T12.15e).
        EditError::WordNotFound(_) => err(
            "word_not_found",
            "This word is no longer in the line. The line may have been edited.",
        ),
        EditError::WordNotListed => err(
            "word_not_listed",
            "That word is not in your dictionary or among the people you saved.",
        ),
        EditError::NoWordChoice(_) => err(
            "no_word_choice",
            "There is nothing to put back for this word. The line may have been edited.",
        ),
        // T12.45: the summary writer of the work in progress was chosen when it started.
        EditError::MeetingStillWorking(_) => err(
            "meeting_still_working",
            "Earshot is still working on this meeting, and that work keeps the summary on this \
             computer. Allow the summary writer once it has finished.",
        ),
        // T12.77: "Not <name>" is for someone else's voice.
        EditError::UserRow(_) => err(
            "user_row",
            "This voice is you. Only a voice named as someone else can be put back as an \
             unnamed speaker.",
        ),
        // T12.90: moving and splitting a line.
        EditError::SpeakerNotOnTrack(_) => err("speaker_not_on_track", SPEAKER_NOT_ON_TRACK_COPY),
        EditError::SplitNeedsWordTimes(_) => {
            err("split_needs_word_times", SPLIT_NEEDS_WORD_TIMES_COPY)
        }
        EditError::SplitOutOfRange(_) => err("split_out_of_range", SPLIT_OUT_OF_RANGE_COPY),
    }
}

/// An id from the UI.
///
/// # Errors
/// `invalid_id` for text that is not a hyphenated UUID.
pub fn parse_id(id: &str) -> Result<EntityId, IpcError> {
    id.parse().map_err(|_| {
        err(
            earshot_views::INVALID_ID_KIND,
            earshot_views::INVALID_ID_COPY,
        )
    })
}

/// An unknown or deleted meeting.
pub(crate) fn not_found() -> IpcError {
    err(
        earshot_views::MEETING_NOT_FOUND_KIND,
        earshot_views::MEETING_NOT_FOUND_COPY,
    )
}

/// The meeting detail of `meeting` ([`earshot_views::detail::meeting_detail`]), naming the
/// computers this process has heard of and reporting damaged rows to this app's damage scans.
///
/// # Errors
/// `meeting_not_found` for an unknown or deleted meeting; store errors.
pub fn meeting_detail(services: &Services, meeting: EntityId) -> Result<MeetingDetail, IpcError> {
    Ok(earshot_views::detail::meeting_detail(
        services,
        meeting,
        crate::offload::known_computers(),
        &crate::ipc::ScanReports,
    )?)
}

/// What adding a word from the transcript did (T12.15f).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct DictionaryWordAdded {
    /// The word as the Dictionary holds it ("Undo" removes exactly this).
    pub word: String,
    /// False when the Dictionary already had it (case ignored): nothing changed, nothing to
    /// undo.
    pub added: bool,
}

/// Adds the word of a transcript token to the Dictionary (`vocabulary::add_word`: the token's
/// core, at the end of the list).
///
/// # Errors
/// `invalid_setting` with the Dictionary page's own message (a full list, a word too long, a
/// token that is not a word): nothing stored; store errors.
pub fn add_dictionary_word(
    services: &Services,
    token: &str,
) -> Result<DictionaryWordAdded, IpcError> {
    let added =
        vocabulary::add_word(services, token).map_err(crate::summary_vocabulary::refusal)?;
    Ok(DictionaryWordAdded {
        word: added.word,
        added: added.added,
    })
}

/// Removes the Dictionary entry that is `word` (case ignored; "Remove from Dictionary" and
/// "Undo" after an add). Returns whether an entry went.
///
/// # Errors
/// Store errors.
pub fn remove_dictionary_word(services: &Services, word: &str) -> Result<bool, IpcError> {
    vocabulary::remove_word(services, word).map_err(crate::summary_vocabulary::refusal)
}

/// Saves a line edit (`edit::edit_segment_offering`) and returns the words the bar under the
/// line offers to add to the Dictionary (T12.15f); nothing is added.
///
/// # Errors
/// As `edit::edit_segment`, through [`edit_error`].
pub fn edit_line(
    services: &Services,
    meeting: EntityId,
    segment: EntityId,
    text: &str,
) -> Result<Vec<String>, IpcError> {
    Ok(edit::edit_segment_offering(
        services, meeting, segment, text,
    )?)
}

/// Every live person, for the Speakers panel's name fields.
///
/// # Errors
/// Store errors.
pub fn persons(services: &Services) -> Result<PersonListView, IpcError> {
    let list = edit::list_persons(services)?;
    crate::damage::report(crate::damage::Scope::People, list.damaged_skipped);
    Ok(PersonListView {
        persons: list.iter().map(PersonItem::of).collect(),
    })
}

/// "This is me" on voice `speaker` of `meeting` (T9.12); returns the separate persons
/// named after the user, whom the panel then offers to merge into the user (T12.44,
/// `edit::named_after_me`), read after the mark is written.
///
/// # Errors
/// Edit refusals ([`edit_error`]); store errors.
pub fn mark_me(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
) -> Result<MarkedMeResult, IpcError> {
    let marked = edit::mark_me(services, meeting, speaker)?;
    Ok(MarkedMeResult {
        offers: edit::named_after_me(services)?
            .iter()
            .map(PersonItem::of)
            .collect(),
        taken_back: count(marked.took_back.taken_back),
    })
}

/// Links a speaker to a person; returns the person's id and what was taken back.
///
/// # Errors
/// Edit refusals ([`edit_error`]); store errors.
pub fn link(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
    choice: &LinkChoice,
) -> Result<LinkResult, IpcError> {
    let linked = edit::link_speaker(services, meeting, speaker, &person_choice(choice)?)?;
    Ok(LinkResult {
        person: linked.person.to_string(),
        taken_back: count(linked.took_back.taken_back),
    })
}

/// "Not <name>" on a named voice (T12.77): what was taken back.
///
/// # Errors
/// Edit refusals ([`edit_error`]); store errors.
pub fn not_this_person(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
) -> Result<NotThisPersonResult, IpcError> {
    let done = edit::not_this_person(services, meeting, speaker)?;
    Ok(NotThisPersonResult {
        taken_back: count(done.took_back.taken_back),
        saved_before_samples: done.saved_before_samples,
    })
}

/// Merges speaker `merge` into `keep`: what was taken back.
///
/// # Errors
/// Edit refusals ([`edit_error`]); store errors.
pub fn merge(
    services: &Services,
    meeting: EntityId,
    keep: EntityId,
    merge: EntityId,
) -> Result<MergeResult, IpcError> {
    let merged = edit::merge_speakers(services, meeting, keep, merge)?;
    Ok(MergeResult {
        samples_taken_back: count(merged.samples_taken_back),
    })
}

fn person_choice(choice: &LinkChoice) -> Result<PersonChoice, IpcError> {
    Ok(match choice {
        LinkChoice::Existing { person } => PersonChoice::Existing(parse_id(person)?),
        LinkChoice::New { name } => PersonChoice::New { name: name.clone() },
    })
}

/// "Save" on a voice (T12.19, `edit::save_voice`): names it, links it and remembers it.
///
/// # Errors
/// Edit refusals ([`edit_error`]); store and voiceprint errors.
pub fn save_voice(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
    choice: &LinkChoice,
) -> Result<SavedVoiceResult, IpcError> {
    let saved = edit::save_voice(services, meeting, speaker, &person_choice(choice)?)?;
    Ok(SavedVoiceResult {
        person: saved.person.to_string(),
        outcome: RememberOutcome::of(&saved.remembered),
        taken_back: count(saved.took_back.taken_back),
        moved: saved.moved_from.is_some(),
    })
}

/// The bytes of a 16-bit mono WAV file of `samples` at `rate_hz` (the core WAV writer).
///
/// # Errors
/// `internal` for a zero rate or a WAV writer failure.
pub fn sample_wav(rate_hz: u32, samples: &[i16]) -> Result<Vec<u8>, IpcError> {
    let rate = SampleRate::new(rate_hz).ok_or_else(|| err("internal", "a sample rate of 0 Hz"))?;
    let audio: Vec<f32> = samples.iter().map(|&s| i16_to_f32(s)).collect();
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    write_wav(&mut out, rate, 1, &audio, WavFormat::Pcm16)
        .map_err(|e| err("internal", &format!("the sample could not be encoded: {e}")))?;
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

/// The play-sample audio of a speaker as a base64 WAV file; `None` when the audio is no
/// longer kept (or the speaker has no segment with audio).
///
/// # Errors
/// Edit refusals; a recording that cannot be decoded; store errors.
pub fn speaker_sample(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
) -> Result<Option<String>, IpcError> {
    match edit::speaker_sample(services, meeting, speaker, SAMPLE_MAX_MS)? {
        None => Ok(None),
        Some(s) => Ok(Some(base64(&sample_wav(s.sample_rate_hz, &s.samples)?))),
    }
}

/// Exports `meeting` into the vault and subfolder of the Obsidian settings
/// (`earshot_runtime::export_settings`), or `no_vault` when no vault is set.
///
/// # Errors
/// `no_vault`; `meeting_busy` (retryable) while the meeting is deleted; export and store
/// errors.
pub fn export(services: &Services, meeting: EntityId) -> Result<ExportDone, IpcError> {
    let (settings, _) = earshot_runtime::export_settings::obsidian_settings(&services.store())?;
    let Some(vault) = settings.vault.as_deref() else {
        return Err(err(
            "no_vault",
            "Set your Obsidian vault in Settings to export.",
        ));
    };
    let report = earshot_runtime::export::export_meeting(
        services,
        vault,
        meeting,
        &settings.export_options(),
        &mut *os_seeded_rng(),
    )?;
    Ok(ExportDone {
        note_path: report.path.to_string(),
    })
}

#[cfg(test)]
#[path = "detail_tests.rs"]
mod tests;
