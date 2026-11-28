//! An exact port of meeteval's time-constrained ORC-WER (tcORC-WER) for one hypothesis stream
//! (T10.6a, `asr.wer_ami_sdm`; the owner's choice of 2026-11-29, made after measuring).
//!
//! Source: meeteval 0.4.3, the PyPI source archive with SHA-256
//! `02d3a359f375d39c67dfb8fe1c061e7dac19d6fc1fb89ee72d793a5813dafeb2` (pinned in
//! `xtask/python/requirements-meeteval.txt`; meeteval tags no git commit inside the archive, so
//! the archive's digest is the citation). Files below are paths inside it.
//!
//! - `meeteval/wer/wer/time_constrained_orc.py`, `time_constrained_orc_wer`: the defaults taken
//!   here are `reference_pseudo_word_level_timing='character_based'`,
//!   `hypothesis_pseudo_word_level_timing='character_based_points'`,
//!   `reference_sort='segment'`, `hypothesis_sort='segment'`. `collar` has no default there
//!   (and `--collar` is `required=True` in `meeteval/wer/__main__.py`); [`COLLAR_S`] is the
//!   value of every example in meeteval's README.
//! - `meeteval/wer/preprocess.py`, `_preprocess_single`: segments sorted by `start_time` with
//!   Python's stable `sorted` (equal starts keep input order); words split on white space; an
//!   empty segment becomes one empty word; pseudo-word-level times from the segment span; the
//!   collar only on the hypothesis (`preprocess`: `collar=None` for the reference) and only when
//!   `collar > 0` (`apply_collar` in `meeteval/wer/wer/time_constrained.py`: start - collar,
//!   end + collar).
//! - `meeteval/wer/wer/time_constrained.py`, `character_based` and `character_based_points`:
//!   one word keeps the whole span; otherwise each word gets a share proportional to its
//!   length in characters, `start + (end - start) / total * cumulative`; points are the middle
//!   of those intervals, `(b + a) / 2`.
//! - `meeteval/wer/wer/orc.py`, `_orc_error_rate`: empty words are dropped from both sides.
//!   With one hypothesis stream every reference segment is assigned to it, so the reference
//!   that is scored is every segment's words in sorted segment order (`apply_orc_assignment`
//!   keeps the first-seen order of `segment_index`, `meeteval/io/seglst.py` `groupby`), and the
//!   counts are `_time_constrained_siso_error_rate` of that sequence against the stream.
//! - `meeteval/wer/matching/cy_levenshtein.pyx`,
//!   `_time_constrained_levenshtein_distance_with_alignment`: empty sides are all insertions
//!   or all deletions; `prune='auto'` is on only when both timing lists have non-decreasing
//!   starts counted from 0 (`_timings_sorted`, so a negative collared start turns it off).
//! - `meeteval/wer/matching/levenshtein.h`, `time_constrained_levenshtein_distance_with_alignment_`
//!   and `overlaps`: the matrix, pruning, `unsigned int` arithmetic (ported as wrapping `u32`)
//!   and the backtracking order that splits substitutions, deletions and insertions.
//!
//! Checked against meeteval itself: `fixtures/meeteval/tcorc_expected.json`, written by
//! `cargo xtask meeteval-cases`.

use earshot_core::metrics::wer::WerCounts;

/// The collar (seconds) applied to hypothesis words: meeteval has no default; 5 s is the
/// value in every example of its README.
pub const COLLAR_S: f64 = 5.0;

/// One segment given to the metric: its span (seconds) and its words (already normalised,
/// split on white space; may be empty).
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub words: Vec<String>,
}

/// `character_based` (module docs).
fn character_based(span: (f64, f64), words: &[String]) -> Vec<(f64, f64)> {
    match words.len() {
        0 => Vec::new(),
        1 => vec![span],
        _ => {
            let lengths: Vec<usize> = words.iter().map(|w| w.chars().count()).collect();
            let total: usize = lengths.iter().sum();
            let character_length = (span.1 - span.0) / total as f64;
            let mut out = Vec::with_capacity(words.len());
            let mut start = 0usize;
            for l in lengths {
                let end = start + l;
                out.push((
                    span.0 + character_length * start as f64,
                    span.0 + character_length * end as f64,
                ));
                start = end;
            }
            out
        }
    }
}

/// `character_based_points` (module docs).
fn character_based_points(span: (f64, f64), words: &[String]) -> Vec<(f64, f64)> {
    character_based(span, words)
        .into_iter()
        .map(|(a, b)| {
            let p = (b + a) / 2.0;
            (p, p)
        })
        .collect()
}

/// Segments to timed words: stable sort by start, an empty segment as one empty word, the
/// pseudo-word-level times, then empty words dropped.
/// A pseudo-word-level timing strategy: a segment's span and words to one span per word.
type Timing = fn((f64, f64), &[String]) -> Vec<(f64, f64)>;

