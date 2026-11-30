//! `accept m10` (T10.6c harness, T10.6a model and scoring): `asr.wer_ami_sdm` (PLAN.md 4.2,
//! M10) measured through the in-person pipeline of T10.4b on the AMI single distant
//! microphone, by `m2_prod --in-person` of earshot-runtime (built first, then the executable
//! spawned under the deadline, never `cargo run`), and the SDM DER of that pipeline as an
//! informational Check (the only `dia.der_ami_sdm` row is M3's; an m10 row is the owner's
//! decision; this one comes from the stored transcript lines and is not comparable with it).
//!
//! The model comes only from [`M10_MODEL`]: Parakeet TDT 0.6B v2 on the CPU, a PLAN D22
//! default (the owner, 2026-11-29). The runner never chooses a model itself.
//!
//! The complete definition is docs/m10-scoring.md; a change to any parameter changes that
//! spec, these pins and, when scoring code changes, the meeteval fixture, in one commit.
//!
//! Scoring (the metric chosen by the owner, the 5 s collar by the coordinator under the
//! owner's delegation, both 2026-11-29 and both after measuring;
//! `m2_prod`'s `in_person.rs` and `tcorc.rs` docs): meeteval's time-constrained ORC-WER
//! (tcORC-WER), an exact port of meeteval 0.4.3 checked against meeteval's own output
//! (`cargo xtask meeteval-cases`), with the AMI oracle segments as the reference, the pipeline's
//! words as one hypothesis stream, a 5 s collar and meeteval's defaults otherwise. tcORC-WER
//! at 0 s and 1 s and the per-segment readings (T10.6a's first rule and its variants) stay
//! informational, as do the word-timed readings (T10.6e: tcORC-WER with each reference word at
//! its own AMI time, at 0, 1 and 5 s), whose Check states the outcome of T10.6e's rule
//! ([`word_timed_outcome`]). What was
//! scored and the readings the owner did not choose reach the committed summary as Checks,
//! because a measurement's detail does not; the alternatives never replace the gated value.
//!
//! T10.6 adds the APK build as a gating Check ([`APK_CHECK`]): the running xtask executable's
//! `android build` (exact entries, JNI exports, one libc++, path scan), in a job object under
//! [`APK_CHECK_TIMEOUT`]; a missing Android toolchain fails it with the install instruction,
//! never a skip. An emulator or device reachable through adb is reported by an informational
//! Check ([`DEVICE_CHECK`], counts only), and nothing is run on it.
//!
//! The row says CPU: `--backend` may only be `cpu` (or absent). The thresholds are read from
//! `acceptance/thresholds.toml` by the framework, never here.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::m2::{EVAL_TIMEOUT, prod_build_args, prod_executable};
use super::{Check, Ctx, Measurement, RunOutput};
use crate::bundle::paths::{Needles, scan_bytes};
use crate::ci::cargo_command;
use crate::proc::{CmdOutput, run_in_job_with_timeout, run_with_timeout};

/// The transcription model `asr.wer_ami_sdm` measures: the one place it is named. Parakeet
/// TDT 0.6B v2 (its `backends::PARAKEET_MODELS` / manifest name), the first rung of the CPU
/// English ladder (PLAN D22), set by T10.6a on the owner's decision of 2026-11-29. Were it
/// ever `None`, `accept m10` would refuse to measure ([`MODEL_UNDECIDED`]).
pub const M10_MODEL: Option<&str> = Some("parakeet-tdt-0.6b-v2");

/// The refusal while [`M10_MODEL`] is not set.
pub const MODEL_UNDECIDED: &str = "accept m10: no model set: asr.wer_ami_sdm measures the model \
     named in xtask/src/accept/m10.rs M10_MODEL (the owner's decision, PLAN.md section 7)";

/// The PLAN.md 4.2 id of milestone m10.
pub const WER_ID: &str = "asr.wer_ami_sdm";
/// `m2_prod --in-person`'s informational DER entry (from the stored lines; not M3's
/// `dia.der_ami_sdm`).
pub const DER_ID: &str = "informational.der_ami_sdm_from_lines";
/// The Check that carries the DER.
pub const DER_CHECK: &str = "informational: in-person SDM DER from stored lines";
/// What the DER Check says about its source.
pub const DER_SOURCE: &str = "from stored transcript lines; not comparable with dia.der_ami_sdm";
/// The Check with what the gated WER counts and leaves out (counts only).
pub const SCORING_CHECK: &str = "WER scoring";
/// The Check with the informational alternative readings of the WER.
pub const ALTERNATIVES_CHECK: &str = "informational: alternative WER readings";
/// The Check of the word-timed tcORC-WER readings (T10.6e).
pub const WORD_TIMED_CHECK: &str = "informational: word-timed tcORC-WER (T10.6e)";
/// The Check that the pipeline was the in-person one on every meeting.
pub const PIPELINE_CHECK: &str = "in-person pipeline";
/// Runtime warnings (as `m2_prod` names them, `Warning.<RuntimeWarning variant>`) that say a
/// live worker or the recording stopped or lost audio; any of them fails the pipeline Check.
/// The strict reading, a judgement made at the coordinator's level (T10.6c review): a run
/// over a degraded recording is never a pass. The names are `RuntimeWarning` variants in
/// earshot-runtime `live/mod.rs`; a variant renamed or added there that stops a worker or a
/// recording changes this list in the same commit. `Pipeline` carries `PipelineError`,
/// including live ASR stopping.
pub const FAILING_RUNTIME_WARNINGS: [&str; 15] = [
    "Warning.Pipeline",
    "Warning.Capture",
    "Warning.CaptureRepeated",
    "Warning.DeviceUnavailable",
    "Warning.Recording",
    "Warning.RecordingStopped",
    "Warning.EveryRecordingStopped",
    "Warning.DeviceStoppedAnswering",
    "Warning.TrackEnded",
    "Warning.LiveCatchUpStalled",
    "Warning.LiveLoadStalled",
    "Warning.Persistence",
    "Warning.LiveLoadFailed",
    "Warning.LiveCutAtStop",
    "Warning.RecordingGap",
];
/// Tolerance when the gated value is recomputed from its counts (JSON round trip only).
pub const RECOMPUTE_EPSILON: f64 = 1e-9;
/// The backend the row names.
pub const BACKEND: &str = "cpu";

/// The model to measure, or the refusal.
///
/// # Errors
/// [`MODEL_UNDECIDED`] when no model is set.
pub fn model_to_measure(decided: Option<&str>) -> Result<&str> {
    decided.ok_or_else(|| anyhow::anyhow!(MODEL_UNDECIDED))
}

/// The backend: the row's CPU.
///
/// # Errors
/// Any `--backend` but `cpu`.
pub fn select_backend(requested: Option<&str>) -> Result<&'static str> {
    match requested {
        None | Some(BACKEND) => Ok(BACKEND),
        Some(other) => bail!("accept m10 measures on the CPU (PLAN.md 4.2), not --backend {other}"),
    }
}

/// The arguments of the built `m2_prod` executable in its in-person mode.
#[must_use]
pub fn in_person_args(
    root: &Path,
    model: &str,
    models: &Path,
    fixtures: &Path,
) -> Vec<std::ffi::OsString> {
    vec![
        root.into(),
        "--in-person".into(),
        "--model".into(),
        model.into(),
        "--backend".into(),
        BACKEND.into(),
        "--models".into(),
        models.into(),
        "--fixtures".into(),
        fixtures.into(),
    ]
}

/// The command that runs the built `m2_prod` executable `exe` in its in-person mode.
#[must_use]
pub fn in_person_command(
    exe: &Path,
    root: &Path,
    model: &str,
    models: &Path,
    fixtures: &Path,
) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(in_person_args(root, model, models, fixtures))
        .current_dir(root);
    cmd
}

pub(super) fn run(ctx: &Ctx) -> Result<RunOutput> {
    run_with(ctx, M10_MODEL)
}

/// [`run`] with the model given (tests pass `None` to see the refusal).
fn run_with(ctx: &Ctx, decided: Option<&str>) -> Result<RunOutput> {
    // Refused before anything is built, fetched or run.
    let model = model_to_measure(decided)?;
    let backend = select_backend(ctx.backend)?;
    let models = crate::models::cache_dir()?;
    let fixtures = crate::fixtures::cache_dir()?;
    let mut build = cargo_command();
    build.args(prod_build_args(backend)).current_dir(ctx.root);
    eprintln!("accept m10: building m2_prod ({backend}, release)");
    let built = run_with_timeout(&mut build, EVAL_TIMEOUT)
        .context("building m2_prod did not finish within the deadline")?;
    if !built.success {
        bail!("building m2_prod failed: {}", built.describe());
    }
    built.require_complete("building m2_prod")?;
    let exe = prod_executable(&built.stdout).context("cargo reported no m2_prod executable")?;
    let mut cmd = in_person_command(&exe, ctx.root, model, &models, &fixtures);
    eprintln!("accept m10: running m2_prod --in-person on {backend} with {model}");
    let out = run_with_timeout(&mut cmd, EVAL_TIMEOUT)
        .context("m2_prod --in-person did not finish within the deadline")?;
    if !out.success {
        bail!("m2_prod --in-person failed: {}", out.describe());
    }
    out.require_complete("m2_prod --in-person")?;
    let json: Value = serde_json::from_str(out.stdout.trim())
        .with_context(|| format!("m2_prod --in-person printed invalid JSON:\n{}", out.stdout))?;
    let mut output = evaluate(&json, model)?;
    // The APK build (T10.6): the running xtask executable's `android build`, in a job object
    // because the Tauri CLI, Gradle and cargo run below it.
    let exe = std::env::current_exe().context("the running xtask executable")?;
    let mut apk = apk_command(&exe, ctx.root);
    eprintln!("accept m10: building the APK (cargo xtask android build)");
    let built = run_in_job_with_timeout(&mut apk, APK_CHECK_TIMEOUT);
    let home =
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    // None (no user name or home known): no build output is quoted at all.
    let needles = Needles::of_this_user().ok();
    output.checks.push(apk_check(
        built,
        ctx.root,
        home.as_deref(),
        needles.as_ref(),
    ));
    output.checks.push(device_check(&probe_adb()));
    Ok(output)
}

fn num(v: &Value, key: &str, what: &str) -> Result<f64> {
    v[key]
        .as_f64()
        .filter(|x| x.is_finite())
        .with_context(|| format!("m2_prod --in-person: {what} has no finite {key}"))
}

fn uint(v: &Value, key: &str, what: &str) -> Result<u64> {
    v[key]
        .as_u64()
        .with_context(|| format!("m2_prod --in-person: {what} has no count {key}"))
}

fn flag(v: &Value, key: &str, what: &str) -> Result<bool> {
    v[key]
        .as_bool()
        .with_context(|| format!("m2_prod --in-person: {what} has no {key}"))
}

/// A WER line from a counts object (`wer_percent`, S/D/I, reference words).
fn counts(v: &Value, what: &str) -> Result<String> {
    let s = uint(v, "substitutions", what)?;
    let d = uint(v, "deletions", what)?;
    let i = uint(v, "insertions", what)?;
    let n = uint(v, "ref_words", what)?;
    let wer = num(v, "wer_percent", what)?;
    Ok(format!("{wer:.2}% (S {s}, D {d}, I {i}, N {n})"))
}

/// Kinds counted by name, as `A 2, B 1` (`none` when empty); the names are fixed words.
fn kinds(v: &Value, what: &str) -> Result<String> {
    let map = v
        .as_object()
        .with_context(|| format!("m2_prod --in-person: {what} has no kinds"))?;
    if map.is_empty() {
        return Ok("none".into());
    }
    map.iter()
        .map(|(k, n)| {
            n.as_u64()
                .map(|n| format!("{k} {n}"))
                .with_context(|| format!("m2_prod --in-person: {what} kind {k} has no count"))
        })
        .collect::<Result<Vec<_>>>()
        .map(|v| v.join(", "))
}

fn meetings(json: &Value) -> Result<&Vec<Value>> {
    json["meetings"]
        .as_array()
        .filter(|m| !m.is_empty())
        .context("m2_prod --in-person: no meetings")
}

fn name_of(m: &Value) -> Result<&str> {
    m["meeting"]
        .as_str()
        .context("m2_prod --in-person: a meeting has no name")
}

/// The one entry of `list` (`metrics` or `informational`), which must be `id` and nothing
/// else, checked to have run `model` on the CPU (the backend the runtime's loaders verified).
fn only_entry<'a>(json: &'a Value, list: &str, id: &str, model: &str) -> Result<&'a Value> {
    let entries = json[list]
        .as_array()
        .with_context(|| format!("m2_prod --in-person: no {list} array"))?;
    let [entry] = entries.as_slice() else {
        bail!(
            "m2_prod --in-person: {} {list} entries, expected exactly {id}",
            entries.len()
        );
    };
    if entry["id"] != id {
        bail!(
            "m2_prod --in-person: unexpected {list} entry {}",
            entry["id"]
        );
    }
    if entry["backend"] != BACKEND {
        bail!(
            "m2_prod --in-person: {id} ran on {}, not the CPU",
            entry["backend"]
        );
    }
    if entry["model"] != model {
        bail!(
            "m2_prod --in-person: {id} ran {}, not {model}",
            entry["model"]
        );
    }
    if entry["unit"] != "%" {
        bail!("m2_prod --in-person: {id} is in {}, not %", entry["unit"]);
    }
    Ok(entry)
}

/// The gated collar (seconds): 5 s, chosen after measuring by the coordinator under the
/// owner's delegation (2026-11-29). `m2_prod` reports the collar it scored with
/// (`collar_s`), and any other value fails.
pub const COLLAR_S: f64 = 5.0;
/// The informational collars (seconds) `m2_prod` must report beside the gated one, as
/// `alternatives.tcorc_collar_0` and `alternatives.tcorc_collar_1`.
pub const INFORMATIONAL_COLLARS_S: [f64; 2] = [0.0, 1.0];
/// Every other fixed scoring parameter `m2_prod` reports, with the only accepted value:
/// the meeteval version ported and meeteval's defaults for word timing and sorting. These are
/// labels: they record which behaviour the port claims, and pinning them catches a label
/// changed alone. What holds the behaviour itself is the port's test against meeteval's own
/// output (`m2_prod_tcorc_matches_meeteval_on_every_committed_case`, over
/// `fixtures/meeteval/tcorc_expected.json`).
pub const SCORING_PARAMETERS: [(&str, &str); 5] = [
    ("meeteval", "0.4.3"),
    ("reference_word_timing", "character_based"),
    ("hypothesis_word_timing", "character_based_points"),
    ("reference_sort", "segment"),
    ("hypothesis_sort", "segment"),
];

