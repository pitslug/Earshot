# How `asr.wer_ami_sdm` is scored (M10, T10.6a)

This is the definition of the gated value of `accept m10` (PLAN.md 4.2, threshold <= 40%,
provisional). It was written down on 2026-11-29, after the decisions below had been made and
measured, and before any further measurement. A change to any parameter here changes this file,
the pins in `xtask/src/accept/m10.rs` (and `m2_prod`'s `tcorc` constants), and, when the scoring
code changes, `fixtures/meeteval/tcorc_expected.json` and its SHA-256 pin, all in one commit.

## What is measured

- **Pipeline:** the in-person pipeline of T10.4b (`m2_prod --in-person`, earshot-runtime): a
  live mic-only session on each pinned AMI meeting's single distant microphone (`IS1009a`,
  `ES2004a`, `Array1-01`), then the final pass. The words scored are the stored Final segments'
  words.
- **Model:** Parakeet TDT 0.6B v2 (`parakeet-tdt-0.6b-v2`) on the CPU, a PLAN D22 default (the
  owner, 2026-11-29). `M10_MODEL` in `xtask/src/accept/m10.rs`.

## The metric

meeteval's time-constrained ORC-WER (tcORC-WER), meeteval 0.4.3 (PyPI source archive SHA-256
`02d3a359f375d39c67dfb8fe1c061e7dac19d6fc1fb89ee72d793a5813dafeb2`), ported exactly to Rust in
`crates/earshot-runtime/examples/m2_prod/tcorc.rs` (each part cites meeteval's file). The port is
checked against meeteval's own output: `cargo xtask meeteval-cases` builds meeteval from that
archive and writes `fixtures/meeteval/tcorc_expected.json` (invented words only, including a
meeting-sized case with pruning off); `m2_prod_tcorc_matches_meeteval_on_every_committed_case`
must pass.

- **Reference:** every speaker's AMI oracle segments, with the spans, words and UEM clipping of
  `asr.wer_ami_ihm` (`asr_eval/refs.rs`): a speaker's words in a segment are those starting in
  `[segment start, segment end)`. Each segment's text goes through the Whisper normaliser
  (`earshot_core::metrics::normalize::normalize_english`). A speaker's words outside every
  segment are added as deletions (zero in both meetings so far).
- **Hypothesis:** the pipeline's words as one stream (one speaker). The stream is the words of
  every live Final segment, in the order the store lists the segments, stable-sorted by word
  start time (words with equal starts keep that order). It is given to the metric as segments
  (`in_person::hypothesis_segments`, this harness's rule, written after measuring; not a
  meeteval default). Each word is its own segment with its own span, except where the
  normaliser joins words (spoken numbers): a boundary is kept only where normalising the
  current group and the whole rest of the stream apart gives the same tokens as normalising
  them together. So the segments' tokens, concatenated, are the normaliser's tokens of the
  whole stream, and a joined segment spans from its earliest start to its latest end. A filler
  the normaliser removes leaves an empty segment, which the metric drops.
- **Token times:** on both sides meeteval's defaults time the tokens inside their segment's span:
  reference `character_based`, hypothesis `character_based_points`.
- **Sorting:** meeteval's default, `segment`, on both sides (stable, so equal starts keep input
  order: speaker load order).
- **Collar:** 5 s, applied to the hypothesis only.
- **Counts:** S, D, I and N summed over the two meetings; the value is `100 (S + D + I) / N`.

## Pinned parameters

`m2_prod` reports each, and `accept m10` fails on any other value or a missing one:

| Key | Value |
|---|---|
| `collar_s` | 5.0 |
| `informational_collars_s` | [0.0, 1.0] |
| `meeteval` | 0.4.3 |
| `reference_word_timing` | character_based |
| `hypothesis_word_timing` | character_based_points |
| `reference_sort` | segment |
| `hypothesis_sort` | segment |
| `word_timed_collars_s` | [0.0, 1.0, 5.0] |
| `word_timed_reference_times` | ami_words |

The timing and sort values are labels of what the port claims. The behaviour itself is held by
the port's test against meeteval's output. The last two rows are the word-timed readings'
(below): informational, never gated.

## Informational readings (never gated)

- **tcORC-WER at collars 0 s and 1 s**, per meeting and in total. They must have the gated N
  (per meeting too), and errors must not rise with the collar
  (`errors(0 s) >= errors(1 s) >= errors(5 s)`).
- **How meeteval times the two sides** (meeteval 0.4.3 source; the lines are cited in
  `tcorc.rs`): the reference has no word times, so meeteval estimates each reference word's
  interval inside its oracle segment in proportion to its characters; each hypothesis word is a
  point; the collar widens only the hypothesis; a word can be correct or substituted only where
  the intervals overlap strictly. A pair that cannot match at a tighter collar costs at most a
  deletion and an insertion (many become substitutions or matches elsewhere instead).
