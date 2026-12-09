# Query speed (kore-sql), measured against DuckDB

Branch `engine-query-speed`, from `master-kore-engine` 082153b3 (CSV P0 reader, SQL P0
fixes, types fix and SQL pushdown are in).

Goal: the same answers, much faster, on one synthetic table.

## Harness

- Data: `synth.csv` from the CSV P0 generator (`scripts/csv_p0/gen.py`, fixed seed
  20261209): 550,000 rows x 25 columns, 138 MB, synthetic only. Not in git.
- KORE: `kore-sql/examples/query_speed.rs`. It loads the file once with
  `kore_io::CsvReader::from_bytes`, registers it as `t`, builds three small dimension
  tables from `t` with SQL (`dim_cat` 11 rows, `dim_city` 1,499 rows, `dim_region` 3 rows),
  then for every query: one first run (timed and reported as `first`, also the warm-up),
  then 30 timed runs; it prints p50 / p95 / max. Only `KqlContext::query` is inside the
  timer. Threads: the rayon pool (`RAYON_NUM_THREADS`, default = logical CPUs), printed.
  `cargo run --offline --release -p kore-sql --example query_speed -- synth.csv 30 DUMP_DIR`
- DuckDB 1.4.3: `scripts/query_speed/duck.py` reads the SQL text out of
  `query_speed.rs` (same text), reads the CSV with `all_varchar=true, null_padding=true`
  and casts the columns to the types the KORE reader gives them. Each timed run is
  `CREATE OR REPLACE TEMP TABLE __r AS <query>` (only the query inside the timer, no
  conversion to Python objects). Threads set with `SET threads=N`.
  `python -I duck.py synth.csv kore-sql/examples/query_speed.rs 30 DUMP_DIR 8`
- Compare: `scripts/query_speed/compare.py KORE_DUMP DUCK_DUMP`. Text, bool and int must
  be equal; floats within 1e-6 relative. Every query has a total ORDER BY (it ends in the
  whole group key; NULLS placed explicitly), so row order is compared too.

Column types (KORE reader on synth.csv; DuckDB casts the same way): `id qty units big`
BIGINT; `amount price rate balance score` DOUBLE; `flag` BOOLEAN; everything else text
(`code_state name category status region` load as dictionary text `StrDict`, the rest as
plain `Str`). Type differences in the results: KORE `SUM(qty)` is Int64, DuckDB's is
HUGEINT (same integer values).

Queries (full SQL in `query_speed.rs`):

| id | shape |
|----|-------|
| q1 | `COUNT(*)` |
| q2 | `WHERE code_x IN (10 text values) GROUP BY category` with COUNT / MIN / MAX / COUNT(DISTINCT city) / SUM |
| q2n | extra: q2 with numbers in the IN list against the text column `code_x` (the SQL P0 latency shape). DuckDB gets `TRY_CAST(code_x AS DOUBLE) IN (...)`, because plain DuckDB casts `code_x` to INTEGER and fails on `XO`. |
| q3 | `GROUP BY SUBSTR(ts_created,1,4), code_state` with `SUM(amount)`, COUNT |
| q4 | `COUNT(*) WHERE name LIKE '%,%'` (`name` is StrDict) |
| q4b | extra: `COUNT(*) WHERE descr LIKE '%lima%'` (plain text column) |
| q5 | LEFT JOIN of two derived tables on `id`, CASE over the right side, GROUP BY 1, 2 |
| q6 | `LAG(amount) OVER (PARTITION BY code_state ORDER BY ts_created, id)`, aggregated per `code_state` |
| q7 | `t LEFT JOIN dim_cat LEFT JOIN dim_city`, GROUP BY two dimension columns |

## Pre-registered criteria

- **Q-a.** All query results (q1-q7 and the extras) equal DuckDB, before and after the change
  (compare.py prints `ALL EQUAL`).
- **Q-b.** `cargo test --offline --release -p kore-sql -p kore-coord -p kore-io -p kore-core -p kore-parquet`
  shows 0 failed (this includes sql_correctness, sql_p0, csv_p0 and the TPC-H / TPC-DS-shaped
  tests: differential, ds_regress, p1_* .. p5_*).
- Numbers only (no pass mark): p50 / p95 / max and the first run per query, before and after,
  and DuckDB's, with the same thread count recorded for both engines.

From the review, added before this file was committed: report p95 and max, not only p50;
investigate the 14 s spike seen on the library path in SQL P0; time the first query after
load separately; same thread count for both engines; parallel (row-range) filter scans with
results merged in row order, keeping the single-thread path for small tables.

## Baseline (082153b3, before any code change)

One process per engine, 30 timed runs per query after the first run, 8 threads for both
(8 logical CPUs; KORE rayon pool 8, DuckDB `SET threads=8`). The machine was shared with
other agents' builds and tests during the run, so all numbers are noisy. KORE load of the
file: 572 ms.

