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