/// The collars (seconds) of the word-timed readings (T10.6e) `m2_prod` must report
/// (`word_timed_collars_s`), as `word_timed.tcorc_collar_0`, `_1` and `_5`: informational only.
pub const WORD_TIMED_COLLARS_S: [f64; 3] = [0.0, 1.0, 5.0];
/// The keys of the word-timed readings, one per [`WORD_TIMED_COLLARS_S`].
pub const WORD_TIMED_KEYS: [&str; 3] = ["tcorc_collar_0", "tcorc_collar_1", "tcorc_collar_5"];
/// The word-timed readings' other fixed parameter: each reference word's time is its own
/// `starttime` and `endtime` in the AMI words file (a label, pinned like
/// [`SCORING_PARAMETERS`]; the behaviour is held by `m2_prod`'s tests and the meeteval cases).
pub const WORD_TIMED_PARAMETERS: [(&str, &str); 1] = [("word_timed_reference_times", "ami_words")];
/// The word-timed readings' counts of what the reference words became.
const WORD_TIMED_GROUP_KEYS: [&str; 3] = [
    "reference_segments",
    "joined_reference_segments",
    "multi_token_reference_segments",
];

/// The outcome of T10.6e's rule (PLAN.md T10.6e, fixed before measuring), from the word-timed
/// WER (%) at 1 s and at 5 s: 1 when the 1 s reading is within 3 points of the 5 s reading, 2
/// when it is at least 10 points above it, 3 (inconclusive) between. Returns the outcome and
/// its condition as the rule states it.
#[must_use]
pub fn word_timed_outcome(one: f64, five: f64) -> (u8, &'static str) {
    let d = one - five;
    if d.abs() <= 3.0 {
        (1, "word-timed 1 s within 3 points of word-timed 5 s")
    } else if d >= 10.0 {
        (2, "word-timed 1 s at least 10 points above word-timed 5 s")
    } else {
        (
            3,
            "neither within 3 points nor at least 10 points above: inconclusive",
        )
    }
}

/// The scoring parameters as reported, each checked against its pin.
///
/// # Errors
/// A missing parameter or any value but the pinned one.
fn check_parameters(wer: &Value) -> Result<()> {
    let collar = num(wer, "collar_s", WER_ID)?;
    if collar != COLLAR_S {
        bail!("m2_prod --in-person: {WER_ID} scored with collar {collar} s, not {COLLAR_S} s");
    }
    let others = wer["informational_collars_s"]
        .as_array()
        .with_context(|| format!("m2_prod --in-person: {WER_ID} has no informational_collars_s"))?
        .iter()
        .map(Value::as_f64)
        .collect::<Option<Vec<f64>>>()
        .with_context(|| format!("m2_prod --in-person: {WER_ID} informational_collars_s"))?;
    if others != INFORMATIONAL_COLLARS_S {
        bail!(
            "m2_prod --in-person: {WER_ID} informational collars {others:?}, not \
             {INFORMATIONAL_COLLARS_S:?}"
        );
    }
    let word_collars = wer["word_timed_collars_s"]
        .as_array()
        .with_context(|| format!("m2_prod --in-person: {WER_ID} has no word_timed_collars_s"))?
        .iter()
        .map(Value::as_f64)
        .collect::<Option<Vec<f64>>>()
        .with_context(|| format!("m2_prod --in-person: {WER_ID} word_timed_collars_s"))?;
    if word_collars != WORD_TIMED_COLLARS_S {
        bail!(
            "m2_prod --in-person: {WER_ID} word-timed collars {word_collars:?}, not \
             {WORD_TIMED_COLLARS_S:?}"
        );
    }
    for (key, want) in SCORING_PARAMETERS.iter().chain(&WORD_TIMED_PARAMETERS) {
        let (key, want) = (*key, *want);
        let got = wer[key]
            .as_str()
            .with_context(|| format!("m2_prod --in-person: {WER_ID} has no {key}"))?;
        if got != want {
            bail!("m2_prod --in-person: {WER_ID} {key} is {got}, not {want}");
        }
    }
    Ok(())
}

/// The head of the scoring Check: the rule, with every parameter as `m2_prod` reported it.
fn scoring_rule(wer: &Value) -> Result<String> {
    let text = |key: &str| {
        wer[key]
            .as_str()
            .with_context(|| format!("m2_prod --in-person: {WER_ID} has no {key}"))
    };
    Ok(format!(
        "tcORC-WER (meeteval {} time-constrained ORC-WER, an exact port checked against \
         meeteval); the metric chosen by the owner and its collar by the coordinator under the \
         owner's delegation, both after measuring: the AMI oracle segments of every speaker as \
         the reference, the pipeline's words as one hypothesis stream, collar {} s, word timing \
         reference {} and hypothesis {}, sorting reference {} and hypothesis {} (meeteval's \
         defaults); text through the Whisper normaliser segment by segment; speakers' words \
         outside every segment as deletions",
        text("meeteval")?,
        num(wer, "collar_s", WER_ID)?,
        text("reference_word_timing")?,
        text("hypothesis_word_timing")?,
        text("reference_sort")?,
        text("hypothesis_sort")?,
    ))
}

/// The WER scoring Check (counts only, never text): the rule, then per meeting and in total
/// the gated tcORC-WER with S/D/I, the speakers' words outside every segment, what the
/// hypothesis became (words, segments, joined segments, tokens) and, for the per-segment
/// readings, how the words were placed, and per meeting the final pass's warnings by kind.
fn scoring_check(json: &Value, wer: &Value) -> Result<Check> {
    let mut parts = vec![scoring_rule(wer)?];
    for m in meetings(json)? {
        let name = name_of(m)?;
        let what = format!("meeting {name}");
        let outside = &m["outside_segments"];
        parts.push(format!(
            "{name}: tcORC-WER {}; outside segments {} words ({} deletions); {} hypothesis \
             words in {} segments ({} joined by the normaliser, {} of them across a reference \
             segment boundary), {} tokens; informational tcORC-WER at collar {} s {} and at {} \
             s {}; per-segment readings: {} in one segment, {} in no segment ({} insertions after normalising), \
             {} in two or more segments ({} segments not given them, {} placed by the \
             tie-break); post warnings {} ({})",
            counts(&m["score"], &what)?,
            uint(outside, "ref_words", &what)?,
            uint(outside, "deletions", &what)?,
            uint(m, "hypothesis_words", &what)?,
            uint(m, "hypothesis_segments", &what)?,
            uint(m, "joined_segments", &what)?,
            uint(m, "joins_across_reference_boundaries", &what)?,
            uint(m, "hypothesis_tokens", &what)?,
            collar_at(wer, 0)?,
            counts(&m["tcorc_collar_0"], &what)?,
            collar_at(wer, 1)?,
            counts(&m["tcorc_collar_1"], &what)?,
            uint(m, "placed_words", &what)?,
            uint(m, "unsegmented_words", &what)?,
            uint(m, "unsegmented_insertions", &what)?,
            uint(m, "multi_segment_words", &what)?,
            uint(m, "extra_placements", &what)?,
            uint(m, "tie_decided_words", &what)?,
            uint(&m["post_warnings"], "count", &what)?,
            kinds(&m["post_warnings"]["kinds"], &what)?,
        ));
    }
    let outside = &wer["outside_segments"];
    parts.push(format!(
        "total: tcORC-WER {}; outside segments {} words; {} hypothesis words in {} segments ({} \
         joined by the normaliser, {} of them across a reference segment boundary), {} tokens; per-segment readings: {} in one segment, {} in \
         no segment ({} insertions after normalising), {} in two or more segments ({} \
         segments not given them, {} placed by the tie-break)",
        counts(&wer["score"], WER_ID)?,
        uint(outside, "ref_words", WER_ID)?,
        uint(wer, "hypothesis_words", WER_ID)?,
        uint(wer, "hypothesis_segments", WER_ID)?,
        uint(wer, "joined_segments", WER_ID)?,
        uint(wer, "joins_across_reference_boundaries", WER_ID)?,
        uint(wer, "hypothesis_tokens", WER_ID)?,
        uint(wer, "placed_words", WER_ID)?,
        uint(wer, "unsegmented_words", WER_ID)?,
        uint(wer, "unsegmented_insertions", WER_ID)?,
        uint(wer, "multi_segment_words", WER_ID)?,
        uint(wer, "extra_placements", WER_ID)?,
        uint(wer, "tie_decided_words", WER_ID)?,
    ));
    Ok(Check::new(SCORING_CHECK, true, parts.join("; ")))
}

/// The `i`th informational collar as `m2_prod` reported it.
fn collar_at(wer: &Value, i: usize) -> Result<f64> {
    wer["informational_collars_s"][i]
        .as_f64()
        .with_context(|| format!("m2_prod --in-person: {WER_ID} informational collar {i}"))
}

/// The readings the owner did not choose, beside the gated value (informational, always
/// passes).
fn alternatives_check(wer: &Value, gated: f64) -> Result<Check> {
    let alt = &wer["alternatives"];
    let what = format!("{WER_ID} alternatives");
    Ok(Check::new(
        ALTERNATIVES_CHECK,
        true,
        format!(
            "informational readings not chosen, never the gated value ({gated:.2}%, tcORC-WER \
             at the {} s collar chosen after measuring): tcORC-WER at collar {} s {}; tcORC-WER \
             at collar {} s {} (meeteval estimates each reference word's interval inside its \
             oracle segment by characters and widens only the hypothesis points: of {} words \
             correct at {} s, {} fall outside their character-estimated reference interval at \
             {} s and {} are {} s or more outside it); per-segment, membership by where a word starts, ties to the segment that started \
             earlier, words in no segment as insertions (T10.6a's first rule) {}; ties to the \
             segment that started later {}; membership by any overlap, words overlapping no \
             segment as insertions {}; every word in every segment its start lies in, words in \
             no segment unscored (T10.6c) {}; every placement, words in no segment as \
             insertions {}; each word once, words in no segment unscored {}",
            num(wer, "collar_s", WER_ID)?,
            collar_at(wer, 0)?,
            counts(&alt["tcorc_collar_0"], &what)?,
            collar_at(wer, 1)?,
            counts(&alt["tcorc_collar_1"], &what)?,
            uint(&wer["collar_diagnostic"], "correct_at_gated", WER_ID)?,
            num(wer, "collar_s", WER_ID)?,
            uint(&wer["collar_diagnostic"], "outside_at_0", WER_ID)?,
            collar_at(wer, 0)?,
            uint(&wer["collar_diagnostic"], "outside_at_1", WER_ID)?,
            collar_at(wer, 1)?,
            counts(&alt["per_segment_earlier_tie"], &what)?,
            counts(&alt["ties_to_later_start"], &what)?,
            counts(&alt["any_overlap"], &what)?,
            counts(&alt["every_placement_unsegmented_unscored"], &what)?,
            counts(&alt["every_placement"], &what)?,
            counts(&alt["unsegmented_unscored"], &what)?,
        ),
    ))
}

/// One meeting's list of live-work uses (`stretches` or `speaker_windows`) as words.
fn uses(m: &Value, key: &str, what: &str) -> Result<String> {
    let list = m[key]
        .as_array()
        .filter(|l| !l.is_empty())
        .with_context(|| format!("m2_prod --in-person: {what} has no {key}"))?;
    list.iter()
        .map(|u| {
            let word = u["use"]
                .as_str()
                .with_context(|| format!("m2_prod --in-person: {what} {key} has no use"))?;
            Ok(if u["stopped_early"] == true {
                format!("{word} (stopped early)")
            } else {
                word.to_owned()
            })
        })
        .collect::<Result<Vec<_>>>()
        .map(|v| v.join(", "))
}

/// S, D, I and N of a counts object.
fn sdin(v: &Value, what: &str) -> Result<[u64; 4]> {
    Ok([
        uint(v, "substitutions", what)?,
        uint(v, "deletions", what)?,
        uint(v, "insertions", what)?,
        uint(v, "ref_words", what)?,
    ])
}

/// `100 (S + D + I) / N`, the corpus WER of summed counts.
fn wer_of([s, d, i, n]: [u64; 4], what: &str) -> Result<f64> {
    if n == 0 {
        bail!("m2_prod --in-person: {what} scored no reference words");
    }
    Ok(100.0 * (s + d + i) as f64 / n as f64)
}

/// The per-meeting word counts whose totals must be the meetings' sums.
const WORD_KEYS: [&str; 11] = [
    "joins_across_reference_boundaries",
    "hypothesis_words",
    "hypothesis_segments",
    "joined_segments",
    "hypothesis_tokens",
    "placed_words",
    "unsegmented_words",
    "unsegmented_insertions",
    "multi_segment_words",
    "extra_placements",
    "tie_decided_words",
];

/// Each hypothesis word counted exactly once: `hypothesis_words` is the words scored in one
/// segment plus the words in no segment.
fn check_each_word_once(v: &Value, what: &str) -> Result<()> {
    let hyp = uint(v, "hypothesis_words", what)?;
    let placed = uint(v, "placed_words", what)?;
    let unsegmented = uint(v, "unsegmented_words", what)?;
    if placed + unsegmented != hyp {
        bail!(
            "m2_prod --in-person: {what} has {hyp} hypothesis words, but {placed} in one \
             segment and {unsegmented} in no segment"
        );
    }
    Ok(())
}

/// The readings the owner did not choose, as `m2_prod` names them.
const ALTERNATIVE_KEYS: [&str; 8] = [
    "tcorc_collar_0",
    "tcorc_collar_1",
    "per_segment_earlier_tie",
    "every_placement_unsegmented_unscored",
    "every_placement",
    "unsegmented_unscored",
    "ties_to_later_start",
    "any_overlap",
];

/// The readings not chosen agree with each other and with the gated counts: each word once
/// with words in no segment unscored is the per-segment reading less their (normalised)
/// insertions; every placement differs from its unscored form by the same insertions; every
/// reading scores the same reference words as the gated tcORC-WER; each WER matches its own
/// counts.
fn check_alternatives(wer: &Value, gated: [u64; 4]) -> Result<()> {
    let alt = &wer["alternatives"];
    let what = format!("{WER_ID} alternatives");
    // The insertions the words in no segment gave, through the normaliser (a filler gives
    // none), not the raw word count.
    let unsegmented = uint(wer, "unsegmented_insertions", WER_ID)?;
    let once = sdin(&alt["unsegmented_unscored"], &what)?;
    let every = sdin(&alt["every_placement"], &what)?;
    let every_unscored = sdin(&alt["every_placement_unsegmented_unscored"], &what)?;
    let per_segment = sdin(&alt["per_segment_earlier_tie"], &what)?;
    let plus = |[s, d, i, n]: [u64; 4]| [s, d, i + unsegmented, n];
    if plus(once) != per_segment {
        bail!(
            "m2_prod --in-person: {what}: each word once {once:?} plus {unsegmented} \
             insertions is not the per-segment reading {per_segment:?}"
        );
    }
    if plus(every_unscored) != every {
        bail!(
            "m2_prod --in-person: {what}: every placement {every:?} is not {every_unscored:?} \
             plus {unsegmented} insertions"
        );
    }
    for key in ALTERNATIVE_KEYS {
        if sdin(&alt[key], &what)?[3] != gated[3] {
            bail!("m2_prod --in-person: {what}: {key} scores other reference words");
        }
    }
    for key in ALTERNATIVE_KEYS {
        let c = sdin(&alt[key], &what)?;
        let own = wer_of(c, &what)?;
        if (own - num(&alt[key], "wer_percent", &what)?).abs() > RECOMPUTE_EPSILON {
            bail!("m2_prod --in-person: {what} {key} WER does not match its counts");
        }
    }
    Ok(())
}