Q-a at baseline: compare.py `ALL EQUAL` (3 dimension tables and 9 queries).

| query | KORE first | KORE p50 | KORE p95 | KORE max | DuckDB first | DuckDB p50 | DuckDB p95 | DuckDB max |
|-------|-----------:|---------:|---------:|---------:|-------------:|-----------:|-----------:|-----------:|
| q1  |     0.7 |     0.5 |      2.3 |       3.2 |   1.2 |   1.0 |   2.0 |   2.6 |
| q2  |     9.9 |     9.0 |     14.8 |      18.7 |  39.9 |  20.5 |  42.8 |  63.8 |
| q2n |   473.1 | 1,614.4 | 81,430.4 | 132,174.3 |  26.6 |  23.5 |  45.1 |  76.0 |
| q3  |   584.7 |   475.7 |    663.1 |     866.6 |  41.9 |  16.6 |  36.5 |  54.7 |
| q4  |    17.3 |     1.3 |     36.7 |      49.6 |  12.9 |   7.0 |  12.2 |  16.0 |
| q4b |    84.3 |    75.8 |    138.2 |     147.3 |  13.4 |  11.6 |  32.3 |  59.7 |
| q5  |   464.3 |   387.6 |    515.2 |     523.9 |  33.5 |  36.8 |  58.1 |  60.6 |
| q6  | 2,784.6 | 3,067.6 | 17,016.1 | 120,329.6 | 176.8 | 233.3 | 423.4 | 430.0 |
| q7  |   728.0 | 1,460.1 |  2,276.1 |   2,396.5 |  70.4 |  49.9 |  89.3 | 151.3 |

All times in ms. Notes: with the new CSV reader, q2 (text IN list) and q4 (`name` is
StrDict) are already fast; the slow IN of the SQL P0 check is the numbers-against-text
shape, q2n. q2n and q6 show the multi-second spikes (max 132 s and 120 s) on this run.

Finding while building the harness (not fixed here, outside the speed scope): a GROUP BY
result names its columns with the table qualifier (`SELECT region, m FROM d GROUP BY region, m`
returns columns `d.region`, `d.m`). Registered as a table, such a column does not resolve as
`c.region`: `t a JOIN d2 c ON a.region = c.region` silently returns 0 rows (cross product, then a
filter that never matches) and `COUNT(c.region)` in a LEFT JOIN fails with `column not found`.
The harness strips the qualifier from the dimension tables before registering them.

## The latency spike (SQL P0: one 14 s run of the SUBSTR GROUP BY)

It reproduces, and it is not work done by the engine. The harness records, for every timed
run, the process CPU time (all threads, `GetProcessTimes`), the page-fault count and the
system's available memory. On the unchanged code (082153b3), 200 runs of q2n and q3 and 60
runs of q6 on the busy machine:

- slow runs came in clusters (q3 runs 156-188; q2n runs 53-65, 130-135 and 151-183), at times
  when other agents' builds were running;
- a slow run used the same CPU time as a normal one (q3: 160-560 ms CPU for 1.5-37 s wall,
  normal runs ~460 ms wall; q2n: 0.5-1.2 s CPU for 5-81 s wall; q6: 1.5 s CPU for 49.6 s wall)
  and exactly the same number of page faults (q3: 13,458 or 13,459 in every run, slow or
  not), with 4-6 GB of physical memory still available;
- so during a slow run the process was not computing, not paging and not allocating
  more: it was waiting for CPU. A parallel query waits for its slowest worker, so when
  the 8 cores are taken by other processes one descheduled rayon thread stalls the
  whole query.

Conclusion: the spike is CPU starvation by other load on the machine, made worse by the
fork-join fan-out. Not an allocator, spill or hash-table-resize problem (the spill path is
off without a memory limit; the fault count does not move). It cannot be fixed in the
engine. Not verified on a quiet machine (none was available during this work). The new code needs much less CPU per query,
which shortens the window in which starvation can hit.

## Changes (each with its own tests in `kore-sql/tests/query_speed.rs` and an A/B switch)

| commit | change | switch (old path) |
|--------|--------|-------------------|
| bbe187a8 | `text IN (numbers / NULL / mixed)` column-at-a-time: decided once per distinct text value with `scalar::eq_vals` (q2n) | `set_no_vecexpr` |
| 02a941f6 | text-key joins on borrowed `&str` keys and row ids (same pairs and order as the `JoinKey` path); lazy and residual joins accept text keys and gather only needed columns; a small plain-text join side gathered into many rows becomes StrDict (q7) | `set_no_text_join`, `set_no_dict_gather` |
| 413a20db | general path: typed sort keys (text, read from the column in place), rayon stable parallel sort, window PARTITION BY / ORDER BY keys from the column, bare columns resolved once, input moved instead of copied (q6) | `set_no_typed_sort` |
| 36d82999 | GROUP BY expression keys (SUBSTR, DOUBLE arithmetic) computed once as a column (q3) | `set_no_expr_keys` |

