//! `accept m10` (T10.6c harness; T10.6a decides the model): `asr.wer_ami_sdm` (PLAN.md 4.2,
//! M10) measured through the in-person pipeline of T10.4b on the AMI single distant
//! microphone, by `m2_prod --in-person` of earshot-runtime (built first, then the executable
//! spawned under the deadline, never `cargo run`), and the SDM DER of that pipeline as an
//! informational Check (the only `dia.der_ami_sdm` row is M3's; an m10 row is the owner's
//! decision; this one comes from the stored transcript lines and is not comparable with it).
//!
//! The model comes only from [`M10_MODEL`]. Until T10.6a sets it the runner refuses to
//! measure ([`MODEL_UNDECIDED`]); it never chooses a model itself. The row's metric text names
//! whisper small.en q5, which PLAN D22 keeps out of every threshold (manifest set `choice`), so
//! the owner decides between that model with a D22 exception and the in-person CPU default.
//!
//! What the gated WER leaves out (words outside every oracle segment, words placed in two
//! speakers' segments) and the alternative readings beside it reach the committed summary as
//! Checks, because a measurement's detail does not. The owner decides the scoring definition;
//! the alternatives never replace the gated value.
//!
//! The row says CPU: `--backend` may only be `cpu` (or absent). The thresholds are read from
//! `acceptance/thresholds.toml` by the framework, never here.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::m2::{EVAL_TIMEOUT, prod_build_args, prod_executable};
use super::{Check, Ctx, Measurement, RunOutput};
use crate::ci::cargo_command;
use crate::proc::run_with_timeout;

/// The transcription model `asr.wer_ami_sdm` measures: the one place it is named. `None`
/// until T10.6a sets it, once the owner decides between whisper small.en q5_1 (the row's
/// text, which needs a PLAN D22 exception) and the in-person CPU default; while `None`,
/// `accept m10` refuses to measure ([`MODEL_UNDECIDED`]).
pub const M10_MODEL: Option<&str> = None;

/// The refusal while [`M10_MODEL`] is not set.
pub const MODEL_UNDECIDED: &str = "accept m10: model not decided (T10.6a): asr.wer_ami_sdm \
     names whisper small.en q5, which PLAN D22 keeps out of every threshold; the owner decides \
     between it (with a D22 exception) and the in-person CPU default, and T10.6a sets \
     xtask/src/accept/m10.rs M10_MODEL";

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
    evaluate(&json, model)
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

/// The WER scoring Check (counts only, never text): per meeting and in total, the gated WER
/// with S/D/I, the speakers' words outside every segment, hypothesis words, unscored words,
/// words scored in two speakers' segments and the final pass's warnings by kind.
fn scoring_check(json: &Value, wer: &Value) -> Result<Check> {
    let mut parts = Vec::new();
    for m in meetings(json)? {
        let name = name_of(m)?;
        let what = format!("meeting {name}");
        let outside = &m["outside_segments"];
        parts.push(format!(
            "{name}: WER {}; outside segments {} words ({} deletions); {} hypothesis words; \
             {} unscored; {} scored in two or more speakers' segments ({} extra placements); \
             post warnings {} ({})",
            counts(&m["score"], &what)?,
            uint(outside, "ref_words", &what)?,
            uint(outside, "deletions", &what)?,
            uint(m, "hypothesis_words", &what)?,
            uint(m, "unscored_words", &what)?,
            uint(m, "double_scored_words", &what)?,
            uint(m, "extra_placements", &what)?,
            uint(&m["post_warnings"], "count", &what)?,
            kinds(&m["post_warnings"]["kinds"], &what)?,
        ));
    }
    let outside = &wer["outside_segments"];
    parts.push(format!(
        "total: WER {}; outside segments {} words; {} unscored; {} scored in two or more \
         speakers' segments ({} extra placements)",
        counts(&wer["score"], WER_ID)?,
        uint(outside, "ref_words", WER_ID)?,
        uint(wer, "unscored_words", WER_ID)?,
        uint(wer, "double_scored_words", WER_ID)?,
        uint(wer, "extra_placements", WER_ID)?,
    ));
    Ok(Check::new(SCORING_CHECK, true, parts.join("; ")))
}