/// The collar readings, per meeting and in total: a wider collar can only allow more matches,
/// so errors never rise with it (`errors(0 s) >= errors(1 s) >= errors(5 s)`); each meeting's
/// 0 s and 1 s counts match their WER, and the totals are the meetings' sums.
fn check_collar_readings(json: &Value, wer: &Value) -> Result<()> {
    let errors = |[s, d, i, _]: [u64; 4]| s + d + i;
    let monotone = |zero: [u64; 4], one: [u64; 4], gated: [u64; 4], what: &str| -> Result<()> {
        let (z, o, g) = (errors(zero), errors(one), errors(gated));
        if !(z >= o && o >= g) {
            bail!(
                "m2_prod --in-person: {what} errors are not monotone in the collar: {z} at 0 s, \
                 {o} at 1 s, {g} at the gated collar"
            );
        }
        Ok(())
    };
    let mut sums = [[0u64; 4]; 2];
    for m in meetings(json)? {
        let what = format!("meeting {}", name_of(m)?);
        let zero = sdin(&m["tcorc_collar_0"], &what)?;
        let one = sdin(&m["tcorc_collar_1"], &what)?;
        for (key, c) in [("tcorc_collar_0", zero), ("tcorc_collar_1", one)] {
            if (wer_of(c, &what)? - num(&m[key], "wer_percent", &what)?).abs() > RECOMPUTE_EPSILON {
                bail!("m2_prod --in-person: {what} {key} WER does not match its counts");
            }
        }
        let gated = sdin(&m["score"], &what)?;
        if zero[3] != gated[3] || one[3] != gated[3] {
            bail!("m2_prod --in-person: {what} collar readings score other reference words");
        }
        monotone(zero, one, gated, &what)?;
        for (sum, c) in sums.iter_mut().zip([zero, one]) {
            for (a, b) in sum.iter_mut().zip(c) {
                *a += b;
            }
        }
    }
    let alt = &wer["alternatives"];
    let zero = sdin(&alt["tcorc_collar_0"], WER_ID)?;
    let one = sdin(&alt["tcorc_collar_1"], WER_ID)?;
    if [zero, one] != sums {
        bail!(
            "m2_prod --in-person: {WER_ID} collar readings {zero:?} and {one:?} are not the \
             meetings' sums {sums:?}"
        );
    }
    monotone(zero, one, sdin(&wer["score"], WER_ID)?, WER_ID)
}

/// The word-timed readings (T10.6e, informational), per meeting and in total: each WER
/// matches its counts, each scores the gated reading's reference words (N), errors never
/// rise with the collar (`errors(0 s) >= errors(1 s) >= errors(5 s)`), and the totals (counts
/// and reference segment counts) are the meetings' sums.
fn check_word_timed(json: &Value, wer: &Value) -> Result<()> {
    let errors = |[s, d, i, _]: [u64; 4]| s + d + i;
    let read = |v: &Value, what: &str| -> Result<[[u64; 4]; 3]> {
        let w = &v["word_timed"];
        let gated = sdin(&v["score"], what)?;
        let mut out = [[0u64; 4]; 3];
        for (o, key) in out.iter_mut().zip(WORD_TIMED_KEYS) {
            let c = sdin(&w[key], what)?;
            if (wer_of(c, what)? - num(&w[key], "wer_percent", what)?).abs() > RECOMPUTE_EPSILON {
                bail!("m2_prod --in-person: {what} word-timed {key} WER does not match its counts");
            }
            if c[3] != gated[3] {
                bail!(
                    "m2_prod --in-person: {what} word-timed {key} scores {} reference words, \
                     the gated reading {}",
                    c[3],
                    gated[3]
                );
            }
            *o = c;
        }
        let [z, o, f] = out.map(errors);
        if !(z >= o && o >= f) {
            bail!(
                "m2_prod --in-person: {what} word-timed errors are not monotone in the collar: \
                 {z} at 0 s, {o} at 1 s, {f} at 5 s"
            );
        }
        Ok(out)
    };
    let groups = |v: &Value, what: &str| -> Result<[u64; 3]> {
        let w = &v["word_timed"];
        Ok([
            uint(w, WORD_TIMED_GROUP_KEYS[0], what)?,
            uint(w, WORD_TIMED_GROUP_KEYS[1], what)?,
            uint(w, WORD_TIMED_GROUP_KEYS[2], what)?,
        ])
    };
    let mut sums = [[0u64; 4]; 3];
    let mut group_sums = [0u64; 3];
    for m in meetings(json)? {
        let what = format!("meeting {}", name_of(m)?);
        for (sum, c) in sums.iter_mut().zip(read(m, &what)?) {
            for (a, b) in sum.iter_mut().zip(c) {
                *a += b;
            }
        }
        for (a, b) in group_sums.iter_mut().zip(groups(m, &what)?) {
            *a += b;
        }
    }
    let total = read(wer, WER_ID)?;
    if total != sums {
        bail!(
            "m2_prod --in-person: {WER_ID} word-timed readings {total:?} are not the meetings' \
             sums {sums:?}"
        );
    }
    if groups(wer, WER_ID)? != group_sums {
        bail!(
            "m2_prod --in-person: {WER_ID} word-timed reference segment counts are not the \
             meetings' sums {group_sums:?}"
        );
    }
    Ok(())
}

/// The word-timed readings' Check (T10.6e, informational, always passes): counts only, the
/// word-timed reading beside the character-estimated one at each collar (the comparison T10.6e's
/// rule names), per meeting, then the outcome of the rule ([`word_timed_outcome`]) and nothing
/// about why.
fn word_timed_check(json: &Value, wer: &Value) -> Result<Check> {
    let what = format!("{WER_ID} word-timed");
    let w = &wer["word_timed"];
    let alt = &wer["alternatives"];
    let character = [
        &alt["tcorc_collar_0"],
        &alt["tcorc_collar_1"],
        &wer["score"],
    ];
    let collar = |i: usize| -> Result<f64> {
        wer["word_timed_collars_s"][i]
            .as_f64()
            .with_context(|| format!("m2_prod --in-person: {WER_ID} word-timed collar {i}"))
    };
    let mut parts = vec![format!(
        "informational, never the gated value: tcORC-WER with each reference word at its own \
         time from the AMI words files ({}), the same words and oracle segments as the gated \
         reading; {} reference segments ({} of two or more words joined by the normaliser, {} \
         holding two or more tokens timed inside their span)",
        wer["word_timed_reference_times"]
            .as_str()
            .with_context(|| format!(
                "m2_prod --in-person: {WER_ID} has no word_timed_reference_times"
            ))?,
        uint(w, WORD_TIMED_GROUP_KEYS[0], &what)?,
        uint(w, WORD_TIMED_GROUP_KEYS[1], &what)?,
        uint(w, WORD_TIMED_GROUP_KEYS[2], &what)?,
    )];
    for (i, key) in WORD_TIMED_KEYS.iter().enumerate() {
        parts.push(format!(
            "at {} s: word-timed {}, character-estimated {}",
            collar(i)?,
            counts(&w[*key], &what)?,
            counts(character[i], &what)?,
        ));
    }
    for m in meetings(json)? {
        let name = name_of(m)?;
        let mw = format!("meeting {name} word-timed");
        parts.push(format!(
            "{name}: word-timed at {} s {}, at {} s {}, at {} s {}",
            collar(0)?,
            counts(&m["word_timed"][WORD_TIMED_KEYS[0]], &mw)?,
            collar(1)?,
            counts(&m["word_timed"][WORD_TIMED_KEYS[1]], &mw)?,
            collar(2)?,
            counts(&m["word_timed"][WORD_TIMED_KEYS[2]], &mw)?,
        ));
    }
    let one = wer_of(sdin(&w[WORD_TIMED_KEYS[1]], &what)?, &what)?;
    let five = wer_of(sdin(&w[WORD_TIMED_KEYS[2]], &what)?, &what)?;
    let (outcome, condition) = word_timed_outcome(one, five);
    parts.push(format!(
        "T10.6e rule: word-timed 1 s minus word-timed 5 s is {:.2} points: outcome {outcome} \
         ({condition})",
        one - five
    ));
    Ok(Check::new(WORD_TIMED_CHECK, true, parts.join("; ")))
}

/// The keys of a collar diagnostic.
const DIAGNOSTIC_KEYS: [&str; 3] = ["correct_at_gated", "outside_at_0", "outside_at_1"];

/// The collar diagnostic (informational): per meeting and in total, the words correct at the
/// gated collar are the gated reading's `N - S - D`, a word outside at the wider collar is
/// outside at the tighter one too (`outside_at_1 <= outside_at_0 <= correct_at_gated`), and
/// the total is the meetings' sum.
fn check_collar_diagnostic(json: &Value, wer: &Value) -> Result<()> {
    let read = |v: &Value, what: &str| -> Result<[u64; 3]> {
        let d = &v["collar_diagnostic"];
        let [s, del, _, n] = sdin(&v["score"], what)?;
        let correct = n.checked_sub(s + del).with_context(|| {
            format!("m2_prod --in-person: {what} has more substitutions and deletions than words")
        })?;
        if uint(d, DIAGNOSTIC_KEYS[0], what)? != correct {
            bail!(
                "m2_prod --in-person: {what} collar diagnostic counts {} correct words, but the \
                 gated counts give N - S - D = {correct}",
                uint(d, DIAGNOSTIC_KEYS[0], what)?
            );
        }
        let [c, o0, o1] = [
            uint(d, DIAGNOSTIC_KEYS[0], what)?,
            uint(d, DIAGNOSTIC_KEYS[1], what)?,
            uint(d, DIAGNOSTIC_KEYS[2], what)?,
        ];
        if !(o1 <= o0 && o0 <= c) {
            bail!("m2_prod --in-person: {what} collar diagnostic {c}, {o0}, {o1} is inconsistent");
        }
        Ok([c, o0, o1])
    };
    let mut sum = [0u64; 3];
    for m in meetings(json)? {
        let what = format!("meeting {}", name_of(m)?);
        for (a, b) in sum.iter_mut().zip(read(m, &what)?) {
            *a += b;
        }
    }
    let total = read(wer, WER_ID)?;
    if total != sum {
        bail!(
            "m2_prod --in-person: {WER_ID} collar diagnostic {total:?} is not the meetings' sum {sum:?}"
        );
    }
    Ok(())
}

/// The gated value is recomputed from the total counts, the total equals the sum of the
/// meetings' counts, each meeting's WER matches its own counts, each hypothesis word is counted
/// exactly once by the per-segment readings (per meeting and in total), the word counts,
/// outside words and per-segment counts total the meetings' sums, the readings not chosen
/// agree with each other and score the gated reference words
/// ([`check_alternatives`]), and the meetings are exactly the pinned SDM set
/// (`refs::AMI_MEETINGS`, in order). Any mismatch fails.
fn check_totals(json: &Value, wer: &Value, value: f64) -> Result<()> {
    let list = meetings(json)?;
    let names = list.iter().map(name_of).collect::<Result<Vec<_>>>()?;
    if names != crate::ami_refs::AMI_MEETINGS {
        bail!(
            "m2_prod --in-person: meetings {names:?}, expected exactly {:?}",
            crate::ami_refs::AMI_MEETINGS
        );
    }
    let total = sdin(&wer["score"], WER_ID)?;
    let recomputed = wer_of(total, WER_ID)?;
    if (recomputed - value).abs() > RECOMPUTE_EPSILON {
        bail!("m2_prod --in-person: {WER_ID} is {value}, but its counts give {recomputed}");
    }
    let mut sum = [0u64; 4];
    let mut word_sums = [0u64; WORD_KEYS.len()];
    let mut outside_sum = 0u64;
    let mut per_segment_sum = [0u64; 4];
    for m in list {
        let what = format!("meeting {}", name_of(m)?);
        let c = sdin(&m["score"], &what)?;
        let own = wer_of(c, &what)?;
        if (own - num(&m["score"], "wer_percent", &what)?).abs() > RECOMPUTE_EPSILON {
            bail!("m2_prod --in-person: {what} WER does not match its counts");
        }
        for (a, b) in sum.iter_mut().zip(c) {
            *a += b;
        }
        check_each_word_once(m, &what)?;
        for (a, key) in word_sums.iter_mut().zip(WORD_KEYS) {
            *a += uint(m, key, &what)?;
        }
        outside_sum += uint(&m["outside_segments"], "ref_words", &what)?;
        let p = sdin(&m["per_segment_score"], &what)?;
        for (a, b) in per_segment_sum.iter_mut().zip(p) {
            *a += b;
        }
    }
    if sum != total {
        bail!("m2_prod --in-person: {WER_ID} counts {total:?} are not the meetings' sum {sum:?}");
    }
    check_each_word_once(wer, WER_ID)?;
    for (key, s) in WORD_KEYS.iter().zip(word_sums) {
        let t = uint(wer, key, WER_ID)?;
        if t != s {
            bail!("m2_prod --in-person: {WER_ID} {key} {t} is not the meetings' sum {s}");
        }
    }
    let outside = uint(&wer["outside_segments"], "ref_words", WER_ID)?;
    if outside != outside_sum {
        bail!(
            "m2_prod --in-person: {WER_ID} outside ref_words {outside} is not the meetings' \
             sum {outside_sum}"
        );
    }
    check_collar_diagnostic(json, wer)?;
    check_collar_readings(json, wer)?;
    check_word_timed(json, wer)?;
    let per_segment = sdin(&wer["alternatives"]["per_segment_earlier_tie"], WER_ID)?;
    if per_segment != per_segment_sum {
        bail!(
            "m2_prod --in-person: {WER_ID} per-segment reading {per_segment:?} is not the \
             meetings' sum {per_segment_sum:?}"
        );
    }
    check_alternatives(wer, total)
}

/// The runtime event kinds of one meeting that are in [`FAILING_RUNTIME_WARNINGS`].
fn stopping_warnings(events: &Value, what: &str) -> Result<Vec<String>> {
    let map = events
        .as_object()
        .with_context(|| format!("m2_prod --in-person: {what} has no runtime_events"))?;
    Ok(map
        .keys()
        .filter(|k| FAILING_RUNTIME_WARNINGS.contains(&k.as_str()))
        .cloned()
        .collect())
}

