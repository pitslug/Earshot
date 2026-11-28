"""Runs meeteval's tcORC-WER on invented cases (T10.6a, `cargo xtask meeteval-cases`).

Usage: python meeteval_cases.py <inputs.json> <expected.json>

Reads the cases of <inputs.json> (invented words only) and writes, for each, the counts of
`meeteval.wer.wer.time_constrained_orc.time_constrained_orc_wer` called with the case's
collar and every other argument at meeteval's default. The hypothesis is one stream (one
speaker). Earshot's Rust port in `crates/earshot-runtime/examples/m2_prod/tcorc.rs` is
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


def main(inputs_path, expected_path):
    with open(inputs_path, encoding="utf-8") as f:
        inputs = json.load(f)
    rng = random.Random(inputs["random"]["seed"])
    cases = list(inputs["cases"])
    cases += [random_case(rng, i) for i in range(inputs["random"]["count"])]
    for s in inputs.get("scale", []):
        cases.append(scale_case(rng, s["reference_words"], s["hypothesis_words"], s["collar"]))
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
