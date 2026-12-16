# Recall v2 and the round prediction ledger (pre-registered)

Written and committed before the code. The exit test below is fixed here; the
numbers it produces are reported as measured, whatever they are.

## Problem (measured live)

`self_recall` for "KORE round lesson DuckDB still behind" returned old prose
memories, not the recent benchmark lessons recorded with `self_ingest`
(which also appends them to the versioned log). `self_plan_problem` only says
"plan stored".

## Recall v2 (`self_recall_v2`, `self_recall` unchanged)

- Reads the versioned event log (events table registered in a `KqlContext`
  through the log's read-only SQL path), latest version.
- Score per event = `w_rel * bm25_norm + w_rec * recency + w_imp * importance`.
  - `bm25_norm`: Okapi BM25 (k1 = 1.2, b = 0.75) over lower-cased word tokens of
    text + tags, divided by the best BM25 among candidates. Only events with
    BM25 > 0 are candidates.
  - `recency = 0.5 ^ (age_days / half_life_days)`, age measured from the newest
    `recorded_at` in the log (or the `as_of` argument), default half-life 7 days.
  - `importance`: an `importance:<x>` tag if present, else 0.8 for lesson-like
    kinds/tags (benchmark, lesson, decision, outcome, goal), else 0.5.
  - default weights 1.0 / 0.3 / 0.2.
- Optional `kind` filter matches the event kind or any of its tags (self_ingest
  stores its kind as a tag).
- Returns top_k with event id, kind, tags, recorded_at, text and every score part.
  Deterministic: ties break by event id.

## Round prediction ledger

`self_round_predict {round, target, prediction, confidence}`,
`self_round_outcome {round, target, outcome, won}`, `self_round_score`.
Stored only in the typed predictions / outcomes / events tables of the versioned
log (.kore). Model id `round_ledger`, question id `round:<round>:<target>`,
options `["won","lost"]`, probs `[confidence, 1-confidence]`.
Rules: an outcome without a prior prediction is refused; a prediction for an
already-resolved round/target is refused. Score = hit rate (confidence >= 0.5
predicted a win) and Brier = mean (confidence - won)^2 over resolved predictions.

## Exit test (fixed before the code)

1. Temp home (`KORE_SELF_HOME`), ~40 synthetic events via `self_ingest`: prose
   memories plus 8 benchmark lessons (kind `benchmark`), each on a known topic.
2. For each of the 8 topic queries, `self_recall_v2` must return the matching
   lesson in its top 3 for **at least 7 of 8** queries. The old `self_recall`
   hit count on the same queries is reported for comparison (not a gate).
3. Ledger: outcome without prediction refused; prediction after resolution
   refused; Brier on a known example (0.9 won, 0.2 lost, 0.6 lost ->
   (0.01 + 0.04 + 0.36) / 3 = 0.136667) and hit rate 2/3 exact.
4. Full `cargo test -p kore-self` stays at 0 failed.