/// The pipeline Check: every meeting recorded the mic only, with no echo lock, its live and
/// final transcription ran on the CPU, the speaker models were placed fully on the CPU, no
/// recording problem, no warning of [`FAILING_RUNTIME_WARNINGS`] and every scratch store
/// removed (the strict reading, a coordinator-level judgement: a run over a degraded recording
/// is never a pass); the detail says which live work was reused and every runtime warning and recording problem
/// by kind.
fn pipeline_check(json: &Value) -> Result<Check> {
    let mut pass = true;
    let mut parts = Vec::new();
    let sessions = json["speaker_models"]
        .as_array()
        .filter(|s| !s.is_empty())
        .context("m2_prod --in-person: no speaker_models placement")?;
    let mut placed = Vec::new();
    for s in sessions {
        let name = s["session"].as_str().unwrap_or("?");
        let on_cpu =
            s["kind"] == BACKEND && flag(s, "fully_on_requested", "speaker model placement")?;
        pass &= on_cpu;
        placed.push(format!("{name} fully on the CPU {on_cpu}"));
    }
    parts.push(format!("speaker models: {}", placed.join(", ")));
    for m in meetings(json)? {
        let name = name_of(m)?;
        let what = format!("meeting {name}");
        let mic_only = m["tracks"] == serde_json::json!(["Mic"]);
        let no_lock = m["echo_locks"] == 0;
        let cpu = m["final_backend"]["kind"] == BACKEND
            && m["live_backends"].as_array().is_some_and(|l| {
                !l.is_empty() && l.iter().all(|b| b["backend_info"]["kind"] == BACKEND)
            });
        let problems = uint(&m["problems"], "count", &what)?;
        let removed = flag(m, "scratch_removed", &what)?;
        let stopped = stopping_warnings(&m["runtime_events"], &what)?;
        // The strict reading (FAILING_RUNTIME_WARNINGS): a degraded recording never passes.
        pass &= mic_only && no_lock && cpu && problems == 0 && removed && stopped.is_empty();
        let stopped = if stopped.is_empty() {
            "none".to_owned()
        } else {
            stopped.join(", ")
        };
        parts.push(format!(
            "{name}: mic only {mic_only}, no echo lock {no_lock}, CPU {cpu}, stretches {}, \
             speaker windows {}, {} speakers, runtime events {}, stopping warnings {stopped}, \
             recording problems {problems} ({}), scratch removed {removed}",
            uses(m, "stretches", &what)?,
            uses(m, "speaker_windows", &what)?,
            uint(m, "speakers_found", &what)?,
            kinds(&m["runtime_events"], &what)?,
            kinds(&m["problems"]["kinds"], &what)?,
        ));
    }
    Ok(Check::new(PIPELINE_CHECK, pass, parts.join("; ")))
}

/// Turns `m2_prod --in-person`'s report into exactly one measurement per m10 threshold id
/// (`asr.wer_ami_sdm`, %) and the Checks: the informational DER, the WER scoring counts, the
/// informational alternative readings and the pipeline.
///
/// # Errors
/// A report that is not the in-person mode, lists anything but the expected entries, ran
/// another model or backend, or lacks a value or any field a Check reports.
pub fn evaluate(json: &Value, model: &str) -> Result<RunOutput> {
    if json["mode"] != "in_person" {
        bail!("m2_prod did not run its in-person mode");
    }
    if json["model"]["name"] != model {
        bail!(
            "m2_prod --in-person ran {}, not {model}",
            json["model"]["name"]
        );
    }
    let wer = only_entry(json, "metrics", WER_ID, model)?;
    let value = num(wer, "value", WER_ID)?;
    check_parameters(wer)?;
    check_totals(json, wer, value)?;
    let der = only_entry(json, "informational", DER_ID, model)?;
    let der_value = num(der, "value", DER_ID)?;
    let unsegmented = uint(wer, "unsegmented_words", WER_ID)?;
    let insertions = uint(wer, "unsegmented_insertions", WER_ID)?;
    let mut m = Measurement::value(WER_ID, value, "%");
    m.backend = Some(BACKEND.into());
    m.detail = Some(format!(
        "model {model}; tcORC-WER, collar 5 s; per-segment readings: {unsegmented} words \
         starting in no oracle segment, {insertions} insertions after normalising (see the \
         {SCORING_CHECK} check)"
    ));
    let der_detail = format!(
        "informational, not a threshold; {DER_SOURCE}: {der_value:.2}% over {:.0} s (missed \
         {:.1} s, false alarm {:.1} s, confusion {:.1} s; NIST collar {} s per side; {} lines \
         without a speaker); model {model} on the CPU",
        num(der, "total_s", DER_ID)?,
        num(der, "missed_s", DER_ID)?,
        num(der, "false_alarm_s", DER_ID)?,
        num(der, "confusion_s", DER_ID)?,
        num(der, "collar_per_side_s", DER_ID)?,
        uint(der, "lines_without_speaker", DER_ID)?,
    );
    Ok(RunOutput {
        measurements: vec![m],
        checks: vec![
            Check::new(DER_CHECK, true, der_detail),
            scoring_check(json, wer)?,
            alternatives_check(wer, value)?,
            word_timed_check(json, wer)?,
            pipeline_check(json)?,
        ],
    })
}

/// The Check of the release APK build (T10.6): `cargo xtask android build` with every check it
/// makes of the APK it wrote.
pub const APK_CHECK: &str = "APK build (cargo xtask android build)";
/// Deadline of the APK build Check: `android build` may run Gradle twice (each bounded by its
/// own hour), plus the checks after it.
pub const APK_CHECK_TIMEOUT: Duration = Duration::from_secs(150 * 60);
/// The lines `android build` prints once each of its APK checks has passed, by what they
/// check. A build that exits 0 without printing every one of them fails the Check, so a check
/// dropped from `android build` cannot pass unnoticed (the lines are pinned to android.rs by a
/// test).
pub const APK_MARKERS: [(&str, &str); 6] = [
    ("exact entries", "xtask android: the APK holds exactly "),
    (
        "backup off",
        "xtask android: the merged manifest turns backup off ",
    ),
    (
        "manifest allow-list",
        "xtask android: the merged manifest holds exactly ",
    ),
    ("JNI exports", "xtask android: the library exports all "),
    ("libc++", "xtask android: one libc++ "),
    ("path scan", "xtask android: none of the APK's "),
];
/// The messages `android build` (and the NDK lookup it uses) gives for a missing Android
/// toolchain; any of them in a failed build's output adds [`TOOLCHAIN_INSTALL`].
pub const TOOLCHAIN_SIGNS: [&str; 3] = [
    "ANDROID_HOME is not set",
    "JAVA_HOME is not set",
    "no Android NDK",
];
/// What to install when the Android toolchain is missing.
pub const TOOLCHAIN_INSTALL: &str = "the Android toolchain is missing: install Android Studio \
     with its SDK, the NDK (Side by side) and its JDK, set ANDROID_HOME and JAVA_HOME (GATE-05; \
     `cargo xtask doctor` lists what is missing; docs/android-build.md)";
/// The informational Check of a reachable emulator or device.
pub const DEVICE_CHECK: &str = "informational: emulator or device";
/// adb's file name in the SDK's `platform-tools`.
pub const ADB_EXE: &str = if cfg!(windows) { "adb.exe" } else { "adb" };
/// Deadline of `adb devices` (it starts adb's server when none runs).
pub const ADB_TIMEOUT: Duration = Duration::from_secs(60);

/// The command that runs the APK build through the built xtask executable `exe` (the running
/// one), never `cargo run`.
#[must_use]
pub fn apk_command(exe: &Path, root: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["android", "build"]).current_dir(root);
    cmd
}

/// What a detail says in place of build output that still names the build user or their home
/// folder after [`without_local_paths`] (or when no user-path matcher could be made).
pub const OUTPUT_NOT_QUOTED: &str = "its output names the build user or their home folder in a \
     form not replaced, so it is not quoted here (the committed report is public); run `cargo \
     xtask android build` to read it";

/// The spellings of `path` a tool may print: as given, with forward slashes, with doubled
/// backslashes, as an MSYS path (`/c/Users/...`) and as a `file:///` URL (`file:///C:/Users/...`).
fn path_spellings(path: &Path) -> Vec<String> {
    let native = path.display().to_string();
    if native.is_empty() {
        return Vec::new();
    }
    let forward = native.replace('\\', "/");
    let mut out = vec![
        native.replace('\\', "\\\\"),
        format!("file:///{forward}"),
        native.clone(),
        forward.clone(),
    ];
    let mut chars = forward.chars();
    if let (Some(drive), Some(':')) = (chars.next(), chars.next()) {
        out.push(format!("/{}{}", drive.to_ascii_lowercase(), chars.as_str()));
    }
    out
}

/// `text` with every ASCII-case-insensitive occurrence of `needle` replaced by `with`.
fn replace_ignoring_case(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    // ASCII folding keeps every byte offset, so offsets in `lower` are offsets in `text`.
    let lower = text.to_ascii_lowercase();
    let needle = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(i) = lower[from..].find(&needle) {
        let at = from + i;
        out.push_str(&text[from..at]);
        out.push_str(with);
        from = at + needle.len();
    }
    out.push_str(&text[from..]);
    out
}

/// `text` with the repository root and the home folder, in every spelling of
/// [`path_spellings`] and in any ASCII case, replaced by `<repo>` and `<home>`: the report is
/// committed, and the build user's folder names them.
#[must_use]
pub fn without_local_paths(text: &str, root: &Path, home: Option<&Path>) -> String {
    let mut text = text.to_owned();
    for spelling in path_spellings(root) {
        text = replace_ignoring_case(&text, &spelling, "<repo>");
    }
    if let Some(home) = home {
        for spelling in path_spellings(home) {
            text = replace_ignoring_case(&text, &spelling, "<home>");
        }
    }
    text
}

/// `text` for a committed detail: [`without_local_paths`], then refused ([`OUTPUT_NOT_QUOTED`])
/// when the case-folding user-path matcher of the APK's own path scan
/// (`bundle::paths::scan_bytes`) still finds the build user or their home folder, or when no
/// matcher could be made (`needles` `None`).
#[must_use]
pub fn quotable(text: &str, root: &Path, home: Option<&Path>, needles: Option<&Needles>) -> String {
    let text = without_local_paths(text, root, home);
    match needles {
        Some(n) if scan_bytes(Path::new("detail"), text.as_bytes(), n).is_none() => text,
        _ => OUTPUT_NOT_QUOTED.to_owned(),
    }
}

/// The APK build Check from the build's output (`None`: it could not start or ran past
/// [`APK_CHECK_TIMEOUT`]). Passes only on exit 0, both streams read to their end and every
/// [`APK_MARKERS`] line printed. Never a skip. Every quoted text goes through [`quotable`].
#[must_use]
pub fn apk_check(
    out: Option<CmdOutput>,
    root: &Path,
    home: Option<&Path>,
    needles: Option<&Needles>,
) -> Check {
    let Some(out) = out else {
        return Check::new(
            APK_CHECK,
            false,
            format!(
                "the APK build could not start or did not finish within the deadline ({} min)",
                APK_CHECK_TIMEOUT.as_secs() / 60
            ),
        );
    };
    if !out.success || !out.complete() {
        let mut detail = String::from("the APK build failed: ");
        if !out.complete() {
            detail.push_str("its output was not read to its end; ");
        }
        let text = format!("{}\n{}", out.stdout, out.stderr);
        if TOOLCHAIN_SIGNS.iter().any(|s| text.contains(s)) {
            detail.push_str(TOOLCHAIN_INSTALL);
            detail.push_str("; ");
        }
        // Replaced over the whole output first, so the tail never starts inside a path.
        let tail = super::m7::tail(&without_local_paths(&out.describe(), root, home));
        detail.push_str(&quotable(&tail, root, home, needles));
        return Check::new(APK_CHECK, false, detail);
    }
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for (what, marker) in APK_MARKERS {
        match out.stderr.lines().find(|l| l.starts_with(marker)) {
            Some(line) => found.push(format!(
                "{what}: {}",
                line.trim_start_matches("xtask android: ").trim()
            )),
            None => missing.push(what),
        }
    }
    if !missing.is_empty() {
        return Check::new(
            APK_CHECK,
            false,
            format!(
                "the APK build exited 0 but did not report these checks: {}",
                missing.join(", ")
            ),
        );
    }
    Check::new(
        APK_CHECK,
        true,
        quotable(&found.join("; "), root, home, needles),
    )
}

/// One line of `adb devices`, without its serial (a device's serial is not committed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdbDevice {
    /// The serial names an emulator (`emulator-<port>`).
    pub emulator: bool,
    /// adb's state is `device` (connected and authorised).
    pub ready: bool,
}

/// What the device Check says when adb's output holds no [`ADB_LIST_HEADER`].
pub const ADB_NO_LIST: &str = "adb did not answer (its output holds no list of devices)";

/// The header line before `adb devices`' list.
pub const ADB_LIST_HEADER: &str = "List of devices attached";

/// The devices `adb devices` lists: the lines after [`ADB_LIST_HEADER`]. `None` without the
/// header: adb did not answer with a list, which says nothing about devices.
#[must_use]
pub fn adb_devices(text: &str) -> Option<Vec<AdbDevice>> {
    let mut lines = text.lines();
    lines.find(|l| l.trim_end() == ADB_LIST_HEADER)?;
    let found = lines
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let serial = parts.next()?;
            let state = parts.next()?;
            Some(AdbDevice {
                emulator: serial.starts_with("emulator-"),
                ready: state == "device",
            })
        })
        .collect();
    Some(found)
}

/// What looking for an emulator or device found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdbProbe {
    /// No adb in the SDK (or no SDK).
    NoAdb,
    /// adb ran but gave no complete answer.
    Unanswered(String),
    /// adb's list.
    Listed(Vec<AdbDevice>),
}

/// adb under the SDK (`ANDROID_HOME`, else `ANDROID_SDK_ROOT`).
#[must_use]
pub fn adb_path(
    android_home: Option<std::ffi::OsString>,
    sdk_root: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let sdk = android_home.or(sdk_root)?;
    Some(PathBuf::from(sdk).join("platform-tools").join(ADB_EXE))
}

/// Runs `adb devices` when adb exists.
///
/// When no adb server is running, `adb devices` starts one, and that server outlives this run
/// (it is adb's own long-lived daemon, used by Android Studio and any later `adb` call). The
/// command is deliberately not run in a job object: closing the job would kill a server other
/// tools may be using, and the probe gates nothing. `run_with_timeout` bounds the wait, and a
/// server holding the output pipe open shows as output not read to its end, reported as no
/// answer.
fn probe_adb() -> AdbProbe {
    let Some(adb) = adb_path(
        std::env::var_os("ANDROID_HOME"),
        std::env::var_os("ANDROID_SDK_ROOT"),
    )
    .filter(|p| p.is_file()) else {
        return AdbProbe::NoAdb;
    };
    let mut cmd = std::process::Command::new(adb);
    cmd.arg("devices");
    match run_with_timeout(&mut cmd, ADB_TIMEOUT) {
        None => AdbProbe::Unanswered("adb devices did not finish within the deadline".into()),
        Some(out) if !out.success => {
            AdbProbe::Unanswered(format!("adb devices failed ({})", out.status_text()))
        }
        Some(out) if !out.stdout_complete => {
            AdbProbe::Unanswered("adb devices' output was not read to its end".into())
        }
        Some(out) => adb_devices(&out.stdout).map_or_else(
            || AdbProbe::Unanswered(ADB_NO_LIST.into()),
            AdbProbe::Listed,
        ),
    }
}