- **`collar_diagnostic`** gives counts only: of the N words correct at 5 s
  (`correct_at_gated`, which equals `N - S - D` of the gated reading), X fall outside their
  character-estimated reference interval at 0 s (on or outside it) and Y are 1 s or more
  outside it. The counts do not say why a word falls outside.
- **Per-segment readings** (T10.6a's first rules): membership by where a word starts, a word in
  several segments scored once in the one it overlaps most, ties to the segment that started
  earlier then the earlier speaker, words in no segment as normalised insertions; and the
  variants (ties to the later start, membership by any overlap, the T10.6c every-placement
  reading with and without insertions, each word once with words in no segment unscored).
- **Hypothesis grouping counts:** segments, joined segments, joined segments that cross a
  reference segment boundary, tokens.
- **Word-timed tcORC-WER at collars 0, 1 and 5 s** (T10.6e, decided by the coordinator under
  the owner's delegation, 2026-11-29), per meeting and in total, in the Check
  "informational: word-timed tcORC-WER (T10.6e)" beside the character-estimated reading at
  each collar. Everything is the gated reading's (pipeline, model, hypothesis segments and
  their point times, sorting, speakers' words outside every segment as deletions, the port)
  except how the reference words are timed:
  - **How the reference word times are read:** the same AMI manual words files `refs` reads
    (`asr_eval/refs.rs`, `parse_ami_words`, which now also keeps each `<w>`'s `endtime`), and
    the same words and segments: each speaker's words starting in `[segment start, segment
    end)` of each oracle segment, inside the UEM, in start order (checked against `refs`'
    own reference text of the segment). Each word becomes its own reference segment from its
    `starttime` to its `endtime`, which is how meeteval takes word-level references (one word
    in a segment keeps the whole span under `character_based`; no character estimate across
    words). A scored word with no `endtime`, or ending before it starts, fails the run (none
    in the pinned meetings).
  - **Normaliser joins:** words the Whisper normaliser joins inside one oracle segment
    (spoken numbers) form one segment from their earliest start to their latest end, by the
    hypothesis grouping rule above, applied segment by segment. So each oracle segment's
    tokens are exactly the gated reference's, and N is the gated N (per meeting too). One
    segment can still hold two or more tokens (a word the normaliser expands, such as a
    contraction); meeteval's estimator times those tokens inside that word's own span. The
    counts of segments, joined segments and segments holding two or more tokens are
    reported.
  - **Checks:** each reading's N equals the gated N, its WER matches its counts, errors do not
    rise with the collar (`errors(0 s) >= errors(1 s) >= errors(5 s)`), and the totals are the
    meetings' sums. The port is checked on word-timed cases too: `cargo xtask meeteval-cases`
    generates invented word-timed cases (every reference word its own segment, some of zero
    length, some holding two words, meeting-sized ones at each collar) and meeteval's counts
    for them are in `fixtures/meeteval/tcorc_expected.json`.
  - **Reading them:** T10.6e's rule (PLAN.md, fixed before measuring) compares the
    word-timed 1 s reading with the word-timed 5 s reading: within 3 points is outcome 1, at
    least 10 points above is outcome 2, anything between is outcome 3 (inconclusive). The
    Check states the counts and the outcome. No outcome changes the gated definition, collar
    or threshold.

## How each decision was made

All on 2026-11-29:

| Decision | By | How |
|---|---|---|
| Model: Parakeet TDT 0.6B v2 on the CPU | the owner | the owner's choice |
| Metric: tcORC-WER (in place of the per-segment rules measured first) | the owner | chosen after measuring |
| Collar: 5 s | the coordinator, under the owner's delegation | chosen after measuring |
| meeteval built from its pinned source archive (PyPI has no wheel) | the owner | the owner's approval |
| Token timing and sorting | meeteval's defaults | taken as they are |
| Hypothesis grouping | this harness | its own rule, written after measuring |
| Speakers' words outside every segment as deletions | this harness | as `refs` scores them |

## Where 5 s comes from

meeteval has no default collar (`--collar` is `required=True` in `meeteval/wer/__main__.py`).
The sources are:

- meeteval 0.4.3's README, whose every time-constrained example uses `--collar 5`;
- CHiME-8's tcpWER: chime-utils meeteval.py line 175 at 1528824
  (`chime_utils/scoring/meeteval.py` in github.com/chimechallenge/chime-utils, commit
  152882404f572d40769ef02bf91c5a9a9cfc9c78, `meeteval.wer.tcpwer(..., collar=5, ...)`).
  CHiME-8 scores tcpWER; the same collar is used here for tcORC-WER.
