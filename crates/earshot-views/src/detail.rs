//! The meeting detail screen (T7.3): what one stored meeting shows ([`meeting_detail`]), shared
//! by the desktop and the phone (T10.2b1b; moved from the desktop's `detail`, which keeps the
//! speaker edits, sample, export and deletion behind its commands).
//!
//! Everything is read from `earshot_runtime::view::MeetingView` (final transcript, else the
//! live draft). The store lock is held for each read only.

use std::collections::{BTreeMap, BTreeSet};

use earshot_core::asr::Segment;
use earshot_core::capture::TrackId;
use earshot_core::diar::SpeakerRole;
use earshot_core::identity::{DeviceId, EntityId};
use earshot_core::model::{AudioFileRepo, MeetingRepo, Speaker, TranscriptPass};
use earshot_core::summary::SummaryV1;
use earshot_runtime::edit::{self, EditError, PersonInfo};
use earshot_runtime::identities::SpeakerIdentity;
use earshot_runtime::pass_backend::pass_backend;
use earshot_runtime::view::MeetingView;
use earshot_runtime::vocabulary;
use earshot_runtime::word_choices;
use earshot_runtime::{RuntimeError, Services};
use serde::Serialize;
use specta::Type;

use crate::summary_order::Named;
use crate::{
    CaptureMode, DamageReport, DamageScope, MeetingState, ViewError, backend_label, needs_name,
};

/// How much of a speaker's longest segment the play button plays (ms).
pub const SAMPLE_MAX_MS: u64 = 8_000;

/// The longest sample line of a speaker card, in characters (before the "...").
pub const SAMPLE_LINE_CHARS: usize = 80;

/// Which transcript the meeting shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum TranscriptKind {
    /// The final pass.
    Final,
    /// The live draft (no final pass yet).
    Draft,
}

/// Where a transcript row was heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum RowTrack {
    /// The mic of a call.
    You,
    /// The computer's audio of a call.
    Them,
    /// The mic of an in-room meeting.
    Room,
}

/// A link from a summary item to the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct Citation {
    /// The cited segment (hyphenated UUID).
    pub segment_id: String,
    /// Its position in [`MeetingDetail::transcript`]; `None` when the transcript no longer
    /// has it (the meeting was transcribed again since the summary).
    pub row: Option<u32>,
}

/// A decision or a note bullet with its citations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct CitedText {
    /// The text.
    pub text: String,
    /// What it cites.
    pub citations: Vec<Citation>,
}

/// An action item (read-only: the app has no ticks, and ticks made in an exported note last only
/// until the next export rewrites it, T14.63).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ActionView {
    /// Who.
    pub owner: String,
    /// What.
    pub task: String,
    /// When, as the summary said it.
    pub due: Option<String>,
    /// What it cites.
    pub citations: Vec<Citation>,
}

/// A section of enhanced notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct NotesView {
    /// The heading.
    pub heading: String,
    /// The bullets.
    pub bullets: Vec<CitedText>,
}

/// The current summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SummaryView {
    /// Its id (hyphenated UUID): edits name the summary they change (T12.16).
    pub id: String,
    /// Its title.
    pub title: String,
    /// TL;DR.
    pub tldr: String,
    /// Decisions.
    pub decisions: Vec<CitedText>,
    /// Action items.
    pub actions: Vec<ActionView>,
    /// Enhanced notes (may be empty).
    pub notes: Vec<NotesView>,
    /// Open questions (may be empty).
    pub open_questions: Vec<String>,
}

/// One transcript row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct TranscriptRow {
    /// Segment id (hyphenated UUID).
    pub segment_id: String,
    /// Start in meeting time (ms).
    pub start_ms: u64,
    /// The speaker row (`None` in a live draft before speakers were found).
    pub speaker_id: Option<String>,
    /// The name shown.
    pub speaker: String,
    /// A final line diarisation gave to none of its speakers (T12.65): shown as
    /// `earshot_core::diar::UNKNOWN_SPEAKER`, and the user can give it a speaker from the
    /// line (`move_line`).
    pub unknown_speaker: bool,
    /// Where it was heard.
    pub track: RowTrack,
    /// The track row it was heard on (hyphenated UUID): its key in
    /// [`MeetingDetail::movable_by_track`].
    pub track_id: String,
    /// The text.
    pub text: String,
    /// The user edited the line (T12.16; its text, speaker or a split, T12.90): it is kept
    /// by a re-transcription.
    pub edited: bool,
    /// The line can be split before a word (T12.90, `edit::can_split_line`: its words still
    /// match its text); false in a draft.
    pub splittable: bool,
    /// Words the word list suggests a listed word for (T12.15e), in token order; empty in a
    /// draft.
    pub suggestions: Vec<WordSuggestionView>,
    /// Words changed from a suggestion (T12.15e), in token order; empty in a draft.
    pub changed_words: Vec<ChangedWordView>,
}

