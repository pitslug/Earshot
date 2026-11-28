//! The meeting detail screen (T7.3): what one stored meeting shows ([`meeting_detail`]) and
//! the speaker edits, sample, export and deletion behind its commands.
//!
//! Everything is read from `earshot_runtime::view::MeetingView` (final transcript, else the
//! live draft) and changed only through `earshot_runtime::edit` and the runtime's export and
//! deletion. The store lock is held for each read only; nothing here holds it across FLAC
//! decoding or vault work (the runtime functions take it themselves).

use earshot_core::identity::EntityId;
use earshot_runtime::edit::{self, EditError, SummaryField};
use earshot_runtime::vocabulary;
use earshot_runtime::{Services, os_seeded_rng};
use earshot_views::speakers::EditRefusal;
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::ipc::IpcError;

// What the meeting detail shows and its builder, shared with the phone (T10.2b1b): one copy, in
// earshot-views. The edits behind the page's commands stay here.
pub use earshot_views::detail::*;
// The Speakers panel's types and refusal words, shared with the phone (T10.2c); the commands
// below are thin wrappers that map the views' errors to this app's.
pub use earshot_views::speakers::{
    LinkChoice, LinkResult, NotThisPersonResult, PersonItem, PersonListView, SavedVoiceResult,
    count,
};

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

/// Plain user copy for an edit refusal: the words both apps share
/// ([`earshot_views::speakers::edit_refusal`], exhaustive), this app's damage refusal and
/// internal copy.
#[must_use]
pub fn edit_error(e: &EditError) -> IpcError {
    match earshot_views::speakers::edit_refusal(e) {
        EditRefusal::Copy { kind, message } => err(kind, message),
        // T14.65 (docs/sync-spec.md 17.5): every refusal a damaged row causes shares one line.
        EditRefusal::Damaged => crate::damage::refusal(),
        EditRefusal::Internal => err("internal", crate::plain_text::INTERNAL),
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

/// Every live person, for the Speakers panel's name fields
/// ([`earshot_views::speakers::persons`]).
///
/// # Errors
/// Store errors.
pub fn persons(services: &Services) -> Result<PersonListView, IpcError> {
    Ok(earshot_views::speakers::persons(
        services,
        &crate::ipc::ScanReports,
    )?)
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

/// Links a speaker to a person ([`earshot_views::speakers::link`]).
///
/// # Errors
/// Edit refusals ([`edit_error`]); store errors.
pub fn link(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
    choice: &LinkChoice,
) -> Result<LinkResult, IpcError> {
    Ok(earshot_views::speakers::link(
        services, meeting, speaker, choice,
    )?)
}

/// "Not <name>" on a named voice (T12.77, [`earshot_views::speakers::not_this_person`]).
///
/// # Errors
/// Edit refusals ([`edit_error`]); store errors.
pub fn not_this_person(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
) -> Result<NotThisPersonResult, IpcError> {
    Ok(earshot_views::speakers::not_this_person(
        services, meeting, speaker,
    )?)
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

/// "Save" on a voice (T12.19, [`earshot_views::speakers::save_voice`]).
///
/// # Errors
/// Edit refusals ([`edit_error`]); store and voiceprint errors.
pub fn save_voice(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
    choice: &LinkChoice,
) -> Result<SavedVoiceResult, IpcError> {
    Ok(earshot_views::speakers::save_voice(
        services, meeting, speaker, choice,
    )?)
}

/// The play-sample audio of a speaker as a base64 WAV file
/// ([`earshot_views::speakers::speaker_sample`]); `None` when the audio is no longer kept.
///
/// # Errors
/// Edit refusals; a recording that cannot be decoded; store errors.
pub fn speaker_sample(
    services: &Services,
    meeting: EntityId,
    speaker: EntityId,
) -> Result<Option<String>, IpcError> {
    Ok(earshot_views::speakers::speaker_sample(
        services, meeting, speaker,
    )?)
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