Every old path is kept and reachable through its switch; shapes the new code does not cover
(other key types, frames with offsets, ambiguous names, Bool sort keys) use the old code.

## Results

**Q-a: PASS.** compare.py `ALL EQUAL` for the 3 dimension tables and all 9 queries, before
(082153b3) and after (36d82999), against DuckDB 1.4.3 (exact text / int, floats within 1e-6
relative, row order compared).

**Q-b: PASS.** `cargo test --offline --release -p kore-sql -p kore-coord -p kore-io -p kore-core -p kore-parquet`
on 36d82999: 46 test binaries, 498 passed, 0 failed, 8 ignored (includes sql_correctness,
sql_p0, csv_p0, csv_p0_identity, differential, ds_regress, p1_* .. p5_*, and the 5 new
query_speed tests). `cargo test -p kore-join`: 13 passed, 0 failed, 1 ignored.

**Numbers.** The machine stayed shared with other agents for the whole session, and its load
changed by 2-10x between runs (q1 alone went from 0.5 to 14 ms p50). So the fair before/after
is a back-to-back pair: the baseline binary (082153b3 engine, same harness) and the new
binary, 30 runs each, one right after the other, 8 threads. DuckDB (8 threads) was measured in
the final run, a few minutes earlier. All ms.

| query | before p50 | before p95 | before max | after p50 | after p95 | after max | DuckDB p50 | DuckDB p95 | DuckDB max |
|-------|-----------:|-----------:|-----------:|----------:|----------:|----------:|-----------:|-----------:|-----------:|
| q1  |     2.6 |    15.0 |    15.3 |   4.3 |    12.3 |    12.7 |   1.0 |   7.2 |  13.9 |
| q2  |    36.4 |    62.4 |    68.9 |  38.4 |    67.7 |    78.6 |  30.5 |  56.8 |  61.6 |
| q2n | 1,252.7 | 1,581.0 | 1,956.3 |  34.1 |    66.9 |    75.7 |  35.4 |  49.1 |  64.4 |
| q3  |   441.2 |   499.5 |   517.7 | 268.8 |   338.6 |   392.1 |  24.8 |  42.3 |  51.9 |
| q4  |     4.5 |    33.1 |    42.4 |   5.5 |    36.7 |    50.5 |  14.3 |  29.7 |  42.5 |
| q4b |    26.5 |    53.1 |    66.0 |  37.5 |    69.8 |    86.1 |  24.9 |  45.6 |  48.7 |
| q5  |   239.9 |   351.5 |   385.3 | 289.3 |   447.1 |   559.2 |  61.9 |  96.2 | 104.6 |
| q6  | 2,448.7 | 3,378.1 | 3,441.4 | 417.0 | 1,261.8 | 1,382.8 | 277.5 | 372.0 | 542.9 |
| q7  | 1,175.7 | 1,556.5 | 1,612.7 | 524.0 |   843.0 |   953.7 |  49.7 |  87.1 |  91.2 |

First run after load (warm-up, same pair): q2n 1,143 -> 32; q3 429 -> 302; q6 2,689 -> 789;
q7 1,269 -> 685; DuckDB first runs q2n 49, q3 24, q6 354, q7 55.

Summary: q2n about 37x faster (now level with DuckDB), q6 about 6x (1.5x DuckDB at p50), q7
about 2.2x, q3 about 1.6x. q1, q2, q4, q4b and q5 are unchanged within the noise (their code
paths did not change; q5 joins on BIGINT ids and groups on a CASE key, which still runs row
by row). q6's p95/max in the "after" column are two runs at ~1.3 s with CPU time equal to
wall time (other load), not engine stalls.

## Limits

- Noise: no quiet machine was available; numbers between sessions differ by several times.
  Only the back-to-back pair is a like-for-like comparison.
- Still far from DuckDB on q3 (11x), q5 (5x) and q7 (10x). The remaining cost is mostly
  copying and freeing per-row Strings: every query copies the text columns it reads out of
  the registered table (`load_table` deep-copies `Vec<Option<String>>`; avoiding that needs
  shared column storage, i.e. a ColumnData change, which was out of scope here), and the
  general path still builds a Value per row for aggregate inputs and CASE / function keys.
- Row-range parallel filters: the column evaluator (`vecexpr`) already evaluates predicates in
  parallel 65,536-row windows merged in row order, with the single-thread path below one
  window; the only filter shape found on the row path (q2n) now uses it. LIKE on plain text
  already ran there (substring search for `%x%`). No other filter work was needed for these
  queries.
- Dictionary gather turns some join outputs from Str into StrDict (values identical); code
  that only has a Str fast path falls back to its general path for such columns.
- The 14 s spike: explained (CPU starvation), not removed; see the section above.
- Not done: typed accumulators / per-group hash sets for COUNT(DISTINCT) on the general path,
  CASE keys as columns (q5), and avoiding the per-query table copy.
