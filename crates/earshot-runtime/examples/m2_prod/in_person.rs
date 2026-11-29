//! `m2_prod --in-person` (T10.6c): the harness of `accept m10`'s `asr.wer_ami_sdm` (PLAN.md 4.2,
//! M10) and the SDM DER beside it, measured through the in-person pipeline of T10.4b on the AMI
//! single distant microphone. It never chooses the model: `--model` names it, and `accept m10`
//! passes the one named in `xtask/src/accept/m10.rs` (`M10_MODEL`: Parakeet TDT 0.6B v2, T10.6a).
//!
//! Setup (fixed before measuring):
//!
//! - **Audio**: each pinned AMI meeting's whole `Array1-01` recording (`refs::load_ami_sdm`,
//!   16 kHz, one channel), the one track an in-person meeting records.
//! - **Model and threads**: the in-person rule (`in_person::choose_in_person`) with `--model` as
//!   the host's choice, on fixed readings (thermal unknown, mains power, no backlog at the
//!   start), so it keeps the named model; a rule that moved off it fails the run. Its thread
//!   count is reported only: `host::live_factory` still gives every live track the two-track
//!   budget until T10.4 wires the rule into `host::choose_model`.
//! - **Recording**: a real live session (`live::start_live`) of a mic-only replay
//!   (`ReplayBuilder` with no reference): no reference track, so no canceller and no echo
//!   locks, as in a room. Production constructors only: `host::live_factory` with live speaker
//!   work, `LiveConfig::default()` (speech stretches). The replay runs as fast as the session
//!   takes it, not in real time: by D20 the stretches decode the same pieces whatever the
//!   timing, and a speaker thread that stops early is finished by the final pass from the same
//!   windows (`diar_stream_then_final_half_equals_the_whole_track_with_the_same_calls`). Which
//!   live work the final pass reused, every runtime warning kind and every recording problem
//!   are reported per meeting (kinds only, fixed words).
//! - **Final pass**: `host::after_meeting` with no summary (`post_processor`: single-track
//!   diarisation of the one mic track in the room, the in-person policy, CPU speaker models),
//!   into a scratch store under `target/m2-prod-in-person/` (`benchmark::Scratch`: folders left by
//!   a crash and older than its `STALE_SCRATCH` are swept at the next start; a folder this run
//!   could not remove is reported as `scratch_removed: false`).
//! - **Placement evidence**: the transcription backend of each entry is the one the runtime's
//!   loaders verified (every `LiveBackend` event and the final pass's `PostOutcome::backend`),
//!   never the flag; the speaker models are loaded once through `backends::load_diarisation`
//!   on the CPU, the loader and arguments `post_processor` uses, and ONNX Runtime's placement of
//!   both sessions must be fully on the CPU (as `accept m3` checks).
//!
//! Scoring (the complete definition is docs/m10-scoring.md; a change to any parameter changes
//! that spec, the pins in `xtask/src/accept/m10.rs` and, when scoring code changes, the meeteval
//! fixture, in one commit):
//!
//! - `asr.wer_ami_sdm` (%, the gated value): meeteval's time-constrained ORC-WER (tcORC-WER).
//!   Both the metric (the owner, 2026-11-29) and its 5 s collar (the coordinator under the
//!   owner's delegation, 2026-11-29) were chosen after measuring: the metric after the
//!   per-segment readings below, the collar beside the readings at 0 s and 1 s, which stay
//!   reported (`tcorc_collar_0`, `tcorc_collar_1`). The reference is oracle segments without
//!   word times, so meeteval estimates each reference word's interval inside its segment by
//!   characters; hypothesis words are points and the collar widens only the hypothesis (the
//!   sources are in [`tcorc::COLLAR_S`]'s docs). `collar_diagnostic` gives counts only: of the
//!   words correct at the gated collar, how many fall outside their character-estimated
//!   reference interval at 0 s (`outside_at_0`: on or outside it) and at 1 s (`outside_at_1`:
//!   1 s or more outside it). It does not say why. The metric is an exact port ([`tcorc`], whose docs cite meeteval's files) with meeteval's
//!   defaults: reference word times estimated from each segment's span (`character_based`),
//!   hypothesis word times as points (`character_based_points`), both sides sorted by segment
//!   start, and a collar of [`tcorc::COLLAR_S`] on the hypothesis (meeteval has no default
//!   collar; the constant's docs give the sources for 5 s). The reference is every speaker's oracle segments with the
//!   spans, words and UEM clipping of `asr.wer_ami_ihm` and `ami_sdm` (`refs`; a speaker's
//!   words in a segment are those starting in `[segment start, segment end)`), its text
//!   through the Whisper normaliser segment by segment; the speakers' words outside every
//!   segment are deletions added to the counts, as `refs` scores them. The hypothesis is the
//!   stored Final segments' words (production already dropped non-speech) as one stream, in the
//!   order the store lists the segments, stable-sorted by word start; it is given to meeteval
//!   as segments by this harness's own rule, written after measuring, not a meeteval default
//!   ([`hypothesis_segments`]): each word its own segment with its own span, except words the
//!   normaliser joins (spoken numbers), which form one segment spanning them.
//!   On both sides the normaliser runs over a segment's text and meeteval's default estimator
//!   times the tokens within that segment's span, so normalised tokens keep times the same way
//!   on both sides. S, D, I and N are summed over meetings.
//! - Reported beside it (counts only): `hypothesis_segments`, `joined_segments` and
//!   `hypothesis_tokens` (what tcORC-WER scored), then, for the per-segment readings (T10.6a's
//!   first rule, informational since the choice): `placed_words` and `unsegmented_words` (which
//!   sum to `hypothesis_words`), `unsegmented_insertions` (the insertions those words give
//!   through the normaliser, each run of consecutive such words joined as one text),
//!   `multi_segment_words`, `extra_placements` and `tie_decided_words`, and the readings the
//!   owner did not choose (`alternatives`, never the gated value): the per-segment reading
//!   (membership by where a word starts; a word starting in two or more segments goes to the
//!   one it overlaps most, ties to the segment that started earlier, then the earlier speaker
//!   in load order, [`GATED`]; a word starting in no segment a normalised insertion); every word
//!   in every segment its start lies in with words in no segment unscored (the T10.6c reading);
//!   every placement with words in no segment as insertions; each word once with words in no
//!   segment unscored; the per-segment rule with ties to the segment that started later
//!   ([`TIES_TO_LATER_START`]); and membership by any overlap of the word's `[start, end)`
//!   ([`ANY_OVERLAP`]).
//! - `word_timed` (T10.6e, informational, never the gated value): tcORC-WER at each of
//!   [`WORD_TIMED_COLLARS_S`] with the gated reading's hypothesis and outside deletions, but
//!   each reference word its own segment from its `starttime` to its `endtime` in the AMI
//!   words file ([`word_timed_reference`]: the same words and segments `refs` reads; words the
//!   normaliser joins in one oracle segment share one segment, so N is the gated N), with the
//!   counts of what the reference words became.
//! - `informational.der_ami_sdm_from_lines` (`accept m10` reports it as a Check): the stored
//!   Final segments' spans with their speaker rows (what the pipeline keeps; its diarisation
//!   turns are not stored) against the pinned AMI `only_words` RTTMs (`rttm::parse_rttm`, as
//!   `diar_eval`), inside each meeting's UEM, NIST collar `DerConfig::nist(AMI_COLLAR_PER_SIDE_S)`,
//!   components summed over meetings. Segments without a speaker are counted and left out. It is
//!   not comparable with M3's `dia.der_ami_sdm`, which scores the diarisation's own turns.
//!
//! The report holds counts and times only, never transcript text.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use earshot_core::asr::{BackendKind, CancelToken, MeetingTime, TranscriptEvent, Word};
use earshot_core::audio::{MonoBuffer, PIPELINE_RATE};
use earshot_core::capture::{DeviceTime, EndReason, ReplayBuilder, TrackId};
use earshot_core::identity::EntityId;
use earshot_core::metrics::der::{AMI_COLLAR_PER_SIDE_S, DerConfig, DerResult, Turn, der};
use earshot_core::metrics::normalize::normalize_english;
use earshot_core::metrics::wer::{WerCounts, word_errors_normalized};
use earshot_core::model::{ClockDomain, TranscriptPass, live_segments};
use earshot_runtime::backends::{Accelerator, ModelDir, init_onnx, load_diarisation, onnx_library};
use earshot_runtime::benchmark::Scratch;
use earshot_runtime::host::{self, AfterMeeting, HostPost};
use earshot_runtime::in_person::{InPersonChoice, InPersonInputs, choose_in_person};
use earshot_runtime::live::{LiveConfig, RuntimeEvent, start_live};
use earshot_runtime::post::{SpeakerWindowUse, StretchUse};
use earshot_runtime::power::PowerSupply;
use earshot_runtime::summary_step::SkipReason;
use earshot_runtime::thermal::ThermalState;
use earshot_runtime::{Services, SystemClock, model_check, os_seeded_rng};
use serde_json::{Value, json};

use super::{Score, backend_name, fail, refs, rttm, tcorc};

/// The PLAN.md 4.2 id this mode measures (milestone m10).
pub const WER_ID: &str = "asr.wer_ami_sdm";
/// The informational DER of the same pipeline, from the stored lines (no threshold row: the
/// owner's decision; not M3's `dia.der_ami_sdm`).
pub const DER_ID: &str = "informational.der_ami_sdm_from_lines";
/// Device time of the replay's first frame (any value works).
const ORIGIN: DeviceTime = DeviceTime::from_ticks(10_000_000);

/// Seconds of a meeting time.
fn seconds(t: MeetingTime) -> f64 {
    t.as_millis() as f64 / 1000.0
}

fn starts_in(w: &Word, span: (f64, f64)) -> bool {
    let at = seconds(w.start);
    at >= span.0 && at < span.1
}

/// The words whose start lies in `span` (seconds, `[start, end)`), in order.
pub fn words_in_span(words: &[Word], span: (f64, f64)) -> Vec<Word> {
    words
        .iter()
        .filter(|w| starts_in(w, span))
        .cloned()
        .collect()
}

/// The variant name of a value's `Debug` text: a fixed word, never the text it carries.
pub fn kind_word(debug: &str) -> String {
    debug
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap_or("")
        .to_owned()
}

/// Kinds counted by name.
fn kinds_of<T: std::fmt::Debug>(items: &[T]) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for i in items {
        *out.entry(kind_word(&format!("{i:?}"))).or_insert(0) += 1;
    }
    out
}

/// `counts` with `extra` more insertions.
fn with_insertions(mut counts: WerCounts, extra: usize) -> WerCounts {
    counts.insertions += extra;
    counts
}

/// Which segments may take a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Membership {
    /// The segments whose `[start, end)` holds the word's start (the gated rule, and how the
    /// references are built).
    Start,
    /// Not chosen (informational): every segment the word's `[start, end)` overlaps by more
    /// than 0; a word with no duration falls back to the segments holding its start.
    AnyOverlap,
}