/// A speaker a line can move to (T12.90). Carries its name because a speaker left with no line
/// has no card in the Speakers panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct MovableSpeaker {
    /// Speaker id (hyphenated UUID).
    pub id: String,
    /// The name the transcript shows for them.
    pub name: String,
}

/// A word of a transcript line with a listed word that sounds like it
/// (`earshot_runtime::word_choices`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct WordSuggestionView {
    /// Index among the line's white-space tokens (the text split on runs of white space).
    pub token: u32,
    /// The word as decoded, without the punctuation around it.
    pub decoded: String,
    /// The listed word offered in its place.
    pub listed: String,
}

/// A word of a transcript line the user changed from a suggestion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ChangedWordView {
    /// Index among the line's white-space tokens.
    pub token: u32,
    /// The word as decoded ("Put back" restores it), without the punctuation around it.
    pub decoded: String,
    /// The word as written now, without the punctuation around it.
    pub written: String,
}

/// Whether a speaker is the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum SpeakerKind {
    /// The meeting's "Me" row.
    Me,
    /// Anyone else.
    Other,
}

/// Where a speaker came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum SpeakerSource {
    /// Heard on the mic.
    Mic,
    /// Heard in the computer's audio (the far end of a call).
    FarEnd,
    /// Named by a stored voiceprint after the meeting.
    Voiceprint,
}

/// The person a speaker is linked to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct PersonRef {
    /// Person id (hyphenated UUID).
    pub id: String,
    /// Their name.
    pub name: String,
    /// A voiceprint is stored for them.
    pub has_voiceprint: bool,
}

/// One row of the Speakers panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SpeakerCard {
    /// Speaker id (hyphenated UUID).
    pub id: String,
    /// The name shown in the transcript.
    pub name: String,
    /// Me or someone else.
    pub kind: SpeakerKind,
    /// The linked person.
    pub person: Option<PersonRef>,
    /// Where the speaker came from.
    pub source: SpeakerSource,
    /// Share of the transcript's talk time, in whole percent.
    pub share_percent: u32,
    /// The start of their longest segment (at most [`SAMPLE_LINE_CHARS`], then "...").
    pub sample_line: String,
    /// Not the user, not linked to a person and not ignored: the voice needs a name
    /// ([`needs_name`]).
    pub needs_name: bool,
    /// The user chose to ignore this voice in this meeting (T12.19, `edit::is_ignored`).
    pub ignored: bool,
    /// The user may ignore this voice (`edit::can_ignore`).
    pub can_ignore: bool,
    /// The user may say this named voice is not that person ("Not <name>", T12.77:
    /// `edit::can_not_this_person`).
    pub can_not_this_person: bool,
    /// This meeting's voice is saved for the linked person as a voice sample, so "Not <name>"
    /// takes it out of their saved voice (`edit::voice_saved_here`, T12.77b7).
    pub voice_saved_here: bool,
    /// The user may say this voice is theirs ("This is me": `edit::can_mark_me`).
    pub can_mark_me: bool,
    /// The user may say this "Me" row is not theirs ("This isn't me": `edit::can_unmark_me`).
    pub can_unmark_me: bool,
    /// This in-room "Me" row was named by the user's own voiceprint, so "This isn't me" is
    /// refused until the user's voice is forgotten (`edit::recognised_me`, T12.44).
    pub recognised_me: bool,
}

/// Why "This isn't me" is refused on a "Me" row the user's voiceprint named (T12.44): the
/// refusal's copy and the Speakers panel's tooltip (mirrored in TypeScript).
pub const RECOGNISED_ME_COPY: &str = "Earshot recognised your voice here from your voiceprint. \
     To change this, forget your voice in Settings, People, then choose \"This isn't me\".";

