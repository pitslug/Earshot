//! `m2_prod --in-person` (T10.6c): the harness of `accept m10`'s `asr.wer_ami_sdm` (PLAN.md 4.2,
//! M10) and the SDM DER beside it, measured through the in-person pipeline of T10.4b on the AMI
//! single distant microphone. It never chooses the model: `--model` names it, and `accept m10`
//! passes the one named in `xtask/src/accept/m10.rs` (`M10_MODEL`, set by T10.6a).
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
//!   windows (`diar_stream_then_final_half_equals_the_whole_track_with_the_same_calls`); which
//!   live work the final pass reused is reported per meeting.
//! - **Final pass**: `host::after_meeting` with no summary (`post_processor`: single-track
//!   diarisation of the one mic track in the room, the in-person policy, CPU speaker models),
//!   into a scratch store under `target/m2-prod-in-person/`, deleted at the end.
//!
//! Scoring:
//!
//! - `asr.wer_ami_sdm` (%): the stored Final segments' words (production already dropped
//!   non-speech) against the oracle segments, references and scoring of `asr.wer_ami_ihm` and
//!   `ami_sdm` (`refs::AmiHeadset::score`, unchanged): the hypothesis of a speaker's segment
//!   is the meeting's words whose start lies in `[segment start, segment end)`, joined by
//!   `refs::hypothesis_text`. A word inside overlapping segments of two speakers is in both
//!   hypotheses (a distant mic hears both); a word starting outside every segment of every
//!   speaker is not scored and is counted in `unscored_words`. Corpus WER over summed
//!   `WerCounts`.
//! - `in_person.der_ami_sdm` (informational, `accept m10` reports it as a Check): the stored
//!   Final segments' spans with their speaker rows (what the pipeline keeps; its diarisation
//!   turns are not stored) against the pinned AMI `only_words` RTTMs (`rttm::parse_rttm`, as
//!   `diar_eval`), inside each meeting's UEM, NIST collar `DerConfig::nist(AMI_COLLAR_PER_SIDE_S)`,
//!   components summed over meetings. Segments without a speaker are counted and left out.
//!
//! The report holds counts and times only, never transcript text.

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
use earshot_runtime::backends::{Accelerator, ModelDir, init_onnx, onnx_library};
use earshot_runtime::host::{self, AfterMeeting, HostPost};
use earshot_runtime::in_person::{InPersonChoice, InPersonInputs, choose_in_person};
use earshot_runtime::live::{LiveConfig, RuntimeEvent, start_live};
use earshot_runtime::power::PowerSupply;
use earshot_runtime::summary_step::SkipReason;
use earshot_runtime::thermal::ThermalState;
use earshot_runtime::{Services, SystemClock, model_check, os_seeded_rng};
use earshot_store::DataDir;
use serde_json::{Value, json};

use super::{Score, backend_name, fail, refs, rttm};

/// The PLAN.md 4.2 id this mode measures (milestone m10).
pub const WER_ID: &str = "asr.wer_ami_sdm";
/// The informational DER of the same pipeline (no threshold row: the owner's decision).
pub const DER_ID: &str = "in_person.der_ami_sdm";
/// Device time of the replay's first frame (any value works).
const ORIGIN: DeviceTime = DeviceTime::from_ticks(10_000_000);

/// Seconds of a meeting time.
fn seconds(t: MeetingTime) -> f64 {
    t.as_millis() as f64 / 1000.0
}

/// The words whose start lies in `span` (seconds, `[start, end)`), in order.
pub fn words_in_span(words: &[Word], span: (f64, f64)) -> Vec<Word> {
    words
        .iter()
        .filter(|w| {
            let at = seconds(w.start);
            at >= span.0 && at < span.1
        })
        .cloned()
        .collect()
}