/// Where equal overlaps go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tie {
    /// To the segment that started earlier (the gated rule).
    EarlierStart,
    /// Not chosen (informational): to the segment that started later.
    LaterStart,
}

/// A placement rule: membership and tie-break. Among the candidate segments the one the word's
/// `[start, end)` overlaps most wins; equal overlaps go by [`Tie`], then to the earlier speaker
/// in load order, then to the earlier segment of that speaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    pub membership: Membership,
    pub tie: Tie,
}

/// The gated rule (the owner's scoring of 2026-11-29; the tie-break is this harness's, fixed
/// before measuring).
pub const GATED: Rule = Rule {
    membership: Membership::Start,
    tie: Tie::EarlierStart,
};
/// Not chosen: the gated rule with ties to the segment that started later.
pub const TIES_TO_LATER_START: Rule = Rule {
    membership: Membership::Start,
    tie: Tie::LaterStart,
};
/// Not chosen: membership by any overlap, the gated tie-break.
pub const ANY_OVERLAP: Rule = Rule {
    membership: Membership::AnyOverlap,
    tie: Tie::EarlierStart,
};

/// Where one hypothesis word is scored (module docs, "Scoring").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// The (speaker, segment) the word is scored in; `None` when no segment of any speaker is a
    /// candidate (it is then an insertion).
    pub chosen: Option<(usize, usize)>,
    /// How many candidate segments the word had, over every speaker.
    pub containing: usize,
    /// Whether two or more candidates shared the largest overlap, so the tie-break chose.
    pub tie_decided: bool,
}

/// The segment `w` is scored in under `rule`, `spans` being every speaker's segments in load
/// order. A word with no duration overlaps every candidate by 0, so the tie-break decides.
pub fn place_word_by(w: &Word, spans: &[&[(f64, f64)]], rule: Rule) -> Placement {
    let start = seconds(w.start);
    let end = seconds(w.end).max(start);
    // (place, overlap, segment start) of the best candidate so far.
    let mut chosen: Option<((usize, usize), f64, f64)> = None;
    let mut containing = 0;
    let mut best_count = 0;
    for (i, speaker) in spans.iter().enumerate() {
        for (j, &span) in speaker.iter().enumerate() {
            let holds_start = start >= span.0 && start < span.1;
            let overlap = end.min(span.1) - start.max(span.0);
            let candidate = match rule.membership {
                Membership::Start => holds_start,
                Membership::AnyOverlap => overlap > 0.0 || (end == start && holds_start),
            };
            if !candidate {
                continue;
            }
            let overlap = overlap.max(0.0);
            containing += 1;
            let better = match chosen {
                None => true,
                Some((_, o, s)) => {
                    overlap > o
                        || (overlap == o
                            && match rule.tie {
                                Tie::EarlierStart => span.0 < s,
                                Tie::LaterStart => span.0 > s,
                            })
                }
            };
            match chosen {
                Some((_, o, _)) if overlap > o => best_count = 1,
                Some((_, o, _)) if overlap == o => best_count += 1,
                None => best_count = 1,
                Some(_) => {}
            }
            if better {
                chosen = Some(((i, j), overlap, span.0));
            }
        }
    }
    Placement {
        chosen: chosen.map(|(at, _, _)| at),
        containing,
        tie_decided: best_count > 1,
    }
}

/// [`place_word_by`] under the gated rule (tests).
#[cfg(test)]
pub fn place_word(w: &Word, spans: &[&[(f64, f64)]]) -> Placement {
    place_word_by(w, spans, GATED)
}

/// The insertions of the words in no segment, scored through the same normaliser as the
/// segments' hypotheses (`word_errors_normalized` against an empty reference). Each maximal
/// run of consecutive unsegmented words (in the stored order, with no placed word between) is
/// joined as one text, as a segment's words are, so a phrase the normaliser joins (spoken
/// numbers) or drops (fillers) counts as it would inside a segment.
fn unsegmented_insertions(words: &[Word], placements: &[Placement]) -> usize {
    let mut total = 0;
    let mut run: Vec<Word> = Vec::new();
    let mut flush = |run: &mut Vec<Word>| {
        if !run.is_empty() {
            total += word_errors_normalized("", &refs::hypothesis_text(run)).insertions;
            run.clear();
        }
    };
    for (w, p) in words.iter().zip(placements) {
        if p.chosen.is_none() {
            run.push(w.clone());
        } else {
            flush(&mut run);
        }
    }
    flush(&mut run);
    total
}

/// One placement rule's reading of a meeting.
#[derive(Default)]
struct Once {
    /// Each segment's counts with its sample length, then the outside bucket (when a speaker
    /// has outside words) with length 0.
    items: Vec<(WerCounts, usize)>,
    /// Every segment and outside bucket summed, with no insertions for unsegmented words.
    counts: WerCounts,
    /// The speakers' words outside every segment.
    outside: WerCounts,
    placed: usize,
    unsegmented: usize,
    unsegmented_insertions: usize,
    multi_segment: usize,
    extra_placements: usize,
    tie_decided: usize,
}

impl Once {
    /// Counts with the unsegmented words as (normalised) insertions.
    fn with_unsegmented(&self) -> WerCounts {
        with_insertions(self.counts, self.unsegmented_insertions)
    }
}

/// Scores each word once under `rule`.
fn score_once(speakers: &[&refs::AmiHeadset], words: &[Word], rule: Rule) -> Once {
    let mut out = Once::default();
    let spans: Vec<&[(f64, f64)]> = speakers.iter().map(|h| h.plan.spans.as_slice()).collect();
    let mut hyps: Vec<Vec<Vec<Word>>> = speakers
        .iter()
        .map(|h| vec![Vec::new(); h.plan.spans.len()])
        .collect();
    let placements: Vec<Placement> = words
        .iter()
        .map(|w| place_word_by(w, &spans, rule))
        .collect();
    for (w, p) in words.iter().zip(&placements) {
        match p.chosen {
            None => out.unsegmented += 1,
            Some((i, j)) => {
                out.placed += 1;
                hyps[i][j].push(w.clone());
            }
        }
        if p.containing > 1 {
            out.multi_segment += 1;
            out.extra_placements += p.containing - 1;
        }
        if p.tie_decided {
            out.tie_decided += 1;
        }
    }
    // Each hypothesis word is counted exactly once: in one segment or in no segment.
    assert_eq!(out.placed + out.unsegmented, words.len());
    out.unsegmented_insertions = unsegmented_insertions(words, &placements);
    for (i, h) in speakers.iter().enumerate() {
        let texts: Vec<String> = hyps[i].iter().map(|ws| refs::hypothesis_text(ws)).collect();
        let scored = h.score(&texts).unwrap_or_else(|e| fail(e));
        for (&c, r) in scored.segments.iter().zip(&h.ranges) {
            out.items.push((c, r.len()));
            out.counts += c;
        }
        // Speaker words outside every segment: deletions, in their own bucket (as ami.rs).
        if !h.plan.outside.is_empty() {
            out.items.push((scored.outside, 0));
            out.counts += scored.outside;
            out.outside += scored.outside;
        }
    }
    out
}

/// `text` through the Whisper normaliser, split on white space.
fn normalised_tokens(text: &str) -> Vec<String> {
    normalize_english(text)
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// The hypothesis as tcORC-WER segments (module docs, "Scoring"): the stored words in order,
/// each its own segment with its own span, except runs the Whisper normaliser treats as one
/// (spoken numbers such as "two point five" or "one hundred and five"), which form one segment
/// spanning from their earliest start to their latest end ([`hypothesis_groups`], a fixed
/// point with no window). A word the
/// normaliser removes (a filler) leaves a segment with no tokens, which tcORC-WER drops.
pub fn hypothesis_segments(words: &[Word]) -> Vec<tcorc::Segment> {
    hypothesis_groups(words)
        .iter()
        .map(|g| {
            let start = g
                .iter()
                .map(|w| seconds(w.start))
                .fold(f64::INFINITY, f64::min);
            let end = g.iter().map(|w| seconds(w.end)).fold(start, f64::max);
            tcorc::Segment {
                start,
                end,
                words: normalised_tokens(&group_text(g)),
            }
        })
        .collect()
}

/// The words of each hypothesis segment, grown to a fixed point with no window: the boundary
/// before word `i` is kept only when normalising the current group and the whole rest of the
/// stream apart gives the same tokens as normalising them together,
/// `tokens(group) ++ tokens(words[i..]) == tokens(group ++ words[i..])`. By induction the
/// groups' tokens, concatenated, are then exactly the normaliser's tokens of the whole stream
/// as one text, and no join is split however far it reaches. Cost: one normalisation of each
/// suffix (quadratic in the stream's length; about two thousand words per meeting here).
fn hypothesis_groups(words: &[Word]) -> Vec<Vec<&Word>> {
    normaliser_groups(words, |w| w.text.as_str())
}

/// [`hypothesis_groups`]' rule over any items with a text (`text`): the hypothesis's words,
/// and the reference words of one oracle segment ([`word_timed_reference`]).
fn normaliser_groups<T>(items: &[T], text: impl Fn(&T) -> &str) -> Vec<Vec<&T>> {
    let joined = |g: &[&T]| g.iter().map(|w| text(w)).collect::<Vec<_>>().join(" ");
    let all: Vec<&T> = items.iter().collect();
    let mut groups: Vec<Vec<&T>> = Vec::new();
    let mut start = 0;
    for i in 1..=all.len() {
        if i == all.len() {
            groups.push(all[start..].to_vec());
            break;
        }
        let mut apart = normalised_tokens(&joined(&all[start..i]));
        apart.extend(normalised_tokens(&joined(&all[i..])));
        if apart == normalised_tokens(&joined(&all[start..])) {
            groups.push(all[start..i].to_vec());
            start = i;
        }
    }
    groups
}

/// Hypothesis segments of two or more words whose span crosses a reference segment boundary
/// (a reference segment starts or ends strictly inside it): informational, joins the
/// normaliser made across what the reference splits.
fn joins_across_reference_boundaries(
    hypothesis: &[tcorc::Segment],
    groups: &[Vec<&Word>],
    reference: &[tcorc::Segment],
) -> usize {
    hypothesis
        .iter()
        .zip(groups)
        .filter(|(h, g)| {
            g.len() > 1
                && reference.iter().any(|r| {
                    (r.start > h.start && r.start < h.end) || (r.end > h.start && r.end < h.end)
                })
        })
        .count()
}

fn group_text(g: &[&Word]) -> String {
    g.iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every speaker's oracle segments (in load order, each speaker's in start order) as
/// tcORC-WER segments: the span `refs` clipped to the UEM and the normalised reference words
/// starting in it.
pub fn reference_segments(speakers: &[&refs::AmiHeadset]) -> Vec<tcorc::Segment> {
    speakers
        .iter()
        .flat_map(|h| {
            h.plan
                .spans
                .iter()
                .zip(&h.plan.references)
                .map(|(&(start, end), text)| tcorc::Segment {
                    start,
                    end,
                    words: normalised_tokens(text),
                })
        })
        .collect()
}

/// The collars (seconds) of the word-timed tcORC-WER readings (T10.6e): informational only,
/// never gated (the coordinator under the owner's delegation, 2026-11-29).
pub const WORD_TIMED_COLLARS_S: [f64; 3] = [0.0, 1.0, 5.0];
/// Where the word-timed readings take each reference word's time: its own `starttime` and
/// `endtime` in the AMI manual words file ([`word_timed_reference`]); reported and pinned by
/// `accept m10`.
pub const WORD_TIMED_REFERENCE_TIMES: &str = "ami_words";

/// What [`word_timed_reference`] made of the reference words (counts only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReferenceGroups {
    /// Reference segments given to tcORC-WER (one per word, or per run the normaliser joins).
    pub segments: usize,
    /// Of them, segments of two or more words (runs the normaliser joins, such as numbers).
    pub joined: usize,
    /// Of them, segments holding two or more tokens, whose tokens meeteval's estimator times
    /// inside the segment's span (for example one word the normaliser expands to two).
    pub multi_token: usize,
}