/// Why a line cannot be split (T12.90): the refusal's copy and the text under the line
/// menu's disabled "Split line" (mirrored in TypeScript, `SPLIT_NEEDS_WORD_TIMES_COPY`).
pub const SPLIT_NEEDS_WORD_TIMES_COPY: &str = "This line was edited, so Earshot no longer knows \
     where its words fall. Split it before editing its words.";

/// A move refused because the speaker no longer belongs to the line's track (T12.90): the
/// menu was out of date (mirrored in TypeScript, `SPEAKER_NOT_ON_TRACK_COPY`).
pub const SPEAKER_NOT_ON_TRACK_COPY: &str =
    "That speaker is no longer on this side of the meeting. Open the menu again.";

/// A split position outside the line (T12.90; mirrored in TypeScript,
/// `SPLIT_OUT_OF_RANGE_COPY`).
pub const SPLIT_OUT_OF_RANGE_COPY: &str = "Choose a word inside the line to split before.";

/// The meeting's header line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct DetailHeader {
    /// Title; empty until the user or a summary gives one.
    pub title: String,
    /// Start (Unix ms).
    pub started_at_ms: i64,
    /// Length in ms (`None` for an interrupted recording).
    pub duration_ms: Option<u64>,
    /// What it recorded.
    pub mode: CaptureMode,
    /// Which transcript is shown (`None` without any).
    pub transcript: Option<TranscriptKind>,
    /// What wrote the current summary, as the user sees it (`summary::writer_name`: a local
    /// model's display name, "Claude (Claude Code)", "Codex" or an endpoint's model name;
    /// never a manifest id), when known.
    pub summary_writer: Option<String>,
    /// Whether the user edited the current summary's text (`summary_edits`, T12.43).
    pub summary_edited: bool,
    /// The backend that ran the shown transcript ("GPU (CUDA)"), when recorded.
    pub transcript_backend: Option<String>,
}

/// Everything the meeting detail screen shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct MeetingDetail {
    /// Meeting id (hyphenated UUID).
    pub id: String,
    /// Where it is in its life.
    pub state: MeetingState,
    /// The header.
    pub header: DetailHeader,
    /// The current summary.
    pub summary: Option<SummaryView>,
    /// The transcript in meeting order.
    pub transcript: Vec<TranscriptRow>,
    /// The speakers each track's lines can move to (T12.90, `edit::movable_by_track`: those
    /// that belong to the track, a speaker left with no line included), by track id, in the
    /// meeting's speaker order, with the names the transcript shows; empty in a draft. A line's
    /// menu offers its `TranscriptRow::track_id`'s list without the line's own speaker
    /// (`edit::movable_speakers`), then a new speaker. One list per track, not per line, so a
    /// long meeting's detail stays small (T12.90a).
    pub movable_by_track: BTreeMap<String, Vec<MovableSpeaker>>,
    /// The speakers with a line in the transcript, in creation order.
    pub speakers: Vec<SpeakerCard>,
    /// The previous summary can be restored ("Switch to previous summary").
    pub can_undo_summary: bool,
    /// The current summary is out of date (`MeetingView::summary_out_of_date`): it cites
    /// segments the transcript no longer has, the user edited the transcript's text after it
    /// was written (T12.16), or it uses a speaker's name the user has since changed (T12.82).
    pub summary_stale: bool,
    /// The summary is out of date only because it uses a speaker's name as it was before the
    /// user changed it (`MeetingView::summary_names_changed`, T12.82), so the note says that
    /// rather than an earlier transcript.
    pub summary_stale_names: bool,
    /// At least one track's recording is still kept: re-transcription and speaker samples
    /// need it (T7.4k: audio retention deletes recordings, everything else stays).
    pub audio_kept: bool,
    /// Another device recorded the meeting ([`recorded_elsewhere`], T10.8f): its Meeting row
    /// was created there, so its recording and the voices its final pass stored are there, not
    /// here (audio and `speaker-identities` never sync). Tells such a meeting apart from one whose
    /// recording this device no longer keeps.
    pub recorded_elsewhere: bool,
    /// This computer exported the meeting to Obsidian before (its export record,
    /// `earshot_runtime::export::was_exported`): exporting again replaces the whole note, so
    /// the page asks first (T14.63).
    pub exported: bool,
    /// Every time a summary of this meeting handed text to Claude Code (T7.4ga) or Codex
    /// (T7.4gc), oldest first (PLAN.md 3.9: when and how much, never text; empty for any
    /// other summary and for a record this version cannot read).
    pub handovers: Vec<HandoverItem>,
    /// The meeting's summary is kept on this computer (T12.13), `None` when it may go to the
    /// summary writer.
    pub kept_local: Option<crate::keep_local::KeptLocalView>,
    /// The word list (the Dictionary's words, then saved people's names; T12.15e) for "another
    /// word" on a changed word; empty for a draft transcript. It stays on this computer.
    pub word_list: Vec<String>,
    /// The Dictionary's entries as stored (T12.15f), so a word of the transcript offers "Remove
    /// from Dictionary" when it is one (case ignored) and "Add to Dictionary" otherwise; empty
    /// for a draft transcript, which offers neither.
    pub dictionary: Vec<String>,
    /// While another computer was asked to write the summary and has not answered (T11.3db):
    /// the meeting's one waiting banner (fixed copy, `offload::waiting_banner`: the computer's
    /// name and what happens if it does not answer; T12.81). `None` once the summary arrived or
    /// the request settled, by whatever route.
    pub waiting_for: Option<String>,
    /// The computer `waiting_for` waits on, by name (or "your other computer"; T14.66): the
    /// header's "being written on" line. `None` exactly when `waiting_for` is.
    pub waiting_device: Option<String>,
    /// The last run of the order of summary writers, when it has something to say (T12.63b,
    /// `summary_order::run_note`): interrupted, a named computer's hand-back, or what became of
    /// each step. Fixed copy, computer names and the endpoint's host only.
    pub summary_run: Option<String>,
}