/// The alternative readings beside the gated value (informational, always passes).
fn alternatives_check(wer: &Value, gated: f64) -> Result<Check> {
    let alt = &wer["alternatives"];
    let what = format!("{WER_ID} alternatives");
    Ok(Check::new(
        ALTERNATIVES_CHECK,
        true,
        format!(
            "informational, never the gated value ({gated:.2}%): unscored words as insertions \
             {}; each word scored once {}; each word once with unscored words as insertions {}",
            counts(&alt["unscored_as_insertions"], &what)?,
            counts(&alt["each_word_once"], &what)?,
            counts(&alt["each_word_once_unscored_as_insertions"], &what)?,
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

/// The gated value is recomputed from the total counts, the total equals the sum of the
/// meetings' counts, each meeting's WER matches its own counts, and the meetings are exactly
/// the pinned SDM set (`refs::AMI_MEETINGS`, in order). Any mismatch fails.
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
    let mut extra_sums = [0u64; 4];
    let extra_keys = [
        "unscored_words",
        "double_scored_words",
        "extra_placements",
        "outside_ref_words",
    ];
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
        let values = [
            uint(m, "unscored_words", &what)?,
            uint(m, "double_scored_words", &what)?,
            uint(m, "extra_placements", &what)?,
            uint(&m["outside_segments"], "ref_words", &what)?,
        ];
        for (a, b) in extra_sums.iter_mut().zip(values) {
            *a += b;
        }
    }
    if sum != total {
        bail!("m2_prod --in-person: {WER_ID} counts {total:?} are not the meetings' sum {sum:?}");
    }
    let totals = [
        uint(wer, "unscored_words", WER_ID)?,
        uint(wer, "double_scored_words", WER_ID)?,
        uint(wer, "extra_placements", WER_ID)?,
        uint(&wer["outside_segments"], "ref_words", WER_ID)?,
    ];
    for ((key, t), s) in extra_keys.iter().zip(totals).zip(extra_sums) {
        if t != s {
            bail!("m2_prod --in-person: {WER_ID} {key} {t} is not the meetings' sum {s}");
        }
    }
    Ok(())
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
    check_totals(json, wer, value)?;
    let der = only_entry(json, "informational", DER_ID, model)?;
    let der_value = num(der, "value", DER_ID)?;
    let unscored = uint(wer, "unscored_words", WER_ID)?;
    let mut m = Measurement::value(WER_ID, value, "%");
    m.backend = Some(BACKEND.into());
    m.detail = Some(format!(
        "model {model}; {unscored} unscored words outside every oracle segment (see the \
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
            pipeline_check(json)?,
        ],
    })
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
                "outside_segments": {"ref_words": 3, "deletions": 3},
                "hypothesis_words": 95,
                "unscored_words": 6,
                "double_scored_words": 4,
                "extra_placements": 4,
            })
        };
        json!({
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
                "score": wer_counts(30.0, 20, 20, 20, 200),
                "outside_segments": {"ref_words": 6, "deletions": 6},
                "unscored_words": 12,
                "double_scored_words": 8,
                "extra_placements": 8,
                "alternatives": {
                    "unscored_as_insertions": wer_counts(37.5, 20, 20, 35, 200),
                    "each_word_once": wer_counts(31.0, 20, 21, 21, 200),
                    "each_word_once_unscored_as_insertions": wer_counts(37.0, 20, 21, 33, 200),
                },
            }],
            "informational": [{
                "id": DER_ID, "value": 24.0, "unit": "%", "backend": "cpu", "model": model,
                "total_s": 1000.0, "missed_s": 100.0, "false_alarm_s": 40.0,
                "confusion_s": 100.0, "collar_per_side_s": 0.25, "lines_without_speaker": 0,
            }],
        })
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
    fn m10_runner_refuses_while_the_model_is_not_decided() {
        let e = model_to_measure(None).unwrap_err().to_string();
        assert!(e.contains("model not decided (T10.6a)"), "{e}");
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
        for want in [
            "IS1009a: WER 30.00% (S 10, D 10, I 10, N 100)",
            "outside segments 3 words (3 deletions)",
            "95 hypothesis words",
            "6 unscored",
            "4 scored in two or more speakers' segments (4 extra placements)",
            "post warnings 2 (RepetitionDropped 2)",
            "total: WER 30.00% (S 20, D 20, I 20, N 200)",
            "12 unscored",
        ] {
            assert!(d.contains(want), "{want} missing from {d}");
        }
        let alt = check(&out, ALTERNATIVES_CHECK);
        assert!(alt.pass);
        let d = alt.detail.as_deref().unwrap();
        assert!(
            d.starts_with("informational, never the gated value (30.00%)"),
            "{d}"
        );
        for want in ["37.50%", "31.00%", "37.00%"] {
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
        assert!(short.contains("6 unscored"), "{short}");
        assert!(short.contains("37.50%"), "{short}");
    }

    #[test]
    fn m10_evaluate_fails_when_a_reported_field_is_missing() {
        let good = sample("a-model");
        assert!(evaluate(&good, "a-model").is_ok());
        for key in [
            "unscored_words",
            "double_scored_words",
            "extra_placements",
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
            "outside_segments",
            "hypothesis_words",
            "unscored_words",
            "double_scored_words",
            "extra_placements",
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
        let mut j = good.clone();
        j["metrics"][0]["alternatives"]
            .as_object_mut()
            .unwrap()
            .remove("each_word_once");
        assert!(evaluate(&j, "a-model").is_err());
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
        // A total of reported words that is not the meetings' sum.
        for key in ["unscored_words", "double_scored_words", "extra_placements"] {
            assert!(fails(&|j| j["metrics"][0][key] = json!(99)), "{key}");
        }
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
        let src =
            std::fs::read_to_string(root.join("crates/earshot-runtime/src/live/mod.rs")).unwrap();
        let start = src.find("pub enum RuntimeWarning {").unwrap();
        let body = &src[start
            ..start
                + src[start..]
                    .find(
                        "
}
",
                    )
                    .unwrap()];
        let variants: Vec<&str> = body
            .lines()
            .filter_map(|l| l.strip_prefix("    "))
            .filter(|l| l.starts_with(|c: char| c.is_ascii_uppercase()))
            .map(|l| {
                l.split(|c: char| !c.is_ascii_alphanumeric())
                    .next()
                    .unwrap()
            })
            .collect();
        for name in FAILING_RUNTIME_WARNINGS {
            let variant = name.strip_prefix("Warning.").unwrap();
            assert!(
                variants.contains(&variant),
                "{variant} is not a RuntimeWarning variant"
            );
        }
    }
}
