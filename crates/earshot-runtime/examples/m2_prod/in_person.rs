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
//! Scoring:
//!
//! - `asr.wer_ami_sdm` (%, the gated value; the owner's scoring of 2026-11-29): the stored Final
//!   segments' words (production already dropped non-speech) against the oracle segments and
//!   references of `asr.wer_ami_ihm` and `ami_sdm` (`refs::AmiHeadset::score`, unchanged; a
//!   speaker's reference in a segment is their words starting in `[segment start, segment end)`).
//!   Each hypothesis word is counted exactly once. A word whose start lies in a segment of some
//!   speaker is scored in one segment only ([`place_word`]): among the segments that hold its
//!   start, the one its `[start, end)` overlaps most; equal overlaps go to the segment that
//!   started earlier, then to the earlier speaker in load order (the tie-break, this harness's,
//!   fixed before measuring). The other segments do not get it, so their speakers' words count
//!   as deletions as normal. A word whose start lies in no segment of any speaker is an
//!   insertion. The speakers' words outside every segment are deletions in their own bucket.
//!   Hypotheses are joined by `refs::hypothesis_text`; corpus WER over summed `WerCounts`.
//! - Reported beside it (counts only): `placed_words` and `unsegmented_words` (which sum to
//!   `hypothesis_words`), `multi_segment_words` (words whose start lay in two or more segments)
//!   and `extra_placements` (the segments that did not get them), and the readings the owner did
//!   not choose (`alternatives`, informational, never the gated value): every word in every
//!   segment its start lies in with words in no segment unscored (the T10.6c reading); every
//!   placement with words in no segment as insertions; and each word once with words in no
//!   segment unscored.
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
use earshot_core::metrics::wer::WerCounts;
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

use super::{Score, backend_name, fail, refs, rttm};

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

/// Where one hypothesis word is scored (module docs, "Scoring").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// The (speaker, segment) the word is scored in; `None` when its start lies in no segment
    /// of any speaker (it is then an insertion).
    pub chosen: Option<(usize, usize)>,
    /// How many segments, over every speaker, hold the word's start.
    pub containing: usize,
}

/// The segment `w` is scored in: among the segments (of every speaker, `spans` in load order)
/// whose `[start, end)` holds the word's start, the one its `[start, end)` overlaps most;
/// equal overlaps go to the segment that started earlier, then to the earlier speaker in load
/// order, then to the earlier segment of that speaker. A word with no duration overlaps every
/// containing segment by 0, so the tie-break decides. Fixed before measuring (the owner's rule
/// of 2026-11-29; the tie-break is this harness's).
pub fn place_word(w: &Word, spans: &[&[(f64, f64)]]) -> Placement {
    let start = seconds(w.start);
    let end = seconds(w.end).max(start);
    let mut chosen: Option<((usize, usize), f64, f64)> = None;
    let mut containing = 0;
    for (i, speaker) in spans.iter().enumerate() {
        for (j, &span) in speaker.iter().enumerate() {
            if !(start >= span.0 && start < span.1) {
                continue;
            }
            containing += 1;
            let overlap = end.min(span.1) - start;
            let better = match chosen {
                None => true,
                Some((_, o, s)) => overlap > o || (overlap == o && span.0 < s),
            };
            if better {
                chosen = Some(((i, j), overlap, span.0));
            }
        }
    }
    Placement {
        chosen: chosen.map(|(at, _, _)| at),
        containing,
    }
}

/// One meeting scored (module docs, "Scoring").
#[derive(Default)]
struct MeetingScore {
    /// The gated reading: each word in the one segment [`place_word`] gives it, words in no
    /// segment as insertions, the speakers' words outside every segment as deletions.
    score: Score,
    /// Not chosen: every word in every segment its start lies in, words in no segment
    /// unscored (the T10.6c reading).
    every_placement: WerCounts,
    /// Not chosen: each word once, words in no segment unscored.
    unsegmented_unscored: WerCounts,
    /// The speakers' words outside every segment (deletions in every reading).
    outside: WerCounts,
    /// Hypothesis words scored in exactly one segment.
    placed: usize,
    /// Hypothesis words starting in no segment (insertions in the gated reading).
    unsegmented: usize,
    /// Hypothesis words whose start lies in two or more segments (each scored once).
    multi_segment: usize,
    /// Segments holding a word's start that were not given it, summed over those words.
    extra_placements: usize,
}