/// One handover to Claude Code or Codex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct HandoverItem {
    /// Which CLI (a fixed word: `claude_code`, `codex`).
    pub cli: String,
    /// When (Unix ms).
    pub at_ms: u64,
    /// Characters handed over.
    pub characters: u64,
    /// How the run ended (a fixed word: `answered`, `cancelled`, `not_signed_in`, ...).
    pub outcome: String,
}

/// An unknown or deleted meeting.
fn not_found() -> ViewError {
    ViewError::NotFound
}

fn citations(ids: &[EntityId], rows: &BTreeMap<EntityId, u32>) -> Vec<Citation> {
    ids.iter()
        .map(|id| Citation {
            segment_id: id.to_string(),
            row: rows.get(id).copied(),
        })
        .collect()
}

fn summary_view(id: EntityId, s: &SummaryV1, rows: &BTreeMap<EntityId, u32>) -> SummaryView {
    SummaryView {
        id: id.to_string(),
        title: s.title.clone(),
        tldr: s.tldr.clone(),
        decisions: s
            .decisions
            .iter()
            .map(|d| CitedText {
                text: d.text.clone(),
                citations: citations(&d.source_segment_ids, rows),
            })
            .collect(),
        actions: s
            .action_items
            .iter()
            .map(|a| ActionView {
                owner: a.owner.clone(),
                task: a.task.clone(),
                due: a.due.clone(),
                citations: citations(&a.source_segment_ids, rows),
            })
            .collect(),
        notes: s
            .enhanced_notes
            .iter()
            .map(|n| NotesView {
                heading: n.heading.clone(),
                bullets: n
                    .bullets
                    .iter()
                    .map(|b| CitedText {
                        text: b.text.clone(),
                        citations: citations(&b.source_segment_ids, rows),
                    })
                    .collect(),
            })
            .collect(),
        open_questions: s.open_questions.clone(),
    }
}

/// The first [`SAMPLE_LINE_CHARS`] of `text`, cut at a word, with "..." when cut.
#[must_use]
pub fn sample_line(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= SAMPLE_LINE_CHARS {
        return text.to_owned();
    }
    let cut: String = text.chars().take(SAMPLE_LINE_CHARS).collect();
    let at_word = match cut.rfind(' ') {
        Some(i) if i > 0 => &cut[..i],
        _ => &cut[..],
    };
    format!("{}...", at_word.trim_end())
}