impl std::ops::AddAssign for ReferenceGroups {
    fn add_assign(&mut self, o: Self) {
        self.segments += o.segments;
        self.joined += o.joined;
        self.multi_token += o.multi_token;
    }
}

/// The reference of the word-timed tcORC-WER readings (T10.6e): the same words and segments
/// `refs` reads ([`reference_segments`]: each speaker's words starting in each oracle segment,
/// in start order, checked against `refs`' own reference text), but each word its own segment
/// spanning its `starttime` to `endtime` in the AMI words file, as meeteval takes word-level
/// references. Words the Whisper normaliser joins inside one oracle segment (spoken numbers)
/// form one segment from the earliest start to the latest end, by [`hypothesis_groups`]' rule
/// ([`normaliser_groups`]), so the tokens of each oracle segment are exactly the gated
/// reference's and N is the gated N. A segment holding two or more tokens (a word the
/// normaliser expands) has them timed inside its span by meeteval's estimator.
///
/// # Errors
/// A scored word without an end time or ending before it starts, or words that do not give
/// `refs`' reference text or tokens.
pub fn word_timed_reference(
    speakers: &[&refs::AmiHeadset],
) -> Result<(Vec<tcorc::Segment>, ReferenceGroups), String> {
    let mut out = Vec::new();
    let mut counts = ReferenceGroups::default();
    for h in speakers {
        let what = format!("{} speaker {}", h.meeting, h.speaker);
        for (&(start, end), reference) in h.plan.spans.iter().zip(&h.plan.references) {
            // `segment_references`' membership and order: UEM, `[start, end)`, stable by start.
            let mut words: Vec<&refs::AmiWord> = h
                .words
                .iter()
                .filter(|w| w.start >= h.uem.0 && w.start < h.uem.1)
                .filter(|w| w.start >= start && w.start < end)
                .collect();
            words.sort_by(|a, b| a.start.total_cmp(&b.start));
            let text = words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            if &text != reference {
                return Err(format!(
                    "{what}: the word-timed reference words of a segment differ from refs' \
                     reference"
                ));
            }
            let mut timed = Vec::with_capacity(words.len());
            for w in words {
                match w.end {
                    Some(e) if e >= w.start => timed.push((w.start, e, w.text.as_str())),
                    Some(_) => {
                        return Err(format!(
                            "{what}: a word at {} s ends before it starts",
                            w.start
                        ));
                    }
                    None => return Err(format!("{what}: a word at {} s has no end time", w.start)),
                }
            }
            let mut tokens = Vec::new();
            for g in normaliser_groups(&timed, |w| w.2) {
                let group_start = g.iter().map(|w| w.0).fold(f64::INFINITY, f64::min);
                let group_end = g.iter().map(|w| w.1).fold(group_start, f64::max);
                let words = normalised_tokens(&g.iter().map(|w| w.2).collect::<Vec<_>>().join(" "));
                counts.segments += 1;
                counts.joined += usize::from(g.len() > 1);
                counts.multi_token += usize::from(words.len() > 1);
                tokens.extend(words.iter().cloned());
                out.push(tcorc::Segment {
                    start: group_start,
                    end: group_end,
                    words,
                });
            }
            if tokens != normalised_tokens(reference) {
                return Err(format!(
                    "{what}: the word-timed reference tokens of a segment differ from the gated \
                     reference's"
                ));
            }
        }
    }
    Ok((out, counts))
}

/// The word-timed tcORC-WER readings of one meeting (T10.6e, informational).
#[derive(Debug, Default)]
struct WordTimed {
    /// tcORC-WER at each of [`WORD_TIMED_COLLARS_S`], the speakers' words outside every
    /// segment added as deletions (as the gated reading adds them).
    counts: [WerCounts; 3],
    /// What the reference words became.
    groups: ReferenceGroups,
}

/// tcORC-WER of one meeting (module docs) with `collar` seconds: the reference segments
/// against the hypothesis as one stream, plus the speakers' words outside every segment as
/// deletions (`outside`). The gated reading uses [`tcorc::COLLAR_S`].
fn tcorc_meeting(
    speakers: &[&refs::AmiHeadset],
    hypothesis: &[tcorc::Segment],
    outside: WerCounts,
    collar: f64,
) -> WerCounts {
    let mut c = tcorc::tcorc_counts(&reference_segments(speakers), hypothesis, collar);
    c += outside;
    c
}

/// One meeting scored (module docs, "Scoring").
#[derive(Default)]
struct MeetingScore {
    /// The gated reading: tcORC-WER ([`tcorc_meeting`]) at [`tcorc::COLLAR_S`].
    tcorc: WerCounts,
    /// Not chosen: tcORC-WER at each of [`tcorc::INFORMATIONAL_COLLARS_S`].
    tcorc_other_collars: [WerCounts; 2],
    /// Why the tighter collars read worse ([`tcorc::collar_diagnostic`]).
    collar_diagnostic: tcorc::CollarDiagnostic,
    /// Not chosen: tcORC-WER with each reference word at its own time (T10.6e).
    word_timed: WordTimed,
    /// The hypothesis segments tcORC-WER scored ([`hypothesis_segments`]).
    hypothesis_segments: usize,
    /// Of them, segments of two or more words the normaliser joined.
    joined_segments: usize,
    /// Hypothesis tokens after normalising.
    hypothesis_tokens: usize,
    /// Joined hypothesis segments whose span crosses a reference segment boundary.
    joins_across_reference: usize,
    /// Not chosen: the per-segment reading (each word in the one segment [`place_word_by`]
    /// gives it under [`GATED`], words in no segment as normalised insertions, the speakers'
    /// words outside every segment as deletions), T10.6a's first rule.
    score: Score,
    /// Not chosen: every word in every segment its start lies in, words in no segment
    /// unscored (the T10.6c reading).
    every_placement: WerCounts,
    /// Not chosen: each word once, words in no segment unscored.
    unsegmented_unscored: WerCounts,
    /// Not chosen: the gated rule with ties to the segment that started later.
    ties_to_later_start: WerCounts,
    /// Not chosen: membership by any overlap, words overlapping no segment as insertions.
    any_overlap: WerCounts,
    /// The speakers' words outside every segment (deletions in every reading).
    outside: WerCounts,
    /// Hypothesis words scored in exactly one segment.
    placed: usize,
    /// Hypothesis words starting in no segment.
    unsegmented: usize,
    /// Their insertions, through the normaliser (in the gated reading).
    unsegmented_insertions: usize,
    /// Hypothesis words whose start lies in two or more segments (each scored once).
    multi_segment: usize,
    /// Segments holding a word's start that were not given it, summed over those words.
    extra_placements: usize,
    /// Words the tie-break placed (two or more segments shared the largest overlap).
    tie_decided: usize,
}

/// Scores the meeting's `words` against its `speakers` (one `AmiHeadset` each, sharing one
/// recording).
fn score_meeting(speakers: &[&refs::AmiHeadset], words: &[Word]) -> MeetingScore {
    let gated = score_once(speakers, words, GATED);
    let mut out = MeetingScore {
        unsegmented_unscored: gated.counts,
        outside: gated.outside,
        placed: gated.placed,
        unsegmented: gated.unsegmented,
        unsegmented_insertions: gated.unsegmented_insertions,
        multi_segment: gated.multi_segment,
        extra_placements: gated.extra_placements,
        tie_decided: gated.tie_decided,
        ties_to_later_start: score_once(speakers, words, TIES_TO_LATER_START).with_unsegmented(),
        any_overlap: score_once(speakers, words, ANY_OVERLAP).with_unsegmented(),
        ..MeetingScore::default()
    };
    for &(c, samples) in &gated.items {
        out.score.add(c, samples, Duration::ZERO);
    }
    // Words in no segment of any speaker: insertions in the per-segment reading.
    out.score.counts.insertions += gated.unsegmented_insertions;
    let hyp = hypothesis_segments(words);
    out.hypothesis_segments = hyp.len();
    let groups = hypothesis_groups(words);
    out.joined_segments = groups.iter().filter(|g| g.len() > 1).count();
    out.joins_across_reference =
        joins_across_reference_boundaries(&hyp, &groups, &reference_segments(speakers));
    out.hypothesis_tokens = hyp.iter().map(|s| s.words.len()).sum();
    out.tcorc = tcorc_meeting(speakers, &hyp, gated.outside, tcorc::COLLAR_S);
    out.tcorc_other_collars = tcorc::INFORMATIONAL_COLLARS_S
        .map(|collar| tcorc_meeting(speakers, &hyp, gated.outside, collar));
    out.collar_diagnostic = tcorc::collar_diagnostic(
        &reference_segments(speakers),
        &hyp,
        tcorc::COLLAR_S,
        tcorc::INFORMATIONAL_COLLARS_S,
    );
    let (word_reference, groups) = word_timed_reference(speakers).unwrap_or_else(|e| fail(e));
    out.word_timed = WordTimed {
        counts: WORD_TIMED_COLLARS_S.map(|collar| {
            let mut c = tcorc::tcorc_counts(&word_reference, &hyp, collar);
            c += gated.outside;
            c
        }),
        groups,
    };
    for h in speakers {
        let every: Vec<String> = h
            .plan
            .spans
            .iter()
            .map(|&span| refs::hypothesis_text(&words_in_span(words, span)))
            .collect();
        let every = h.score(&every).unwrap_or_else(|e| fail(e));
        for &c in &every.segments {
            out.every_placement += c;
        }
        if !h.plan.outside.is_empty() {
            out.every_placement += every.outside;
        }
    }
    out
}

/// One stored Final segment: its span and speaker row.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredLine {
    pub start: MeetingTime,
    pub end: MeetingTime,
    pub speaker: Option<EntityId>,
}

