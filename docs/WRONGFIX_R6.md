# Wrong answers in the data reasoner, round 6: refuse what the grounding cannot prove (pre-registered)

Written and committed before any reasoner change. Everything above "Results" is frozen; deviations go at the end.

## Problem

The unchanged system gave 3 wrong of 90 answered on F3hand (docs/COVERAGE_R4.md on branch `brain-coverage`), so "0 wrong" does not hold in general.
F3 is burned and used here as development data. The six failures (three unchanged system, three coverage switch) have these root causes:

1. **Threshold bound to the wrong column.** A comparison takes the nearest earlier word that has any column link. In "pickups with fewer than 10 bags"
   that word is the table noun `pickups`, which part-matches `pickup_id` and `pickup_date`; the noun after the number is ignored.
2. **Weak part match taken as a column.** `pickups` -> `pickup_id` / `pickup_date`; the task models then break the tie without lexical proof.
3. **Ambiguous word read as an operation.** "across <table>" read as "per"; a numeric column after "number of" read as COUNT(DISTINCT).
4. **Meaningful words dropped silently.** "value" is a stopword; the measure disappears and `SELECT *` is returned.

## Design: a verifier that only removes answers

The grammar and the models propose exactly what they propose today. A verification step inside the grammar then accepts the reading or refuses it.
It never changes the SQL, never rebinds a column, and no threshold, margin or guard changes. It covers rule readings and model readings alike.
Stored owner-taught question -> SQL mappings are not touched; an owner-taught alias counts as a proven link.

- V1 thresholds: the column must stand directly before the comparison and must not be a table noun; a noun directly after the number must be the
  same column; an aggregate directly before the column (a condition on a group) refuses; id-like columns only when named in full.
- V2 id-like columns (`*_id`, key, code, number, ...) are never summed, averaged, ranked or compared with a quantity; percentages and averages are not summed.
- V3 column proof: every content part of a numeric column's name must be said in the question (units, generic suffixes and the table's own name
  excepted); prefix and one-letter matches only when long and unique; a model link needs the same proof or an exact alias seen in training; a model may break a tie only when exactly one side is proven.
- V4 aggregates: two different aggregates, count together with another aggregate (except "total number of <numeric column>"), "number of <numeric column>" alone, top N
  without a stated aggregate, and ambiguous words (across, amount, value, volume, figure, size) read as an operation all refuse.
- V5 nothing dropped: "value", "or" between unlike things, leftover month / year / distinct / columns, several date ranges, and "which / who / where ... highest" refuse.
- V6 joins: a sum, average or count across two tables needs the other side's join key to be unique, and the counted noun must be the many-side table.
- V7 grouping by the measured table's own row noun, and a listing whose column has duplicates without "distinct", refuse.

## Blind set F4

Written by a separate agent that was told to read no code, docs or earlier set; not read by the developer. 7 new schemas, 319 answerable and 161 must-refuse
questions, each gold checked twice (DuckDB and plain Python). Folder `C:/Users/skathera/kw/cov-blind4`, last line of `SHA256.txt`:
`41692ab2576538b2e10d28de3de51149f73533cc1c142686c4c2873774b41153`. F4 is run once, on the final committed code. If anything is changed after that, F4 is burned.

## Measurement

Harness `wrongfix_score_sets` (ignored test) reads question files and CSV tables, writes the SQL of four systems: before / after, each with rules only and with the
round-2 models (same models for before and after). `scripts/wrongfix_score.py` executes answer and gold in DuckDB. Any answer to a must-refuse question is wrong.
Debatable gold still counts as wrong.

## Exit tests

- (W1) F4: wrong = 0 after, in both modes. The claim is reported with the exact two-sided 95% upper bound; with fewer than 100 answered it is labelled too weak to support a claim.
- (W2) F1, F2, F2-R, F3 (all parts), frozen S7-S8 and the 60-set: wrong = 0 after, in both modes. The two as-of questions of the 60-set are judged by our own engine,
  because DuckDB was already known to disagree with our as-of SQL form before this round.
- (W3) Only removals: on every set and in both modes, every answer after is the same SQL as the answer before.
- (W4) `cargo test --offline -p kore-self` passes; a failing test is rerun alone and both results are reported.
- Coverage has no target; the drop is reported per set.

## Results
