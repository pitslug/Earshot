//! `accept m10` (T10.6c harness; T10.6a decides the model): `asr.wer_ami_sdm` (PLAN.md 4.2,
//! M10) measured through the in-person pipeline of T10.4b on the AMI single distant
//! microphone, by `m2_prod --in-person` of earshot-runtime (built first, then the executable
//! spawned under the deadline, never `cargo run`), and the SDM DER of that pipeline as an
//! informational Check (the only `dia.der_ami_sdm` row is M3's; an m10 row is the owner's
//! decision).
//!
//! The model comes only from [`M10_MODEL`]. Until T10.6a sets it the runner refuses to
//! measure ([`MODEL_UNDECIDED`]); it never chooses a model itself. The row's metric text names
//! whisper small.en q5, which PLAN D22 keeps out of every threshold (manifest set `choice`), so
//! the owner decides between that model with a D22 exception and the in-person CPU default.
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
/// `m2_prod --in-person`'s informational DER entry.
pub const DER_ID: &str = "in_person.der_ami_sdm";
/// The Check that carries the DER.
pub const DER_CHECK: &str = "informational: in-person SDM DER";
/// The Check that the pipeline was the in-person one on every meeting.
pub const PIPELINE_CHECK: &str = "in-person pipeline";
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
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(in_person_args(ctx.root, model, &models, &fixtures))
        .current_dir(ctx.root);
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

/// The one entry of `list` (`metrics` or `informational`), which must be `id` and nothing
/// else, checked to have run `model` on the CPU.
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

/// The pipeline Check: every meeting recorded the mic only, with no echo lock, and its live
/// and final transcription ran on the CPU; the detail says which live work was reused.
fn pipeline_check(json: &Value) -> Result<Check> {
    let meetings = json["meetings"]
        .as_array()
        .filter(|m| !m.is_empty())
        .context("m2_prod --in-person: no meetings")?;
    let mut pass = true;
    let mut parts = Vec::new();
    for m in meetings {
        let name = m["meeting"].as_str().unwrap_or("?");
        let mic_only = m["tracks"] == serde_json::json!(["Mic"]);
        let no_lock = m["echo_locks"] == 0;
        let cpu = m["final_backend"]["kind"] == "Cpu"
            && m["live_backends"].as_array().is_some_and(|l| {
                !l.is_empty() && l.iter().all(|b| b["backend_info"]["kind"] == "Cpu")
            });
        pass &= mic_only && no_lock && cpu;
        parts.push(format!(
            "{name}: mic only {mic_only}, no echo lock {no_lock}, CPU {cpu}, stretches {}, \
             speaker windows {}, {} speakers",
            m["stretches"], m["speaker_windows"], m["speakers_found"]
        ));
    }
    Ok(Check::new(PIPELINE_CHECK, pass, parts.join("; ")))
}

/// Turns `m2_prod --in-person`'s report into exactly one measurement per m10 threshold id
/// (`asr.wer_ami_sdm`, %) and the informational DER and pipeline Checks.
///
/// # Errors
/// A report that is not the in-person mode, lists anything but the expected entries, ran
/// another model or backend, or lacks a value.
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
    let der = only_entry(json, "informational", DER_ID, model)?;
    let der_value = num(der, "value", DER_ID)?;
    let mut m = Measurement::value(WER_ID, value, "%");
    m.backend = Some(BACKEND.into());
    m.detail = Some(format!(
        "model {model}; {} unscored words outside every oracle segment",
        wer["unscored_words"]
    ));
    let der_detail = format!(
        "informational, not a threshold: {der_value:.2}% over {:.0} s (missed {:.1} s, false \
         alarm {:.1} s, confusion {:.1} s; NIST collar {} s per side; {} lines without a \
         speaker); model {model} on the CPU",
        num(der, "total_s", DER_ID)?,
        num(der, "missed_s", DER_ID)?,
        num(der, "false_alarm_s", DER_ID)?,
        num(der, "confusion_s", DER_ID)?,
        der["collar_per_side_s"],
        der["lines_without_speaker"],
    );
    Ok(RunOutput {
        measurements: vec![m],
        checks: vec![
            Check::new(DER_CHECK, true, der_detail),
            pipeline_check(json)?,
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample(model: &str) -> Value {
        let meeting = |name: &str| {
            json!({
                "meeting": name,
                "tracks": ["Mic"],
                "echo_locks": 0,
                "live_backends": [{"track": "Mic", "backend_info": {"kind": "Cpu"}}],
                "final_backend": {"kind": "Cpu"},
                "stretches": [{"track": "Mic", "use": "Reused"}],
                "speaker_windows": [{"track": "Mic", "use": "Reused"}],
                "speakers_found": 4,
            })
        };
        json!({
            "mode": "in_person",
            "selected_backend": "cpu",
            "model": {"name": model},
            "meetings": [meeting("IS1009a"), meeting("ES2004a")],
            "metrics": [{
                "id": WER_ID, "value": 31.5, "unit": "%", "backend": "cpu", "model": model,
                "unscored_words": 12,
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
    fn m10_spawns_m2_prod_in_person_with_the_named_model() {
        let args = in_person_args(Path::new("r"), "a-model", Path::new("m"), Path::new("f"));
        let args: Vec<String> = args
            .iter()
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
        // Built, never `cargo run`.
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
        assert_eq!(out.measurements[0].value, Some(31.5));
        assert_eq!(out.measurements[0].backend.as_deref(), Some("cpu"));
        // The framework finds no missing, extra or unit-mismatched measurement.
        let rows = super::super::evaluate(&selected, &out.measurements);
        assert_eq!(rows.len(), selected.len(), "{rows:?}");
        assert!(rows.iter().all(|r| r.pass), "{rows:?}");
        // The DER is a Check, never a measurement, and it always passes (informational).
        let der = out.checks.iter().find(|c| c.name == DER_CHECK).unwrap();
        assert!(der.pass);
        let detail = der.detail.as_deref().unwrap();
        assert!(
            detail.contains("informational") && detail.contains("24.00%"),
            "{detail}"
        );
        assert!(out.measurements.iter().all(|m| m.id != DER_ID));
        let pipeline = out
            .checks
            .iter()
            .find(|c| c.name == PIPELINE_CHECK)
            .unwrap();
        assert!(pipeline.pass, "{pipeline:?}");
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
    fn m10_pipeline_check_fails_unless_every_meeting_was_in_person_on_the_cpu() {
        let check = |f: &dyn Fn(&mut Value)| {
            let mut j = sample("a-model");
            f(&mut j);
            let out = evaluate(&j, "a-model").unwrap();
            out.checks
                .into_iter()
                .find(|c| c.name == PIPELINE_CHECK)
                .unwrap()
                .pass
        };
        assert!(check(&|_| {}));
        assert!(!check(
            &|j| j["meetings"][1]["tracks"] = json!(["Mic", "Reference"])
        ));
        assert!(!check(&|j| j["meetings"][0]["echo_locks"] = json!(1)));
        assert!(!check(
            &|j| j["meetings"][0]["final_backend"]["kind"] = json!("Cuda")
        ));
        assert!(!check(&|j| j["meetings"][0]["live_backends"] = json!([])));
        let mut j = sample("a-model");
        j["meetings"] = json!([]);
        assert!(evaluate(&j, "a-model").is_err());
    }
}