/// DER turns of the stored lines: every line with a speaker and a positive span, labelled by
/// its speaker row; also how many lines had no speaker (left out).
pub fn turns_of(lines: &[StoredLine]) -> (Vec<Turn>, usize) {
    let mut without = 0;
    let mut turns = Vec::new();
    for l in lines {
        match l.speaker {
            Some(s) if l.end > l.start => {
                turns.push(Turn::new(seconds(l.start), seconds(l.end), s.to_string()));
            }
            Some(_) => {}
            None => without += 1,
        }
    }
    (turns, without)
}

/// The in-person rule on the fixed readings of the module docs.
pub fn policy(model: &str, backend: BackendKind, cores: usize) -> InPersonChoice {
    let ladder = model_check::candidates(backend, &[]);
    choose_in_person(&InPersonInputs {
        thermal: ThermalState::Unknown,
        power: PowerSupply::Mains,
        backlog: Duration::ZERO,
        backend,
        cores,
        ladder: &ladder,
        chosen: model,
    })
}

fn counts_json(c: WerCounts) -> Value {
    json!({
        "wer_percent": c.wer().map(|w| w * 100.0),
        "substitutions": c.substitutions,
        "deletions": c.deletions,
        "insertions": c.insertions,
        "ref_words": c.ref_words,
    })
}

fn stretch_word(u: &StretchUse) -> &'static str {
    match u {
        StretchUse::Reused { .. } => "reused",
        StretchUse::Transcribed { .. } => "transcribed",
    }
}

fn windows_json(u: &SpeakerWindowUse) -> Value {
    match u {
        SpeakerWindowUse::Reused { windows, stopped } => {
            json!({"use": "reused", "windows": windows, "stopped_early": stopped.is_some()})
        }
        SpeakerWindowUse::Diarised { .. } => json!({"use": "diarised"}),
    }
}

/// What one meeting's pipeline left: the stored Final words and lines, the backends that ran
/// and its report.
struct MeetingRun {
    words: Vec<Word>,
    lines: Vec<StoredLine>,
    backends: Vec<BackendKind>,
    report: Value,
}

fn record_and_finish(
    root: &Path,
    models: &ModelDir,
    model: &str,
    order: &[Accelerator],
    meeting: &str,
    audio: &[f32],
    backend: BackendKind,
) -> MeetingRun {
    let scratch = Scratch::create(&root.join("target").join("m2-prod-in-person"))
        .unwrap_or_else(|e| fail(format!("scratch folder: {e}")));
    let scratch_path = scratch.path().to_path_buf();
    let data = earshot_store::DataDir::new(&scratch_path);
    data.create().unwrap_or_else(|e| fail(e));
    let store = data.open_store().unwrap_or_else(|e| fail(e));
    let clock: earshot_runtime::SharedClock = Arc::new(SystemClock);
    let services = Services::new(store, data, Arc::clone(&clock)).unwrap_or_else(|e| fail(e));
    let factory = host::live_factory(models, model, order, clock, true);
    let source = ReplayBuilder::new(ORIGIN, MonoBuffer::new(PIPELINE_RATE, audio.to_vec()))
        .build()
        .unwrap_or_else(|e| fail(format!("replay: {e:?}")));
    let config = LiveConfig {
        title: format!("m2_prod in-person {meeting}"),
        clock_domain: ClockDomain::Replay,
        ..LiveConfig::default()
    };
    let started = Instant::now();
    let mut session = start_live(
        source,
        services.clone(),
        config,
        Some(factory),
        os_seeded_rng(),
    )
    .unwrap_or_else(|e| fail(format!("{meeting}: session: {e}")));
    let events = session
        .take_events()
        .unwrap_or_else(|| fail("no event stream"));
    let mut live_backends = Vec::new();
    let mut backends = Vec::new();
    let mut live_finals = 0usize;
    // Session events that tell the user something went wrong or changed, by kind.
    let mut runtime_kinds: BTreeMap<String, usize> = BTreeMap::new();
    for event in events.iter() {
        match event {
            RuntimeEvent::LiveBackend {
                track,
                backend: info,
                fallbacks,
            } => {
                if info.kind != backend || !fallbacks.is_empty() {
                    fail(format!(
                        "{meeting}: live transcription on {:?} (refused {fallbacks:?})",
                        info.kind
                    ));
                }
                backends.push(info.kind);
                live_backends.push(json!({"track": format!("{track:?}"), "backend_info": info}));
            }
            RuntimeEvent::Transcript {
                event: TranscriptEvent::Final(_),
                ..
            } => live_finals += 1,
            RuntimeEvent::Warning(w) => {
                *runtime_kinds
                    .entry(format!("Warning.{}", kind_word(&format!("{w:?}"))))
                    .or_insert(0) += 1;
            }
            e @ (RuntimeEvent::LiveSpeakersOff { .. }
            | RuntimeEvent::LivePartials { .. }
            | RuntimeEvent::LiveSummariesOff { .. }
            | RuntimeEvent::Discontinuity { .. }
            | RuntimeEvent::Resynced { .. }) => {
                *runtime_kinds
                    .entry(kind_word(&format!("{e:?}")))
                    .or_insert(0) += 1;
            }
            RuntimeEvent::Ended(_) => break,
            _ => {}
        }
    }
    let outcome = session
        .wait()
        .unwrap_or_else(|e| fail(format!("{meeting}: session: {e}")));
    let record_s = started.elapsed().as_secs_f64();
    let tracks: Vec<TrackId> = outcome.tracks.iter().map(|(k, _)| *k).collect();
    if tracks != [TrackId::Mic] {
        fail(format!(
            "{meeting}: an in-person meeting records the mic only, not {tracks:?}"
        ));
    }
    if !outcome.echo_locks.is_empty() {
        fail(format!(
            "{meeting}: a canceller locked without a reference track"
        ));
    }
    if outcome.reason != EndReason::Finished {
        fail(format!("{meeting}: the replay ended {:?}", outcome.reason));
    }
    let cancel = CancelToken::new();
    let run = AfterMeeting {
        models,
        model,
        order,
        post: true,
        whole_pass: false,
        summary: None,
        no_summary: SkipReason::NotRequested,
        post_cancel: &cancel,
        summary_cancel: &cancel,
        offload: None,
        order_run: None,
    };
    let started = Instant::now();
    let done = host::after_meeting(&services, &outcome, &run, &mut |_| {});
    let post_s = started.elapsed().as_secs_f64();
    let post = match done.post {
        Ok(HostPost::Done(p)) => p,
        Ok(other) => fail(format!("{meeting}: the final pass did not run: {other:?}")),
        Err(e) => fail(format!("{meeting}: final pass: {e}")),
    };
    if post.backend.kind != backend {
        fail(format!(
            "{meeting}: the final pass ran on {:?}",
            post.backend.kind
        ));
    }
    backends.push(post.backend.kind);
    let rows = {
        let store = services.store();
        live_segments(&**store, outcome.meeting, TranscriptPass::Final)
            .unwrap_or_else(|e| fail(format!("{meeting}: reading the final transcript: {e}")))
    };
    let mut words = Vec::new();
    let mut lines = Vec::new();
    for r in rows {
        words.extend(r.segment.words.iter().cloned());
        lines.push(StoredLine {
            start: r.segment.start,
            end: r.segment.end,
            speaker: r.segment.speaker_id,
        });
    }
    words.sort_by_key(|w| w.start);
    drop(services);
    drop(scratch);
    let scratch_removed = !scratch_path.exists();
    if !scratch_removed {
        eprintln!("m2_prod: in-person: {meeting}: the scratch store could not be removed");
    }
    let report = json!({
        "meeting": meeting,
        "audio_s": audio.len() as f64 / f64::from(PIPELINE_RATE.hz()),
        "tracks": tracks.iter().map(|t| format!("{t:?}")).collect::<Vec<_>>(),
        "echo_locks": outcome.echo_locks.len(),
        "live_backends": live_backends,
        "live_finals": live_finals,
        "final_backend": post.backend,
        "runtime_events": runtime_kinds,
        "problems": {"count": outcome.problems.len(), "kinds": kinds_of(&outcome.problems)},
        "stretches": post
            .stretches
            .iter()
            .map(|(t, u)| json!({"track": format!("{t:?}"), "use": stretch_word(u)}))
            .collect::<Vec<_>>(),
        "speaker_windows": post
            .speaker_windows
            .iter()
            .map(|(t, u)| {
                let mut v = windows_json(u);
                v["track"] = json!(format!("{t:?}"));
                v
            })
            .collect::<Vec<_>>(),
        "speakers_found": post.speakers.len(),
        "final_segments": post.final_segments,
        "post_warnings": {"count": post.warnings.len(), "kinds": kinds_of(&post.warnings)},
        "scratch_removed": scratch_removed,
        "record_s": record_s,
        "post_s": post_s,
    });
    MeetingRun {
        words,
        lines,
        backends,
        report,
    }
}

/// The speaker models' placement, loaded as `post_processor` loads them (module docs).
fn speaker_placement(models: &ModelDir) -> Value {
    let (segmenter, embedder) = load_diarisation(models, host::ONNX_ACCELERATOR)
        .unwrap_or_else(|e| fail(format!("speaker models: {e}")));
    let placement = [
        ("segmentation", segmenter.backend().clone()),
        ("embedding", embedder.backend().clone()),
    ];
    let mut out = Vec::new();
    for (name, b) in &placement {
        if b.kind() != Some(BackendKind::Cpu) || !b.fully_on_requested() {
            fail(format!(
                "{name}: ONNX Runtime placed the session as {b}, expected the CPU"
            ));
        }
        out.push(json!({
            "session": name,
            "kind": b.kind(),
            "placement": b.to_string(),
            "fully_on_requested": b.fully_on_requested(),
        }));
    }
    Value::Array(out)
}

