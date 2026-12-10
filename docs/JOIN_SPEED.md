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

## Merges during the work

After the pre-registration commit (e706731f) this branch merged master-kore-engine twice: 7b1a95ee (08989c42: u32
dictionary codes, many more text columns load as dictionaries, e.g. `city`) and 3894759b (b88fa223: scoreboard doc and
script only). The criteria and the baseline above stay as committed. **All "after" numbers below include those merges.**
The merge alone already changed the picture: with `city` loaded as dictionary text, q7's join step fell from 120-180 ms
to about 55-65 ms before any change of this branch.

## Changes

| commit | change | switch (old path) |
|--------|--------|-------------------|
| 5a2561b1 | `kore-join/src/typed_keys.rs`: text-key join kernel over borrowed Str / StrDict columns and optional row-id vectors. Build rows get dense key slots; dictionary columns are hashed once per dictionary entry (a dictionary probe column costs one array lookup per row); parallel probe in 32k-row chunks merged in order. Same pairs and order as `join_text_row_ids`. Used by `HashJoin::join`, `lazy_right_hash_join`, `hash_join_with_residual` and the chain. Code width `u32` / `kore_core::DICT_NULL`. | `set_no_typed_keys` |
| 5a2561b1 | `kore-sql/src/joinchain.rs`: `FROM t [INNER\|LEFT] JOIN x ON a = b [INNER\|LEFT] JOIN ...` (single-column ON equalities, catalog or derived tables, no LIMIT, no memory limit) runs as a row-id chain: no copy of the base table; keys read in place through per-table row ids (BIGINT via `HashJoin::join_row_ids`, text via `typed_keys`); only the columns the rest of the statement reads are gathered, once, at the end (ON-only key columns never; identity columns of derived tables are moved). Key resolution and output names (`alias.col`, `_r` on a clash) use the join loop's own functions on names-only blocks. Other shapes return None and the loop runs unchanged. | `set_no_join_chain` (env `KORE_NO_JOIN_CHAIN`) |
| results commit | harness: `QS_AB=1` runs one old-path run (both switches on) before every timed run, so old and new see the same machine load | - |

Tests (`kore-sql/tests/join_speed.rs`): 16 chain shapes (LEFT / INNER; BIGINT keys with a duplicate and a NULL build
key; dictionary-vs-dictionary, dictionary-vs-plain and plain-vs-dictionary text keys; the anti shape `WHERE r.k IS NULL`;
a key taken from the second table; name clashes; derived tables on both sides with CASE; COUNT(*) only; bare and
reversed ON names; full row output) at 300 and 150,000 rows, each compared exactly (names, row order, values) between
new, old and both mixed switch settings; 4 other text-join shapes (ON with a right-side filter, implicit join, IN
subquery); 5 queries on small tables whose expected rows are DuckDB 1.4.3's answer on the same data (`ref_join_small.py`
in the session scratchpad). kore-join unit tests check the typed kernel against `join_text_row_ids` for all four join
types, NULLs, row-id vectors with no-row entries and a dictionary holding the same text under two codes.

## Results

**J1: PASS.** compare.py `ALL EQUAL` (dimension tables, q5, q7, q8-q11) against DuckDB 1.4.3 at baseline (c00d6217) and
after (5a2561b1 with the merges; two separate runs). `join_speed.rs`: 3 passed, including the DuckDB-checked small
cases; the existing join tests pass (J2).

**J2: PASS.** On 5a2561b1: `cargo test --offline --release -p kore-sql`: 37 test binaries, 379 passed, 0 failed,
6 ignored (includes prefix_fix, sql_p0, query_speed, join_speed, differential, ds_regress and the TPC-shaped corpus
tests). `-p kore-coord -p kore-io -p kore-core -p kore-parquet -p kore-ffi -p kore-join`: 15 binaries, 163 passed,
0 failed, 6 ignored. Total 542 passed, 0 failed.

**Numbers.** Other agents' builds shared the machine throughout, and its load changed 2-5x between runs: q8, whose path
did not change, went 93 -> 262 -> 648 -> 120 ms p50 over four consecutive single-binary runs. So the before/after pair
is the interleaved one (`QS_AB=1`: old and new path alternate run by run in one process, same build, 30 runs each), with
DuckDB (8 threads) run right after. All ms, 8 threads.

