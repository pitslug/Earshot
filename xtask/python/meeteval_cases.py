"""Runs meeteval's tcORC-WER on invented cases (T10.6a, `cargo xtask meeteval-cases`).

Usage: python meeteval_cases.py <inputs.json> <expected.json>

Reads the cases of <inputs.json> (invented words only) and writes, for each, the counts of
`meeteval.wer.wer.time_constrained_orc.time_constrained_orc_wer` called with the case's
collar and every other argument at meeteval's default. The hypothesis is one stream (one
speaker). The word-timed cases (T10.6e) give every reference word its own segment, as
meeteval takes word-level references. Earshot's Rust port in `crates/earshot-runtime/examples/m2_prod/tcorc.rs` is
compared with this file; its values are never written by hand.
"""

import importlib.metadata
import json
import random
import sys

try:
    import numpy  # noqa: F401  meeteval's pseudo-word-level timing imports it
    from meeteval.wer.wer.time_constrained_orc import time_constrained_orc_wer
except ImportError as e:
    sys.exit(
        f"meeteval_cases.py: missing Python module ({e}); run `cargo xtask meeteval-cases`, "
        "which installs the pinned requirements into target/meeteval/venv"
    )


def segment(s, speaker):
    return {
        "session_id": "case",
        "speaker": speaker,
        "start_time": float(s["start"]),
        "end_time": float(s["end"]),
        "words": s["words"],
    }


VOCABULARY = ["red", "green", "blue", "amber", "lemon", "lime", "teal", "plum"]
COLLARS = [5.0, 5.0, 5.0, 1.0, 0.25, 0.0]


def grid(rng, low, high):
    """A time on the 1/8 s grid in [low, high]: exact in binary, so it parses identically."""
    return rng.randint(int(low * 8), int(high * 8)) / 8


def random_case(rng, index):
    reference = []
    for speaker in ["A", "B", "C"][: rng.randint(1, 3)]:
        for _ in range(rng.randint(0, 4)):
            start = grid(rng, 0, 60)
            end = start + grid(rng, 0.25, 8)
            words = " ".join(rng.choice(VOCABULARY) for _ in range(rng.randint(0, 6)))
            reference.append({"speaker": speaker, "start": start, "end": end, "words": words})
    hypothesis = []
    for _ in range(rng.randint(0, 25)):
        start = grid(rng, 0, 70)
        end = start + grid(rng, 0, 1.5)
        words = " ".join(rng.choice(VOCABULARY) for _ in range(rng.choice([1, 1, 1, 1, 2, 3])))
        hypothesis.append({"start": start, "end": end, "words": words})
    return {
        "name": f"random_{index:03d}",
        "collar": rng.choice(COLLARS),
        "reference": reference,
        "hypothesis": hypothesis,
    }


def scale_case(rng, reference_words, hypothesis_words, collar):
    """One meeting-sized case: four speakers' segments overlapping in time (so the reference
    timings are not sorted and pruning is off), about `reference_words` reference tokens and
    `hypothesis_words` hypothesis words near them with substitutions, drops and extras, so
    meeteval's own `errors == distance` check runs at that size."""
    reference = []
    truth = []
    t = 0.0
    while sum(len(s["words"].split()) for s in reference) < reference_words:
        speaker = rng.choice(["A", "B", "C", "D"])
        start = max(0.0, t - grid(rng, 0, 3))
        n = rng.randint(1, 20)
        end = start + n * 0.375 + grid(rng, 0, 2)
        words = [rng.choice(VOCABULARY) for _ in range(n)]
        reference.append({"speaker": speaker, "start": start, "end": end, "words": " ".join(words)})
        step = (end - start) / n
        truth += [(w, start + i * step, start + (i + 1) * step) for i, w in enumerate(words)]
        t = end
    truth.sort(key=lambda x: x[1])
    hypothesis = []
    for w, s, e in truth:
        if len(hypothesis) >= hypothesis_words:
            break
        r = rng.random()
        if r < 0.12:
            continue
        if r < 0.24:
            w = rng.choice(VOCABULARY)
        shift = grid(rng, 0, 1) - 0.5
        # Back onto the 1/8 s grid (rounding keeps start <= end).
        start, end = (max(0.0, round((x + shift) * 8) / 8) for x in (s, e))
        hypothesis.append({"start": start, "end": end, "words": w})
        if rng.random() < 0.05:
            extra = round(e * 8) / 8
            hypothesis.append({"start": extra, "end": extra + 0.25,
                               "words": rng.choice(VOCABULARY)})
    return {"name": f"scale_{reference_words}_{hypothesis_words}_collar_{collar:g}",
            "collar": collar, "reference": reference, "hypothesis": hypothesis}


WORD_COLLARS = [0.0, 0.0, 1.0, 1.0, 5.0, 0.25]