/// Runs the in-person harness (module docs) and returns the report: `mode`, `model`,
/// `meetings`, `metrics` (exactly [`WER_ID`]) and `informational` (exactly [`DER_ID`]).
pub fn run(
    root: &Path,
    backend: BackendKind,
    models: &ModelDir,
    fixtures: &Path,
    model: &str,
) -> Value {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let choice = policy(model, backend, cores);
    if choice.model != model {
        fail(format!(
            "the in-person rule moved {model} to {} on fixed readings ({:?})",
            choice.model, choice.reasons
        ));
    }
    let accel =
        Accelerator::of(backend).unwrap_or_else(|| fail(format!("no accelerator for {backend:?}")));
    let order = vec![accel];
    let ort = init_onnx(models, onnx_library(model, &order))
        .unwrap_or_else(|e| fail(format!("ONNX Runtime: {e}")));
    eprintln!(
        "m2_prod: in-person: {model} on {backend:?}; ONNX Runtime {}",
        ort.display()
    );
    let speaker_models = speaker_placement(models);
    let set = refs::load_ami_sdm(fixtures, &refs::AMI_MEETINGS).unwrap_or_else(|e| fail(e));
    let mut score = Score::default();
    let mut tcorc_total = WerCounts::default();
    let mut tcorc_other_collars = [WerCounts::default(); 2];
    let mut diagnostic = tcorc::CollarDiagnostic::default();
    let mut word_timed = WordTimed::default();
    let (mut hyp_segments, mut joined_segments, mut hyp_tokens) = (0usize, 0usize, 0usize);
    let mut joins_across = 0usize;
    let mut every_placement = WerCounts::default();
    let mut unsegmented_unscored = WerCounts::default();
    let mut ties_to_later_start = WerCounts::default();
    let mut any_overlap = WerCounts::default();
    let mut outside = WerCounts::default();
    let (mut placed, mut unsegmented, mut unsegmented_ins) = (0usize, 0usize, 0usize);
    let (mut multi_segment, mut extra_placements, mut tie_decided) = (0usize, 0usize, 0usize);
    let mut der_results = Vec::new();
    let mut meetings = Vec::new();
    let mut without_speaker = 0usize;
    let mut ran_on = Vec::new();
    for meeting in refs::AMI_MEETINGS {
        let speakers: Vec<&refs::AmiHeadset> =
            set.iter().filter(|h| h.meeting == meeting).collect();
        let first = speakers
            .first()
            .unwrap_or_else(|| fail(format!("{meeting}: no speakers loaded")));
        if speakers.iter().any(|h| {
            h.channel != refs::AmiMic::Sdm.channel(h.headset)
                || !Arc::ptr_eq(&h.audio, &first.audio)
        }) {
            fail(format!(
                "{meeting}: the speakers do not share one Array1-01 recording"
            ));
        }
        eprintln!(
            "m2_prod: in-person: {meeting} ({} speakers)",
            speakers.len()
        );
        let ran = record_and_finish(root, models, model, &order, meeting, &first.audio, backend);
        ran_on.extend(ran.backends.iter().copied());
        let s = score_meeting(&speakers, &ran.words);
        score.counts += s.score.counts;
        score.items += s.score.items;
        score.audio_s += s.score.audio_s;
        tcorc_total += s.tcorc;
        for (t, c) in tcorc_other_collars.iter_mut().zip(s.tcorc_other_collars) {
            *t += c;
        }
        diagnostic.correct += s.collar_diagnostic.correct;
        for (t, c) in diagnostic
            .outside
            .iter_mut()
            .zip(s.collar_diagnostic.outside)
        {
            *t += c;
        }
        for (t, c) in word_timed.counts.iter_mut().zip(s.word_timed.counts) {
            *t += c;
        }
        word_timed.groups += s.word_timed.groups;
        hyp_segments += s.hypothesis_segments;
        joined_segments += s.joined_segments;
        hyp_tokens += s.hypothesis_tokens;
        joins_across += s.joins_across_reference;
        every_placement += s.every_placement;
        unsegmented_unscored += s.unsegmented_unscored;
        ties_to_later_start += s.ties_to_later_start;
        any_overlap += s.any_overlap;
        outside += s.outside;
        placed += s.placed;
        unsegmented += s.unsegmented;
        unsegmented_ins += s.unsegmented_insertions;
        multi_segment += s.multi_segment;
        extra_placements += s.extra_placements;
        tie_decided += s.tie_decided;
        let rttm_path = fixtures.join(format!("ami/rttm/{meeting}.rttm"));
        let rttm_text = std::fs::read(&rttm_path)
            .map(|b| refs::latin1(&b))
            .unwrap_or_else(|e| fail(format!("{}: {e}; {}", rttm_path.display(), refs::FETCH_AMI)));
        let reference = rttm::parse_rttm(&rttm_text, meeting).unwrap_or_else(|e| fail(e));
        let (turns, without) = turns_of(&ran.lines);
        without_speaker += without;
        let cfg = DerConfig::nist(AMI_COLLAR_PER_SIDE_S).with_uem(vec![first.uem]);
        let r = der(&reference, &turns, &cfg);
        let mut report = ran.report;
        report["score"] = counts_json(s.tcorc);
        report["per_segment_score"] = counts_json(s.score.counts);
        report["outside_segments"] = counts_json(s.outside);
        report["hypothesis_words"] = json!(ran.words.len());
        report["hypothesis_segments"] = json!(s.hypothesis_segments);
        report["joined_segments"] = json!(s.joined_segments);
        report["hypothesis_tokens"] = json!(s.hypothesis_tokens);
        report["joins_across_reference_boundaries"] = json!(s.joins_across_reference);
        report["tcorc_collar_0"] = counts_json(s.tcorc_other_collars[0]);
        report["tcorc_collar_1"] = counts_json(s.tcorc_other_collars[1]);
        report["collar_diagnostic"] = diagnostic_json(s.collar_diagnostic);
        report["word_timed"] = word_timed_json(&s.word_timed);
        report["placed_words"] = json!(s.placed);
        report["unsegmented_words"] = json!(s.unsegmented);
        report["unsegmented_insertions"] = json!(s.unsegmented_insertions);
        report["multi_segment_words"] = json!(s.multi_segment);
        report["extra_placements"] = json!(s.extra_placements);
        report["tie_decided_words"] = json!(s.tie_decided);
        report["der"] = der_json(&r);
        report["lines_without_speaker"] = json!(without);
        report["uem"] = json!([first.uem.0, first.uem.1]);
        eprintln!(
            "m2_prod: in-person: {meeting} tcORC-WER {:.3}%, DER from lines {:.3}%",
            100.0
                * s.tcorc
                    .wer()
                    .unwrap_or_else(|| fail("no reference words scored")),
            100.0 * r.der()
        );
        meetings.push(report);
        der_results.push(r);
    }
    // The backend every entry reports is what the loaders verified, never the flag.
    let observed = ran_on
        .first()
        .copied()
        .unwrap_or_else(|| fail("no backend evidence"));
    if ran_on.iter().any(|&k| k != observed) {
        fail(format!("the meetings ran on mixed backends: {ran_on:?}"));
    }
    let name = backend_name(observed);
    let (missed, false_alarm, confusion, total) =
        der_results.iter().fold((0.0, 0.0, 0.0, 0.0), |a, r| {
            (
                a.0 + r.missed,
                a.1 + r.false_alarm,
                a.2 + r.confusion,
                a.3 + r.total,
            )
        });
    let der_percent = 100.0 * (missed + false_alarm + confusion) / total;
    let per_segment = score.counts;
    let tcorc_value = 100.0
        * tcorc_total
            .wer()
            .unwrap_or_else(|| fail("no reference words scored"));
    let mut report = json!({
        "mode": "in_person",
        "selected_backend": backend_name(backend),
        "model": {
            "name": model,
            "policy": {
                "model": choice.model,
                "threads": choice.threads.get(),
                "steps_down": choice.steps_down,
                "reasons": format!("{:?}", choice.reasons),
                "readings": "thermal unknown, mains power, no backlog",
                "threads_applied": false,
            },
        },
        "speaker_models": speaker_models,
        "meetings": meetings,
        "metrics": [{
            "id": WER_ID,
            "value": tcorc_value,
            "unit": "%",
            "backend": name,
            "model": model,
            "score": counts_json(tcorc_total),
            "outside_segments": counts_json(outside),
            "hypothesis_words": placed + unsegmented,
            "hypothesis_segments": hyp_segments,
            "joined_segments": joined_segments,
            "hypothesis_tokens": hyp_tokens,
            "placed_words": placed,
            "unsegmented_words": unsegmented,
            "unsegmented_insertions": unsegmented_ins,
            "multi_segment_words": multi_segment,
            "extra_placements": extra_placements,
            "tie_decided_words": tie_decided,
            "alternatives": {
                "note": "informational readings the owner did not choose, never the gated value",
                "tcorc_collar_0": counts_json(tcorc_other_collars[0]),
                "tcorc_collar_1": counts_json(tcorc_other_collars[1]),
                "per_segment_earlier_tie": counts_json(per_segment),
                "every_placement_unsegmented_unscored": counts_json(every_placement),
                "every_placement": counts_json(with_insertions(every_placement, unsegmented_ins)),
                "unsegmented_unscored": counts_json(unsegmented_unscored),
                "ties_to_later_start": counts_json(ties_to_later_start),
                "any_overlap": counts_json(any_overlap),
            },
        }],
        "informational": [{
            "id": DER_ID,
            "value": der_percent,
            "unit": "%",
            "backend": name,
            "model": model,
            "source": "stored transcript lines; not comparable with dia.der_ami_sdm",
            "total_s": total,
            "missed_s": missed,
            "false_alarm_s": false_alarm,
            "confusion_s": confusion,
            "lines_without_speaker": without_speaker,
            "collar_per_side_s": AMI_COLLAR_PER_SIDE_S,
        }],
    });
    // Every fixed scoring parameter, reported for `accept m10` to pin (outside `json!`, whose
    // recursion limit the report above already nears).
    let metric = &mut report["metrics"][0];
    metric["collar_s"] = json!(tcorc::COLLAR_S);
    metric["joins_across_reference_boundaries"] = json!(joins_across);
    metric["collar_diagnostic"] = diagnostic_json(diagnostic);
    metric["word_timed"] = word_timed_json(&word_timed);
    metric["word_timed_collars_s"] = json!(WORD_TIMED_COLLARS_S);
    metric["word_timed_reference_times"] = json!(WORD_TIMED_REFERENCE_TIMES);
    metric["informational_collars_s"] = json!(tcorc::INFORMATIONAL_COLLARS_S);
    metric["meeteval"] = json!(tcorc::MEETEVAL_VERSION);
    metric["reference_word_timing"] = json!(tcorc::REFERENCE_WORD_TIMING);
    metric["hypothesis_word_timing"] = json!(tcorc::HYPOTHESIS_WORD_TIMING);
    metric["reference_sort"] = json!(tcorc::SORT);
    metric["hypothesis_sort"] = json!(tcorc::SORT);
    report
}

/// The keys of the word-timed readings in the report, one per [`WORD_TIMED_COLLARS_S`].
pub const WORD_TIMED_KEYS: [&str; 3] = ["tcorc_collar_0", "tcorc_collar_1", "tcorc_collar_5"];

/// The word-timed readings (T10.6e) as the report holds them: counts at each collar and what
/// the reference words became.
fn word_timed_json(w: &WordTimed) -> Value {
    let mut out = json!({
        "note": "informational: tcORC-WER with each reference word at its own AMI time, never \
                 the gated value",
        "reference_segments": w.groups.segments,
        "joined_reference_segments": w.groups.joined,
        "multi_token_reference_segments": w.groups.multi_token,
    });
    for (key, &c) in WORD_TIMED_KEYS.iter().zip(&w.counts) {
        out[*key] = counts_json(c);
    }
    out
}