fn timed_words(
    segments: &[Segment],
    timing: Timing,
    collar: f64,
) -> (Vec<String>, Vec<(f64, f64)>) {
    let mut sorted: Vec<&Segment> = segments.iter().collect();
    sorted.sort_by(|a, b| a.start.partial_cmp(&b.start).expect("finite times"));
    let mut words = Vec::new();
    let mut times = Vec::new();
    for s in sorted {
        let ws = if s.words.is_empty() {
            vec![String::new()]
        } else {
            s.words.clone()
        };
        for (w, t) in ws.iter().zip(timing((s.start, s.end), &ws)) {
            let t = if collar > 0.0 {
                (t.0 - collar, t.1 + collar)
            } else {
                t
            };
            if !w.is_empty() {
                words.push(w.clone());
                times.push(t);
            }
        }
    }
    (words, times)
}

/// `overlaps` in levenshtein.h: `a.first < b.second && a.second > b.first`.
fn overlaps(a: (f64, f64), b: (f64, f64)) -> bool {
    a.0 < b.1 && a.1 > b.0
}

/// `_timings_sorted` in cy_levenshtein.pyx (`last_begin` starts at 0).
fn timings_sorted(timing: &[(f64, f64)]) -> bool {
    let mut last_begin = 0.0;
    for t in timing {
        if t.0 < last_begin {
            return false;
        }
        last_begin = t.0;
    }
    true
}

/// `time_constrained_levenshtein_distance_with_alignment_` with unit costs (levenshtein.h),
/// returning the counts of its backtracking.
fn tc_levenshtein(
    reference: &[String],
    hypothesis: &[String],
    reference_timing: &[(f64, f64)],
    hypothesis_timing: &[(f64, f64)],
    prune: bool,
) -> WerCounts {
    const COST: u32 = 1;
    let (r_len, h_len) = (reference.len(), hypothesis.len());
    let max_value = u32::MAX - COST;
    let mut matrix = vec![vec![max_value; h_len + 1]; r_len + 1];
    matrix[0][0] = 0;
    for i in 1..=h_len {
        matrix[0][i] = matrix[0][i - 1].wrapping_add(COST);
    }
    let mut start_hyp_index = 1usize;
    let mut ref_end_time = reference_timing[0].1;
    for ref_index in 0..r_len {
        let ref_interval = reference_timing[ref_index];
        // `std::max(ref_interval.second, ref_end_time)`: the first when not less (the times
        // are finite: a NaN would already have failed the sort in `timed_words`).
        if ref_interval.1 >= ref_end_time {
            ref_end_time = ref_interval.1;
        }
        if prune {
            while start_hyp_index < h_len + 1 {
                if hypothesis_timing[start_hyp_index - 1].1 > ref_interval.0 {
                    break;
                }
                start_hyp_index += 1;
            }
        }
        let (before, after) = matrix.split_at_mut(ref_index + 1);
        let prev_row = &before[ref_index];
        let row = &mut after[0];
        row[start_hyp_index - 1] = prev_row[start_hyp_index - 1].wrapping_add(COST);
        let mut hyp_index = start_hyp_index;
        while hyp_index < h_len + 1 {
            let hyp_interval = hypothesis_timing[hyp_index - 1];
            if prune && hyp_interval.0 > ref_end_time {
                break;
            }
            let ins_or_del = row[hyp_index - 1]
                .wrapping_add(COST)
                .min(prev_row[hyp_index].wrapping_add(COST));
            row[hyp_index] = if overlaps(ref_interval, hyp_interval) {
                let diagonal = prev_row[hyp_index - 1].wrapping_add(
                    if hypothesis[hyp_index - 1] == reference[ref_index] {
                        0
                    } else {
                        COST
                    },
                );
                ins_or_del.min(diagonal)
            } else {
                ins_or_del
            };
            hyp_index += 1;
        }
        if prune {
            if ref_index < r_len - 1 {
                while hyp_index < h_len + 1 {
                    row[hyp_index] = row[hyp_index - 1].wrapping_add(COST);
                    if hypothesis_timing[hyp_index - 1].0 > reference_timing[ref_index + 1].1 {
                        break;
                    }
                    hyp_index += 1;
                }
            } else {
                while hyp_index < h_len + 1 {
                    row[hyp_index] = row[hyp_index - 1].wrapping_add(COST);
                    hyp_index += 1;
                }
            }
        }
    }
    // Backtracking (levenshtein.h): a correct or substitution step only when strictly
    // cheaper than both others, then a deletion only when strictly cheaper than an insertion.
    let mut out = WerCounts {
        ref_words: r_len,
        ..WerCounts::default()
    };
    let (mut ref_index, mut hyp_index) = (r_len, h_len);
    while ref_index > 0 || hyp_index > 0 {
        if ref_index == 0 {
            hyp_index -= 1;
            out.insertions += 1;
        } else if hyp_index == 0 {
            ref_index -= 1;
            out.deletions += 1;
        } else {
            let cost_insertion = matrix[ref_index][hyp_index - 1].wrapping_add(COST);
            let cost_deletion = matrix[ref_index - 1][hyp_index].wrapping_add(COST);
            if overlaps(
                hypothesis_timing[hyp_index - 1],
                reference_timing[ref_index - 1],
            ) {
                let same = reference[ref_index - 1] == hypothesis[hyp_index - 1];
                let cost_cor_sub =
                    matrix[ref_index - 1][hyp_index - 1].wrapping_add(if same { 0 } else { COST });
                if cost_cor_sub < cost_deletion.min(cost_insertion) {
                    ref_index -= 1;
                    hyp_index -= 1;
                    if !same {
                        out.substitutions += 1;
                    }
                    continue;
                }
            }
            if cost_deletion < cost_insertion {
                ref_index -= 1;
                out.deletions += 1;
            } else {
                hyp_index -= 1;
                out.insertions += 1;
            }
        }
    }
    out
}