fn duration_ms(s: &Segment) -> u64 {
    s.end.as_millis().saturating_sub(s.start.as_millis())
}

/// Whether the final pass named `row` from a voiceprint (it linked the row to a person and
/// the user has not edited the row since). `legacy` is whether legacy ignores still count
/// (`earshot_runtime::ignore_copy`).
fn named_by_voiceprint(row: &Speaker, identities: &[SpeakerIdentity], legacy: bool) -> bool {
    identities.iter().any(|i| {
        i.speaker == row.id
            && i.given_person.is_some()
            && i.given_person == row.person_id
            && !i.edited(row, legacy)
    })
}

/// Whether another device recorded `meeting` (T10.8f): its live Meeting row was created by a
/// device other than `here` (`SyncMeta::origin_device_id`). The one production creation path
/// (`earshot_runtime::live`'s session start) creates the Meeting row and its Track rows in one
/// transaction on the recording device; every later write re-reads the row and only `touch`es
/// it (`updated_at`), which keeps the origin, and sync stores the origin it receives. The
/// Meeting row is read rather than the tracks because sync can hold a child row back (a later
/// pull page, `parent`), while the meeting row is there whenever the detail is. An unknown or
/// deleted meeting is not recorded elsewhere.
///
/// # Errors
/// Store errors.
pub fn recorded_elsewhere(
    repo: &dyn MeetingRepo,
    here: DeviceId,
    meeting: EntityId,
) -> Result<bool, RuntimeError> {
    let row = repo.meeting(meeting).map_err(RuntimeError::from)?;
    Ok(row.is_some_and(|m| !m.meta.deleted && m.meta.origin_device_id != here))
}

/// What the Speakers panel reads beside the meeting's rows, from one snapshot.
struct SpeakerReads {
    /// The meeting's speaker identity entries.
    identities: Vec<SpeakerIdentity>,
    /// Legacy ignores still honoured (`edit::legacy_ignores`; empty after the one-off copy).
    legacy: BTreeSet<EntityId>,
    /// Whether the one-off copy of legacy ignores has not run yet.
    legacy_on: bool,
}

fn speaker_cards(
    view: &MeetingView,
    persons: &[PersonInfo],
    reads: &SpeakerReads,
    voiceprint_me: Option<EntityId>,
    resolved: &BTreeMap<EntityId, EntityId>,
    not_person: &BTreeSet<EntityId>,
    saved_here: &BTreeSet<EntityId>,
) -> Vec<SpeakerCard> {
    let total: u64 = view.segments.iter().map(duration_ms).sum();
    // `list_persons_in` counts the voiceprints of everyone merged into a person, as
    // `edit::user_has_voiceprint` does.
    let user_print = persons.iter().any(|p| p.is_me && p.has_voiceprint);
    view.speakers
        .iter()
        .filter_map(|s| {
            let own: Vec<&Segment> = view
                .segments
                .iter()
                .filter(|seg| seg.speaker_id == Some(s.id))
                .collect();
            // A speaker with no line in this transcript (a voice no word went to, from a
            // final pass before T7.3b) has nothing to show, play or name.
            if own.is_empty() {
                return None;
            }
            let talk: u64 = own.iter().map(|seg| duration_ms(seg)).sum();
            let share_percent = (talk.saturating_mul(100) + total / 2)
                .checked_div(total)
                .map_or(0, |p| u32::try_from(p).unwrap_or(100));
            let longest = own
                .iter()
                .max_by_key(|seg| (duration_ms(seg), std::cmp::Reverse(seg.start)))
                .map(|seg| sample_line(&seg.text))
                .unwrap_or_default();
            // A link to a person merged into another (T12.44, `merged_into`) stands for that
            // other person, as voiceprint matching and renames treat it.
            let person = s.person_id.and_then(|id| resolved.get(&id)).and_then(|id| {
                persons.iter().find(|p| p.id == *id).map(|p| PersonRef {
                    id: p.id.to_string(),
                    name: p.name.clone(),
                    has_voiceprint: p.has_voiceprint,
                })
            });
            let ignored = edit::is_ignored(s, &reads.legacy);
            let kind = if s.role == SpeakerRole::Me {
                SpeakerKind::Me
            } else {
                SpeakerKind::Other
            };
            let source = if kind == SpeakerKind::Other
                && named_by_voiceprint(s, &reads.identities, reads.legacy_on)
            {
                SpeakerSource::Voiceprint
            } else if s.role == SpeakerRole::Remote {
                SpeakerSource::FarEnd
            } else {
                SpeakerSource::Mic
            };
            Some(SpeakerCard {
                id: s.id.to_string(),
                name: s.display_name.clone(),
                kind,
                needs_name: needs_name(s.role, s.person_id.is_some(), ignored),
                ignored,
                can_ignore: edit::can_ignore(s),
                can_not_this_person: not_person.contains(&s.id),
                voice_saved_here: saved_here.contains(&s.id),
                can_mark_me: edit::can_mark_me(&view.tracks, &view.speakers, s),
                can_unmark_me: edit::can_unmark_me(&view.tracks, s, voiceprint_me, user_print),
                recognised_me: edit::recognised_me(&view.tracks, s, voiceprint_me, user_print),
                person,
                source,
                share_percent,
                sample_line: longest,
            })
        })
        .collect()
}