/// A [`tcorc::CollarDiagnostic`] as the report holds it: the words matched as correct at the
/// gated collar and how many of them each informational collar would lose.
fn diagnostic_json(d: tcorc::CollarDiagnostic) -> Value {
    json!({
        "correct_at_gated": d.correct,
        "outside_at_0": d.outside[0],
        "outside_at_1": d.outside[1],
    })
}

fn der_json(r: &DerResult) -> Value {
    json!({
        "total_s": r.total,
        "missed_s": r.missed,
        "false_alarm_s": r.false_alarm,
        "confusion_s": r.confusion,
        "der_percent": 100.0 * (r.missed + r.false_alarm + r.confusion) / r.total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(start_ms: u64) -> Word {
        named(&format!("w{start_ms}"), start_ms)
    }

    fn named(text: &str, start_ms: u64) -> Word {
        Word {
            text: text.into(),
            start: MeetingTime::from_millis(start_ms),
            end: MeetingTime::from_millis(start_ms + 100),
            probability: 1.0,
        }
    }

    #[test]
    fn m2_prod_in_person_a_word_belongs_to_the_span_its_start_lies_in() {
        let words = [
            word(999),
            word(1_000),
            word(1_999),
            word(2_000),
            word(5_000),
        ];
        let texts = |span| {
            words_in_span(&words, span)
                .into_iter()
                .map(|w| w.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(texts((1.0, 2.0)), ["w1000", "w1999"]);
        // Overlapping spans of two speakers both hold the word.
        assert_eq!(texts((1.5, 2.5)), ["w1999", "w2000"]);
        assert!(texts((3.0, 4.0)).is_empty());
    }

    #[test]
    fn m2_prod_in_person_turns_are_the_lines_with_a_speaker() {
        let a = EntityId::from_bytes([1; 16]);
        let b = EntityId::from_bytes([2; 16]);
        let line = |s: u64, e: u64, speaker| StoredLine {
            start: MeetingTime::from_millis(s),
            end: MeetingTime::from_millis(e),
            speaker,
        };
        let (turns, without) = turns_of(&[
            line(0, 1_500, Some(a)),
            line(1_500, 1_500, Some(a)),
            line(2_000, 3_000, None),
            line(3_000, 4_250, Some(b)),
        ]);
        assert_eq!(without, 1);
        assert_eq!(
            turns,
            [
                Turn::new(0.0, 1.5, a.to_string()),
                Turn::new(3.0, 4.25, b.to_string()),
            ]
        );
    }

    #[test]
    fn m2_prod_in_person_rule_keeps_the_named_model_on_fixed_readings() {
        for backend in [BackendKind::Cpu, BackendKind::Cuda] {
            for model in model_check::candidates(backend, &[]) {
                let choice = policy(model, backend, 8);
                assert_eq!(choice.model, model);
                assert_eq!(choice.steps_down, 0);
                assert!(choice.reasons.is_empty(), "{:?}", choice.reasons);
            }
        }
        // A model off the ladder is kept as named (the rule never moves it).
        assert_eq!(
            policy("an-unlisted-model", BackendKind::Cpu, 8).model,
            "an-unlisted-model"
        );
    }

    #[test]
    fn m2_prod_in_person_kind_words_never_carry_the_text_inside() {
        #[derive(Debug)]
        #[allow(dead_code)] // read through Debug only
        enum Sample {
            Plain,
            WithText(String),
            WithFields { why: String },
        }
        assert_eq!(kind_word(&format!("{:?}", Sample::Plain)), "Plain");
        assert_eq!(
            kind_word(&format!("{:?}", Sample::WithText("secret words".into()))),
            "WithText"
        );
        assert_eq!(
            kind_word(&format!("{:?}", Sample::WithFields { why: "x y".into() })),
            "WithFields"
        );
        let kinds = kinds_of(&[Sample::Plain, Sample::WithText("a".into()), Sample::Plain]);
        assert_eq!(
            kinds.into_iter().collect::<Vec<_>>(),
            [("Plain".to_owned(), 2), ("WithText".to_owned(), 1)]
        );
    }

    // Two invented speakers sharing one 6 s recording: A's segments 1.0-2.0 and 3.0-3.5 (a word
    // of A at 2.5 lies outside them), B's segment 1.5-2.5 overlaps A's first.
    const A_WORDS: &str = r#"<nite:root>
   <w nite:id="a1" starttime="1.1" endtime="1.3">alpha</w>
   <w nite:id="a2" starttime="1.6" endtime="1.8">beta</w>
   <w nite:id="a3" starttime="2.5" endtime="2.7">gap</w>
   <w nite:id="a4" starttime="3.1" endtime="3.3">gamma</w>
</nite:root>"#;
    const A_SEGMENTS: &str = r#"<nite:root>
   <segment nite:id="s1" channel="1" transcriber_start="1.0" transcriber_end="2.0"></segment>
   <segment nite:id="s2" channel="1" transcriber_start="3.0" transcriber_end="3.5"></segment>
</nite:root>"#;
    const B_WORDS: &str = r#"<nite:root>
   <w nite:id="b1" starttime="2.1" endtime="2.3">delta</w>
</nite:root>"#;
    const B_SEGMENTS: &str = r#"<nite:root>
   <segment nite:id="t1" channel="2" transcriber_start="1.5" transcriber_end="2.5"></segment>
</nite:root>"#;

    fn speakers() -> Vec<refs::AmiHeadset> {
        let audio: Arc<[f32]> = vec![0.0; 16_000 * 6].into();
        [(1, "A", A_WORDS, A_SEGMENTS), (2, "B", B_WORDS, B_SEGMENTS)]
            .into_iter()
            .map(|(headset, speaker, words, segments)| {
                refs::AmiHeadset::new(
                    "IS1009a",
                    (headset, speaker),
                    (0.0, 6.0),
                    words,
                    segments,
                    (refs::AmiMic::Sdm, Arc::clone(&audio)),
                )
                .unwrap()
            })
            .collect()
    }

    fn timed(text: &str, start_ms: u64, end_ms: u64) -> Word {
        Word {
            end: MeetingTime::from_millis(end_ms),
            ..named(text, start_ms)
        }
    }

    fn sdin(c: WerCounts) -> (usize, usize, usize, usize) {
        (c.ref_words, c.substitutions, c.deletions, c.insertions)
    }

    fn per_segment(s: &MeetingScore) -> (usize, usize, usize, usize) {
        sdin(s.score.counts)
    }

    #[test]
    fn m2_prod_in_person_scoring_counts_unsegmented_words_as_insertions_and_each_word_once() {
        let set = speakers();
        let refs: Vec<&refs::AmiHeadset> = set.iter().collect();
        // Every reference word recognised; "beta" (1.6-1.7 s) starts in A's and B's segments
        // and overlaps both by 0.1 s, so it goes to A's (started earlier), where it is A's
        // reference; one word starts in no segment (5.0 s).
        let words = [
            named("alpha", 1_100),
            named("beta", 1_600),
            named("delta", 2_100),
            named("gamma", 3_100),
            named("stray", 5_000),
        ];
        let s = score_meeting(&refs, &words);
        assert_eq!((s.placed, s.unsegmented), (4, 1));
        assert_eq!(s.placed + s.unsegmented, words.len());
        assert_eq!((s.multi_segment, s.extra_placements), (1, 1));
        // A's word outside its segments is a deletion in its own bucket.
        assert_eq!(sdin(s.outside), (1, 0, 1, 0));
        // Gated: 5 reference words (4 in segments + 1 outside); errors: the outside deletion
        // and the word in no segment as an insertion.
        assert_eq!(per_segment(&s), (5, 0, 1, 1));
        // Not chosen: each word once with the word in no segment unscored.
        assert_eq!(sdin(s.unsegmented_unscored), (5, 0, 1, 0));
        // Not chosen (T10.6c): "beta" is also an insertion in B's segment, "stray" unscored.
        assert_eq!(sdin(s.every_placement), (5, 0, 1, 1));
        // Negative control: the old double count, with the word in no segment as an insertion
        // as the owner chose, differs from the gated reading by the second placement of "beta".
        assert_eq!(
            sdin(with_insertions(s.every_placement, s.unsegmented)),
            (5, 0, 1, 2)
        );
    }

    // Two invented speakers whose segments overlap from 2.0 to 2.6 s: P's 1.0-2.6, Q's 2.0-3.5.
    const P_WORDS: &str = r#"<nite:root>
   <w nite:id="p1" starttime="1.2" endtime="1.4">orange</w>
</nite:root>"#;
    const P_SEGMENTS: &str = r#"<nite:root>
   <segment nite:id="ps1" channel="1" transcriber_start="1.0" transcriber_end="2.6"></segment>
</nite:root>"#;
    const Q_WORDS: &str = r#"<nite:root>
   <w nite:id="q1" starttime="2.3" endtime="2.9">violet</w>
</nite:root>"#;
    const Q_SEGMENTS: &str = r#"<nite:root>
   <segment nite:id="qs1" channel="2" transcriber_start="2.0" transcriber_end="3.5"></segment>
</nite:root>"#;

    fn headset(n: u8, name: &str, words: &str, segments: &str) -> refs::AmiHeadset {
        let audio: Arc<[f32]> = vec![0.0; 16_000 * 6].into();
        refs::AmiHeadset::new(
            "IS1009a",
            (n, name),
            (0.0, 6.0),
            words,
            segments,
            (refs::AmiMic::Sdm, audio),
        )
        .unwrap()
    }

    #[test]
    fn m2_prod_in_person_a_word_in_two_segments_is_scored_once_in_the_larger_overlap() {
        let p = headset(1, "P", P_WORDS, P_SEGMENTS);
        let q = headset(2, "Q", Q_WORDS, Q_SEGMENTS);
        // "violet" (2.3-2.9 s) starts in both segments; it overlaps P's by 0.3 s and Q's by
        // 0.6 s, so it is scored in Q's only.
        let words = [timed("orange", 1_200, 1_400), timed("violet", 2_300, 2_900)];
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!((s.placed, s.unsegmented), (2, 0));
        assert_eq!((s.multi_segment, s.extra_placements), (1, 1));
        assert_eq!(per_segment(&s), (2, 0, 0, 0));
        // Negative control: the old double count gives P's segment an insertion as well.
        assert_eq!(sdin(s.every_placement), (2, 0, 0, 1));
        assert_ne!(per_segment(&s), sdin(s.every_placement));
        // The same word, shorter (2.3-2.5 s), overlaps both by 0.2 s: the tie goes to P's
        // segment (started earlier), so P has an insertion and Q's reference word is a
        // deletion, as normal; it is still scored once.
        let words = [timed("orange", 1_200, 1_400), timed("violet", 2_300, 2_500)];
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!(per_segment(&s), (2, 0, 1, 1));
        assert_eq!(sdin(s.every_placement), (2, 0, 0, 1));
    }

    #[test]
    fn m2_prod_in_person_placement_rule_and_tie_break() {
        let a: &[(f64, f64)] = &[(1.0, 2.0), (3.0, 3.5)];
        let b: &[(f64, f64)] = &[(1.5, 2.6)];
        let c: &[(f64, f64)] = &[(1.0, 2.0)];
        // In no segment: no placement.
        let none = place_word(&timed("x", 2_700, 2_800), &[a, b]);
        assert_eq!((none.chosen, none.containing), (None, 0));
        // The start decides membership: a word starting just before a segment is not in it.
        let before = place_word(&timed("x", 2_950, 3_200), &[a, b]);
        assert_eq!((before.chosen, before.containing), (None, 0));
        // One segment.
        let one = place_word(&timed("x", 3_100, 3_200), &[a, b]);
        assert_eq!((one.chosen, one.containing), (Some((0, 1)), 1));
        // Two segments, larger overlap wins: 1.8-2.4 overlaps A's by 0.2 s and B's by 0.6 s.
        let larger = place_word(&timed("x", 1_800, 2_400), &[a, b]);
        assert_eq!((larger.chosen, larger.containing), (Some((1, 0)), 2));
        // Equal overlaps: the segment that started earlier, whatever the load order.
        let tie = timed("x", 1_600, 1_700);
        assert_eq!(place_word(&tie, &[a, b]).chosen, Some((0, 0)));
        assert_eq!(place_word(&tie, &[b, a]).chosen, Some((1, 0)));
        // A word with no duration overlaps every segment by 0: the same tie-break.
        assert_eq!(
            place_word(&timed("x", 1_600, 1_600), &[b, a]).chosen,
            Some((1, 0))
        );
        // Equal overlaps and equal starts: the earlier speaker in load order.
        assert_eq!(place_word(&tie, &[a, c]).chosen, Some((0, 0)));
        assert_eq!(place_word(&tie, &[c, a]).chosen, Some((0, 0)));
        assert_eq!(place_word(&tie, &[c, a]).containing, 2);
    }

    #[test]
    fn m2_prod_in_person_outside_bucket_is_added_only_when_a_speaker_has_outside_words() {
        let set = speakers();
        let only_b: Vec<&refs::AmiHeadset> = set.iter().filter(|h| h.speaker == "B").collect();
        assert!(only_b[0].plan.outside.is_empty());
        let s = score_meeting(&only_b, &[named("delta", 2_100)]);
        assert_eq!(s.outside, WerCounts::default());
        // One segment scored, no zero-length outside item added.
        assert_eq!(s.score.items, 1);
        assert_eq!(s.score.counts.ref_words, 1);
        assert_eq!(s.score.counts.errors(), 0);
    }

    // A third invented speaker whose one segment starts and ends exactly when A's first does.
    const C_WORDS: &str = r#"<nite:root>
   <w nite:id="c1" starttime="4.0" endtime="4.2">epsilon</w>
</nite:root>"#;
    const C_SEGMENTS: &str = r#"<nite:root>
   <segment nite:id="u1" channel="3" transcriber_start="1.0" transcriber_end="2.0"></segment>
</nite:root>"#;

    #[test]
    fn m2_prod_in_person_equal_segments_go_to_the_earlier_speaker_in_load_order() {
        let a = speakers().remove(0);
        let c = headset(3, "C", C_WORDS, C_SEGMENTS);
        assert_eq!(a.plan.spans[0], c.plan.spans[0], "equal segments");
        let words = [named("alpha", 1_100), named("beta", 1_600)];
        // A loaded first: both words go to A's segment, where they are its reference.
        let first = score_meeting(&[&a, &c], &words);
        assert_eq!(first.score.counts.insertions, 0);
        assert_eq!(first.multi_segment, 2);
        // C loaded first: both go to C's empty segment (insertions) and A loses them.
        let second = score_meeting(&[&c, &a], &words);
        assert_eq!(second.score.counts.insertions, 2);
        assert_eq!(
            second.score.counts.deletions,
            first.score.counts.deletions + 2
        );
        // The every-placement reading does not depend on the order.
        assert_eq!(first.every_placement, second.every_placement);
    }

    #[test]
    fn m2_prod_in_person_unsegmented_words_go_through_the_normaliser_in_runs() {
        let p = headset(1, "P", P_WORDS, P_SEGMENTS);
        let q = headset(2, "Q", Q_WORDS, Q_SEGMENTS);
        let scored = [timed("orange", 1_200, 1_400), timed("violet", 2_300, 2_900)];
        // A filler the normaliser removes, in no segment: a word counted, no insertion.
        let mut words = scored.to_vec();
        words.push(timed("um", 4_000, 4_200));
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!((s.unsegmented, s.unsegmented_insertions), (1, 0));
        assert_eq!(per_segment(&s), (2, 0, 0, 0));
        // A real word in no segment is one insertion.
        let mut words = scored.to_vec();
        words.push(timed("stray", 4_000, 4_200));
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!((s.unsegmented, s.unsegmented_insertions), (1, 1));
        assert_eq!(per_segment(&s), (2, 0, 0, 1));
        // A consecutive run is joined as a segment's words are: a spoken number the
        // normaliser joins is one insertion, as it would be inside a segment.
        let mut words = scored.to_vec();
        words.push(timed("twenty", 4_000, 4_200));
        words.push(timed("five", 4_200, 4_400));
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!((s.unsegmented, s.unsegmented_insertions), (2, 1));
        // Split by a placed word, the two are separate runs.
        let words = [
            timed("twenty", 1_000 - 300, 1_000 - 200),
            timed("orange", 1_200, 1_400),
            timed("five", 4_000, 4_200),
            timed("violet", 2_300, 2_900),
        ];
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!((s.unsegmented, s.unsegmented_insertions), (2, 2));
    }

    #[test]
    fn m2_prod_in_person_counts_tie_decided_words_and_the_readings_not_chosen() {
        let p = headset(1, "P", P_WORDS, P_SEGMENTS);
        let q = headset(2, "Q", Q_WORDS, Q_SEGMENTS);
        // "violet" overlaps P's and Q's segments by 0.2 s: the tie-break places it.
        let words = [timed("orange", 1_200, 1_400), timed("violet", 2_300, 2_500)];
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!(s.tie_decided, 1);
        assert_eq!(per_segment(&s), (2, 0, 1, 1));
        // (a) Ties to the segment that started later: Q's, where it is the reference.
        assert_eq!(sdin(s.ties_to_later_start), (2, 0, 0, 0));
        // A larger overlap is not a tie.
        let words = [timed("orange", 1_200, 1_400), timed("violet", 2_300, 2_900)];
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!(s.tie_decided, 0);
        assert_eq!(sdin(s.ties_to_later_start), per_segment(&s));
        // (b) Membership by any overlap: "orange" (0.9-1.4 s) starts before P's segment, so
        // the gated rule counts it as an insertion and P's reference as a deletion; any
        // overlap gives it to P's segment.
        let words = [timed("orange", 900, 1_400), timed("violet", 2_300, 2_900)];
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!((s.unsegmented, s.unsegmented_insertions), (1, 1));
        assert_eq!(per_segment(&s), (2, 0, 1, 1));
        assert_eq!(sdin(s.any_overlap), (2, 0, 0, 0));
        // Every reading scores the same reference words.
        assert_eq!(s.any_overlap.ref_words, s.score.counts.ref_words);
        assert_eq!(s.ties_to_later_start.ref_words, s.score.counts.ref_words);
    }

    #[test]
    fn m2_prod_in_person_any_overlap_and_later_start_placements() {
        let a: &[(f64, f64)] = &[(1.0, 2.0)];
        let b: &[(f64, f64)] = &[(1.5, 2.6)];
        // Starts before every segment but overlaps A's: a candidate only by any overlap.
        let w = timed("x", 900, 1_300);
        assert_eq!(place_word_by(&w, &[a, b], GATED).chosen, None);
        let p = place_word_by(&w, &[a, b], ANY_OVERLAP);
        assert_eq!(
            (p.chosen, p.containing, p.tie_decided),
            (Some((0, 0)), 1, false)
        );
        // A word touching a segment only at its end does not overlap it.
        let w = timed("x", 600, 1_000);
        assert_eq!(place_word_by(&w, &[a, b], ANY_OVERLAP).chosen, None);
        // A word with no duration falls back to the segments holding its start.
        let w = timed("x", 1_600, 1_600);
        let p = place_word_by(&w, &[a, b], ANY_OVERLAP);
        assert_eq!(
            (p.chosen, p.containing, p.tie_decided),
            (Some((0, 0)), 2, true)
        );
        // Ties to the later start.
        let tie = timed("x", 1_600, 1_700);
        assert!(place_word(&tie, &[a, b]).tie_decided);
        assert_eq!(
            place_word_by(&tie, &[a, b], TIES_TO_LATER_START).chosen,
            Some((1, 0))
        );
        assert_eq!(
            place_word_by(&tie, &[b, a], TIES_TO_LATER_START).chosen,
            Some((0, 0))
        );
    }

    #[test]
    fn m2_prod_in_person_hypothesis_segments_join_only_what_the_normaliser_joins() {
        let words = [
            timed("red", 1_000, 1_200),
            timed("twenty", 2_000, 2_200),
            timed("five", 2_300, 2_500),
            timed("um", 3_000, 3_100),
            timed("green", 4_000, 4_200),
        ];
        let segs = hypothesis_segments(&words);
        let shown: Vec<(f64, f64, Vec<&str>)> = segs
            .iter()
            .map(|s| (s.start, s.end, s.words.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(
            shown,
            [
                (1.0, 1.2, vec!["red"]),
                // Joined by the normaliser: one segment spanning both words.
                (2.0, 2.5, vec!["25"]),
                // A filler: a segment with no tokens, which tcORC-WER drops.
                (3.0, 3.1, vec![]),
                (4.0, 4.2, vec!["green"]),
            ]
        );
        assert_eq!(
            hypothesis_groups(&words)
                .iter()
                .filter(|g| g.len() > 1)
                .count(),
            1
        );
    }

    #[test]
    fn m2_prod_in_person_hypothesis_segments_keep_joins_the_next_word_alone_misses() {
        let tokens = |texts: &[&str]| {
            let words: Vec<Word> = texts
                .iter()
                .enumerate()
                .map(|(i, t)| timed(t, 1_000 + 300 * i as u64, 1_200 + 300 * i as u64))
                .collect();
            hypothesis_segments(&words)
                .into_iter()
                .map(|s| (s.start, s.end, s.words))
                .collect::<Vec<_>>()
        };
        // As the reference side normalises them within one segment.
        assert_eq!(normalised_tokens("two point five"), ["2.5"]);
        assert_eq!(normalised_tokens("one hundred and five"), ["105"]);
        // "point" alone does not join "two", but "point five" does.
        assert_eq!(
            tokens(&["red", "two", "point", "five", "green"]),
            [
                (1.0, 1.2, vec!["red".to_owned()]),
                (1.3, 2.1, vec!["2.5".to_owned()]),
                (2.2, 2.4, vec!["green".to_owned()]),
            ]
        );
        // "and" alone does not join "one hundred", but "and five" does.
        assert_eq!(
            tokens(&["one", "hundred", "and", "five", "red"]),
            [
                (1.0, 2.1, vec!["105".to_owned()]),
                (2.2, 2.4, vec!["red".to_owned()]),
            ]
        );
        // Words the normaliser keeps apart stay apart.
        assert_eq!(tokens(&["red", "and", "green"]).len(), 3);
    }

    #[test]
    fn m2_prod_in_person_hypothesis_tokens_are_the_whole_stream_normalised() {
        // The fixed point: the segments' tokens, concatenated, are the normaliser's tokens of
        // the whole stream as one text, joins of any length included.
        let texts = [
            "red", "um", "one", "hundred", "and", "twenty", "three", "point", "five", "green",
            "uh", "twenty", "five", "percent", "blue", "two", "point", "five", "amber",
        ];
        let words: Vec<Word> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| timed(t, 1_000 + 300 * i as u64, 1_200 + 300 * i as u64))
            .collect();
        let segs = hypothesis_segments(&words);
        let joined: Vec<String> = segs.iter().flat_map(|s| s.words.clone()).collect();
        assert_eq!(joined, normalised_tokens(&texts.join(" ")));
        // Fillers leave empty segments; joins happened.
        assert!(segs.iter().any(|s| s.words.is_empty()));
        assert!(
            hypothesis_groups(&words).iter().any(|g| g.len() >= 4),
            "{segs:?}"
        );
    }

    #[test]
    fn m2_prod_in_person_hypothesis_grouping_sees_joins_beyond_four_words() {
        // The normaliser drops fillers before it joins numbers, so "two point" and "five"
        // join across four fillers: five words of look-ahead from "two" (a window of four
        // would split it). The fixed point keeps it one segment.
        let texts = [
            "red", "two", "point", "um", "um", "um", "um", "five", "green",
        ];
        assert_eq!(normalised_tokens(&texts[1..8].join(" ")), ["2.5"]);
        let words: Vec<Word> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| timed(t, 1_000 + 300 * i as u64, 1_200 + 300 * i as u64))
            .collect();
        let segs: Vec<Vec<String>> = hypothesis_segments(&words)
            .into_iter()
            .map(|s| s.words)
            .collect();
        assert_eq!(segs, [vec!["red"], vec!["2.5"], vec!["green"]]);
    }

    #[test]
    fn m2_prod_in_person_counts_joins_that_cross_a_reference_boundary() {
        let seg = |start: f64, end: f64| tcorc::Segment {
            start,
            end,
            words: Vec::new(),
        };
        let words = [
            timed("twenty", 1_000, 1_400),
            timed("five", 1_500, 2_000),
            timed("red", 3_000, 3_200),
        ];
        let groups = hypothesis_groups(&words);
        let hyp = hypothesis_segments(&words);
        assert_eq!(groups.len(), 2);
        // A reference segment ends at 1.45 s, inside the joined "twenty five" (1.0-2.0 s).
        assert_eq!(
            joins_across_reference_boundaries(&hyp, &groups, &[seg(0.0, 1.45), seg(1.45, 4.0)]),
            1
        );
        // Boundaries at the join's edges or elsewhere do not count; single words never do.
        assert_eq!(
            joins_across_reference_boundaries(&hyp, &groups, &[seg(0.0, 1.0), seg(2.0, 3.1)]),
            0
        );
    }

    #[test]
    fn m2_prod_in_person_tcorc_scores_the_meeting_and_adds_outside_words() {
        let set = speakers();
        let refs: Vec<&refs::AmiHeadset> = set.iter().collect();
        // A's segments 1.0-2.0 and 3.0-3.5 (and "gap" outside them), B's 1.5-2.5, in load
        // order; tcORC-WER sorts them by start (A's first, B's, A's second).
        let segs = reference_segments(&refs);
        let words: Vec<Vec<&str>> = segs
            .iter()
            .map(|s| s.words.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(words, [vec!["alpha", "beta"], vec!["gamma"], vec!["delta"]]);
        let hyp = [
            named("alpha", 1_100),
            named("beta", 1_600),
            named("delta", 2_100),
            named("gamma", 3_100),
            named("stray", 5_000),
        ];
        let s = score_meeting(&refs, &hyp);
        // Every word matched within the collar, "stray" an insertion, "gap" a deletion.
        assert_eq!(sdin(s.tcorc), (5, 0, 1, 1));
        assert_eq!(
            (
                s.hypothesis_segments,
                s.joined_segments,
                s.hypothesis_tokens
            ),
            (5, 0, 5)
        );
        // The same reference words as every per-segment reading.
        assert_eq!(s.tcorc.ref_words, s.score.counts.ref_words);
        assert_eq!(s.tcorc.ref_words, s.any_overlap.ref_words);
        // With no hypothesis, every reference word is a deletion.
        let none = score_meeting(&refs, &[]);
        assert_eq!(sdin(none.tcorc), (5, 0, 5, 0));
    }

    fn sdin_at(s: &MeetingScore) -> [(usize, usize, usize, usize); 3] {
        s.word_timed.counts.map(sdin)
    }

    #[test]
    fn m2_prod_in_person_word_timed_reference_gives_each_word_its_own_time() {
        let set = speakers();
        let refs: Vec<&refs::AmiHeadset> = set.iter().collect();
        let (segs, groups) = word_timed_reference(&refs).unwrap();
        let got: Vec<(f64, f64, Vec<&str>)> = segs
            .iter()
            .map(|s| (s.start, s.end, s.words.iter().map(String::as_str).collect()))
            .collect();
        // Each word at its own start and end from the words file, in load order; "gap" lies
        // outside every segment and stays a deletion of the meeting, not a segment.
        assert_eq!(
            got,
            [
                (1.1, 1.3, vec!["alpha"]),
                (1.6, 1.8, vec!["beta"]),
                (3.1, 3.3, vec!["gamma"]),
                (2.1, 2.3, vec!["delta"]),
            ]
        );
        assert_eq!(
            groups,
            ReferenceGroups {
                segments: 4,
                joined: 0,
                multi_token: 0
            }
        );
        // The same tokens as the gated reference, segment by segment concatenated.
        let tokens = |v: &[tcorc::Segment]| -> Vec<String> {
            v.iter().flat_map(|s| s.words.clone()).collect()
        };
        assert_eq!(tokens(&segs), tokens(&reference_segments(&refs)));
    }

    #[test]
    fn m2_prod_in_person_word_timed_reference_joins_only_what_the_normaliser_joins() {
        // A spoken number over three words becomes one segment spanning them; a contraction
        // the normaliser expands stays one segment of one word holding two tokens.
        let words = r#"<nite:root>
   <w nite:id="a1" starttime="1.0" endtime="1.2">two</w>
   <w nite:id="a2" starttime="1.3" endtime="1.5">point</w>
   <w nite:id="a3" starttime="1.6" endtime="1.9">five</w>
   <w nite:id="a4" starttime="2.0" endtime="2.4">I&#39;m</w>
   <w nite:id="a5" starttime="2.5" endtime="2.9">done</w>
</nite:root>"#;
        let segments = r#"<nite:root>
   <segment nite:id="s1" channel="1" transcriber_start="0.5" transcriber_end="3.0"></segment>
</nite:root>"#;
        let audio: Arc<[f32]> = vec![0.0; 16_000 * 6].into();
        let h = refs::AmiHeadset::new(
            "IS1009a",
            (1, "A"),
            (0.0, 6.0),
            words,
            segments,
            (refs::AmiMic::Sdm, audio),
        )
        .unwrap();
        let (segs, groups) = word_timed_reference(&[&h]).unwrap();
        let got: Vec<(f64, f64, usize)> = segs
            .iter()
            .map(|s| (s.start, s.end, s.words.len()))
            .collect();
        assert_eq!(got, [(1.0, 1.9, 1), (2.0, 2.4, 2), (2.5, 2.9, 1)]);
        assert_eq!(
            groups,
            ReferenceGroups {
                segments: 3,
                joined: 1,
                multi_token: 1
            }
        );
        let tokens: Vec<String> = segs.iter().flat_map(|s| s.words.clone()).collect();
        assert_eq!(tokens, normalised_tokens(&h.plan.references[0]));
    }

    #[test]
    fn m2_prod_in_person_word_timed_reference_refuses_a_word_without_an_end_time() {
        let words = r#"<nite:root>
   <w nite:id="a1" starttime="1.1">alpha</w>
</nite:root>"#;
        let segments = r#"<nite:root>
   <segment nite:id="s1" channel="1" transcriber_start="1.0" transcriber_end="2.0"></segment>
</nite:root>"#;
        let audio: Arc<[f32]> = vec![0.0; 16_000 * 6].into();
        let h = refs::AmiHeadset::new(
            "IS1009a",
            (1, "A"),
            (0.0, 6.0),
            words,
            segments,
            (refs::AmiMic::Sdm, Arc::clone(&audio)),
        )
        .unwrap();
        assert!(word_timed_reference(&[&h]).is_err());
        // An end before the start is refused too.
        let backwards = words.replace(r#"starttime="1.1""#, r#"starttime="1.1" endtime="1.0""#);
        let h = refs::AmiHeadset::new(
            "IS1009a",
            (1, "A"),
            (0.0, 6.0),
            &backwards,
            segments,
            (refs::AmiMic::Sdm, audio),
        )
        .unwrap();
        assert!(word_timed_reference(&[&h]).is_err());
    }

    #[test]
    fn m2_prod_in_person_word_timed_readings_score_the_gated_words_at_each_collar() {
        let set = speakers();
        let refs: Vec<&refs::AmiHeadset> = set.iter().collect();
        // alpha 0.6 s before its word starts (1.1-1.3); beta and delta inside theirs
        // (1.6-1.8, 2.1-2.3); gamma 1.7 s after its word ends (3.1-3.3); "stray" in no word.
        let hyp = [
            named("alpha", 500),
            named("beta", 1_700),
            named("delta", 2_200),
            named("gamma", 5_000),
            named("stray", 5_800),
        ];
        let s = score_meeting(&refs, &hyp);
        assert_eq!(WORD_TIMED_COLLARS_S, [0.0, 1.0, 5.0]);
        // N is the gated N (with "gap", outside every segment, a deletion in each).
        // 0 s: alpha and gamma cannot match (each a deletion and an insertion); 1 s: alpha
        // matches; 5 s: every word matches. "stray" is an insertion and "gap" a deletion in
        // every reading.
        assert_eq!(sdin_at(&s), [(5, 0, 3, 3), (5, 0, 2, 2), (5, 0, 1, 1)]);
        for c in s.word_timed.counts {
            assert_eq!(c.ref_words, s.tcorc.ref_words);
        }
        // The character-estimated reading at 5 s (gated) agrees here.
        assert_eq!(sdin(s.tcorc), (5, 0, 1, 1));
        assert_eq!(s.word_timed.groups.segments, 4);
    }
}