/// How many `words` start outside every span.
pub fn outside_every_span(words: &[Word], spans: &[(f64, f64)]) -> usize {
    words
        .iter()
        .filter(|w| {
            let at = seconds(w.start);
            !spans.iter().any(|&(a, b)| at >= a && at < b)
        })
        .count()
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

fn der_json(r: &DerResult) -> Value {
    json!({
        "total_s": r.total,
        "missed_s": r.missed,
        "false_alarm_s": r.false_alarm,
        "confusion_s": r.confusion,
        "der_percent": 100.0 * (r.missed + r.false_alarm + r.confusion) / r.total,
    })
}

/// What one meeting's pipeline left: the stored Final words and lines, and its report.
struct MeetingRun {
    words: Vec<Word>,
    lines: Vec<StoredLine>,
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
    let scratch = root
        .join("target")
        .join("m2-prod-in-person")
        .join(format!("run-{}-{meeting}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let data = DataDir::new(&scratch);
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
    let mut live_finals = 0usize;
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
                live_backends.push(json!({"track": format!("{track:?}"), "backend_info": info}));
            }
            RuntimeEvent::Transcript {
                event: TranscriptEvent::Final(_),
                ..
            } => live_finals += 1,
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
    let report = json!({
        "meeting": meeting,
        "audio_s": audio.len() as f64 / f64::from(PIPELINE_RATE.hz()),
        "tracks": tracks.iter().map(|t| format!("{t:?}")).collect::<Vec<_>>(),
        "echo_locks": outcome.echo_locks.len(),
        "live_backends": live_backends,
        "live_finals": live_finals,
        "final_backend": post.backend,
        "stretches": post
            .stretches
            .iter()
            .map(|(t, u)| json!({"track": format!("{t:?}"), "use": format!("{u:?}")}))
            .collect::<Vec<_>>(),
        "speaker_windows": post
            .speaker_windows
            .iter()
            .map(|(t, u)| json!({"track": format!("{t:?}"), "use": format!("{u:?}")}))
            .collect::<Vec<_>>(),
        "speakers_found": post.speakers.len(),
        "final_segments": post.final_segments,
        "warnings": post.warnings.len(),
        "record_s": record_s,
        "post_s": post_s,
    });
    drop(services);
    let _ = std::fs::remove_dir_all(&scratch);
    MeetingRun {
        words,
        lines,
        report,
    }
}

/// Runs the in-person harness (module docs) and returns the report: `mode`, `model`,
/// `metrics` (exactly [`WER_ID`]) and `informational` (exactly [`DER_ID`]).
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
    let set = refs::load_ami_sdm(fixtures, &refs::AMI_MEETINGS).unwrap_or_else(|e| fail(e));
    let mut score = Score::default();
    let mut outside = WerCounts::default();
    let mut unscored = 0usize;
    let mut der_results = Vec::new();
    let mut meetings = Vec::new();
    let mut without_speaker = 0usize;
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
        let mut meeting_score = Score::default();
        let mut all_spans = Vec::new();
        for h in &speakers {
            let hyps: Vec<String> = h
                .plan
                .spans
                .iter()
                .map(|&span| refs::hypothesis_text(&words_in_span(&ran.words, span)))
                .collect();
            let counts = h.score(&hyps).unwrap_or_else(|e| fail(e));
            for (&c, r) in counts.segments.iter().zip(&h.ranges) {
                for s in [&mut score, &mut meeting_score] {
                    s.add(c, r.len(), Duration::ZERO);
                }
            }
            for s in [&mut score, &mut meeting_score] {
                s.add(counts.outside, 0, Duration::ZERO);
            }
            outside += counts.outside;
            all_spans.extend_from_slice(&h.plan.spans);
        }
        let meeting_unscored = outside_every_span(&ran.words, &all_spans);
        unscored += meeting_unscored;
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
        report["score"] = meeting_score.json();
        report["unscored_words"] = json!(meeting_unscored);
        report["hypothesis_words"] = json!(ran.words.len());
        report["der"] = der_json(&r);
        report["lines_without_speaker"] = json!(without);
        report["uem"] = json!([first.uem.0, first.uem.1]);
        eprintln!(
            "m2_prod: in-person: {meeting} WER {:.3}%, DER {:.3}%",
            meeting_score.percent(),
            100.0 * r.der()
        );
        meetings.push(report);
        der_results.push(r);
    }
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
    let name = backend_name(backend);
    json!({
        "mode": "in_person",
        "selected_backend": name,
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
        "meetings": meetings,
        "metrics": [{
            "id": WER_ID,
            "value": score.percent(),
            "unit": "%",
            "backend": name,
            "model": model,
            "score": score.json(),
            "outside_segments": {
                "ref_words": outside.ref_words,
                "deletions": outside.deletions,
            },
            "unscored_words": unscored,
        }],
        "informational": [{
            "id": DER_ID,
            "value": der_percent,
            "unit": "%",
            "backend": name,
            "model": model,
            "total_s": total,
            "missed_s": missed,
            "false_alarm_s": false_alarm,
            "confusion_s": confusion,
            "lines_without_speaker": without_speaker,
            "collar_per_side_s": AMI_COLLAR_PER_SIDE_S,
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(start_ms: u64) -> Word {
        Word {
            text: format!("w{start_ms}"),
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
        // Words outside every span are counted, never dropped silently.
        assert_eq!(outside_every_span(&words, &[(1.0, 2.0), (1.5, 2.5)]), 2);
        assert_eq!(outside_every_span(&words, &[]), words.len());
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
}