/// The meeting detail of `meeting`, naming the user's other computers from `names` (what the
/// app has heard of them) and reporting damaged rows to `damage`.
///
/// # Errors
/// [`ViewError::NotFound`] for an unknown or deleted meeting; store errors.
pub fn meeting_detail(
    services: &Services,
    meeting: EntityId,
    names: BTreeMap<DeviceId, Named>,
    damage: &dyn DamageReport,
) -> Result<MeetingDetail, ViewError> {
    let read = meeting_detail_read(services, meeting, names);
    if read.is_err() {
        // A meeting page that meets rows that do not read reports them to the damage scans
        // (T14.65, docs/sync-spec.md 17.3): every damaged part of the meeting, the figure the
        // scan keeps for it.
        let damaged = services
            .guarded_read()
            .read()
            .damaged_parts_of(meeting)
            .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
        damage.report(DamageScope::Meeting(meeting), damaged);
    }
    read
}

fn meeting_detail_read(
    services: &Services,
    meeting: EntityId,
    names: BTreeMap<DeviceId, Named>,
) -> Result<MeetingDetail, ViewError> {
    // The activity comes from this process's job leases, read before the store lock
    // (`meeting_activity` takes the activity lock, then the store lock, never nested); a job
    // that starts or ends between the two reads shows on the next read.
    let state = services
        .meeting_activity(meeting)?
        .map(MeetingState::of)
        .ok_or_else(not_found)?;
    // Everything else is one snapshot under one store lock, so the shown summary,
    // `can_undo_summary` and the transcript the citations resolve against agree.
    let (
        persons,
        history,
        view,
        identities,
        backend,
        handovers,
        (audio_kept, recorded_elsewhere),
        kept_local,
        words,
        dictionary,
        summary_edited,
        waiting_for,
        run_view,
        stop_stands,
        exported,
    ) = {
        let db = services.store();
        let persons = edit::list_persons_in(&db.guarded_read())?.persons;
        let history = match edit::summary_history_in(&**db, meeting) {
            Ok(h) => h,
            Err(RuntimeError::Edit(EditError::MeetingNotFound(_))) => return Err(not_found()),
            Err(e) => return Err(e.into()),
        };
        let view = MeetingView::load_named(&db, meeting)?.ok_or_else(not_found)?;
        // The identity entries, the voiceprint-named "Me" row and where each linked person
        // resolves to (T12.44), read in the same snapshot.
        let mut resolved = BTreeMap::new();
        for id in view.speakers.iter().filter_map(|s| s.person_id) {
            if let Some(to) = edit::resolved_person(&**db, id)? {
                resolved.insert(id, to);
            }
        }
        let entries = SpeakerReads {
            identities: edit::identities_in(&db, meeting)?,
            legacy: view.legacy_ignores.clone(),
            legacy_on: !earshot_runtime::ignore_copy::copied(&db)?,
        };
        // Where "Not <name>" is offered (T12.77), by the runtime's own rule over this snapshot.
        let mut not_person = BTreeSet::new();
        let mut saved_here = BTreeSet::new();
        for s in &view.speakers {
            if edit::can_not_this_person(&**db, s)? {
                not_person.insert(s.id);
            }
            if edit::voice_saved_here(&**db, s)? {
                saved_here.insert(s.id);
            }
        }
        let identities = (
            entries,
            edit::voiceprint_me_in(&db, meeting)?,
            resolved,
            not_person,
            saved_here,
        );
        let backend = match view.pass {
            Some(TranscriptPass::Final) => pass_backend(&db, meeting, TranscriptPass::Final, None)?,
            Some(TranscriptPass::Live) => {
                pass_backend(&db, meeting, TranscriptPass::Live, Some(TrackId::Mic))?
            }
            None => None,
        };
        let handovers = earshot_runtime::claude_code::summary_handovers(&db, meeting)?;
        let audio_kept = db
            .audio_files(meeting)
            .map_err(RuntimeError::from)?
            .iter()
            .any(|f| services.data.resolve(&f.path).is_ok_and(|p| p.exists()));
        let recorded_elsewhere = recorded_elsewhere(&**db, db.device(), meeting)?;
        let kept_local = crate::keep_local::kept_local_view(&db, meeting);
        let words = word_choices::word_marks(&db, &view)?;
        let dictionary = if view.pass == Some(TranscriptPass::Final) {
            // A stored list this version refuses reads as no words, as everywhere else.
            Vec::from(vocabulary::vocabulary(&db)?.0)
        } else {
            Vec::new()
        };
        let summary_edited = match &view.summary {
            Some(s) => earshot_runtime::summary_edits::is_edited(&db, meeting, s.id)?,
            None => false,
        };
        // A summary that arrived before the request's own row ends the waiting (T12.81).
        let waiting_for = earshot_runtime::offload::waiting_shown(&db, db.device(), meeting)?;
        let run_view = earshot_runtime::summary_order::run::run_view(&db, meeting)?;
        // A stopped run's note holds only while no summary came after the stopped request.
        let stop_stands = match &run_view {
            earshot_runtime::summary_order::run::RunView::Ended(run) => {
                earshot_runtime::summary_order::run::stop_stands(&db, meeting, run)?
            }
            _ => false,
        };
        let exported =
            earshot_runtime::export::was_exported(&db, meeting).map_err(RuntimeError::from)?;
        (
            persons,
            history,
            view,
            identities,
            backend,
            handovers,
            (audio_kept, recorded_elsewhere),
            kept_local,
            words,
            dictionary,
            summary_edited,
            waiting_for,
            run_view,
            stop_stands,
            exported,
        )
    };
    // Names of the user's computers and the endpoint, read with the store lock free.
    let cx = crate::summary_order::StepContext::read(services, names);
    // The final pass's own rule, as the Speakers panel's offers use it.
    let in_room = earshot_runtime::edit::records_in_room(&view.tracks);
    let track_of = |segment: &Segment| match view
        .tracks
        .iter()
        .find(|t| t.id == segment.track)
        .map(|t| t.kind)
    {
        _ if in_room => RowTrack::Room,
        Some(TrackId::Reference) => RowTrack::Them,
        _ => RowTrack::You,
    };
    let is_final = view.pass == Some(TranscriptPass::Final);
    let labels: BTreeMap<EntityId, String> = view.labels().into_iter().collect();
    let movable_by_track: BTreeMap<String, Vec<MovableSpeaker>> = if is_final {
        edit::movable_by_track(&view.segments, &view.speakers, &view.tracks)
            .into_iter()
            .map(|(track, ids)| {
                let speakers = ids
                    .into_iter()
                    .map(|id| MovableSpeaker {
                        id: id.to_string(),
                        name: labels.get(&id).cloned().unwrap_or_default(),
                    })
                    .collect();
                (track.to_string(), speakers)
            })
            .collect()
    } else {
        BTreeMap::new()
    };
    let transcript: Vec<TranscriptRow> = view
        .segments
        .iter()
        .map(|s| TranscriptRow {
            segment_id: s.id.to_string(),
            start_ms: s.start.as_millis(),
            speaker_id: s.speaker_id.map(|id| id.to_string()),
            speaker: view.speaker_name(s),
            unknown_speaker: view.is_unknown_speaker(s),
            track: track_of(s),
            track_id: s.track.to_string(),
            text: s.text.clone(),
            edited: view.edited.contains_key(&s.id),
            splittable: is_final && edit::can_split_line(s),
            suggestions: words.lines.get(&s.id).map_or_else(Vec::new, |l| {
                l.suggestions
                    .iter()
                    .map(|w| WordSuggestionView {
                        token: token_index(w.token),
                        decoded: w.decoded.clone(),
                        listed: w.listed.clone(),
                    })
                    .collect()
            }),
            changed_words: words.lines.get(&s.id).map_or_else(Vec::new, |l| {
                l.changed
                    .iter()
                    .map(|w| ChangedWordView {
                        token: token_index(w.token),
                        decoded: w.decoded.clone(),
                        written: w.written.clone(),
                    })
                    .collect()
            }),
        })
        .collect();
    let rows: BTreeMap<EntityId, u32> = view
        .segments
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, u32::try_from(i).unwrap_or(u32::MAX)))
        .collect();
    let summary = view
        .summary
        .as_ref()
        .map(|s| summary_view(s.id, &s.summary, &rows));
    let summary_stale = view.summary_out_of_date();
    let summary_stale_names = view.summary_names_changed() && !view.summary_transcript_changed();
    let can_undo_summary = history.previous.is_some_and(|p| p.restorable);
    // The CLIs this meeting was handed to: an agent-CLI writer name counts only with one.
    let handed_to: Vec<earshot_runtime::claude_code::HandoverCli> =
        handovers.entries.iter().map(|e| e.cli).collect();
    Ok(MeetingDetail {
        id: meeting.to_string(),
        state,
        header: DetailHeader {
            title: view.meeting.title.clone(),
            started_at_ms: i64::try_from(view.meeting.started_unix_ms).unwrap_or(i64::MAX),
            duration_ms: view.meeting.duration_ms,
            mode: if in_room {
                CaptureMode::InRoom
            } else {
                CaptureMode::Call
            },
            transcript: view.pass.map(|p| match p {
                TranscriptPass::Final => TranscriptKind::Final,
                TranscriptPass::Live => TranscriptKind::Draft,
            }),
            summary_writer: view
                .summary
                .as_ref()
                .and_then(|s| s.model.as_deref())
                .map(|m| earshot_runtime::summary::writer_name(m, &handed_to)),
            summary_edited,
            transcript_backend: backend.map(|b| backend_label(b.kind).to_owned()),
        },
        speakers: speaker_cards(
            &view,
            &persons,
            &identities.0,
            identities.1,
            &identities.2,
            &identities.3,
            &identities.4,
        ),
        summary,
        transcript,
        movable_by_track,
        can_undo_summary,
        summary_stale,
        summary_stale_names,
        audio_kept,
        recorded_elsewhere,
        exported,
        handovers: handovers
            .entries
            .iter()
            .map(|e| HandoverItem {
                cli: serde_json::to_value(e.cli)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                at_ms: e.at_unix_ms,
                characters: e.characters,
                outcome: serde_json::to_value(e.outcome)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
            })
            .collect(),
        kept_local,
        word_list: words.list,
        dictionary,
        // The device's name as this process heard it (its presence, or when it was asked);
        // "your other computer" until then.
        waiting_for: waiting_for.map(|device| {
            let name = cx.names.get(&device).and_then(|n| n.name.clone());
            let banner = crate::offload::waiting_banner(
                name.as_deref(),
                crate::offload::if_no_answer(&run_view),
            );
            // The steps the run already left (T14.66), read from its record.
            match crate::summary_order::earlier_text(&run_view, &cx) {
                Some(earlier) => format!("{banner} {earlier}"),
                None => banner,
            }
        }),
        waiting_device: waiting_for.map(|d| crate::offload::waiting_device_name_of(&cx.names, d)),
        // A run not ended while the meeting's work or a job still holds it is not interrupted.
        summary_run: crate::summary_order::run_note_stopped(
            &run_view,
            matches!(
                state,
                MeetingState::Recording | MeetingState::Processing | MeetingState::Waiting
            ),
            stop_stands,
            &cx,
        ),
    })
}

/// A token index for the UI (a line holds at most a few thousand tokens).
fn token_index(token: usize) -> u32 {
    u32::try_from(token).unwrap_or(u32::MAX)
}

#[cfg(test)]
#[path = "detail_tests.rs"]
mod tests;
