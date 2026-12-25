# Wrong answers in the data reasoner, round 7: ties and identifier quoting (pre-registered)

Written and committed before any code change. Everything above "Results" is frozen; deviations go at the end.

## Problem

Blind set F5 (docs/WRONGFIX_R6.md): 14 wrong of 171 answered. 12 are ties (a top N cut between equal values, several rows on the latest or first date),
2 are a column named `limit` written into the SQL without quotes.

## Principle

If an answer depends on an arbitrary choice between equally good rows, the brain does not answer. This is decided by running a query on the data, never by the wording.

## Design

- Q1 quoting: every table, column and output name the reasoner and the template proposer write into SQL goes through one function (`ask::qi`: double quotes, inner quotes doubled).
  The engine session used for asking is pinned to read `"x"` as an identifier. Which columns can be linked does not change: names with spaces or non-ASCII letters stay unlinked (refused), so quoting cannot add new readings.
- C1 top N: the same grouped query is run with N + 1 rows. Refuse when row N + 1 has the key of row N (the count of rows with the N-th key is larger than the number needed to fill N),
  or when one of the first N keys is empty. Fewer than N + 1 groups: no cut, no tie.
- C2 latest / earliest row: the same with N = 1 on the date column.
- C3 latest / earliest per group: all rows with rank 1 in their group. Refuse when a group has two, or an empty date.
- C4 as-of join: refuse when the right table has two rows with the same key and time.
- C5 stored owner-taught SQL: run again on the tables in reversed row order; refuse when the result differs. An explicit tie-break written by the owner is the owner's rule and stays.
- Numbers within 1e-9 (relative, floor 1) are equal keys: sums that are equal in exact arithmetic may differ in the last bit.
- Value questions (highest / lowest value, MAX / MIN per group) are not checked: a tie does not change the value.
- A check that fails to run refuses. A tie refusal is not queued for an LLM source or alias learning: no source can settle it. SQL given by the caller is not checked.

The checks only remove answers; the task models, thresholds and the round-6 verifier are unchanged.

## Blind set F6

Written by a separate fresh agent that was told to read no code, docs or earlier set; not read by the developer. 11 schemas, 369 answerable and 236 must-refuse
questions (158 because of ties), every gold checked in DuckDB and plain Python. Folder `C:/Users/skathera/kw/cov-blind6`, last line of `SHA256.txt`:
`83590cc106ccab8abd995ba175991bd23dd7ca82bc51c73d21d3161646d87171`. The reasoner answers F6 once, on a committed, frozen build. Any later change burns F6.

## Measurement

Harness `wrongfix_score_sets`, scorer `scripts/wrongfix_score.py`. "Before" = this build without the checks (round 6 plus quoting); "after" = with the checks, run on our own engine as in `self_ask_data`;
an answer whose SQL our engine cannot run is a refusal there too. Each with rules only and with the round-2 models. Any answer to a must-refuse question is wrong. Debatable gold counts as wrong.

## Exit tests

- (T1) F6: wrong = 0 after, both parts, both modes. Reported with the exact two-sided 95% upper bound either way. Zero wrong is claimed only if this holds.
- (T2) Burned sets F1, F2, F2-R, F3, F4, F5, frozen S7-S8 and the 60-set: wrong = 0 after, both modes (regression only, no claim).
- (T3) Only removals: every answer after is the same SQL as the answer before, on every set and mode.
- (T4) Quoting: columns and tables named limit, order, group, select, from, table, where, key, index, value, date, a name with a space, a non-ASCII name and a name with a quote inside run correctly on our engine; a question on a `limit` column is answered correctly.
- (T5) For each of C1 to C5 a unit test with tied data refuses and the same question on untied data is still answered. Correct answers lost on F6 answerable questions are counted and reported.
- (T6) `cargo test --offline -p kore-self` passes; a failing test is rerun alone and both results are reported.