/// The informational device Check: always a pass, counts only (no serial). Nothing is run on a
/// device: the app's checks there need a tap.
#[must_use]
pub fn device_check(probe: &AdbProbe) -> Check {
    let detail = match probe {
        AdbProbe::NoAdb => "no emulator (no adb in the Android SDK); not gated".to_owned(),
        AdbProbe::Unanswered(why) => {
            format!("{why}; whether an emulator or device is reachable is not known; not gated")
        }
        AdbProbe::Listed(found) if found.is_empty() => {
            "no emulator or device reachable through adb; not gated".to_owned()
        }
        AdbProbe::Listed(found) => {
            let emulators = found.iter().filter(|d| d.emulator && d.ready).count();
            let devices = found.iter().filter(|d| !d.emulator && d.ready).count();
            let not_ready = found.iter().filter(|d| !d.ready).count();
            format!(
                "reachable through adb: {emulators} emulator(s), {devices} device(s), \
                 {not_ready} not ready; nothing was run on them (the app's checks there need a \
                 tap); not gated"
            )
        }
    };
    Check::new(DEVICE_CHECK, true, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wer_counts(wer: f64, s: u64, d: u64, i: u64, n: u64) -> Value {
        json!({"wer_percent": wer, "substitutions": s, "deletions": d, "insertions": i,
               "ref_words": n})
    }

    fn sample(model: &str) -> Value {
        let meeting = |name: &str| {
            json!({
                "meeting": name,
                "tracks": ["Mic"],
                "echo_locks": 0,
                "live_backends": [{"track": "Mic", "backend_info": {"kind": "cpu"}}],
                "final_backend": {"kind": "cpu"},
                "runtime_events": {"Warning.SleepNotPrevented": 1},
                "problems": {"count": 0, "kinds": {}},
                "stretches": [{"track": "Mic", "use": "reused"}],
                "speaker_windows": [{"track": "Mic", "use": "reused", "windows": 9,
                                     "stopped_early": true}],
                "speakers_found": 4,
                "post_warnings": {"count": 2, "kinds": {"RepetitionDropped": 2}},
                "scratch_removed": true,
                "score": wer_counts(30.0, 10, 10, 10, 100),
                "per_segment_score": wer_counts(31.0, 10, 11, 10, 100),
                "outside_segments": {"ref_words": 3, "deletions": 3},
                "hypothesis_words": 95,
                "hypothesis_segments": 90,
                "joined_segments": 2,
                "hypothesis_tokens": 93,
                "placed_words": 89,
                "unsegmented_words": 6,
                "unsegmented_insertions": 5,
                "multi_segment_words": 4,
                "extra_placements": 4,
                "tie_decided_words": 3,
            })
        };
        let mut j = json!({
            "mode": "in_person",
            "selected_backend": "cpu",
            "model": {"name": model},
            "speaker_models": [
                {"session": "segmentation", "kind": "cpu", "fully_on_requested": true},
                {"session": "embedding", "kind": "cpu", "fully_on_requested": true},
            ],
            "meetings": [meeting("IS1009a"), meeting("ES2004a")],
            "metrics": [{
                "id": WER_ID, "value": 30.0, "unit": "%", "backend": "cpu", "model": model,
                "collar_s": 5.0, "informational_collars_s": [0.0, 1.0], "meeteval": "0.4.3",
                "reference_word_timing": "character_based",
                "hypothesis_word_timing": "character_based_points",
                "reference_sort": "segment", "hypothesis_sort": "segment",
                "score": wer_counts(30.0, 20, 20, 20, 200),
                "outside_segments": {"ref_words": 6, "deletions": 6},
                "hypothesis_words": 190,
                "hypothesis_segments": 180,
                "joined_segments": 4,
                "hypothesis_tokens": 186,
                "placed_words": 178,
                "unsegmented_words": 12,
                "unsegmented_insertions": 10,
                "multi_segment_words": 8,
                "extra_placements": 8,
                "tie_decided_words": 6,
                "alternatives": {
                    "tcorc_collar_0": wer_counts(45.0, 30, 40, 20, 200),
                    "tcorc_collar_1": wer_counts(33.0, 22, 24, 20, 200),
                    "per_segment_earlier_tie": wer_counts(31.0, 20, 22, 20, 200),
                    "every_placement_unsegmented_unscored": wer_counts(27.5, 20, 20, 15, 200),
                    "every_placement": wer_counts(32.5, 20, 20, 25, 200),
                    "unsegmented_unscored": wer_counts(26.0, 20, 22, 10, 200),
                    "ties_to_later_start": wer_counts(31.0, 21, 21, 20, 200),
                    "any_overlap": wer_counts(29.0, 20, 18, 20, 200),
                },
            }],
            "informational": [{
                "id": DER_ID, "value": 24.0, "unit": "%", "backend": "cpu", "model": model,
                "total_s": 1000.0, "missed_s": 100.0, "false_alarm_s": 40.0,
                "confusion_s": 100.0, "collar_per_side_s": 0.25, "lines_without_speaker": 0,
            }],
        });
        // Outside `json!`, whose recursion limit the sample already nears.
        j["metrics"][0]["collar_diagnostic"] =
            json!({"correct_at_gated": 160, "outside_at_0": 80, "outside_at_1": 20});
        j["metrics"][0]["joins_across_reference_boundaries"] = json!(2);
        for m in j["meetings"].as_array_mut().unwrap() {
            m["collar_diagnostic"] =
                json!({"correct_at_gated": 80, "outside_at_0": 40, "outside_at_1": 10});
            m["joins_across_reference_boundaries"] = json!(1);
            m["tcorc_collar_0"] = wer_counts(45.0, 15, 20, 10, 100);
            m["tcorc_collar_1"] = wer_counts(33.0, 11, 12, 10, 100);
            m["word_timed"] = json!({
                "tcorc_collar_0": wer_counts(37.0, 12, 15, 10, 100),
                "tcorc_collar_1": wer_counts(33.0, 11, 12, 10, 100),
                "tcorc_collar_5": wer_counts(30.0, 10, 10, 10, 100),
                "reference_segments": 90, "joined_reference_segments": 2,
                "multi_token_reference_segments": 3,
            });
        }
        let metric = &mut j["metrics"][0];
        metric["word_timed_collars_s"] = json!([0.0, 1.0, 5.0]);
        metric["word_timed_reference_times"] = json!("ami_words");
        metric["word_timed"] = json!({
            "tcorc_collar_0": wer_counts(37.0, 24, 30, 20, 200),
            "tcorc_collar_1": wer_counts(33.0, 22, 24, 20, 200),
            "tcorc_collar_5": wer_counts(30.0, 20, 20, 20, 200),
            "reference_segments": 180, "joined_reference_segments": 4,
            "multi_token_reference_segments": 6,
        });
        j
    }

    fn ctx(root: &Path) -> Ctx<'_> {
        Ctx {
            root,
            milestone: "m10",
            backend: None,
        }
    }

    fn check<'a>(out: &'a RunOutput, name: &str) -> &'a Check {
        out.checks.iter().find(|c| c.name == name).unwrap()
    }

    #[test]
    fn m10_measures_parakeet_tdt_0_6b_v2_the_first_rung_of_the_cpu_english_ladder() {
        // The owner's decision (2026-11-29): a PLAN D22 default, so it is the CPU English
        // ladder's first model in the manifest.
        assert_eq!(M10_MODEL, Some("parakeet-tdt-0.6b-v2"));
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let manifest =
            crate::manifest::Manifest::load(&crate::models::manifest_path(root)).unwrap();
        let ladder = manifest
            .ladders
            .iter()
            .find(|l| l.backend == "cpu" && l.scope == "english")
            .unwrap();
        assert_eq!(ladder.models.first().map(String::as_str), M10_MODEL);
    }

    #[test]
    fn m10_runner_refuses_while_no_model_is_set() {
        let e = model_to_measure(None).unwrap_err().to_string();
        assert!(e.contains("no model set"), "{e}");
        assert_eq!(model_to_measure(Some("a-model")).unwrap(), "a-model");
        // The whole runner refuses before building or reading anything: the root does not exist.
        let missing = Path::new("this-folder-does-not-exist-m10");
        let e = run_with(&ctx(missing), None).unwrap_err().to_string();
        assert_eq!(e, MODEL_UNDECIDED);
        assert!(super::super::runner_for("m10").is_ok());
    }

    #[test]
    fn m10_measures_only_on_the_cpu() {
        assert_eq!(select_backend(None).unwrap(), "cpu");
        assert_eq!(select_backend(Some("cpu")).unwrap(), "cpu");
        for other in ["cuda", "vulkan", "qnn"] {
            assert!(select_backend(Some(other)).is_err(), "{other}");
        }
    }

    #[test]
    fn m10_spawns_the_built_m2_prod_executable_in_person_with_the_named_model() {
        // The executable cargo's JSON names is what runs, never `cargo run`.
        let exe = Path::new("built")
            .join("release")
            .join("examples")
            .join("m2_prod.exe");
        let message = json!({
            "reason": "compiler-artifact",
            "target": {"name": "m2_prod"},
            "executable": exe,
        });
        let other = json!({"reason": "compiler-artifact", "target": {"name": "xtask"},
                           "executable": "other.exe"});
        let messages = format!("{other}\n{message}\n");
        let found = prod_executable(&messages).unwrap();
        assert_eq!(found, exe);
        let cmd = in_person_command(
            &found,
            Path::new("r"),
            "a-model",
            Path::new("m"),
            Path::new("f"),
        );
        assert_eq!(Path::new(cmd.get_program()), exe.as_path());
        assert_eq!(cmd.get_current_dir(), Some(Path::new("r")));
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "r",
                "--in-person",
                "--model",
                "a-model",
                "--backend",
                "cpu",
                "--models",
                "m",
                "--fixtures",
                "f"
            ]
        );
        assert!(prod_build_args("cpu").iter().any(|a| a == "build"));
        assert!(!prod_build_args("cpu").iter().any(|a| a == "run"));
    }

    #[test]
    fn m10_evaluate_emits_exactly_the_m10_threshold_ids_and_units() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let all = crate::thresholds::load(&crate::thresholds::path_in(root)).unwrap();
        let selected = super::super::select(&all, "m10");
        assert!(!selected.is_empty());
        let out = evaluate(&sample("a-model"), "a-model").unwrap();
        let ids: Vec<&str> = out.measurements.iter().map(|m| m.id.as_str()).collect();
        let want: Vec<&str> = selected.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, want);
        for t in &selected {
            let m = out.measurements.iter().find(|m| m.id == t.id).unwrap();
            assert_eq!(m.unit, t.unit, "{}", t.id);
        }
        assert_eq!(out.measurements[0].value, Some(30.0));
        assert_eq!(out.measurements[0].backend.as_deref(), Some("cpu"));
        // The framework finds no missing, extra or unit-mismatched measurement.
        let rows = super::super::evaluate(&selected, &out.measurements);
        assert_eq!(rows.len(), selected.len(), "{rows:?}");
        assert!(rows.iter().all(|r| r.pass), "{rows:?}");
        // The DER is a Check, never a measurement, it always passes (informational) and it
        // says where it comes from.
        let der = check(&out, DER_CHECK);
        assert!(der.pass);
        let detail = der.detail.as_deref().unwrap();
        assert!(
            detail.contains("informational") && detail.contains("24.00%"),
            "{detail}"
        );
        assert!(detail.contains(DER_SOURCE), "{detail}");
        assert!(out.measurements.iter().all(|m| m.id != DER_ID));
        assert_ne!(DER_ID, "dia.der_ami_sdm");
        assert!(check(&out, PIPELINE_CHECK).pass);
    }

    #[test]
    fn m10_scoring_and_alternatives_reach_the_summary_as_checks() {
        let out = evaluate(&sample("a-model"), "a-model").unwrap();
        let scoring = check(&out, SCORING_CHECK);
        let d = scoring.detail.as_deref().unwrap();
        assert!(d.starts_with("tcORC-WER (meeteval 0.4.3"), "{d}");
        for want in [
            "the metric chosen by the owner and its collar by the coordinator under the \
             owner's delegation, both after measuring",
            "collar 5 s",
            "word timing reference character_based and hypothesis character_based_points",
            "sorting reference segment and hypothesis segment",
        ] {
            assert!(d.contains(want), "{want} missing from {d}");
        }
        for want in [
            "IS1009a: tcORC-WER 30.00% (S 10, D 10, I 10, N 100)",
            "95 hypothesis words in 90 segments (2 joined by the normaliser, 1 of them across a \
             reference segment boundary), 93 tokens",
            "outside segments 3 words (3 deletions)",
            "per-segment readings: 89 in one segment, 6 in no segment (5 insertions after \
             normalising), 4 in two or more segments (4 segments not given them, 3 placed by \
             the tie-break)",
            "post warnings 2 (RepetitionDropped 2)",
            "total: tcORC-WER 30.00% (S 20, D 20, I 20, N 200)",
            "190 hypothesis words in 180 segments (4 joined by the normaliser, 2 of them across a reference segment boundary)",
            "178 in one segment, 12 in no segment (10 insertions after normalising), 8 in two \
             or more segments (8 segments not given them, 6 placed by the tie-break)",
        ] {
            assert!(d.contains(want), "{want} missing from {d}");
        }
        let alt = check(&out, ALTERNATIVES_CHECK);
        assert!(alt.pass);
        let d = alt.detail.as_deref().unwrap();
        assert!(
            d.starts_with("informational readings not chosen, never the gated value (30.00%,"),
            "{d}"
        );
        for want in [
            "(T10.6c) 27.50% (S 20, D 20, I 15, N 200)",
            "insertions (T10.6a's first rule) 31.00% (S 20, D 22, I 20, N 200)",
            "5 s collar chosen after measuring",
            "tcORC-WER at collar 0 s 45.00% (S 30, D 40, I 20, N 200)",
            "tcORC-WER at collar 1 s 33.00% (S 22, D 24, I 20, N 200)",
            "of 160 words correct at 5 s, 80 fall outside their character-estimated reference \
             interval at 0 s and 20 are 1 s or more outside it",
            "every placement, words in no segment as insertions 32.50%",
            "each word once, words in no segment unscored 26.00%",
            "ties to the segment that started later 31.00% (S 21, D 21, I 20, N 200)",
            "membership by any overlap, words overlapping no segment as insertions 29.00% \
             (S 20, D 18, I 20, N 200)",
        ] {
            assert!(d.contains(want), "{want} missing from {d}");
        }
        // The gated measurement is the gated value, never an alternative.
        assert_eq!(out.measurements[0].value, Some(30.0));
        // Checks are kept in the committed summary; a measurement's detail is not.
        let report = super::super::build_report(
            "m10",
            "t".into(),
            "h".into(),
            "c".into(),
            None,
            Vec::new(),
            out.checks.clone(),
        );
        let short = serde_json::to_string(&super::super::summary(&report)).unwrap();
        assert!(
            short.contains("6 in no segment (5 insertions after normalising)"),
            "{short}"
        );
        assert!(short.contains("3 placed by the tie-break"), "{short}");
        assert!(short.contains("29.00%"), "{short}");
    }

    #[test]
    fn m10_evaluate_fails_when_a_reported_field_is_missing() {
        let good = sample("a-model");
        assert!(evaluate(&good, "a-model").is_ok());
        for key in [
            "hypothesis_words",
            "hypothesis_segments",
            "joined_segments",
            "hypothesis_tokens",
            "placed_words",
            "unsegmented_words",
            "unsegmented_insertions",
            "multi_segment_words",
            "extra_placements",
            "tie_decided_words",
            "score",
            "outside_segments",
            "alternatives",
        ] {
            let mut j = good.clone();
            j["metrics"][0].as_object_mut().unwrap().remove(key);
            assert!(evaluate(&j, "a-model").is_err(), "metric without {key}");
        }
        for key in [
            "score",
            "per_segment_score",
            "outside_segments",
            "hypothesis_words",
            "hypothesis_segments",
            "joined_segments",
            "hypothesis_tokens",
            "placed_words",
            "unsegmented_words",
            "unsegmented_insertions",
            "multi_segment_words",
            "extra_placements",
            "tie_decided_words",
            "post_warnings",
            "runtime_events",
            "problems",
            "stretches",
            "speaker_windows",
            "speakers_found",
            "scratch_removed",
        ] {
            let mut j = good.clone();
            j["meetings"][1].as_object_mut().unwrap().remove(key);
            assert!(evaluate(&j, "a-model").is_err(), "meeting without {key}");
        }
        for key in [
            "tcorc_collar_0",
            "tcorc_collar_1",
            "per_segment_earlier_tie",
            "every_placement_unsegmented_unscored",
            "every_placement",
            "unsegmented_unscored",
            "ties_to_later_start",
            "any_overlap",
        ] {
            let mut j = good.clone();
            j["metrics"][0]["alternatives"]
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(
                evaluate(&j, "a-model").is_err(),
                "alternatives without {key}"
            );
        }
        let mut j = good.clone();
        j.as_object_mut().unwrap().remove("speaker_models");
        assert!(evaluate(&j, "a-model").is_err());
    }

    #[test]
    fn m10_evaluate_refuses_another_model_backend_or_extra_entries() {
        let good = sample("a-model");
        assert!(evaluate(&good, "another-model").is_err());
        let mut j = good.clone();
        j["mode"] = json!("m2");
        assert!(evaluate(&j, "a-model").is_err());
        let mut j = good.clone();
        j["metrics"][0]["backend"] = json!("cuda");
        assert!(evaluate(&j, "a-model").is_err());
        let mut j = good.clone();
        j["metrics"][0]["model"] = json!("another-model");
        assert!(evaluate(&j, "a-model").is_err());
        let mut j = good.clone();
        j["metrics"][0]["unit"] = json!("ratio");
        assert!(evaluate(&j, "a-model").is_err());
        let mut j = good.clone();
        j["metrics"][0]["value"] = json!(null);
        assert!(evaluate(&j, "a-model").is_err());
        let mut j = good.clone();
        j["metrics"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "extra"}));
        assert!(evaluate(&j, "a-model").is_err());
        let mut j = good.clone();
        j["informational"] = json!([]);
        assert!(evaluate(&j, "a-model").is_err());
        let mut j = good.clone();
        j["informational"][0]["total_s"] = json!(null);
        assert!(evaluate(&j, "a-model").is_err());
    }

    #[test]
    fn m10_pipeline_check_shows_reuse_and_problems_and_fails_off_the_in_person_cpu_path() {
        let pipeline = |f: &dyn Fn(&mut Value)| {
            let mut j = sample("a-model");
            f(&mut j);
            let out = evaluate(&j, "a-model").unwrap();
            check(&out, PIPELINE_CHECK).clone()
        };
        let ok = pipeline(&|_| {});
        assert!(ok.pass);
        let d = ok.detail.unwrap();
        for want in [
            "speaker models: segmentation fully on the CPU true, embedding fully on the CPU true",
            "stretches reused",
            "speaker windows reused (stopped early)",
            "runtime events Warning.SleepNotPrevented 1",
            "stopping warnings none",
            "recording problems 0 (none)",
            "scratch removed true",
        ] {
            assert!(d.contains(want), "{want} missing from {d}");
        }
        let shown = pipeline(&|j| {
            j["meetings"][0]["stretches"][0]["use"] = json!("transcribed");
            j["meetings"][0]["problems"] = json!({"count": 1, "kinds": {"RecordingGap": 1}});
        });
        let d = shown.detail.unwrap();
        assert!(d.contains("stretches transcribed"), "{d}");
        assert!(d.contains("recording problems 1 (RecordingGap 1)"), "{d}");
        assert!(!pipeline(&|j| j["meetings"][1]["tracks"] = json!(["Mic", "Reference"])).pass);
        assert!(!pipeline(&|j| j["meetings"][0]["echo_locks"] = json!(1)).pass);
        assert!(!pipeline(&|j| j["meetings"][0]["final_backend"]["kind"] = json!("cuda")).pass);
        assert!(!pipeline(&|j| j["meetings"][0]["live_backends"] = json!([])).pass);
        assert!(!pipeline(&|j| j["speaker_models"][1]["fully_on_requested"] = json!(false)).pass);
        assert!(!pipeline(&|j| j["speaker_models"][0]["kind"] = json!("cuda")).pass);
        let mut j = sample("a-model");
        j["meetings"] = json!([]);
        assert!(evaluate(&j, "a-model").is_err());
    }

    #[test]
    fn m10_evaluate_recomputes_the_gated_value_and_its_totals() {
        let good = sample("a-model");
        assert!(evaluate(&good, "a-model").is_ok());
        let fails = |f: &dyn Fn(&mut Value)| {
            let mut j = good.clone();
            f(&mut j);
            evaluate(&j, "a-model").is_err()
        };
        // A gated value its own counts do not give.
        assert!(fails(&|j| j["metrics"][0]["value"] = json!(31.5)));
        // Total counts that are not the meetings' sum (the value still matches the total).
        assert!(fails(&|j| {
            j["metrics"][0]["score"] = wer_counts(30.5, 20, 20, 21, 200);
            j["metrics"][0]["value"] = json!(30.5);
        }));
        // A meeting whose WER does not match its counts.
        assert!(fails(
            &|j| j["meetings"][1]["score"]["wer_percent"] = json!(29.0)
        ));
        // A total of reported words that is not the meetings' sum (kept consistent with
        // itself where a key takes part in the each-word-once rule).
        for key in ["multi_segment_words", "extra_placements"] {
            assert!(fails(&|j| j["metrics"][0][key] = json!(99)), "{key}");
        }
        assert!(fails(&|j| {
            j["metrics"][0]["hypothesis_words"] = json!(191);
            j["metrics"][0]["placed_words"] = json!(179);
        }));
    }

    #[test]
    fn m10_evaluate_requires_every_scoring_parameter_at_its_pin() {
        let good = sample("a-model");
        assert!(evaluate(&good, "a-model").is_ok());
        let fails = |f: &dyn Fn(&mut Value)| {
            let mut j = good.clone();
            f(&mut j);
            evaluate(&j, "a-model").is_err()
        };
        // A collar diagnostic that is missing, inconsistent or not the meetings' sum.
        assert!(fails(&|j| {
            j["metrics"][0]
                .as_object_mut()
                .unwrap()
                .remove("collar_diagnostic");
        }));
        assert!(fails(&|j| {
            j["meetings"][1]
                .as_object_mut()
                .unwrap()
                .remove("collar_diagnostic");
        }));
        assert!(fails(
            &|j| j["metrics"][0]["collar_diagnostic"]["outside_at_1"] = json!(90)
        ));
        assert!(fails(
            &|j| j["meetings"][0]["collar_diagnostic"]["outside_at_0"] = json!(81)
        ));
        assert!(fails(
            &|j| j["metrics"][0]["collar_diagnostic"]["correct_at_gated"] = json!(161)
        ));
        // Correct words that are not N - S - D, with the meetings' sum kept.
        assert!(fails(&|j| {
            j["meetings"][0]["collar_diagnostic"]["correct_at_gated"] = json!(79);
            j["meetings"][1]["collar_diagnostic"]["correct_at_gated"] = json!(81);
        }));
        // A wrong or missing collar.
        assert!(fails(&|j| j["metrics"][0]["collar_s"] = json!(1.0)));
        assert!(fails(&|j| j["metrics"][0]["collar_s"] = json!("5")));
        assert!(fails(&|j| {
            j["metrics"][0].as_object_mut().unwrap().remove("collar_s");
        }));
        // Wrong or missing informational collars.
        assert!(fails(
            &|j| j["metrics"][0]["informational_collars_s"] = json!([0.0, 2.0])
        ));
        assert!(fails(
            &|j| j["metrics"][0]["informational_collars_s"] = json!([0.0])
        ));
        assert!(fails(&|j| {
            j["metrics"][0]
                .as_object_mut()
                .unwrap()
                .remove("informational_collars_s");
        }));
        // Every other parameter: wrong, and missing.
        for (key, _) in SCORING_PARAMETERS {
            assert!(
                fails(&|j| j["metrics"][0][key] = json!("other")),
                "{key} wrong"
            );
            assert!(
                fails(&|j| {
                    j["metrics"][0].as_object_mut().unwrap().remove(key);
                }),
                "{key} missing"
            );
        }
    }

    #[test]
    fn m10_evaluate_requires_collar_readings_monotone_and_summed() {
        let good = sample("a-model");
        assert!(evaluate(&good, "a-model").is_ok());
        let fails = |f: &dyn Fn(&mut Value)| {
            let mut j = good.clone();
            f(&mut j);
            evaluate(&j, "a-model").is_err()
        };
        // A swapped pair in total (0 s better than 1 s), the sums kept consistent.
        assert!(fails(&|j| {
            j["metrics"][0]["alternatives"]["tcorc_collar_0"] = wer_counts(33.0, 22, 24, 20, 200);
            j["metrics"][0]["alternatives"]["tcorc_collar_1"] = wer_counts(45.0, 30, 40, 20, 200);
            for m in j["meetings"].as_array_mut().unwrap() {
                m["tcorc_collar_0"] = wer_counts(33.0, 11, 12, 10, 100);
                m["tcorc_collar_1"] = wer_counts(45.0, 15, 20, 10, 100);
            }
        }));
        // One meeting's 1 s reading better than its gated one.
        assert!(fails(&|j| {
            j["meetings"][0]["tcorc_collar_1"] = wer_counts(25.0, 5, 10, 10, 100);
            j["meetings"][1]["tcorc_collar_1"] = wer_counts(41.0, 17, 14, 10, 100);
        }));
        // Totals that are not the meetings' sums, a missing per-meeting reading, and a
        // per-meeting WER that is not its counts'.
        assert!(fails(
            &|j| j["meetings"][0]["tcorc_collar_0"] = wer_counts(46.0, 16, 20, 10, 100)
        ));
        assert!(fails(&|j| {
            j["meetings"][1]
                .as_object_mut()
                .unwrap()
                .remove("tcorc_collar_1");
        }));
        assert!(fails(
            &|j| j["meetings"][1]["tcorc_collar_0"]["wer_percent"] = json!(44.0)
        ));
        // A per-meeting reading over other reference words than that meeting's gated N.
        assert!(fails(&|j| {
            j["meetings"][0]["tcorc_collar_1"] = wer_counts(30.0, 11, 12, 10, 110);
            j["meetings"][1]["tcorc_collar_1"] = wer_counts(36.0, 11, 12, 10, 90);
        }));
        // The counts reach the scoring Check per meeting.
        let out = evaluate(&good, "a-model").unwrap();
        let d = check(&out, SCORING_CHECK).detail.clone().unwrap();
        assert!(
            d.contains(
                "informational tcORC-WER at collar 0 s 45.00% (S 15, D 20, I 10, N 100) \
                        and at 1 s 33.00% (S 11, D 12, I 10, N 100)"
            ),
            "{d}"
        );
        assert!(
            d.contains("1 of them across a reference segment boundary"),
            "{d}"
        );
    }

    #[test]
    fn m10_spec_parameter_table_matches_the_pins() {
        // docs/m10-scoring.md's "Pinned parameters" table, row by row, against the pins.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let spec = std::fs::read_to_string(root.join("docs/m10-scoring.md")).unwrap();
        let section = spec
            .split("## Pinned parameters")
            .nth(1)
            .and_then(|rest| rest.split("\n## ").next())
            .expect("a Pinned parameters section");
        let rows: Vec<(String, String)> = section
            .lines()
            .filter_map(|l| {
                let cells: Vec<&str> = l.split('|').map(str::trim).collect();
                let key = cells.get(1)?.strip_prefix('`')?.strip_suffix('`')?;
                Some((key.to_owned(), cells.get(2)?.to_string()))
            })
            .collect();
        let mut want = vec![
            ("collar_s".to_owned(), format!("{COLLAR_S:.1}")),
            (
                "informational_collars_s".to_owned(),
                format!(
                    "[{:.1}, {:.1}]",
                    INFORMATIONAL_COLLARS_S[0], INFORMATIONAL_COLLARS_S[1]
                ),
            ),
        ];
        want.extend(
            SCORING_PARAMETERS
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        want.push((
            "word_timed_collars_s".to_owned(),
            format!(
                "[{:.1}, {:.1}, {:.1}]",
                WORD_TIMED_COLLARS_S[0], WORD_TIMED_COLLARS_S[1], WORD_TIMED_COLLARS_S[2]
            ),
        ));
        want.extend(
            WORD_TIMED_PARAMETERS
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        assert_eq!(rows, want);
    }

    #[test]
    fn m10_check_text_prints_the_reported_parameters_never_a_literal() {
        // Called directly, past `check_parameters`, with values other than the pins: the text
        // shows what was reported.
        let mut wer = sample("a-model")["metrics"][0].clone();
        wer["collar_s"] = json!(2.5);
        wer["informational_collars_s"] = json!([0.25, 0.75]);
        wer["reference_word_timing"] = json!("equidistant_intervals");
        wer["hypothesis_sort"] = json!("word");
        let rule = scoring_rule(&wer).unwrap();
        assert!(rule.contains("collar 2.5 s"), "{rule}");
        assert!(
            rule.contains("word timing reference equidistant_intervals"),
            "{rule}"
        );
        assert!(rule.contains("hypothesis word (meeteval's"), "{rule}");
        assert!(!rule.contains("collar 5 s"), "{rule}");
        let alt = alternatives_check(&wer, 30.0).unwrap().detail.unwrap();
        assert!(alt.contains("at the 2.5 s collar"), "{alt}");
        assert!(
            alt.contains("collar 0.25 s") && alt.contains("collar 0.75 s"),
            "{alt}"
        );
        assert!(alt.contains("words correct at 2.5 s"), "{alt}");
        assert!(
            !alt.contains("the 5 s collar") && !alt.contains("collar 0 s"),
            "{alt}"
        );
    }

    #[test]
    fn m10_evaluate_counts_each_hypothesis_word_exactly_once() {
        let good = sample("a-model");
        let fails = |f: &dyn Fn(&mut Value)| {
            let mut j = good.clone();
            f(&mut j);
            evaluate(&j, "a-model").is_err()
        };
        // A meeting whose words in one segment and in no segment do not make up its words.
        assert!(fails(&|j| j["meetings"][0]["placed_words"] = json!(90)));
        assert!(fails(&|j| j["meetings"][1]["hypothesis_words"] = json!(94)));
        // The same in total, with the meetings' sums still matching each key.
        assert!(fails(&|j| {
            for m in j["meetings"].as_array_mut().unwrap() {
                m["placed_words"] = json!(90);
            }
            j["metrics"][0]["placed_words"] = json!(180);
        }));
        // A word in no segment that the gated counts do not hold as an insertion: each word
        // once with them unscored must be the gated reading less exactly those insertions.
        assert!(fails(&|j| {
            j["metrics"][0]["alternatives"]["unsegmented_unscored"] =
                wer_counts(30.0, 20, 20, 20, 200);
        }));
        // The insertions are the reported normalised count (10), not the raw words in no
        // segment (12): claiming every raw word as an insertion breaks the agreement.
        assert!(fails(&|j| {
            j["metrics"][0]["unsegmented_insertions"] = json!(12);
            j["meetings"][0]["unsegmented_insertions"] = json!(6);
            j["meetings"][1]["unsegmented_insertions"] = json!(6);
        }));
        // Every placement must differ from its unscored form by the same insertions.
        assert!(fails(&|j| {
            j["metrics"][0]["alternatives"]["every_placement"] = wer_counts(33.5, 20, 20, 27, 200);
        }));
        // Every reading scores the same reference words.
        assert!(fails(&|j| {
            j["metrics"][0]["alternatives"]["every_placement_unsegmented_unscored"] =
                wer_counts(100.0 * 55.0 / 210.0, 20, 20, 15, 210);
            j["metrics"][0]["alternatives"]["every_placement"] =
                wer_counts(100.0 * 65.0 / 210.0, 20, 20, 25, 210);
        }));
        // The per-segment reading must be the meetings' sum.
        assert!(fails(&|j| {
            j["meetings"][0]["per_segment_score"] = wer_counts(32.0, 11, 11, 10, 100);
        }));
        for key in [
            "tcorc_collar_0",
            "tcorc_collar_1",
            "per_segment_earlier_tie",
            "ties_to_later_start",
            "any_overlap",
        ] {
            assert!(
                fails(&|j| {
                    j["metrics"][0]["alternatives"][key] =
                        wer_counts(100.0 * 60.0 / 210.0, 20, 20, 20, 210);
                }),
                "{key} with another N"
            );
            // An alternative whose WER is not its counts'.
            assert!(
                fails(&|j| j["metrics"][0]["alternatives"][key]["wer_percent"] = json!(99.0)),
                "{key} WER"
            );
        }
        assert!(fails(&|j| {
            j["metrics"][0]["alternatives"]["unsegmented_unscored"]["wer_percent"] = json!(24.0);
        }));
        assert!(fails(
            &|j| j["metrics"][0]["outside_segments"]["ref_words"] = json!(7)
        ));
        // Exactly the pinned SDM meetings, in order.
        assert!(fails(&|j| j["meetings"][1]["meeting"] = json!("ES2003a")));
        assert!(fails(&|j| {
            j["meetings"].as_array_mut().unwrap().swap(0, 1);
        }));
        assert!(fails(&|j| {
            j["meetings"].as_array_mut().unwrap().pop();
        }));
        assert!(fails(&|j| {
            let extra = j["meetings"][0].clone();
            j["meetings"].as_array_mut().unwrap().push(extra);
        }));
        assert_eq!(crate::ami_refs::AMI_MEETINGS, ["IS1009a", "ES2004a"]);
    }

    #[test]
    fn m10_pipeline_check_fails_on_a_degraded_recording() {
        let passes = |f: &dyn Fn(&mut Value)| {
            let mut j = sample("a-model");
            f(&mut j);
            check(&evaluate(&j, "a-model").unwrap(), PIPELINE_CHECK).pass
        };
        assert!(passes(&|_| {}));
        // A recording problem.
        assert!(!passes(&|j| {
            j["meetings"][0]["problems"] = json!({"count": 1, "kinds": {"RecordingGap": 1}});
        }));
        // Every warning that says a live worker or the recording stopped.
        for kind in FAILING_RUNTIME_WARNINGS {
            assert!(
                !passes(&|j| j["meetings"][1]["runtime_events"][kind] = json!(1)),
                "{kind}"
            );
        }
        // A warning outside the list is shown, never failed.
        assert!(passes(
            &|j| j["meetings"][1]["runtime_events"]["Warning.RawMicRefused"] = json!(1)
        ));
        // A scratch store left behind.
        assert!(!passes(
            &|j| j["meetings"][0]["scratch_removed"] = json!(false)
        ));
        let mut j = sample("a-model");
        j["meetings"][0]["runtime_events"]["Warning.TrackEnded"] = json!(2);
        let d = check(&evaluate(&j, "a-model").unwrap(), PIPELINE_CHECK)
            .detail
            .clone()
            .unwrap();
        assert!(d.contains("stopping warnings Warning.TrackEnded"), "{d}");
    }

    #[test]
    fn m10_failing_runtime_warnings_are_runtime_warning_variants() {
        // Pinned to the source, so a renamed variant cannot leave a name that never matches.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let src = shipped(
            &std::fs::read_to_string(root.join("crates/earshot-runtime/src/live/mod.rs")).unwrap(),
        );
        let start = src.find("pub enum RuntimeWarning {").unwrap();
        let body = &src[start..start + src[start..].find("\n}\n").unwrap()];
        let variants = enum_variants(body);
        for name in FAILING_RUNTIME_WARNINGS {
            let variant = name.strip_prefix("Warning.").unwrap();
            assert!(
                variants.contains(&variant),
                "{variant} is not a RuntimeWarning variant"
            );
        }
    }

    /// What the source scans of this module read: the text with every `#[cfg(test)]` item
    /// blanked, everything else as it was (T10.8k).
    fn shipped(source: &str) -> String {
        crate::source_scan::without_test_items(source)
    }

    /// The variant names of an enum body: lines indented by four spaces that start upper case.
    fn enum_variants(body: &str) -> Vec<&str> {
        body.lines()
            .filter_map(|l| l.strip_prefix("    "))
            .filter(|l| l.starts_with(|c: char| c.is_ascii_uppercase()))
            .map(|l| {
                l.split(|c: char| !c.is_ascii_alphanumeric())
                    .next()
                    .unwrap()
            })
            .collect()
    }

    /// The variant scan, through its own matcher on what it reads, sees a variant line placed
    /// after each kind of test-only item, once (T10.8k).
    #[test]
    fn m10_variant_scan_finds_shipped_code_after_test_items() {
        for planted in crate::source_scan::after_test_items("Planted,") {
            let read = shipped(&planted);
            let found = enum_variants(&read);
            assert_eq!(
                found.iter().filter(|v| **v == "Planted").count(),
                1,
                "{planted}"
            );
        }
    }

    #[test]
    fn m10_word_timed_keys_and_collars_are_m2_prods() {
        // m2_prod's `in_person.rs` names the same keys and collars; xtask cannot link the
        // example, so its constants are read from the source.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let src = std::fs::read_to_string(
            root.join("crates/earshot-runtime/examples/m2_prod/in_person.rs"),
        )
        .unwrap();
        let body = |name: &str| -> String {
            let at = src
                .find(&format!("pub const {name}: "))
                .unwrap_or_else(|| panic!("{name} missing from in_person.rs"));
            let rest = &src[at..];
            let open = rest.find("= [").unwrap() + 3;
            rest[open..open + rest[open..].find("];").unwrap()].to_owned()
        };
        let keys: Vec<String> = body("WORD_TIMED_KEYS")
            .split(',')
            .map(|k| k.trim().trim_matches('"').to_owned())
            .filter(|k| !k.is_empty())
            .collect();
        assert_eq!(keys, WORD_TIMED_KEYS);
        let collars: Vec<f64> = body("WORD_TIMED_COLLARS_S")
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(|c| c.parse().unwrap())
            .collect();
        assert_eq!(collars, WORD_TIMED_COLLARS_S);
    }

    #[test]
    fn m10_word_timed_outcome_follows_the_rule_fixed_before_measuring() {
        assert_eq!(word_timed_outcome(33.0, 30.0).0, 1);
        assert_eq!(word_timed_outcome(30.0, 30.0).0, 1);
        assert_eq!(word_timed_outcome(33.01, 30.0).0, 3);
        assert_eq!(word_timed_outcome(39.99, 30.0).0, 3);
        assert_eq!(word_timed_outcome(40.0, 30.0).0, 2);
        assert_eq!(word_timed_outcome(55.0, 30.0).0, 2);
        assert_eq!(
            word_timed_outcome(40.0, 30.0).1,
            "word-timed 1 s at least 10 points above word-timed 5 s"
        );
    }

    #[test]
    fn m10_word_timed_readings_reach_their_check_with_the_outcome() {
        let out = evaluate(&sample("a-model"), "a-model").unwrap();
        let c = check(&out, WORD_TIMED_CHECK);
        assert!(c.pass);
        let d = c.detail.as_deref().unwrap();
        for want in [
            "informational, never the gated value",
            "(ami_words)",
            "180 reference segments (4 of two or more words joined by the normaliser, 6 \
             holding two or more tokens timed inside their span)",
            "at 0 s: word-timed 37.00% (S 24, D 30, I 20, N 200), character-estimated 45.00% \
             (S 30, D 40, I 20, N 200)",
            "at 1 s: word-timed 33.00% (S 22, D 24, I 20, N 200), character-estimated 33.00% \
             (S 22, D 24, I 20, N 200)",
            "at 5 s: word-timed 30.00% (S 20, D 20, I 20, N 200), character-estimated 30.00% \
             (S 20, D 20, I 20, N 200)",
            "IS1009a: word-timed at 0 s 37.00% (S 12, D 15, I 10, N 100), at 1 s 33.00% (S \
             11, D 12, I 10, N 100), at 5 s 30.00% (S 10, D 10, I 10, N 100)",
            "word-timed 1 s minus word-timed 5 s is 3.00 points: outcome 1 (word-timed 1 s \
             within 3 points of word-timed 5 s)",
        ] {
            assert!(d.contains(want), "{want} missing from {d}");
        }
        // The outcome follows the counts reported, never a literal.
        let mut j = sample("a-model");
        j["metrics"][0]["word_timed"]["tcorc_collar_1"] = wer_counts(41.0, 26, 30, 26, 200);
        j["meetings"][0]["word_timed"]["tcorc_collar_1"] = wer_counts(41.0, 13, 15, 13, 100);
        j["meetings"][1]["word_timed"]["tcorc_collar_1"] = wer_counts(41.0, 13, 15, 13, 100);
        j["metrics"][0]["word_timed"]["tcorc_collar_0"] = wer_counts(45.0, 30, 40, 20, 200);
        j["meetings"][0]["word_timed"]["tcorc_collar_0"] = wer_counts(45.0, 15, 20, 10, 100);
        j["meetings"][1]["word_timed"]["tcorc_collar_0"] = wer_counts(45.0, 15, 20, 10, 100);
        let out = evaluate(&j, "a-model").unwrap();
        let d = check(&out, WORD_TIMED_CHECK).detail.clone().unwrap();
        assert!(d.contains("is 11.00 points: outcome 2"), "{d}");
        // The gated measurement is unchanged by the word-timed readings.
        assert_eq!(out.measurements[0].value, Some(30.0));
    }

    #[test]
    fn m10_evaluate_requires_word_timed_readings_consistent_and_pinned() {
        let good = sample("a-model");
        assert!(evaluate(&good, "a-model").is_ok());
        let fails = |f: &dyn Fn(&mut Value)| {
            let mut j = good.clone();
            f(&mut j);
            evaluate(&j, "a-model").is_err()
        };
        // Pinned parameters: wrong and missing.
        assert!(fails(
            &|j| j["metrics"][0]["word_timed_collars_s"] = json!([0.0, 1.0, 2.0])
        ));
        assert!(fails(
            &|j| j["metrics"][0]["word_timed_collars_s"] = json!([0.0, 1.0])
        ));
        assert!(fails(&|j| {
            j["metrics"][0]
                .as_object_mut()
                .unwrap()
                .remove("word_timed_collars_s");
        }));
        assert!(fails(
            &|j| j["metrics"][0]["word_timed_reference_times"] = json!("character_based")
        ));
        assert!(fails(&|j| {
            j["metrics"][0]
                .as_object_mut()
                .unwrap()
                .remove("word_timed_reference_times");
        }));
        // Missing readings or counts, in total and per meeting.
        for key in WORD_TIMED_KEYS.iter().chain(&WORD_TIMED_GROUP_KEYS) {
            assert!(
                fails(&|j| {
                    j["metrics"][0]["word_timed"]
                        .as_object_mut()
                        .unwrap()
                        .remove(*key);
                }),
                "total without {key}"
            );
            assert!(
                fails(&|j| {
                    j["meetings"][1]["word_timed"]
                        .as_object_mut()
                        .unwrap()
                        .remove(*key);
                }),
                "meeting without {key}"
            );
        }
        assert!(fails(&|j| {
            j["meetings"][0]
                .as_object_mut()
                .unwrap()
                .remove("word_timed");
        }));
        // A WER that is not its counts'.
        assert!(fails(
            &|j| j["metrics"][0]["word_timed"]["tcorc_collar_5"]["wer_percent"] = json!(31.0)
        ));
        assert!(fails(
            &|j| j["meetings"][1]["word_timed"]["tcorc_collar_0"]["wer_percent"] = json!(36.0)
        ));
        // Another N than the gated reading's, per meeting with the total kept.
        assert!(fails(&|j| {
            j["meetings"][0]["word_timed"]["tcorc_collar_5"] = wer_counts(30.0, 11, 11, 11, 110);
            j["meetings"][1]["word_timed"]["tcorc_collar_5"] = wer_counts(30.0, 9, 9, 9, 90);
        }));
        // Errors rising with the collar, per meeting and in total.
        assert!(fails(&|j| {
            j["meetings"][0]["word_timed"]["tcorc_collar_5"] = wer_counts(34.0, 12, 12, 10, 100);
            j["meetings"][1]["word_timed"]["tcorc_collar_5"] = wer_counts(26.0, 8, 8, 10, 100);
        }));
        assert!(fails(&|j| {
            j["metrics"][0]["word_timed"]["tcorc_collar_0"] = wer_counts(31.0, 21, 21, 20, 200);
            j["meetings"][0]["word_timed"]["tcorc_collar_0"] = wer_counts(31.0, 11, 10, 10, 100);
            j["meetings"][1]["word_timed"]["tcorc_collar_0"] = wer_counts(31.0, 10, 11, 10, 100);
        }));
        // Totals that are not the meetings' sums.
        assert!(fails(
            &|j| j["metrics"][0]["word_timed"]["tcorc_collar_1"] =
                wer_counts(33.5, 23, 24, 20, 200)
        ));
        assert!(fails(
            &|j| j["metrics"][0]["word_timed"]["reference_segments"] = json!(181)
        ));
    }

    fn out(success: bool, stderr: &str, complete: bool) -> CmdOutput {
        CmdOutput {
            success,
            code: Some(if success { 0 } else { 1 }),
            stdout: String::new(),
            stderr: stderr.into(),
            stdout_complete: true,
            stderr_complete: complete,
        }
    }

    /// The five summary lines `android build` prints after its checks, as it words them.
    fn apk_report() -> String {
        [
            "xtask android: pnpm --filter @earshot/android tauri android build",
            "xtask android: the APK holds exactly lib/x.so, assets/licences/y.txt under lib/ and \
             assets/licences/, each carried file with the expected bytes",
            "xtask android: the merged manifest turns backup off (allowBackup=\"false\"); the \
             linked resource package holds the rule files only as res/xml/",
            "xtask android: the merged manifest holds exactly the 21 permissions and components \
             of android::MANIFEST_ALLOWED (WorkManager's foreground service and diagnostics \
             receiver removed) and no tools: attribute",
            "xtask android: the library exports all 12 JNI entry points",
            "xtask android: one libc++ (libc++_shared.so) and no ggml or gguf export outside \
             llama.cpp's set",
            "xtask android: none of the APK's 40 entries, their names or the file's own bytes \
             names the build user or their home folder",
            r"xtask android: ok, C:\repo\apps\android\app.apk",
        ]
        .map(|l| format!("{l}\n"))
        .concat()
    }

    /// The user-path matcher of an invented build user.
    fn someone() -> Needles {
        Needles::new("someone", r"C:\Users\someone").unwrap()
    }

    /// The body of the one function declared by a line starting with `signature` in the shipped
    /// code of `source` (T10.8k: test items are not read), to its closing `}` at column 0.
    fn body_of(source: &str, signature: &str) -> String {
        let code = shipped(source);
        let found = bodies_of(&code, signature);
        assert_eq!(found.len(), 1, "{signature} once");
        found[0].to_owned()
    }

    /// Every function in `code` declared by a line starting with `signature` (the first line
    /// included), each to its closing `}` at column 0.
    fn bodies_of<'a>(code: &'a str, signature: &str) -> Vec<&'a str> {
        let first = code.starts_with(signature).then_some(0);
        first
            .into_iter()
            .chain(
                code.match_indices(&format!("\n{signature}"))
                    .map(|(at, _)| at + 1),
            )
            .map(|at| {
                let rest = &code[at..];
                &rest[..rest.find("\n}\n").unwrap_or(rest.len())]
            })
            .collect()
    }

    /// The path check's call, as [`CHECK_CALLS`] holds it (named, so a new check in the list
    /// leaves it alone).
    const APK_PATHS_CALL: &str = "check_apk_paths(apk, ";

    /// The body scan, through its own matcher on what it reads, sees a check call placed in a
    /// function after each kind of test-only item, once (T10.8k).
    #[test]
    fn m10_body_scan_finds_shipped_code_after_test_items() {
        for planted in crate::source_scan::after_test_items("check_apk_paths(apk, x);") {
            let code = shipped(&planted);
            let calls: usize = ["fn t(", "fn shipped("]
                .iter()
                .flat_map(|s| bodies_of(&code, s))
                .map(|b| b.matches(APK_PATHS_CALL).count())
                .sum();
            assert_eq!(calls, 1, "{planted}");
        }
    }

    /// Each check `android build` makes of the APK, as `build_checked` calls it, in the order of
    /// [`APK_MARKERS`].
    const CHECK_CALLS: [&str; 6] = [
        "entries == want",
        "check_backup_off(root)",
        "check_manifest_allowed(root)",
        "check_jni_exports(root, ndk, apk)",
        "check_symbols(ndk, &extracted_library_path(root), &files)",
        "check_apk_paths(apk, ",
    ];

    #[test]
    fn m10_apk_paths_call_is_one_of_the_checks() {
        assert!(CHECK_CALLS.contains(&APK_PATHS_CALL));
    }

    #[test]
    fn m10_apk_markers_follow_their_own_checks_in_build_checked() {
        // Each marker line must be printed right after its own check and before the next one,
        // so a line can only appear once the check it names has passed.
        let body = body_of(include_str!("../android.rs"), "fn build_checked(");
        let once = |text: &str| {
            let at = body.find(text).unwrap_or_else(|| panic!("no {text}"));
            assert_eq!(body.matches(text).count(), 1, "{text} more than once");
            at
        };
        let mut previous = 0;
        for (i, ((what, marker), call)) in APK_MARKERS.iter().zip(CHECK_CALLS).enumerate() {
            let call_at = once(call);
            let marker_at = once(&format!("\"{marker}"));
            assert!(
                previous <= call_at,
                "{what}: its check comes after the previous marker"
            );
            assert!(call_at < marker_at, "{what}: printed before its check");
            if let Some(next) = CHECK_CALLS.get(i + 1) {
                assert!(
                    marker_at < once(next),
                    "{what}: printed after the next check"
                );
            }
            previous = marker_at;
        }
    }

    #[test]
    fn m10_apk_toolchain_signs_are_the_messages_of_the_builds_own_guards() {
        let android = include_str!("../android.rs");
        let build = body_of(android, "pub fn build(root: &Path)");
        // The guards `android build` runs before anything else.
        let ndk = build
            .find("crate::build::android_ndk()?")
            .expect("android build looks up the NDK");
        for sign in ["ANDROID_HOME is not set", "JAVA_HOME is not set"] {
            let at = build
                .find(&format!("bail!(\n            r\"{sign}"))
                .or_else(|| build.find(&format!("bail!(\"{sign}")));
            let at = at.unwrap_or_else(|| panic!("android build's own guard gives {sign}"));
            assert!(at < ndk, "{sign} comes before the NDK lookup");
        }
        let ndk_body = body_of(include_str!("../build.rs"), "pub fn android_ndk()");
        assert!(
            ndk_body.contains("\"no Android NDK"),
            "android_ndk's own error gives no Android NDK"
        );
        assert_eq!(
            TOOLCHAIN_SIGNS,
            [
                "ANDROID_HOME is not set",
                "JAVA_HOME is not set",
                "no Android NDK"
            ]
        );
    }

    #[test]
    fn m10_apk_command_runs_the_built_xtask_directly() {
        let cmd = apk_command(Path::new(r"C:\x\xtask.exe"), Path::new(r"C:\repo"));
        assert_eq!(cmd.get_program(), r"C:\x\xtask.exe");
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["android", "build"]);
        assert_eq!(cmd.get_current_dir(), Some(Path::new(r"C:\repo")));
    }

    #[test]
    fn m10_apk_check_passes_only_with_every_check_reported() {
        let root = Path::new(r"C:\repo");
        let c = apk_check(
            Some(out(true, &apk_report(), true)),
            root,
            None,
            Some(&someone()),
        );
        assert!(c.pass, "{c:?}");
        assert_eq!(c.name, APK_CHECK);
        let detail = c.detail.unwrap();
        assert!(detail.contains("holds exactly"), "{detail}");
        assert!(
            detail.contains("exports all 12 JNI entry points"),
            "{detail}"
        );
        assert!(detail.contains("one libc++"), "{detail}");
        assert!(detail.contains("turns backup off"), "{detail}");
        assert!(detail.contains("none of the APK's 40 entries"), "{detail}");
        // Never the APK's path (the report is committed).
        assert!(!detail.contains(r"C:\repo"), "{detail}");
        // Each summary line missing fails the Check, naming what was not reported.
        for (what, marker) in APK_MARKERS {
            let report: String = apk_report()
                .lines()
                .filter(|l| !l.starts_with(marker))
                .map(|l| format!("{l}\n"))
                .collect();
            let c = apk_check(Some(out(true, &report, true)), root, None, Some(&someone()));
            assert!(!c.pass, "{what}");
            assert!(c.detail.unwrap().contains(what), "{what}");
        }
    }

    #[test]
    fn m10_apk_check_fails_on_a_failed_unfinished_or_cut_off_build() {
        let root = Path::new(r"C:\repo");
        let failed = apk_check(
            Some(out(false, "Error: the APK build failed: boom", true)),
            root,
            None,
            Some(&someone()),
        );
        assert!(!failed.pass);
        assert!(failed.detail.unwrap().contains("boom"));
        let none = apk_check(None, root, None, Some(&someone()));
        assert!(!none.pass);
        assert!(none.detail.unwrap().contains("deadline"));
        // A success whose output was not read to its end is not a pass, even with every line.
        let cut = apk_check(
            Some(out(true, &apk_report(), false)),
            root,
            None,
            Some(&someone()),
        );
        assert!(!cut.pass);
    }

    #[test]
    fn m10_apk_check_gives_the_install_instruction_for_a_missing_toolchain() {
        let root = Path::new(r"C:\repo");
        for sign in TOOLCHAIN_SIGNS {
            let c = apk_check(
                Some(out(false, &format!("Error: {sign} (x)"), true)),
                root,
                None,
                Some(&someone()),
            );
            assert!(!c.pass, "{sign}");
            assert!(c.detail.unwrap().contains(TOOLCHAIN_INSTALL), "{sign}");
        }
        let other = apk_check(
            Some(out(false, "Error: gradle broke", true)),
            root,
            None,
            Some(&someone()),
        );
        assert!(!other.detail.unwrap().contains(TOOLCHAIN_INSTALL));
    }

    #[test]
    fn m10_build_output_paths_are_replaced_in_every_spelling() {
        let root = Path::new(r"C:\Users\someone\repo");
        let home = Path::new(r"C:\Users\someone");
        let cases = [
            (r"C:\Users\someone\repo\a.apk", r"<repo>\a.apk"),
            ("c:/users/someone/repo/b.kt", "<repo>/b.kt"),
            (r"C:\USERS\SOMEONE\.gradle\c", r"<home>\.gradle\c"),
            ("/c/Users/someone/.cargo/d", "<home>/.cargo/d"),
            ("file:///C:/Users/someone/repo/e.kt:3", "<repo>/e.kt:3"),
            ("file:///c:/users/someone/f", "<home>/f"),
            (r"C:\\Users\\someone\\repo\\g.c", r"<repo>\\g.c"),
        ];
        for (text, want) in cases {
            let got = quotable(
                &format!("Error at {text} here"),
                root,
                Some(home),
                Some(&someone()),
            );
            assert_eq!(got, format!("Error at {want} here"), "{text}");
        }
    }

    #[test]
    fn m10_build_output_still_naming_the_user_is_not_quoted() {
        let root = Path::new(r"C:\Users\someone\repo");
        let home = Path::new(r"C:\Users\someone");
        // Spellings no replacement covers: the matcher still finds the user, so nothing is quoted.
        for text in [
            r"D:\cache\Someone-builds\x.o",
            r"\\server\SOMEONE\share",
            "user someone failed",
        ] {
            assert_eq!(
                quotable(text, root, Some(home), Some(&someone())),
                OUTPUT_NOT_QUOTED,
                "{text}"
            );
        }
        // No matcher: nothing is quoted at all.
        assert_eq!(
            quotable("gradle broke", root, Some(home), None),
            OUTPUT_NOT_QUOTED
        );
        assert_eq!(
            quotable("gradle broke", root, Some(home), Some(&someone())),
            "gradle broke"
        );
        let c = apk_check(
            Some(out(false, r"Error: see D:\x\someone\log", true)),
            root,
            Some(home),
            Some(&someone()),
        );
        assert!(!c.pass);
        let detail = c.detail.unwrap();
        assert!(detail.contains(OUTPUT_NOT_QUOTED), "{detail}");
        assert!(!detail.to_lowercase().contains("someone"), "{detail}");
    }

    #[test]
    fn m10_apk_check_never_names_the_repo_or_home_folder() {
        let root = Path::new(r"C:\Users\someone\repo");
        let home = Path::new(r"C:\Users\someone");
        let c = apk_check(
            Some(out(
                false,
                r"Error: no file C:\Users\someone\repo\a.apk nor C:\Users\someone\.gradle\b",
                true,
            )),
            root,
            Some(home),
            Some(&someone()),
        );
        let detail = c.detail.unwrap();
        assert!(!detail.contains("someone"), "{detail}");
        assert!(detail.contains(r"<repo>\a.apk"), "{detail}");
        assert!(detail.contains(r"<home>\.gradle\b"), "{detail}");
    }

    #[test]
    fn m10_adb_devices_reads_states_and_emulators() {
        let text = [
            "* daemon not running; starting now at tcp:5037",
            "* daemon started successfully",
            "List of devices attached",
            "emulator-5554\tdevice",
            "1A2B3C4D\tunauthorized",
            "0123ABCD\tdevice product:x model:y",
            "",
        ]
        .join("\n");
        let found = adb_devices(&text).unwrap();
        assert_eq!(
            found,
            [
                AdbDevice {
                    emulator: true,
                    ready: true
                },
                AdbDevice {
                    emulator: false,
                    ready: false
                },
                AdbDevice {
                    emulator: false,
                    ready: true
                },
            ]
        );
        assert_eq!(adb_devices("List of devices attached\n\n"), Some(vec![]));
        // No header: adb did not answer with a list, which is not "no device".
        assert_eq!(adb_devices("error: protocol fault\n"), None);
        assert_eq!(adb_devices(""), None);
    }

    #[test]
    fn m10_device_check_is_informational_and_names_no_serial() {
        let three = vec![
            AdbDevice {
                emulator: true,
                ready: true,
            },
            AdbDevice {
                emulator: false,
                ready: true,
            },
            AdbDevice {
                emulator: false,
                ready: false,
            },
        ];
        for probe in [
            AdbProbe::NoAdb,
            AdbProbe::Unanswered("adb did not finish".into()),
            AdbProbe::Listed(vec![]),
            AdbProbe::Listed(three.clone()),
        ] {
            let c = device_check(&probe);
            assert!(c.pass, "{probe:?}");
            assert_eq!(c.name, DEVICE_CHECK);
            let detail = c.detail.unwrap();
            assert!(detail.contains("not gated"), "{detail}");
        }
        let none = device_check(&AdbProbe::Listed(vec![])).detail.unwrap();
        assert!(none.contains("no emulator"), "{none}");
        let some = device_check(&AdbProbe::Listed(three)).detail.unwrap();
        assert!(some.contains("1 emulator"), "{some}");
        assert!(some.contains("1 device"), "{some}");
        assert!(some.contains("1 not ready"), "{some}");
        assert!(some.contains("nothing was run"), "{some}");
        let no_adb = device_check(&AdbProbe::NoAdb).detail.unwrap();
        assert!(no_adb.contains("no emulator"), "{no_adb}");
        // adb gave no list: said so, never "no emulator" or "no device".
        let no_list = device_check(&AdbProbe::Unanswered(ADB_NO_LIST.into()))
            .detail
            .unwrap();
        assert!(no_list.contains("adb did not answer"), "{no_list}");
        assert!(!no_list.contains("no emulator"), "{no_list}");
        assert!(!no_list.contains("no device"), "{no_list}");
    }

    #[test]
    fn m10_adb_is_looked_for_in_the_sdk_platform_tools() {
        assert_eq!(
            adb_path(Some(r"C:\sdk".into()), None),
            Some(Path::new(r"C:\sdk").join("platform-tools").join(ADB_EXE))
        );
        assert_eq!(
            adb_path(None, Some(r"C:\sdk2".into())),
            Some(Path::new(r"C:\sdk2").join("platform-tools").join(ADB_EXE))
        );
        assert_eq!(adb_path(None, None), None);
    }
}
