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

## Results

Frozen code: b2288691. F6 hashes matched; the reasoner answered F6 once. correct / wrong / refused; rules only and with models are the same on F6.

| part | n | before | after |
|---|---|---|---|
| **F6 answerable (blind)** | 369 | 51/1/317 | 51/1/317 |
| **F6 must-refuse (blind)** | 236 | 0/6/230 | 0/0/236 |

- **T1 FAIL: 1 wrong of 52 answered on F6 (1.9%, exact 95% upper bound 10.3%). Zero wrong is NOT claimed.** Before the checks: 7 of 58 (12.1%).
- The wrong answer: "below -5" was read as "below 5"; the tokenizer drops the minus sign of a number. It is neither a tie nor quoting, so it was out of the approved scope and is not fixed. F6 is burned now.
- The tie checks removed all 6 other wrong answers and no correct answer on F6. Only 52 of 605 questions are answered (51 of 369 answerable, 14%), so F6 is weak evidence about the rate.

T2 pass, regression only (after, wrong = 0 on every set; models, with rules only in brackets where different):

| set | round 6 correct/wrong | now correct/wrong |
|---|---|---|
| F1 | 180/0 (91/0) | 180/0 (91/0) |
| F2 | 130/0 (104/0) | 130/0 (104/0) |
| F2-R | 0/0 | 0/0 |
| F3gen | 238/0 (174/0) | 238/0 (174/0) |
| F3hand | 87/0 | 85/0 |
| F3refuse | 0/0 | 0/0 |
| F4 with must-refuse | 108/2 as blind, 108/0 after its repair | 108/0 |
| F5 with must-refuse | 157/14 (161/15) | 159/0 (163/0) |
| frozen S7-S8 | 87/0 (50/0) | 87/0 (50/0) |
| frozen 60-set | 54/0 | 53/0 |

- The 3 answers lost are real ties at the cut, confirmed in DuckDB ("top 3 transaction types by count": four types with 60 each). Their gold broke the tie by name; under the principle above they are refused.
- The 2 answers gained on F5 are the `limit` column.
- T3 pass: 0 answers differ from the answer before. T4 and T5 pass (9 unit tests).
- T6: first full run 825 passed, 1 failed in the main test binary (`l32_exit_e1_e2_e3_heldout_rises_with_n`, no panic message in the log); alone it passed, and a second full run of that binary gave 826 passed, 0 failed, 15 ignored.
  The cause of the single failure was not found. All other test binaries passed.

## Deviations

1. Whole-number keys below 9e15 are compared exactly; the 1e-9 tolerance is used only for fractions. Otherwise large whole totals that differ by 1 would count as equal.
2. Before F6 was run, the scorer was changed to quote identifiers and read CSV headers as UTF-8; it gives the same F5 scores as before on the saved round-6 answers.
3. In three new unit tests the data or wording was corrected before the freeze (they did not reach the check they were written for).

## Known limits

Negative numbers in a question lose their sign (see T1). Dates that are not written year-first are compared as text.

## Post-hoc repair of number literals: unit-tested, not blind-validated

Made after F6 was seen; the F6 record above is unchanged and F6 was not run again.

- After a comparison a number keeps its sign: "below -5", "below minus 5", "at least -2.5", "<-5". Also read there: `.5`, `1e3`, `1.5e-3`, `1,000`, and the signs `≥` and `≤`.
- Refused as unclear: "- 5", "-$5", "below-5", "(5)", "5 - 3", "5-10", a signed number that does not follow a comparison, "2,5", "1,000" without a comparison, a number with `%` ("-5%": the scale of the column is unknown), "1/2", `!=`.
- Before, the tokenizer dropped these characters: ".5" was read as 5, "!=" as "=", "≥ 5" as "= 5".
- A stored question with such a number no longer shares its key with the question without the sign.
- Regression on all burned sets: every answer is identical to the frozen round-7 build. None of those sets can confirm the repair; that needs a new blind set.

### Tests after the merge with main c0d06c64

- Full `cargo test --offline -p kore-self`: main test binary 832 passed, 1 failed, 15 ignored; all other test binaries passed. The failure is again `l32_exit_e1_e2_e3_heldout_rises_with_n`; alone it passed 3 of 3.
- Cause (this also explains the failure noted under T6): `SET verify = 'all'` switches the engine's process-wide fast-path flags while its reference query runs. A query running at the same time on another thread can see
  them change midway and panics in `kore-sql/src/window.rs:547` (index out of bounds). It is older than this branch: main c0d06c64 without it fails the same way in 11 of 60 runs of a small test group.
  It is an engine bug that can also reach concurrent queries outside tests. It is not fixed here (the engine is synced from its own branch).