/// tcORC-WER counts of `reference` (every speaker's segments) against one hypothesis stream
/// (`hypothesis`, its segments) with `collar` seconds (module docs). `ref_words` is the number
/// of reference words scored.
#[must_use]
pub fn tcorc_counts(reference: &[Segment], hypothesis: &[Segment], collar: f64) -> WerCounts {
    let (r_words, r_times) = timed_words(reference, character_based, 0.0);
    let (h_words, h_times) = timed_words(hypothesis, character_based_points, collar);
    if r_words.is_empty() {
        return WerCounts {
            insertions: h_words.len(),
            ..WerCounts::default()
        };
    }
    if h_words.is_empty() {
        return WerCounts {
            ref_words: r_words.len(),
            deletions: r_words.len(),
            ..WerCounts::default()
        };
    }
    let prune = timings_sorted(&r_times) && timings_sorted(&h_times);
    tc_levenshtein(&r_words, &h_words, &r_times, &h_times, prune)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn segments(v: &Value) -> Vec<Segment> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| Segment {
                start: s["start"].as_f64().unwrap(),
                end: s["end"].as_f64().unwrap(),
                words: s["words"]
                    .as_str()
                    .unwrap()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect(),
            })
            .collect()
    }

    #[test]
    fn m2_prod_tcorc_matches_meeteval_on_every_committed_case() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/meeteval/tcorc_expected.json");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "{}: {e}; regenerate it with `cargo xtask meeteval-cases`",
                path.display()
            )
        });
        let doc: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(doc["meeteval"], "0.4.3");
        let cases = doc["cases"].as_array().unwrap();
        assert!(cases.len() >= 300, "{} cases", cases.len());
        let mut errors_seen = 0;
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let got = tcorc_counts(
                &segments(&case["reference"]),
                &segments(&case["hypothesis"]),
                case["collar"].as_f64().unwrap(),
            );
            let e = &case["expected"];
            let want = (
                e["length"].as_u64().unwrap() as usize,
                e["substitutions"].as_u64().unwrap() as usize,
                e["deletions"].as_u64().unwrap() as usize,
                e["insertions"].as_u64().unwrap() as usize,
            );
            assert_eq!(
                (
                    got.ref_words,
                    got.substitutions,
                    got.deletions,
                    got.insertions
                ),
                want,
                "case {name}"
            );
            assert_eq!(got.errors() as u64, e["errors"].as_u64().unwrap(), "{name}");
            errors_seen += got.errors();
        }
        // The cases exercise errors of every kind, not only perfect matches.
        assert!(errors_seen > 1000, "{errors_seen}");
    }

    #[test]
    fn m2_prod_tcorc_character_based_timing_and_pruning_rule() {
        let w = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(character_based((1.0, 2.0), &w("abc")), [(1.0, 2.0)]);
        assert_eq!(
            character_based((0.0, 4.0), &w("a bbb")),
            [(0.0, 1.0), (1.0, 4.0)]
        );
        assert_eq!(
            character_based_points((0.0, 4.0), &w("a bbb")),
            [(0.5, 0.5), (2.5, 2.5)]
        );
        // A negative start (a collared word near 0) turns pruning off.
        assert!(timings_sorted(&[(0.0, 1.0), (1.0, 2.0)]));
        assert!(!timings_sorted(&[(-1.0, 1.0)]));
        assert!(!timings_sorted(&[(2.0, 3.0), (1.0, 4.0)]));
    }
}
