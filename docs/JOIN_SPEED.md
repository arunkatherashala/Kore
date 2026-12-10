# Join speed (kore-sql, kore-join), measured against DuckDB

Branch `engine-join-speed`, from `master-kore-engine` c00d6217 (query-speed and prefix-fix work are in).

Goal: the same answers, much faster joins. Scope: hash build / probe, key handling, output gather,
LEFT / semi / anti joins, join order. Aggregation (GROUP BY, accumulators, CASE) is changed by another
branch and is out of scope here.

## Harness

The query-speed harness of docs/QUERY_SPEED.md, unchanged except for four join extras added to
`kore-sql/examples/query_speed.rs` (DuckDB reads the same SQL text through `scripts/query_speed/duck.py`):

| id | shape |
|----|-------|
| q5 | LEFT JOIN of two derived tables on BIGINT `id`, CASE over the right side, GROUP BY 1, 2 |
| q7 | `t LEFT JOIN dim_cat LEFT JOIN dim_city` on text keys (dictionary `category`, plain `city`), GROUP BY two dimension columns |
| q8 | BIGINT self-join `t a JOIN t b ON a.id = b.id`, then `JOIN dim_region` on the dictionary key `region` |
| q9 | anti-shaped `t LEFT JOIN dim_city ... WHERE d.city IS NULL` |
| q10 | text output through two joins (`JOIN dim_city`, `LEFT JOIN dim_cat`), filter, ORDER BY id (5,302 rows) |
| q11 | semi join `WHERE t.category IN (SELECT category FROM dim_cat WHERE ...)` |

Data: the synthetic `synth.csv` (550,000 x 25, fixed seed, not in git). Same thread count for both engines
(8: rayon pool 8, DuckDB `SET threads=8`). One process per engine, first run then 30 timed runs.

## Pre-registered criteria

- **J1.** q5, q7 and the join extras q8-q11 equal DuckDB 1.4.3
  (`C:/Users/skathera/AppData/Local/miniconda3/python.exe -I`, `scripts/query_speed/compare.py` prints
  `ALL EQUAL`), before and after; and every join test (the new `kore-sql/tests/join_speed.rs` and the existing
  join tests) passes, with the new tests' expected rows checked against DuckDB on the same tables.
- **J2.** `cargo test --offline --release -p kore-sql -p kore-coord -p kore-io -p kore-core -p kore-parquet -p kore-ffi -p kore-join`
  shows 0 failed (includes prefix_fix, sql_p0, query_speed, the TPC-H / TPC-DS-shaped tests and differential).
- Numbers only (no pass mark): p50 / p95 / max (and first run) before and after, DuckDB at the same thread count.
- Every change has an off-switch in `kore_sql::testing` that brings back the old path, and its tests compare
  the new path with the old one.

## Profile at baseline (KORE_PROF, one run each)

- q7: the explicit-join chain takes 120-180 ms of 236-330 ms (the aggregation after it ~90-110 ms, about 30 ms
  more after the aggregation for freeing the joined block). The simple `ON a = b` joins go through
  `join_blocks` -> `HashJoin::join_owned`, which for text keys falls back to the borrowed `HashJoin::join`:
  every column of both sides is gathered (copied), including the 550k plain-text `t.city` Strings, once per
  join; the base table's needed columns are deep-copied before the first join; columns needed only by an ON
  stay in the result; a dictionary probe key is hashed per row, not per dictionary value.
- q5: the join itself is about 15 ms of ~130 ms (derived tables ~20 ms, aggregation with the CASE key ~90 ms,
  out of scope).

## Baseline (c00d6217 engine, harness with the extras)

Q-a / J1 at baseline: compare.py `ALL EQUAL` (3 dimension tables, q5, q7, q8, q9, q10, q11).
Machine shared with other agents' builds (numbers move 2x between runs). All ms, 8 threads.

| query | KORE first | KORE p50 | KORE p95 | KORE max | DuckDB first | DuckDB p50 | DuckDB p95 | DuckDB max |
|-------|-----------:|---------:|---------:|---------:|-------------:|-----------:|-----------:|-----------:|
| q5  | 122.9 | 146.1 |   240.8 |   302.7 | 112.6 | 73.6 |  109.7 | 122.1 |
| q7  | 357.1 | 360.5 |   903.8 |   967.9 |  61.5 | 65.4 |  107.6 | 113.7 |
| q8  | 728.7 | 907.3 | 1,364.5 | 1,426.4 |  32.8 | 76.1 |  104.3 | 107.8 |
| q9  | 443.7 | 363.1 |   581.4 |   611.6 |  69.6 |  9.3 |   90.0 |  91.6 |
| q10 | 113.9 |  36.1 |    81.1 |   163.4 |  11.4 | 16.5 |  108.7 | 125.1 |
| q11 | 118.4 |  84.1 |   139.6 |   201.9 |  14.3 | 14.0 |  107.3 | 121.0 |

Earlier the same session, quieter: q5 p50 149.8 / q7 p50 253.4 (KORE, 15 runs).
