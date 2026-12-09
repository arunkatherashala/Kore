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