/// Scores the meeting's `words` against its `speakers` (one `AmiHeadset` each, sharing one
/// recording).
fn score_meeting(speakers: &[&refs::AmiHeadset], words: &[Word]) -> MeetingScore {
    let mut out = MeetingScore::default();
    let spans: Vec<&[(f64, f64)]> = speakers.iter().map(|h| h.plan.spans.as_slice()).collect();
    let mut hyps: Vec<Vec<Vec<Word>>> = speakers
        .iter()
        .map(|h| vec![Vec::new(); h.plan.spans.len()])
        .collect();
    for w in words {
        let p = place_word(w, &spans);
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
    }
    // Each hypothesis word is counted exactly once: in one segment or as an insertion.
    assert_eq!(out.placed + out.unsegmented, words.len());
    for (i, h) in speakers.iter().enumerate() {
        let once: Vec<String> = hyps[i].iter().map(|ws| refs::hypothesis_text(ws)).collect();
        let once = h.score(&once).unwrap_or_else(|e| fail(e));
        for (&c, r) in once.segments.iter().zip(&h.ranges) {
            out.score.add(c, r.len(), Duration::ZERO);
            out.unsegmented_unscored += c;
        }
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
        // Speaker words outside every segment: deletions, in their own bucket (as ami.rs).
        if !h.plan.outside.is_empty() {
            out.score.add(once.outside, 0, Duration::ZERO);
            out.unsegmented_unscored += once.outside;
            out.every_placement += every.outside;
            out.outside += once.outside;
        }
    }
    // Words in no segment of any speaker: insertions in the gated reading.
    out.score.counts.insertions += out.unsegmented;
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
    let mut every_placement = WerCounts::default();
    let mut unsegmented_unscored = WerCounts::default();
    let mut outside = WerCounts::default();
    let (mut placed, mut unsegmented) = (0usize, 0usize);
    let (mut multi_segment, mut extra_placements) = (0usize, 0usize);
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
        every_placement += s.every_placement;
        unsegmented_unscored += s.unsegmented_unscored;
        outside += s.outside;
        placed += s.placed;
        unsegmented += s.unsegmented;
        multi_segment += s.multi_segment;
        extra_placements += s.extra_placements;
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
        report["score"] = counts_json(s.score.counts);
        report["outside_segments"] = counts_json(s.outside);
        report["hypothesis_words"] = json!(ran.words.len());
        report["placed_words"] = json!(s.placed);
        report["unsegmented_words"] = json!(s.unsegmented);
        report["multi_segment_words"] = json!(s.multi_segment);
        report["extra_placements"] = json!(s.extra_placements);
        report["der"] = der_json(&r);
        report["lines_without_speaker"] = json!(without);
        report["uem"] = json!([first.uem.0, first.uem.1]);
        eprintln!(
            "m2_prod: in-person: {meeting} WER {:.3}%, DER from lines {:.3}%",
            s.score.percent(),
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
    let gated = score.counts;
    json!({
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
            "value": score.percent(),
            "unit": "%",
            "backend": name,
            "model": model,
            "score": counts_json(gated),
            "outside_segments": counts_json(outside),
            "hypothesis_words": placed + unsegmented,
            "placed_words": placed,
            "unsegmented_words": unsegmented,
            "multi_segment_words": multi_segment,
            "extra_placements": extra_placements,
            "alternatives": {
                "note": "informational readings the owner did not choose, never the gated value",
                "every_placement_unsegmented_unscored": counts_json(every_placement),
                "every_placement": counts_json(with_insertions(every_placement, unsegmented)),
                "unsegmented_unscored": counts_json(unsegmented_unscored),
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

    fn gated(s: &MeetingScore) -> (usize, usize, usize, usize) {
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
        assert_eq!(gated(&s), (5, 0, 1, 1));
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
        assert_eq!(gated(&s), (2, 0, 0, 0));
        // Negative control: the old double count gives P's segment an insertion as well.
        assert_eq!(sdin(s.every_placement), (2, 0, 0, 1));
        assert_ne!(gated(&s), sdin(s.every_placement));
        // The same word, shorter (2.3-2.5 s), overlaps both by 0.2 s: the tie goes to P's
        // segment (started earlier), so P has an insertion and Q's reference word is a
        // deletion, as normal; it is still scored once.
        let words = [timed("orange", 1_200, 1_400), timed("violet", 2_300, 2_500)];
        let s = score_meeting(&[&p, &q], &words);
        assert_eq!(gated(&s), (2, 0, 1, 1));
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
}
