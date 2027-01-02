# Aggregation speed (kore-sql): GROUP BY, aggregates, CASE, expressions, windows

Branch `engine-agg-speed`, from `master-kore-engine` c00d6217 (after QUERY_SPEED and PREFIX_FIX).

Goal: GROUP BY / aggregation much faster, with exactly the same answers. Target: DuckDB 1.4.3 on this
machine. Joins are out of scope here (another branch works on them).

## Harness

The one from docs/QUERY_SPEED.md, unchanged except for one new query:

- Data: `synth.csv` (CSV P0 generator, fixed seed), 550,000 rows x 25 columns, synthetic only, not in git.
- KORE: `kore-sql/examples/query_speed.rs` (`FILE.csv RUNS DUMP_DIR`): first run, then 30 timed runs, p50 / p95 / max.
- DuckDB 1.4.3: `scripts/query_speed/duck.py` with the same SQL text, same thread count (`SET threads=N`).
- Compare: `scripts/query_speed/compare.py KORE_DUMP DUCK_DUMP` (text / int / bool exact, floats 1e-6 relative,
  row order compared).
- New: **q8**, the TPC-H Q1 shape on the synthetic table: `WHERE ts_created <= '2022-06-30' GROUP BY category, status`
  with SUM(qty), SUM(amount), SUM(amount * (1 - rate)), SUM(amount * (1 - rate) * (1 + rate)), three AVGs and COUNT(*).
  The real TPC-H Q1 runs in the TPC-shaped tests of the suite (differential, p1_agg).

Queries this work targets: **q3** (GROUP BY SUBSTR(ts_created, 1, 4), code_state with SUM / COUNT), **q5** (the CASE
key and aggregate inputs after the LEFT JOIN), **q6** (LAG window, then GROUP BY), **q8** (Q1 shape). The others are
measured as a guard against regressions.

## Profile at baseline (KORE_PROF=1, c00d6217)

- q3 (~150 ms on a quiet moment): it runs the general path because of the expression key. ~37 ms copying the needed
  columns of `t` (`load_table`, every `ts_created` String cloned), ~80 ms grouping with a `Value` per row and group
  (rollup grouping_sets, aggregate inputs as `Vec<Value>`), ~20 ms freeing the copied Strings at the end.
- q5 (~150 ms): ~35 ms join (out of scope), ~50 ms building the CASE key and the aggregate inputs as one `Value`
  per row, ~30 ms grouping on Values, ~55 ms freeing.
- q6 (~480 ms): ~40 ms copying, ~70 ms sorting the partitions for the window, ~45 ms LAG, ~25 ms projection, then
  **~240-390 ms sorting all 544k rows a second time** (a window without an outer ORDER BY returns its rows in window
  order: the general path sorts again by partition and order keys), ~75 ms gather and free.
- q8: already on the fused filter + aggregate path (fusedagg.rs).

## Pre-registered criteria

- **A1.** q3, q5, q6, q8 and every other harness query (and the 3 dimension tables) equal DuckDB 1.4.3, before and
  after: compare.py prints `ALL EQUAL` (`C:/Users/skathera/AppData/Local/miniconda3/python.exe -I`). Floats to 1e-6
  relative. The engine's summation order stays deterministic (for a given thread count, as before).
- **A2.** `cargo test --offline --release -p kore-sql -p kore-coord -p kore-io -p kore-core -p kore-parquet -p kore-ffi`
  shows 0 failed (includes prefix_fix, sql_p0, query_speed, sql_correctness, differential, ds_regress, p1_* .. p5_*,
  and the new tests of this work).
- Numbers only (no pass mark): p50 / p95 / max before and after, DuckDB at the same thread count.

Every new path has its own tests comparing it with the old path (kept, behind an off-switch in `kore_sql::testing`).

## Baseline (c00d6217 engine, harness with q8)