def word_timed_reference(rng, n_speakers, utterances, max_words, horizon, long_runs=False):
    """Word-timed reference segments (T10.6e): every reference word its own segment with its
    own span (some of zero length, as a few AMI words are), and now and then a segment of two
    words in one span (one AMI word the normaliser turns into two tokens, such as a
    contraction). With `long_runs`, some segments hold three or four words instead (a run
    the normaliser joins, such as a spoken number, or an expansion past two tokens).
    Speakers overlap in time; one speaker's words never do. Also returns the
    true (word, start, end) of every token, the middle of its share of the span."""
    reference = []
    truth = []
    for speaker in ["A", "B", "C", "D"][:n_speakers]:
        t = grid(rng, 0, horizon)
        for _ in range(utterances):
            for _ in range(rng.randint(1, max_words)):
                start = t + grid(rng, 0, 0.5)
                end = start + rng.choice([0.0, 0.125, 0.25, 0.375, 0.5, 0.75])
                if long_runs and rng.random() < 0.3:
                    words = [rng.choice(VOCABULARY) for _ in range(rng.choice([3, 4]))]
                elif rng.random() < 0.15:
                    words = [rng.choice(VOCABULARY), rng.choice(VOCABULARY)]
                else:
                    words = [rng.choice(VOCABULARY)]
                reference.append({"speaker": speaker, "start": start, "end": end,
                                  "words": " ".join(words)})
                step = (end - start) / len(words)
                truth += [(w, start + (i + 0.5) * step) for i, w in enumerate(words)]
                t = end
            t += grid(rng, 0.5, 6)
    truth.sort(key=lambda x: x[1])
    return reference, truth


def word_timed_hypothesis(rng, truth, limit):
    """Hypothesis points near the true tokens: some dropped, some substituted, extras, and
    time shifts on the 1/8 s grid from none to 3 s either way, so that each of the collars
    0, 1 and 5 s matches a different share."""
    hypothesis = []
    for w, t in truth:
        if len(hypothesis) >= limit:
            break
        r = rng.random()
        if r < 0.1:
            continue
        if r < 0.2:
            w = rng.choice(VOCABULARY)
        shift = rng.choice([0.0, 0.0, 0.0, grid(rng, 0, 1) - 0.5, grid(rng, 0, 6) - 3.0])
        at = max(0.0, round((t + shift) * 8) / 8)
        hypothesis.append({"start": at, "end": at + rng.choice([0.0, 0.125, 0.25]),
                           "words": w})
        if rng.random() < 0.05:
            extra = grid(rng, 0, at + 2)
            hypothesis.append({"start": extra, "end": extra, "words": rng.choice(VOCABULARY)})
    return hypothesis


def word_timed_case(rng, index):
    reference, truth = word_timed_reference(
        rng, rng.randint(1, 4), rng.randint(1, 3), 8, 20)
    return {
        "name": f"word_timed_{index:03d}",
        "collar": rng.choice(WORD_COLLARS),
        "reference": reference,
        "hypothesis": word_timed_hypothesis(rng, truth, 10**9),
    }


def word_timed_long_case(rng, index):
    """A word-timed case whose reference has segments of three and four words in one span."""
    reference, truth = word_timed_reference(
        rng, rng.randint(1, 4), rng.randint(1, 3), 8, 20, long_runs=True)
    return {
        "name": f"word_timed_long_{index:03d}",
        "collar": rng.choice(WORD_COLLARS),
        "reference": reference,
        "hypothesis": word_timed_hypothesis(rng, truth, 10**9),
    }


def word_timed_scale_case(rng, reference_words, hypothesis_words, collar):
    """One meeting-sized word-timed case: four speakers, about `reference_words` tokens."""
    utterances = max(1, reference_words // (4 * 10))
    reference, truth = word_timed_reference(rng, 4, utterances, 19, 30)
    return {
        "name": f"word_timed_scale_{reference_words}_{hypothesis_words}_collar_{collar:g}",
        "collar": collar,
        "reference": reference,
        "hypothesis": word_timed_hypothesis(rng, truth, hypothesis_words),
    }


def main(inputs_path, expected_path):
    with open(inputs_path, encoding="utf-8") as f:
        inputs = json.load(f)
    rng = random.Random(inputs["random"]["seed"])
    cases = list(inputs["cases"])
    cases += [random_case(rng, i) for i in range(inputs["random"]["count"])]
    for s in inputs.get("scale", []):
        cases.append(scale_case(rng, s["reference_words"], s["hypothesis_words"], s["collar"]))
    # Word-timed cases (T10.6e) from their own generator, so the cases above stay as they were.
    word_timed = inputs.get("word_timed")
    if word_timed is not None:
        wrng = random.Random(word_timed["seed"])
        cases += [word_timed_case(wrng, i) for i in range(word_timed["count"])]
        for s in word_timed.get("scale", []):
            cases.append(word_timed_scale_case(
                wrng, s["reference_words"], s["hypothesis_words"], s["collar"]))
    # Word-timed cases with three- and four-word segments, from their own seed (T10.6e review).
    long_runs = inputs.get("word_timed_long")
    if long_runs is not None:
        lrng = random.Random(long_runs["seed"])
        cases += [word_timed_long_case(lrng, i) for i in range(long_runs["count"])]
    out = []
    for case in cases:
        reference = [segment(s, s["speaker"]) for s in case["reference"]]
        hypothesis = [segment(s, "hyp") for s in case["hypothesis"]]
        er = time_constrained_orc_wer(reference, hypothesis, collar=float(case["collar"]))
        out.append({
            "name": case["name"],
            "collar": case["collar"],
            "reference": case["reference"],
            "hypothesis": case["hypothesis"],
            "expected": {
                "errors": int(er.errors),
                "length": int(er.length),
                "substitutions": int(er.substitutions),
                "deletions": int(er.deletions),
                "insertions": int(er.insertions),
            },
        })
    doc = {
        "note": "Generated by `cargo xtask meeteval-cases` from tcorc_inputs.json; never edit by hand.",
        "meeteval": importlib.metadata.version("meeteval"),
        "function": "meeteval.wer.wer.time_constrained_orc.time_constrained_orc_wer",
        "cases": out,
    }
    with open(expected_path, "w", encoding="utf-8", newline="\n") as f:
        json.dump(doc, f, indent=2, sort_keys=True)
        f.write("\n")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