| query | old p50 | old p95 | old max | new p50 | new p95 | new max | DuckDB p50 | DuckDB p95 | DuckDB max |
|-------|--------:|--------:|--------:|--------:|--------:|--------:|-----------:|-----------:|-----------:|
| q5  | 125.5 | 180.7 | 193.7 | 124.6 | 165.3 | 197.9 | 44.7 | 69.8 | 86.9 |
| q7  | 145.8 | 208.0 | 292.7 | 110.3 | 174.1 | 196.9 | 37.7 | 58.6 | 58.8 |
| q8  | 154.7 | 299.4 | 331.6 | 128.6 | 241.5 | 344.9 | 51.7 | 80.2 | 83.1 |
| q9  |  30.8 |  61.0 |  68.9 |  18.9 |  62.2 |  84.6 | 10.5 | 36.2 | 38.1 |
| q10 |   4.7 |  25.8 |  73.1 |   4.2 |  16.6 |  20.8 | 13.6 | 50.0 | 51.5 |
| q11 |  18.3 |  29.0 |  38.7 |  20.4 |  29.4 |  40.5 | 20.1 | 59.1 | 77.3 |

An earlier interleaved run under heavier load: q7 228.0 -> 160.9, q9 35.9 -> 19.9, q5 212.1 -> 206.0, q8 241.6 -> 238.2.
Against the pre-registered baseline (c00d6217, different load): q5 146.1 -> 124.6, q7 360.5 -> 110.3, q8 907.3 -> 128.6,
q9 363.1 -> 18.9, q10 36.1 -> 4.2, q11 84.1 -> 20.4. Most of that drop comes from the merged dictionary change (see above).

Where the time goes now (KORE_PROF): q7's two joins take 9-25 ms for the row ids plus 6-15 ms for the final gather (3 of
7 columns), out of 110-190 ms. The rest is the GROUP BY over the joined rows, which is out of scope here (another branch).
q5's join is ~15 ms; the derived tables take ~20 ms and the CASE-key aggregation ~90 ms (out of scope), so q5 does not
move. q8 is a pure INNER chain, which the engine rewrites to a comma join (the planned path, already on row ids), so it is
unchanged.

**TPC-H SF1 scoreboard** (`scripts/scoreboard/run.py --skip-synth`, 8 threads, 22/22 answers equal in both runs):
- before (b88fa223: this branch with the merges, without its own change; quiet period): geomean KORE 57.3 ms, DuckDB
  66.8 ms, ratio 0.86. Q3 97.1 / 77.8, Q9 200 / 168, Q10 133 / 98.8 (KORE / DuckDB median).
- after (5a2561b1, heavy load): geomean KORE 168.0 ms, DuckDB 104.6 ms, ratio 1.61.
- These two runs cannot be compared. The TPC-H queries use comma joins (Q13 has its own LEFT JOIN count path), which
  this branch does not change. An alternating A/B of Q3, Q9, Q19 with and without `KORE_NO_JOIN_CHAIN=1` gave on / off
  medians Q3 132 / 280 and 92 / 320, Q9 317 / 362 and 286 / 1059 (DuckDB 52-214 in the same runs). That is load noise in
  both directions: no sign of a regression, and no gain. The large Q9 / Q10 / Q3 ratios in docs/SCOREBOARD.md were
  measured under load; in the quiet run above they are 1.20x, 1.35x and 1.25x.

## Limits

- No quiet machine was available; only the interleaved pairs compare like for like.
- q5 and q7 stay about 2.8x / 2.9x behind DuckDB at p50. What is left is mainly aggregation (CASE key, COUNT / SUM over
  the joined rows), not the join.
- The chain covers INNER / LEFT joins with single-column ON equalities on BIGINT or text keys. RIGHT / FULL joins,
  composite or non-equi ON, mixed key types (DOUBLE vs BIGINT), views, LIMIT and memory-limited (spill) queries keep the
  old loop. Pure INNER chains are rewritten to comma joins before this point and take the planned path.
- Output types: a plain-text dimension column gathered once into the final row count may stay Str where the old per-join
  gather produced StrDict, or the reverse. The values are identical.
- The chain drops columns that no later part of the statement reads (the rule `hash_join_with_residual` already uses).
  A column whose bare name is referenced anywhere is kept.
- TPC-H joins (comma joins on BIGINT keys) are not changed. The int kernel (FlatTable) and the planned path already work
  on row ids; under quiet conditions a large join there costs 10-25 ms.