8 threads for both engines (8 logical CPUs). The machine is shared with other agents' builds; numbers are noisy
(q6 measured 417 ms p50 in QUERY_SPEED's final run and 1,492 ms here). A1 at baseline: compare.py `ALL EQUAL`
(3 dimension tables, 10 queries). All ms.

| query | KORE p50 | KORE p95 | KORE max | DuckDB p50 | DuckDB p95 | DuckDB max |
|-------|---------:|---------:|---------:|-----------:|-----------:|-----------:|
| q1 | 3.2 | 17.8 | 64.6 | 0.8 | 2.1 | 10.0 |
| q2 | 102.6 | 167.7 | 181.1 | 15.9 | 35.5 | 37.5 |
| q2n | 71.9 | 190.7 | 241.4 | 20.6 | 32.6 | 45.6 |
| q3 | 294.5 | 383.7 | 434.1 | 14.9 | 38.0 | 46.5 |
| q4 | 1.0 | 16.7 | 93.3 | 5.9 | 37.1 | 43.0 |
| q4b | 58.6 | 121.6 | 151.5 | 9.6 | 23.7 | 25.3 |
| q5 | 351.8 | 535.2 | 545.8 | 39.7 | 60.0 | 64.9 |
| q6 | 1,491.7 | 1,997.6 | 2,034.3 | 199.4 | 286.9 | 384.1 |
| q7 | 500.8 | 758.7 | 830.9 | 44.7 | 66.4 | 76.7 |
| q8 | 84.4 | 127.9 | 132.6 | 26.8 | 45.4 | 55.0 |

## Changes (each with tests in `kore-sql/tests/agg_speed.rs` and an off-switch in `kore_sql::testing`)

| commit | change | switch (old path) |
|--------|--------|-------------------|
| 9b32209b | general GROUP BY: typed group ids hashed from the column data (dictionary entries looked up once) and typed accumulators (COUNT, COUNT(DISTINCT) with one hash set of (group, value code), SUM, AVG, MIN, MAX) in arrays indexed by group id; one pass in row order, so every group adds its values in the same order as before (bit-identical; the old rollup merge `0.0 + partial` is reproduced) | `set_no_typed_agg` / `KORE_NO_TYPED_AGG` |
| 63613bcf | searched CASE GROUP BY keys with constant results computed as one column (conditions column-at-a-time, text results as a dictionary column) | `set_no_case_col` / `KORE_NO_CASE_COL` |
| ffbece62 | a window query without an outer ORDER BY: output order from the window's already sorted partitions (partitions sorted by key, concatenated) instead of a second sort of all rows | `set_no_window_order` / `KORE_NO_WINDOW_ORDER` |
| f058614c | GROUP BY expression keys (SUBSTR, DOUBLE arithmetic, CASE) computed on the registered table; the statement runs on a stand-in table with the key column, so the text column the key read is never copied | `set_no_agg_shadow` / `KORE_NO_AGG_SHADOW` |
| agg-v3 | typed path also for statements without GROUP BY (one group; zero input rows keep the old path, which returns one row of NULLs), for MIN / MAX over text and dictionary columns (`scalar::cmp_str`, the first of equal values stays, as in `aggs::total_cmp`), and for aggregate arguments that are a searched CASE with constant results (`casecol`); COUNT(DISTINCT) of one group counts the value codes without a second hash set | `set_no_typed_agg` / `KORE_NO_TYPED_AGG` |
| agg-v3 | a boolean column as a condition (`WHERE flag`, `NOT flag`, `CASE WHEN flag`) in the column-at-a-time evaluator (TRUE / FALSE / NULL, as the row evaluator) | `set_no_vecexpr` / `KORE_NO_VECEXPR` |
| agg-v3 | DISTINCT in the old path (`aggs::aggregate`) hashes a borrowed key with the equality of `key_of` instead of building a text key per row | (none: same answers, checked against the typed path) |
| window-v4 | windows: partition ids from the typed group ids (`typedagg::group_ids`, same equality and numbering); the partitions of the last window kept as one flat array instead of one list per partition; ROW_NUMBER over that array (an Int64 column, no value per row); when the first PARTITION BY key is an Int64 column (others Int64 / text), partitions built directly in key order (integer sort, then each integer run sorted by the other keys in parallel, partition ends found in parallel), so the output needs no second sort; otherwise the partition order sorted in parallel on (key, key, position) tuples. Two different partition keys that compare equal (`2021-01-01` vs `2021-01-01 00:00:00`) fall back to the hash partitions | `set_no_fast_window` / `KORE_NO_FAST_WINDOW` |
| window-v4 | the window sort-key stand-in (ordkey.rs) decides before copying: the columns a statement reads are copied only when at least one text key is replaced | (none: same statement, same table) |
| having-v5 | `GROUP BY .. HAVING agg <op> k` (lifted to an outer `WHERE __aggN <op> k`): the typed general aggregation drops the groups that certainly fail the threshold before their keys and output rows are built (as the fused aggregation already did); NULL and NaN aggregates are kept for the outer filter, and each aggregate column keeps the type it had before the drop. Only when the statement has no window, QUALIFY, DISTINCT, LIMIT or OFFSET. 22.4M-row transactions table, duplicate-key `GROUP BY .. HAVING COUNT(*) > 1`: 55.1 s -> 21.7 s; no-regression guard (scripts/scoreboard/guard.py, TPC-H SF1 + synthetic harness, 8 threads): GUARD PASS, TPC-H 22 / 22 queries ok, synthetic 14 / 14 ok, geomean over the 36 queries 77.8 ms -> 76.6 ms | `set_no_having_push` / `KORE_NO_HAVING_PUSH` |

Every old path is kept and reachable through its switch. Shapes the new code does not cover fall back to it: several
grouping sets, FILTER / statistical / ordered aggregates, SUM / AVG over text, keys that are row-evaluated
expressions, CASE with non-constant results or DOUBLE comparisons, window partitions on DOUBLE / BOOLEAN or
expression keys, statements with joins / subqueries / windows / `*` for the stand-in table.

Code width: the new code reads dictionary codes as `u32` with `u32::MAX` / `kore_core::DICT_NULL` as NULL (the width
master moved to during this work); nothing in it depends on the width beyond that constant.

## Findings

- **CASE vs WHERE on NaN.** For a DOUBLE column holding NaN, `CASE WHEN x > 0.5 THEN ..` (row evaluator) takes the
  branch (NaN treated as greater, like Spark and DuckDB), while `WHERE x > 0.5` (column evaluator and the row filter)
  drops the row. Pre-existing and not changed here (it would change answers of existing paths); the CASE column skips
  DOUBLE comparisons so it cannot introduce the difference. Worth a separate fix. (Fixed later: both now treat NaN
  as greater, docs/SQL_SUPPORT.md.)
- `git fetch` was run once at the start of this work, against the GitHub remote, before the no-network rule was
  applied; every later merge used refs already present locally.

## Results

The final numbers **include the merges** of master-kore-engine made during this work: 7b1a95ee (StrDict codes u32,
more text columns as dictionaries), 3894759b (scoreboard) and a0d9d3d8 (join speed: typed join keys, join chain).
Master's harness gained join queries q8-q11, so the Q1-shape query pre-registered above as q8 is named **q12** in the
final harness (same SQL).

**A1: PASS.** compare.py `ALL EQUAL` against DuckDB 1.4.3 for the 3 dimension tables and all 14 harness queries
(q1-q12, q2n, q4b), including q3, q5, q6 and q12 (exact text / int, floats within 1e-6 relative, row order compared).
At baseline (c00d6217) also `ALL EQUAL` (see Baseline). The new paths are bit-identical to the old ones on the test
tables (agg_speed.rs compares floats by their bits), so summation order is unchanged.

**A2: PASS.** `cargo test --offline --release -p kore-sql -p kore-coord -p kore-io -p kore-core -p kore-parquet -p kore-ffi`
on the merged tree (bdb4dd35): 51 test binaries, 532 passed, **0 failed**, 11 ignored. This includes agg_speed (5 new
tests), join_speed, prefix_fix, sql_p0, query_speed, sql_correctness, differential, ds_regress and p1_* .. p5_*.

**Numbers.** The machine was heavily shared during the final runs. Sequential runs of the same binary differed by
2-10x (q12 measured 34 ms p50 in one profile run and 368 ms in the final one), so a sequential before/after is not a
fair comparison. The fair pair is interleaved: `QS_AB_AGG=1` makes the harness run each query once with the four
AGG_SPEED paths switched off (`set_no_typed_agg`, `set_no_case_col`, `set_no_window_order`, `set_no_agg_shadow`)
before every timed run, so the old and new paths see the same load. 30 pairs per query, 8 threads. DuckDB (8 threads)
was measured in the same session about 10 minutes earlier, under different load, so its column is for reference only.
All times in ms.

| query | old p50 | old p95 | old max | new p50 | new p95 | new max | DuckDB p50 | DuckDB p95 | DuckDB max | old/new p50 |
|-------|--------:|--------:|--------:|--------:|--------:|--------:|-----------:|-----------:|-----------:|------------:|
| q1 | 1.5 | 12.8 | 22.6 | 1.4 | 22.5 | 27.9 | 0.9 | 1.6 | 1.7 | 1.07x |
| q2 | 25.3 | 57.5 | 62.2 | 17.8 | 47.5 | 58.0 | 22.2 | 40.8 | 43.1 | 1.42x |
| q2n | 18.8 | 42.3 | 44.8 | 15.9 | 31.2 | 53.1 | 19.9 | 43.3 | 47.4 | 1.18x |
| q3 | 175.5 | 226.1 | 227.6 | 85.4 | 127.4 | 144.2 | 19.7 | 34.9 | 44.0 | 2.06x |
| q4 | 2.7 | 24.1 | 28.4 | 2.8 | 22.7 | 26.7 | 6.4 | 13.0 | 15.9 | 0.96x |
| q4b | 21.6 | 34.7 | 48.9 | 17.3 | 49.2 | 55.0 | 10.6 | 17.0 | 19.4 | 1.25x |
| q5 | 268.2 | 444.5 | 487.7 | 168.1 | 382.5 | 412.7 | 40.0 | 68.4 | 97.1 | 1.60x |
| q6 | 1,408.5 | 1,825.2 | 1,891.3 | 682.5 | 792.8 | 822.4 | 185.6 | 226.5 | 292.0 | 2.06x |
| q7 | 326.1 | 501.9 | 504.9 | 158.9 | 312.5 | 377.1 | 31.4 | 50.1 | 59.9 | 2.05x |
| q8 | 865.7 | 1,156.6 | 1,228.2 | 801.2 | 1,101.9 | 1,381.3 | 46.8 | 66.7 | 76.3 | 1.08x |
| q9 | 105.5 | 159.4 | 310.6 | 108.8 | 200.7 | 236.4 | 9.3 | 17.3 | 21.9 | 0.97x |
| q10 | 18.8 | 57.8 | 62.8 | 15.0 | 42.1 | 60.4 | 13.2 | 19.6 | 29.1 | 1.25x |
| q11 | 49.3 | 80.7 | 126.3 | 47.9 | 91.8 | 116.2 | 15.3 | 31.1 | 32.5 | 1.03x |
| q12 | 381.2 | 497.0 | 534.0 | 367.6 | 501.7 | 515.4 | 22.2 | 35.4 | 44.6 | 1.04x |

Target queries: q3 2.1x faster, q5 1.6x, q6 2.1x, q7 2.1x (its GROUP BY after the joins now takes the typed path) and
q2 1.4x (COUNT(DISTINCT) is typed). q12 (Q1 shape) and the join-only queries do not change. They do not use the
general aggregation path: q12 already ran on the fused filter + aggregate path.

Profiles at a less loaded moment (KORE_PROF=1, single runs, ms):
- q3: the general part went from 82 to 14 with the typed path, and the whole query from about 170 to 60-90 with the
  registered-table keys (key column 11-15, stand-in table 6, grouping 12).
- q5: grouping went from 97 to 7, and the whole query from about 150 to 42, of which 31 is the join.
- q6: the second sort went from 240-390 to 11.

TPC-H SF1 scoreboard (scripts/scoreboard/run.py): not re-run. It has no interleaved mode, and under the load of the
final session a sequential before/after would mostly measure the load.

## Limits

- Still behind DuckDB on:
  - q3: computing the key column, and copying the remaining columns into the general path;
  - q5: the join, which is out of scope here;
  - q6: the window sort on text keys, LAG through one Value per row, and copying `ts_created` into the general path
    and freeing it;
  - q7: the joins.
- The typed path needs a single grouping set, column keys (or none), and COUNT / COUNT(DISTINCT) / SUM / AVG / MIN / MAX
  over typed columns (MIN / MAX also over text). Everything else runs the old code.
- ROW_NUMBER is the only window function with the flat path; RANK / DENSE_RANK / aggregates OVER get the faster
  partition ids and flat partition order but still one value per row.
- A GROUP BY with HAVING still aggregates every group (the HAVING is lifted to an outer statement). Since having-v5,
  a single threshold `HAVING agg <op> k` drops the failing groups before their output rows are built; any other
  HAVING (several conditions, expressions over aggregates, or with a window / QUALIFY / DISTINCT / LIMIT / OFFSET)
  still builds every group and filters afterwards.
- Accumulation is serial, in row order, per aggregate (different aggregates run in parallel). This keeps the results
  bit-identical. Parallel partial aggregation would change the float summation order and was not done.
- The CASE column skips DOUBLE comparisons because of the NaN difference under Findings.
- The window order shortcut covers integer and text partition columns read in place, without QUALIFY.
- From the scoreboard notes, not done: TPC-H Q10 (7-key GROUP BY after joins, on the classic path), the expression
  and filter costs of Q9 / Q6, and the subquery shapes of Q11 / Q22.
