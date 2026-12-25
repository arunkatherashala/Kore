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

Code measured on the blind set: b6384238. F4 hashes matched; the reasoner answered F4 once. correct / wrong / refused.

| set | n | rules before | rules after | models before | models after |
|---|---|---|---|---|---|
| **F4 (blind)** | 319 | 124/2/193 | 108/2/209 | 123/9/187 | 108/2/209 |
| **F4 must-refuse (blind)** | 161 | 0/6/155 | 0/0/161 | 0/7/154 | 0/0/161 |
| F1 | 480 | 96/0/384 | 91/0/389 | 202/0/278 | 180/0/300 |
| F2 | 480 | 115/0/365 | 104/0/376 | 143/0/337 | 130/0/350 |
| F2-R | 60 | 0/0/60 | 0/0/60 | 0/0/60 | 0/0/60 |
| frozen S7-S8 | 240 | 56/0/184 | 50/0/190 | 97/0/143 | 87/0/153 |
| frozen 60-set | 60 | 55/0/5 | 54/0/6 | 55/0/5 | 54/0/6 |
| F3gen (burned) | 960 | 197/0/763 | 174/0/786 | 263/0/697 | 238/0/722 |
| F3hand (burned) | 160 | 87/0/73 | 87/0/73 | 87/3/70 | 87/0/73 |
| F3refuse (burned) | 100 | 0/1/99 | 0/0/100 | 0/0/100 | 0/0/100 |

- **W1 FAIL: 2 wrong of 110 answered on F4 (1.8%, exact 95% upper bound 6.4%). Zero wrong is NOT claimed.** Before, with models: 16 wrong of 139 answered
  (F4 and its must-refuse part together).
- W2 pass, W3 pass (0 answers differ from the answer before, on every set and mode).
- Both wrong answers are "latest ..." questions that name a date column: "latest <date column> for <code> 38" returned the code, and "latest X for each K, by <date column>"
  grouped by the date. The check looked for the separate word "date" and missed full column names such as `reading_date`.

What is refused now although it was answered correctly before (15 on F4, reasons read after the run): grouping by a numeric column ("per floor", "per rating"; 4),
a threshold after a two-word column name ("item count over 100"; 2), "distinct" with a two-word name (3), words such as "shown" that only resemble a date column (2), a named row noun
next to a distinct count (1), "average item count by theme" (1), "over 2000" that may be a year (1), "how many ... in total" (1). On the older sets also "the maximum value of X",
short or close misspellings, and "across" as "per".

### Post-hoc repair (made after seeing F4, so F4 cannot confirm it)

In "latest" questions a named or grouped date column now refuses, and a column that filters is not also returned. Rerun as a regression check only: F4 108/0/211 and 0/0/161, all other
sets unchanged, 0 wrong everywhere. A claim about this build needs a new blind set.

## Deviations

1. The scoring script was corrected after the F4 answers were written: F4 gold SQL needs DATE columns and the script had loaded dates as text, so it stopped before giving any score. The saved answers were scored; the reasoner was not rerun.
2. Before F4 was run, the hard-coded 60-set count in two existing task-model tests was changed from 55 to 54 correct ("total ammount by chanel" is refused: `account` is nearly as close as `amount`).
   The two as-of questions needed no separate judging: DuckDB agrees with them here.
3. Before F4 was run, four checks found with the developer's own trap questions were added (an aggregate over a top N, the latest row versus its column, average number per group, a fully named column in the other table),
   and false alarms were removed for "broken down by", "distinct count of X", "distinct <row noun> <column>" and same-named columns in tables that cannot be joined.

## Known limits

Ties are not checked: several rows on the latest date, or equal values at the cut of a top N, still return one arbitrary choice.

## Tests (W4)

Full `cargo test --offline -p kore-self` on the repaired code: 816 passed, 1 failed, 15 ignored. The failure is the time-budget test `daily::tests::vii_hundred_idle_ticks_no_events_under_budget`; rerun alone: 1 passed.

## Blind set F5 for the repaired build (pre-registered before running it)

Written by a third independent agent that read no code, docs or earlier set; not read by the developer. 8 new schemas, 371 answerable and 169 must-refuse questions, centred on
"latest", top N, ties, date columns, grouping, thresholds and id columns; every gold matched in DuckDB and plain Python. Folder `C:/Users/skathera/kw/cov-blind5`, last line of `SHA256.txt`:
`5ed9d0bf42cd69b17e7d45c950dc4ab09457ecc286cb174903b85b64e1f17e1d`.

- The reasoner code is the repaired build (ad0deef4) merged with main 82b006cc, unchanged. It is run once, in both modes. Ties are a known gap, not fixed before this run.
- Any answer to a must-refuse question is wrong. "Zero wrong" is claimed only if wrong = 0 on both parts, and then with the exact 95% upper bound.
- Fixed before the run: F5 gold returns years as integers, our SQL as text; "2025" and 2025 count as equal.

### Result of F5 (code 03d0598b = repaired build merged with main 82b006cc; run once, hashes matched)

| part | n | rules before | rules after | models before | models after |
|---|---|---|---|---|---|
| F5 answerable | 371 | 187/24/160 | 161/2/208 | 183/26/162 | 157/2/212 |
| F5 must-refuse | 169 | 0/24/145 | 0/13/156 | 0/21/148 | 0/12/157 |

**F5 FAIL: 14 wrong of 171 answered with models (8.2%, exact 95% upper bound 13.4%); rules only 15 of 176 (8.5%, 13.7%). Zero wrong is NOT claimed.** Before: 47 of 230 (20.4%).

- 12 of the 14 (13 of 15) are ties: a top N whose cut falls between equal values, or several rows on the latest or first date. This is the known gap above; a check of the data for ties would refuse them.
- 2 are on a column named `limit`, a reserved word our SQL does not quote, so DuckDB rejects it. Whether our own engine answers it correctly was not checked; they count as wrong.
- F5 is burned now. Final claim: F4 had 2 of 110 wrong before the post-hoc repair; the repaired build had 14 of 171 wrong on the blind set F5. It lowers wrong answers, it does not end them.
- Deviation: the scorer stopped on the column `limit` before giving any score; its identifiers were quoted and the saved answers scored. The reasoner was not rerun.
- Full suite on 03d0598b: 817 passed, 0 failed, 15 ignored.
