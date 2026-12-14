# Workload benchmark: financial-reporting query shapes, KORE vs DuckDB vs Spark

Status: PRE-REGISTERED. The data spec, queries, method, correctness rule and win rule below were committed before
any timing was taken, and are not changed after seeing results. Any later correction (a harness bug, a query that
some engine cannot parse) is listed under "Amendments" with the reason and the date, never silently.

Branch `engine-workload-bench`, from master-kore-engine `24ecafea`.

## Why

TPC-H (docs/SCOREBOARD.md) is star-join and group-by heavy. Reporting pipelines over account / position data run other
shapes: point and IN-list reads from partitioned Parquet, latest-version-per-key, multi-source dedup with precedence,
as-of joins to prices with weekend / holiday gaps, interval joins to validity ranges, per-account windows (LAG,
forward fill, running sums), date spines, multi-horizon return aggregates, wide lookup-join chains, sign-conditional
flow sums and holdings snapshots. This benchmark measures those shapes on identical synthetic data in three engines,
checks that all answers agree, and then picks the shapes where KORE loses by most for engine work.

## Data (synthetic only, seeded)

`python -I scripts/workload/gen_data.py --out DIR` (seed 20261211, numpy `default_rng`). Nothing is copied from any
real system; all names are generated (`branch_00017`, `S000123`). As-of date of the data: 2026-06-30.

| table | rows (about) | content |
|---|---:|---|
| holidays | 72 | 9 fixed-rule holidays per year 2019-2026 (no weekend shift) |
| calendar | 2,404 | every day 2019-12-01..2026-06-30 with `is_business_day` (weekday and not a holiday), `is_month_end` |
| accounts | 200,000 | random unique ids in [1e6, 1e8), 8 lookup keys, `open_date` (3 % opened 2020-01..2021-06, the rest 2026-02-01..2026-06-15, business days), `close_date` (4 % closed in the last 10 days, else NULL), `end_units` |
| securities | 20,000 | id, 4 lookup keys, ticker |
| 12 lookup tables | 4..5,000 each | account_type, branch, advisor, region, currency (with `fx_rate`), risk_level, product, status, security_type, sector, exchange, country; lookups with >= 30 keys miss about 2 % of keys |
| account_validity | ~400,000 | 1-3 contiguous intervals per account, first from 2019-12-31, last to 9999-12-31; 2 % of boundaries leave a 5-day gap |
| daily_values | ~20 M | one row per account per business day open..2026-06-30: market_value (random walk), net_flow (5 % non-zero), daily_return, reported_value (30 % NULL) |
| positions | ~8.8 M | 1-5 securities per account, every calendar day 2026-06-17..2026-06-30 (weekends included), base_qty, override_qty (5 % set), feed_id 1, plus 5 % duplicate rows from feed_id 2 |
| prices | ~4.7 M | close per (security, business day) 2025-07-01..2026-06-30; 3 % extra random gaps; 1 % of securities have no price at all; 2 % start late |
| transactions | ~2.4 M | 1.6 M txn ids x 1-3 versions by load_date (60/30/10 %); 5 % of latest versions are tombstones (`is_deleted`); type BUY/SELL/DIV/FEE/DEP/WD, signed amount, quantity |
| src_custodian / src_ledger / src_manual | ~0.8 M / 0.6 M / 0.1 M | overlapping rows keyed by (account, security, as_of_date) over the last 5 business days |

Layout: `daily_values` is Hive partitioned, `DIR/daily_values/bucket=<account_id % 256>/year=<yyyy>/part-0.parquet`,
rows sorted by (account_id, value_date) inside each file. Every other table is `DIR/<table>/part-<i>.parquet`. Dates
are Parquet DATE. The data lives outside git (`C:/Users/skathera/kw/workload-data/full`).

## Queries

The exact SQL is in `scripts/workload/queries.py` (one text for all three engines except the rewrites listed under
"Dialect"). Parameters: Q1 account = smallest account_id opened before 2021-07-01; Q2 accounts = 1,000 ids drawn by
`random.Random(7).sample` from the sorted ids. All dates are literals (as-of 2026-06-30).

| # | shape | what it computes |
|---|---|---|
| Q1 | point/range read from partitioned Parquet | one account, 2025, `bucket = id % 256 AND year = 2025 AND account_id = .. AND value_date BETWEEN ..` |
| Q2 | IN-list read from partitioned Parquet | 1,000 accounts (and their buckets), year 2026, date range |
| Q3 | latest row per key | `QUALIFY ROW_NUMBER() OVER (PARTITION BY txn_id ORDER BY load_date DESC) = 1`, then drop tombstones |
| Q4 | 3-source UNION ALL + dedup with precedence | manual > ledger > custodian per (account, security, as_of_date), ROW_NUMBER = 1 |
| Q5 | as-of join | each position (incl. weekend dates) gets the last price on or before its date (NULL if none); sum qty x price per (date, security) |
| Q6 | interval join | daily_values joined to validity intervals by `value_date BETWEEN valid_from AND valid_to`; count and sum per advisor |
| Q7 | LAG / forward fill / running sum | per account by date: LAG(mv), LAST_VALUE(reported_value IGNORE NULLS), running SUM(net_flow); rows of 2026-06-30 |
| Q8 | date spine + reverse running sum | accounts of branches 1-50 expanded open..close over the calendar; units = end_units - sum of later daily flows; month-ends and the as-of day |
| Q9 | multi-horizon aggregate | per account: flow sums and compounded returns EXP(SUM(LN(1+r)))-1 for 1M, 3M, YTD, 1Y, 3Y, 5Y, inception |
| Q10 | 12-way LEFT JOIN chain | positions of 2026-06-30 (feed 1) to accounts, securities and 10 lookups, COALESCE / CASE / CAST |
| Q11 | daily flows | per (account, trade_date) since 2026-04-01: sign-conditional CASE sums, non-deleted rows |
| Q12 | holdings snapshot | positions of 2026-06-30 grouped by (account, security): MAX(COALESCE(override_qty, base_qty)), feed count |

### Dialect (per-engine rewrites)

* DuckDB: `LAST_VALUE(x) IGNORE NULLS OVER` is written `LAST_VALUE(x IGNORE NULLS) OVER` (DuckDB's syntax).
* Q5: DuckDB supports `ASOF LEFT JOIN`, so its Q5 is
  `positions p ASOF LEFT JOIN prices pr ON p.security_id = pr.security_id AND p.pos_date >= pr.price_date`.
  KORE and Spark have no ASOF JOIN; they run the window form: UNION ALL of position and price events, then
  `LAST_VALUE(px) IGNORE NULLS OVER (PARTITION BY security_id ORDER BY d, ord ROWS UNBOUNDED PRECEDING ..)` with prices
  ordered before positions of the same day. Same answer by construction.
* `NVL` is written `COALESCE` (DuckDB has no NVL).
* Q1 / Q2 read the partitioned Parquet in every engine: DuckDB
  `read_parquet('<dir>/*/*/*.parquet', hive_partitioning = true)`; Spark a temp view over `spark.read.parquet(<dir>)`
  (partition discovery happens once when the view is created, before timing); KORE
  `load_parquet_prefix('dv_files', <dir>, columns=[4 columns], where=<the query's WHERE>, hive_partitions=True)`
  followed by `SELECT <4 columns> FROM dv_files`, both inside the timed region. KORE has no SQL table function for
  Parquet, so the WHERE goes to the reader, which applies it exactly.
* Q3..Q12 run on tables loaded into memory once per process (DuckDB `CREATE TABLE .. AS SELECT * FROM read_parquet`,
  Spark `CACHE TABLE` on a view, KORE `load_parquet_prefix` of each table directory).

## Method

* Same machine, one engine process at a time. Thread count 8 for all: `RAYON_NUM_THREADS=8` (KORE), `SET threads=8`
  (DuckDB), `master local[8]` (Spark; driver memory 8g, `spark.sql.shuffle.partitions=16`, AQE default on, UI off).
* Spark's JVM start and every engine's table load are excluded from the timings and reported separately.
* Warm runs: per process and query, 1 warm-up run, then 3 timed runs. 2 rounds (two fresh processes per engine).
  Interleaved order: round 0 runs KORE, DuckDB, Spark with the queries Q1..Q12; round 1 runs Spark, DuckDB, KORE with
  the queries Q12..Q1. Reported number: median of the 6 timed runs.
* Timed region: KORE `query_num_rows` (result built in the engine, not sent to Python; Q1/Q2 plus the Parquet load);
  DuckDB `CREATE OR REPLACE TEMP TABLE __r AS <query>`; Spark `df.write.format("noop").mode("overwrite").save()`.
* Per-query timeout 600 s (warm-up + timed runs + result fetch); a timeout or engine error is reported as such.
* Harness: `python -I scripts/workload/run.py --data DIR --tag before|after` (the same command BEFORE and AFTER).

## Correctness rule

Each engine's full result of each query (round 0, after the timed runs) is compared with each other engine's as a row
multiset: same number of columns and rows; text, integers, booleans and dates exact (dates as ISO text); floating
point `|a - b| <= 1e-9 * max(|a|, |b|, 1)` (1e-9 relative, with an absolute floor of 1e-9 near zero). Column names
are not compared. "Answers equal" = all three engines returned a result and every pair is equal. An engine's answer
is "verified" when it equals at least one other engine's answer.

## Win rule

Per query the winner is the engine with the lowest median among engines with a verified answer; if the second
lowest is within 5 % of the lowest, the query is a tie (`tie (a~b)`). An error, timeout or unverified answer never
wins. Summary: geometric mean of medians per engine over the queries where all three answers are equal, and KORE vs
DuckDB geomean over the queries where both are verified. KORE "loses" a query when it is not the winner or part of a
tie. Engine work (step 2) targets the 2-3 queries with the largest KORE / best-other ratio (or KORE errors) whose fix
is a general engine feature; after the change the whole table is measured again with the same command, and TPC-H 22
plus the synthetic harness are checked with `scripts/scoreboard/guard.py` (old vs new build, both orders).

## Amendments

* 2026-12-11, before the first full-scale timing (found by a smoke run on a 5 % data set): (1) `params()` in
  queries.py crashed on a pyarrow call, rewritten with the same meaning; (2) the KORE worker loaded the tables in one
  try block, so one table that the KORE reader cannot load ended the whole worker. Now a table that fails to load is
  recorded (shown as `load errors` in the result header) and the queries that use it report the engine error. The
  KORE reader cannot list a nested (Hive) directory in this engine: `daily_values` does not load, so Q1, Q2, Q6, Q7
  and Q9 are KORE errors in BEFORE. Nothing else changed.

## Engine work after BEFORE (step 2)

Chosen from the BEFORE table and `KORE_PROF=1` profiles of the losing queries (all general features, each with an
off-switch in `kore_sql::testing`, also as a `KORE_NO_*` environment variable):

| change | where | BEFORE cause it removes | switch |
|---|---|---|---|
| A local prefix lists its sub-directories (as an object-store prefix list does) | kore-coord `scan.rs` | `daily_values` (Hive layout) did not load: Q1, Q2, Q6, Q7, Q9 errored | `set_no_local_recurse` |
| Hive partition pruning: with `hive_partitions`, the filter may name `name=value` directory columns; directory-only AND-parts skip directories while listing (evaluated once per distinct value tuple) and objects before they are opened; file-only parts go to the reader (statistics, probe); every part naming a directory column is applied again to the final rows | kore-coord `scan.rs` | Q1 / Q2 would read every bucket | `set_no_hive_prune` |
| Band join: two inputs linked only by `x BETWEEN lo AND hi` (BIGINT, or canonical ISO-date text) are joined by sorting the `x` side and a binary search per row of the other side, in the cross product's row order | kore-sql `bandjoin.rs` | Q8 built a 48 M-row cross product (20,000 accounts x 2,404 days) and filtered it row by row | `set_no_band_join` |
| `DATE '..'` literals (parsed as `TO_DATE('..')`) are taken by the vectorised evaluators as the ISO text they return | kore-sql `vecexpr.rs` | every predicate / CASE with a DATE literal fell back to the row interpreter (Q12 filter 7 s of 8.8 M rows, Q11, Q8, Q9) | `set_no_date_lit_fold` |
| WHERE AND-parts that read only the first table of an INNER / LEFT join chain filter it before the joins (kept in WHERE too) | kore-sql `joinpre.rs` | Q10 joined all 8.8 M positions through 12 joins, then kept 600 K | `set_no_join_prefilter` |
| Projected expressions without a vectorised form (columns, literals, arithmetic, comparisons, CASE, COALESCE, CAST) over >= 65,536 rows are evaluated in parallel chunks of the same row interpreter (errors passed on in row order) | kore-sql `executor.rs` | Q10's 12 COALESCE / CASE / CAST columns ran on one thread | `set_no_par_project` |
| LN / EXP in the vectorised numeric evaluator (same rules as the row interpreter) | kore-sql `vecexpr.rs` | Q9's `EXP(SUM(LN(1 + r)))` horizons ran through the row interpreter over 20 M rows (150 s, a timeout in AFTER) | `set_no_vec_math` |

Correctness: `kore-sql/tests/workload_paths.rs` runs 13 queries with every switch on and off (same rows in the same
order, same names); `kore-coord` `test_s10_nested_local_dirs_and_hive_pruning_equal_the_full_filter` compares 8
filters over a two-level Hive layout with a full read plus the filter. Not done (honest limits): an ASOF / one-pass
window path for the UNION ALL + `LAST_VALUE IGNORE NULLS` form of Q5 and the 3-key ROW_NUMBER dedup of Q4 (both still
run through the general row-value window path), and Q7's three windows over 20 M rows.

### Checks

* `scripts/scoreboard/guard.py` (baseline `24ecafea` vs the final engine, both load orders, TPC-H SF1 22 queries +
  the 14-query synthetic harness): GUARD: PASS, every answer equal, no confirmed slower query; geomean base 14.9 ms,
  new 14.7 ms over 36 queries (an earlier guard of commit `c6542a75` also passed).
* `cargo test --offline --release --no-fail-fast -p kore-sql -p kore-core -p kore-join -p kore-coord -p kore-ffi
  -p kore-io -p kore-parquet -p kore-store -p kore-object-store -p kore-iceberg`: 761 passed, 0 failed, 14 ignored
  (baseline 759 / 0 / 14; the 2 new tests are `workload_paths` and `test_s10_..`).

## BEFORE (master-kore-engine 24ecafea engine)

<!-- workload:before:begin -->

Run 2026-12-11 22:54 | commit `b0a4312f` | 8 logical CPUs, RAM 31.7 GB (9.0 GB free at start) | Windows-11-10.0.26100-SP0

Versions / threads / load (s, per round): kore (this commit) threads 8 load [1.87, 3.51] (load errors: {'daily_values': "KORE error: invalid argument: no .parquet objects under  [load_parquet_prefix table='daily_values' url='C:\\\\Users\\\\skathera\\\\kw\\\\workload-data\\\\full\\\\daily_valu"}); duckdb 1.4.3 threads 8 load [4.07, 5.59]; spark 4.2.0 threads local[8] load [39.87, 49.09] (JVM start 30.24 s, not timed)

Median of 2 rounds x 3 timed runs (1 warm-up per round), ms. equal = all three answers equal. winner = fastest verified answer (tie: within 5 %).

| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
|---|---:|---:|---:|---:|---|---|---:|---|
| Q1 | 252 | - | 637 | 96.7 | NO | spark | - | kore: error: KoreError: KORE error: invalid argument: no .parquet objects under  [load_parquet_prefix table='dv_files' url='C:\\Users |
| Q2 | 59,816 | - | 1904 | 1100 | NO | spark | - | kore: error: KoreError: KORE error: invalid argument: no .parquet objects under  [load_parquet_prefix table='dv_files' url='C:\\Users |
| Q3 | 1,520,074 | 741 | 688 | 2372 | yes | duckdb | 1.08 |  |
| Q4 | 927,723 | 3973 | 437 | 2629 | yes | duckdb | 9.10 |  |
| Q5 | 280,000 | 36206 | 3555 | 5531 | yes | duckdb | 10.18 |  |
| Q6 | 5,000 | - | 848 | 3647 | NO | duckdb | - | kore: error: KoreError: KORE error: invalid argument: unknown table: daily_values   SQL: SELECT v.advisor_id, COUNT(*) AS n, SUM(d.ma |
| Q7 | 200,000 | - | 12770 | 8831 | NO | spark | - | kore: error: KoreError: KORE error: invalid argument: unknown table: daily_values   SQL: SELECT account_id, value_date, market_value, |
| Q8 | 104,907 | 31420 | 1361 | 5430 | yes | duckdb | 23.09 |  |
| Q9 | 200,000 | - | 596 | 4544 | NO | duckdb | - | kore: error: KoreError: KORE error: invalid argument: unknown table: daily_values   SQL: SELECT account_id,   SUM(CASE WHEN value_dat |
| Q10 | 599,676 | 8091 | 3436 | 2297 | yes | spark | 3.52 |  |
| Q11 | 1,232,050 | 1092 | 790 | 2016 | yes | duckdb | 1.38 |  |
| Q12 | 599,676 | 2515 | 198 | 712 | yes | duckdb | 12.67 |  |

Geometric mean over the 7 queries where all three answers are equal: kore 4965.5 ms, duckdb 965.7 ms, spark 2504.4 ms.
KORE vs DuckDB over the 7 queries where both are verified: KORE 4965.5 ms, DuckDB 965.7 ms.
Winners: duckdb 8, spark 4.

<!-- workload:before:end -->

## AFTER

<!-- workload:after:begin -->

Engine at commit `c6542a75` (the changes above). The machine was more loaded during this run than during BEFORE (DuckDB's own medians moved by up to 3x between the two runs, e.g. Q1 637 -> 1741 ms), so compare engines within a table, not one engine across tables. Q9: KORE's round-0 run (with the answer fetch) passed the 600 s limit, so it is a timeout here; its round-1 timed runs had a median of 150.8 s.

Run 2026-12-12 01:02 | commit `c6542a75` | 8 logical CPUs, RAM 31.7 GB (14.4 GB free at start) | Windows-11-10.0.26100-SP0

Versions / threads / load (s, per round): kore (this commit) threads 8 load [31.08, 27.34]; duckdb 1.4.3 threads 8 load [12.15, 15.01]; spark 4.2.0 threads local[8] load [101.37, 124.04] (JVM start 36.08 s, not timed)

Median of 2 rounds x 3 timed runs (1 warm-up per round), ms. equal = all three answers equal. winner = fastest verified answer (tie: within 5 %).

| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
|---|---:|---:|---:|---:|---|---|---:|---|
| Q1 | 252 | 32.1 | 1741 | 169 | yes | kore | 0.19 |  |
| Q2 | 59,816 | 719 | 4307 | 3633 | yes | kore | 0.20 |  |
| Q3 | 1,520,074 | 667 | 1702 | 5369 | yes | kore | 0.39 |  |
| Q4 | 927,723 | 3704 | 881 | 4679 | yes | duckdb | 4.21 |  |
| Q5 | 280,000 | 34791 | 5516 | 15327 | yes | duckdb | 6.31 |  |
| Q6 | 5,000 | 4259 | 597 | 11560 | yes | duckdb | 7.14 |  |
| Q7 | 200,000 | 30458 | 12849 | 27924 | yes | duckdb | 2.37 |  |
| Q8 | 104,907 | 5215 | 3115 | 13391 | yes | duckdb | 1.67 |  |
| Q9 | 200,000 | - | 1922 | 16632 | NO | duckdb | - | kore: timeout: exit 124:  |
| Q10 | 599,676 | 4341 | 4671 | 6078 | yes | kore | 0.93 |  |
| Q11 | 1,232,050 | 1263 | 1032 | 4171 | yes | duckdb | 1.22 |  |
| Q12 | 599,676 | 1319 | 241 | 2641 | yes | duckdb | 5.47 |  |

Geometric mean over the 11 queries where all three answers are equal: kore 2303.8 ms, duckdb 1968.5 ms, spark 5155.2 ms.
KORE vs DuckDB over the 11 queries where both are verified: KORE 2303.8 ms, DuckDB 1968.5 ms.
Winners: duckdb 8, kore 4.

<!-- workload:after:end -->

### Supplementary: Q9 after the LN / EXP change (commit after `c6542a75`)

Measured after the AFTER table with the same harness and method, Q9 only
(`run.py --tag after_q9 --only Q9`); not part of the pre-registered AFTER run.

| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other |
|---|---:|---:|---:|---:|---|---|---:|
| Q9 | 200,000 | 3994 | 319 | 1874 | yes | duckdb | 12.52 |


## Round 2 (pre-registered 2026-12-12, before any round-2 timing)

Branch `engine-window-v1`, base `eb3bec43` (master-kore-engine `5e4915c1` + engine-sf-coverage merge). Written and
committed before any round-2 measurement or engine change; not edited afterwards (corrections go under
"Round 2 amendments" with date and reason).

* Targets: Q4, Q5, Q6, Q7, Q8, Q9, Q11, Q12 (the queries KORE lost in the round-1 AFTER table). Q1, Q2, Q3, Q10 are
  measured too and must keep correct answers.
* Data, queries, dialect rewrites, method, timed region, timeout and correctness rule: exactly as in round 1 above
  (same data directory, same `scripts/workload/run.py` command for BEFORE and AFTER). The KORE text of every query is
  unchanged; if KORE gains ASOF JOIN syntax, KORE still runs the round-1 window form of Q5.
* BEFORE = the base `eb3bec43` engine, AFTER = the round-2 engine; both tables are run close in time on the same
  machine, and the machine load is noted with each.
* Win rule: the round-1 win rule, unchanged (lowest median among verified answers; within 5 % = tie; errors,
  timeouts and unverified answers never win). A target counts as "won" in round 2 when KORE is the winner or part of a
  tie in the AFTER table; "matched DuckDB" when KORE's median is within 5 % of DuckDB's or lower. Summary: per-engine
  geometric means as in round 1, for BEFORE and AFTER.
* Engine changes must be general features with an off-switch in `kore_sql::testing` (and a `KORE_NO_*` environment
  variable). Checks after the change: `scripts/scoreboard/guard.py` base vs new must pass; the SF coverage test must
  stay at >= 181 (Snowflake dialect) / >= 142 (default); the full test suite must pass with no existing test or golden
  changed.

## Round 2 results (2026-12-12)

BEFORE = base `eb3bec43` engine (copy of its kore_ffi), AFTER = `186e0370`; same harness command, run back to back (BEFORE 18:12, AFTER 18:39; the harness header prints the checked-out commit for both). Same machine, other work running on it (free RAM 12.5 / 15.9 GB at start). All 12 answers equal in both runs.

### BEFORE
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
| Q1 | 252 | 58.6 | 534 | 83.9 | yes | kore | 0.70 |  |
| Q2 | 59,816 | 923 | 1588 | 815 | yes | spark | 1.13 |  |
| Q3 | 1,520,074 | 1094 | 632 | 1252 | yes | duckdb | 1.73 |  |
| Q4 | 927,723 | 6785 | 433 | 1795 | yes | duckdb | 15.68 |  |
| Q5 | 280,000 | 47705 | 2460 | 3292 | yes | duckdb | 19.39 |  |
| Q6 | 5,000 | 2913 | 170 | 2236 | yes | duckdb | 17.13 |  |
| Q7 | 200,000 | 20350 | 6102 | 5623 | yes | spark | 3.62 |  |
| Q8 | 104,907 | 4085 | 1196 | 2717 | yes | duckdb | 3.42 |  |
| Q9 | 200,000 | 7668 | 511 | 3782 | yes | duckdb | 14.99 |  |
| Q10 | 599,676 | 1727 | 2300 | 1551 | yes | spark | 1.11 |  |
| Q11 | 1,232,050 | 1094 | 401 | 1361 | yes | duckdb | 2.73 |  |
| Q12 | 599,676 | 786 | 163 | 904 | yes | duckdb | 4.82 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 2475.0 ms, duckdb 784.6 ms, spark 1495.1 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 2475.0 ms, DuckDB 784.6 ms.
Winners: duckdb 8, kore 1, spark 3.

### AFTER
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
| Q1 | 252 | 45.9 | 473 | 90.7 | yes | kore | 0.51 |  |
| Q2 | 59,816 | 693 | 1578 | 831 | yes | kore | 0.83 |  |
| Q3 | 1,520,074 | 873 | 570 | 1459 | yes | duckdb | 1.53 |  |
| Q4 | 927,723 | 384 | 490 | 1813 | yes | kore | 0.78 |  |
| Q5 | 280,000 | 3280 | 2815 | 3380 | yes | duckdb | 1.16 |  |
| Q6 | 5,000 | 2227 | 177 | 2092 | yes | duckdb | 12.60 |  |
| Q7 | 200,000 | 3348 | 6209 | 6007 | yes | kore | 0.56 |  |
| Q8 | 104,907 | 2665 | 1147 | 3255 | yes | duckdb | 2.32 |  |
| Q9 | 200,000 | 2203 | 532 | 2299 | yes | duckdb | 4.14 |  |
| Q10 | 599,676 | 1903 | 2314 | 1226 | yes | spark | 1.55 |  |
| Q11 | 1,232,050 | 553 | 470 | 1349 | yes | duckdb | 1.18 |  |
| Q12 | 599,676 | 147 | 127 | 607 | yes | duckdb | 1.16 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 887.1 ms, duckdb 784.6 ms, spark 1413.4 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 887.1 ms, DuckDB 784.6 ms.
Winners: duckdb 7, kore 4, spark 1.

Round-2 targets won by KORE: Q4, Q7 (and Q1, Q2 kept). Matched DuckDB within 5 %: none further; Q5 1.16x, Q11 1.18x, Q12 1.16x, Q8 2.3x, Q9 4.1x, Q6 12.6x DuckDB. Not done: an equi-key + band join for Q6 (the join still materialises 40 M pairs before the BETWEEN filter), a separate top-k operator (Q4 now runs through the typed window), more for Q8 / Q9. Small GROUP BY (1,004 rows) measured 0.8 ms in KORE on the synthetic calendar: no fixed-cost change made.

Checks: `scripts/scoreboard/guard.py` base `eb3bec43` vs `186e0370` (TPC-H SF1 22 + synthetic 14, both orders):
GUARD: PASS, every answer equal, geomean base 25.9 ms, new 24.5 ms over 36 queries. SF coverage test passes (floors
181 / 142). Full suite (10 crates): 765 passed, 1 failed, 14 ignored on the first run; the failure
(`agg_speed::fast_window_row_number_matches_old_path_in_order`, which asserts that its ROW_NUMBER takes
`row_number_typed`) was fixed by leaving a non-shared ROW_NUMBER to that path; agg_speed, workload_paths and
workload_round2 then pass (766 passed, 0 failed, 14 ignored in total). New test: `kore-sql/tests/workload_round2.rs`.

## Round 3 (pre-registered 2026-12-12, before any round-3 timing)

Branch `engine-round3`, base `95a5f7be` (master-kore-engine). Written and committed before any round-3 measurement or
engine change; not edited afterwards (corrections go under "Round 3 amendments" with date and reason).

* Targets: Q6, Q9, Q8, Q5, Q11, Q12 (the queries KORE still lost to DuckDB in the round-2 AFTER table). Q1, Q2, Q3,
  Q4, Q7, Q10 are measured too; they must keep correct answers and should keep their round-2 standing.
* Data, queries, dialect rewrites, method, timed region, timeout and correctness rule: exactly as in rounds 1 and 2
  (same data directory, same `scripts/workload/run.py` command for BEFORE and AFTER). The KORE text of every query is
  unchanged.
* BEFORE = the base `95a5f7be` engine, AFTER = the round-3 engine; both tables are run back to back on the same
  machine, and the machine load is noted with each.
* Win rule: the round-1 win rule, unchanged (lowest median among verified answers; within 5 % = tie; errors,
  timeouts and unverified answers never win). A target counts as "won" when KORE is the winner or part of a tie in
  the AFTER table; "matched DuckDB" when KORE's median is within 5 % of DuckDB's or lower. Summary: per-engine
  geometric means for BEFORE and AFTER.
* Engine changes must be general features with an off-switch in `kore_sql::testing` (and a `KORE_NO_*` environment
  variable). Checks after the change: `scripts/scoreboard/guard.py` base vs new must pass; the SF coverage test must
  stay at >= 181 (Snowflake dialect) / >= 142 (default); the full test suite must pass with no existing test or golden
  changed.

## Round 3 amendments (2026-12-13)

* The first AFTER run (engine `9660d19b`, 00:46) showed Q12 slower than BEFORE (83 -> 156 ms): fused aggregation
  over function calls also took single-table queries whose WHERE has a DATE literal, replacing the narrowing table
  load by a full scan. Fixed in `91bee6d9` (function calls only outside WHERE). Both tables were then run again with
  the same command; a first re-run overlapped with the next one after the machine slept (discarded). The tables below
  are AFTER (12:00) followed directly by BEFORE (12:31), nothing else of this work running in between; the machine had
  other load (DuckDB's own medians moved up to 2x against the 00:30 run).

## Round 3 results (2026-12-13)

BEFORE = base `95a5f7be` engine (copy of its kore_ffi), AFTER = `91bee6d9`; same harness command (the header prints
the checked-out commit for both). All 12 answers equal in both runs.

### AFTER (12:00)
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
| Q1 | 252 | 33.1 | 597 | 74.2 | yes | kore | 0.45 |  |
| Q2 | 59,816 | 745 | 1855 | 1048 | yes | kore | 0.71 |  |
| Q3 | 1,520,074 | 1157 | 635 | 1665 | yes | duckdb | 1.82 |  |
| Q4 | 927,723 | 470 | 446 | 1930 | yes | duckdb | 1.05 |  |
| Q5 | 280,000 | 3464 | 2665 | 4392 | yes | duckdb | 1.30 |  |
| Q6 | 5,000 | 1208 | 210 | 2565 | yes | duckdb | 5.74 |  |
| Q7 | 200,000 | 4366 | 6586 | 6577 | yes | kore | 0.66 |  |
| Q8 | 104,907 | 1324 | 1300 | 2781 | yes | tie (duckdb~kore) | 1.02 |  |
| Q9 | 200,000 | 972 | 681 | 2953 | yes | duckdb | 1.43 |  |
| Q10 | 599,676 | 1805 | 2715 | 1206 | yes | spark | 1.50 |  |
| Q11 | 1,232,050 | 645 | 446 | 1057 | yes | duckdb | 1.44 |  |
| Q12 | 599,676 | 166 | 119 | 449 | yes | duckdb | 1.40 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 791.9 ms, duckdb 852.6 ms, spark 1450.9 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 791.9 ms, DuckDB 852.6 ms.
Winners: duckdb 7, kore 3, spark 1, tie (duckdb~kore) 1.

### BEFORE (12:31)
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
| Q1 | 252 | 36.7 | 550 | 90.6 | yes | kore | 0.40 |  |
| Q2 | 59,816 | 837 | 1562 | 924 | yes | kore | 0.91 |  |
| Q3 | 1,520,074 | 1106 | 555 | 1973 | yes | duckdb | 1.99 |  |
| Q4 | 927,723 | 659 | 389 | 2073 | yes | duckdb | 1.70 |  |
| Q5 | 280,000 | 5472 | 2095 | 4935 | yes | duckdb | 2.61 |  |
| Q6 | 5,000 | 3027 | 212 | 2787 | yes | duckdb | 14.29 |  |
| Q7 | 200,000 | 5211 | 6206 | 9345 | yes | kore | 0.84 |  |
| Q8 | 104,907 | 3442 | 1329 | 3659 | yes | duckdb | 2.59 |  |
| Q9 | 200,000 | 2445 | 607 | 4122 | yes | duckdb | 4.03 |  |
| Q10 | 599,676 | 2052 | 2536 | 1532 | yes | spark | 1.34 |  |
| Q11 | 1,232,050 | 633 | 421 | 1513 | yes | duckdb | 1.50 |  |
| Q12 | 599,676 | 225 | 121 | 769 | yes | duckdb | 1.87 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 1138.7 ms, duckdb 782.9 ms, spark 1803.3 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 1138.7 ms, DuckDB 782.9 ms.
Winners: duckdb 8, kore 3, spark 1.

Round-3 targets: Q8 won (tie with DuckDB, 1.02x; was 2.6x). Still lost: Q6 5.7x (was 14.3x), Q9 1.43x (was 4.0x),
Q5 1.30x (was 2.6x), Q11 1.44x (unchanged), Q12 1.40x (was 1.9x in this BEFORE run). Kept: Q1, Q2, Q7. Q4 1.05x
DuckDB in this AFTER run (just outside the 5 % tie; KORE 470 ms vs 659 ms BEFORE). KORE's geometric mean is below
DuckDB's in the AFTER table (791.9 vs 852.6 ms; BEFORE 1138.7 vs 782.9 ms).

Engine changes (each with an off-switch in `kore_sql::testing` and a `KORE_NO_*` variable): keyed band join for an
equality plus BETWEEN (`KORE_NO_KEYED_BAND`, Q6), dictionary text out of band joins (`KORE_NO_BAND_DICT`, Q8),
fused aggregation over function calls outside WHERE (`KORE_NO_FUSED_FUNC`, Q9), shared CASE conditions and pooled
buffers in the fused aggregate (`KORE_NO_FUSED_CASE_FAST`), run reuse of the previous group
(`KORE_NO_FUSED_RUN_CACHE`), sort-ordered merge of partitioned groups (`KORE_NO_PART_SORT_ORDER`), column-wise
general-path projections, bare-name and parallel column copies, repeated one-row constants
(`KORE_NO_GEN_VEC_PROJECT`, Q5 / Q8 / Q9). New test: `kore-sql/tests/workload_round3.rs`.

Checks: `scripts/scoreboard/guard.py` base `95a5f7be` vs `91bee6d9` (TPC-H SF1 22 + synthetic 14, both orders):
GUARD: PASS, geomean base 21.7 ms, new 21.9 ms over 36 queries.
SF coverage test passes at 142 (default) / 181 (Snowflake dialect) of 182 probes (floors 142 / 181). Full suite
(10 crates, one run at the end): 776 passed, 0 failed, 14 ignored (base 775 / 0 / 14 plus the new round-3 test).

## Round 4 (pre-registered 2026-12-13, before any round-4 timing)

Branch `engine-round4`, base `84074278` (master-kore-engine). Written and committed before any round-4 measurement or
engine change; not edited afterwards (corrections go under "Round 4 amendments" with date and reason).

* Targets: Q6, Q3, Q11, Q12, Q9, Q5, Q4 (lost to DuckDB in the round-3 AFTER table) and Q10 (lost to Spark). Q1, Q2,
  Q7, Q8 are measured too; they must keep correct answers and should be at least as fast as BEFORE. Also checked:
  fixed per-query overhead of a small (about 1k-row) GROUP BY.
* Data, queries, dialect rewrites, method, timed region, timeout and correctness rule: exactly as in rounds 1 to 3
  (same data directory, same `scripts/workload/run.py` command for BEFORE and AFTER). The KORE text of every query is
  unchanged.
* BEFORE = the base `84074278` engine, AFTER = the round-4 engine; both tables are run back to back on the same
  machine, and the machine load is noted with each.
* Win rule: the round-1 win rule, unchanged (lowest median among verified answers; within 5 % = tie; errors,
  timeouts and unverified answers never win). Summary: per-engine geometric means for BEFORE and AFTER.
* Engine changes must be general features with an off-switch in `kore_sql::testing` (and a `KORE_NO_*` environment
  variable), profiled before they are written. Checks after the change: `scripts/scoreboard/guard.py` base vs new must
  pass; the SF coverage test must stay at >= 181 (Snowflake dialect) / >= 142 (default); the full test suite must pass
  with no existing test or golden changed.

## Round 4 results (2026-12-13, incomplete: stopped at low disk space)

BEFORE = base `84074278` engine (copy of its kore_ffi), AFTER = `41e2419d`; same harness command, all 12 answers equal
in every completed run. The machine was shared and noisy; the runs and what happened to them:

* AFTER 14:06-14:41 completed (table below). The BEFORE run started right after crashed in Spark round 0 after the
  machine slept (14:41 -> 16:48; empty worker result file); discarded.
* BEFORE 16:49-17:18 completed (table below), followed directly by AFTER 17:18-17:47, whose KORE round 1 ran 3-10x
  slower on every query including the unchanged Q1 / Q7 (Q1 35 ms in round 0, 358 ms in round 1): external load,
  table not used (KORE geomean 990.7 ms; its round-0 KORE medians: Q3 667, Q4 463, Q5 3367, Q6 263, Q9 703, Q10 659,
  Q11 513, Q12 81 ms).
* A third AFTER run (17:47) crashed in DuckDB round 0 with C: down to 9.6 GB free (the stop rule is 16 GB). Work
  stopped there: guard.py, the SF coverage test and the full suite were not run in round 4.

### AFTER (14:41)
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
|---|---:|---:|---:|---:|---|---|---:|---|
| Q1 | 252 | 31.2 | 636 | 87.3 | yes | kore | 0.36 |  |
| Q2 | 59,816 | 768 | 1810 | 1149 | yes | kore | 0.67 |  |
| Q3 | 1,520,074 | 543 | 846 | 1979 | yes | kore | 0.64 |  |
| Q4 | 927,723 | 387 | 557 | 2111 | yes | kore | 0.69 |  |
| Q5 | 280,000 | 4107 | 3388 | 4194 | yes | duckdb | 1.21 |  |
| Q6 | 5,000 | 287 | 270 | 2753 | yes | duckdb | 1.06 |  |
| Q7 | 200,000 | 4083 | 8723 | 6824 | yes | kore | 0.60 |  |
| Q8 | 104,907 | 1480 | 1762 | 3595 | yes | kore | 0.84 |  |
| Q9 | 200,000 | 1302 | 791 | 3083 | yes | duckdb | 1.65 |  |
| Q10 | 599,676 | 881 | 3531 | 1559 | yes | kore | 0.57 |  |
| Q11 | 1,232,050 | 1127 | 566 | 1244 | yes | duckdb | 1.99 |  |
| Q12 | 599,676 | 142 | 148 | 560 | yes | tie (kore~duckdb) | 0.96 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 657.9 ms, duckdb 1048.9 ms, spark 1646.8 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 657.9 ms, DuckDB 1048.9 ms.
Winners: duckdb 4, kore 7, tie (kore~duckdb) 1.

### BEFORE (17:18)
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
|---|---:|---:|---:|---:|---|---|---:|---|
| Q1 | 252 | 48.7 | 692 | 85.5 | yes | kore | 0.57 |  |
| Q2 | 59,816 | 761 | 2057 | 817 | yes | kore | 0.93 |  |
| Q3 | 1,520,074 | 998 | 787 | 1492 | yes | duckdb | 1.27 |  |
| Q4 | 927,723 | 425 | 449 | 1847 | yes | kore | 0.95 |  |
| Q5 | 280,000 | 3322 | 2807 | 3593 | yes | duckdb | 1.18 |  |
| Q6 | 5,000 | 1220 | 213 | 2233 | yes | duckdb | 5.72 |  |
| Q7 | 200,000 | 3924 | 6941 | 5842 | yes | kore | 0.67 |  |
| Q8 | 104,907 | 1240 | 1173 | 2954 | yes | duckdb | 1.06 |  |
| Q9 | 200,000 | 915 | 495 | 2887 | yes | duckdb | 1.85 |  |
| Q10 | 599,676 | 1782 | 2731 | 1360 | yes | spark | 1.31 |  |
| Q11 | 1,232,050 | 815 | 434 | 991 | yes | duckdb | 1.88 |  |
| Q12 | 599,676 | 183 | 115 | 500 | yes | duckdb | 1.59 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 806.3 ms, duckdb 860.9 ms, spark 1389.8 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 806.3 ms, DuckDB 860.9 ms.
Winners: duckdb 7, kore 4, spark 1.

Engine changes (profiled first; each with an off-switch in `kore_sql::testing` and a `KORE_NO_*` variable): GROUP BY
over an equality-plus-BETWEEN join of two stored tables aggregated per matched bounds row without materialising the
join (`KORE_NO_BAND_GROUPJOIN`, Q6: in-process 1950 -> 245 ms; DOUBLE sums differ from the old path only in rounding,
within 1e-9 relative), vectorised QUALIFY with the kept rows ordered from the last window's partitions
(`KORE_NO_QUALIFY_FAST`, Q3), column-wise `COALESCE(text, 'lit')`, text-literal CASE, `CAST(BIGINT AS STRING)` and
`CAST(DOUBLE arithmetic AS DOUBLE)` projections (`KORE_NO_VEC_TEXT_PROJECT`, Q10: projection 1.3 s -> 0.13 s),
sorted-run fused GROUP BY over two or three sorted integer keys (`KORE_NO_SORTED_MULTI`, Q12). New test:
`kore-sql/tests/workload_round4.rs` (passes; `workload_round3.rs` passes). Small-query overhead: a GROUP BY over a
12-row table took 0.0-0.2 ms and a 20 K-row filtered GROUP BY 1.2-2 ms in process: no fixed overhead found to remove.
Not changed: Q5 (window over 13.6 M rows), Q9 (fused aggregate over 20 M rows), Q11 (unsorted 2-key GROUP BY).

### Round 4 checks (2026-12-13, after disk space came back)

* `58f1cde6`: the column-wise text projections run only in the final projection. The GROUP BY key paths try
  `fast_project_expr` and then `casecol::case_column`; the text-literal CASE form took that CASE key column away
  (existing test `agg_speed` `case_key_column_matches_row_path` failed in the full suite).
* `scripts/scoreboard/guard.py` base `84074278` vs `58f1cde6` (TPC-H SF1 22 + synthetic 14, both orders): GUARD:
  PASS, geomean base 19.8 ms, new 19.9 ms over 36 queries. A first guard run (of `84279f54`) flagged synthetic q5 at
  1.41x; q5 alone kept showing it, but q5 run with q4 / q6 showed 0.99x, and the full guard run afterwards passed.
* Full suite (10 crates, one run): 777 passed, 0 failed, 14 ignored (base 776 / 0 / 14 plus `workload_round4`); the
  SF coverage test is part of it and passes at its floors (142 / 181).

## Round 5 (pre-registered 2026-12-13, before any round-5 timing)

Branch `engine-round5`, base `f3d85b8e` (master-kore-engine). Written and committed before any round-5 measurement or
engine change; not edited afterwards (corrections go under "Round 5 amendments" with date and reason).

* Targets: Q5 (as-of), Q9 (multi-horizon) and Q11 (daily flows), lost to DuckDB in the round-4 AFTER table; Q6 and
  Q12 (near ties) are improved only if cheap. The other queries are measured too; they must keep correct answers and
  should be at least as fast as BEFORE.
* Data, queries, dialect rewrites, method, timed region, timeout and correctness rule: exactly as in rounds 1 to 4
  (same data directory, same `scripts/workload/run.py` command for BEFORE and AFTER). The KORE text of every query is
  unchanged.
* BEFORE = the base `f3d85b8e` engine, AFTER = the round-5 engine; both tables are run back to back on the same
  machine, and the machine load is noted with each.
* Win rule: the round-1 win rule, unchanged. Summary: per-engine geometric means for BEFORE and AFTER.
* Engine changes must be general features with an off-switch in `kore_sql::testing` (and a `KORE_NO_*` environment
  variable), profiled before they are written. Checks after the change: `scripts/scoreboard/guard.py` base vs new must
  pass; the full test suite (10 crates, one run) must pass with no existing test or golden changed.

## Round 5 results (2026-12-13)

BEFORE = base `f3d85b8e` engine (target built from a detached `f3d85b8e` worktree), AFTER = `5b179803`; same harness
command (`scripts/workload/run.py --data <full>`), run back to back (BEFORE then AFTER); all 12 answers equal in both.
The machine was shared and under outside load (50-70 % CPU busy before the runs), so single numbers move by tens of
percent between runs (DuckDB's own Q11 went 480 -> 556 ms between the two tables).

### BEFORE
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
|---|---:|---:|---:|---:|---|---|---:|---|
| Q1 | 252 | 67.1 | 756 | 102 | yes | kore | 0.66 |  |
| Q2 | 59,816 | 1086 | 2244 | 911 | yes | spark | 1.19 |  |
| Q3 | 1,520,074 | 1074 | 822 | 1825 | yes | duckdb | 1.31 |  |
| Q4 | 927,723 | 777 | 478 | 2126 | yes | duckdb | 1.63 |  |
| Q5 | 280,000 | 4675 | 3161 | 4859 | yes | duckdb | 1.48 |  |
| Q6 | 5,000 | 403 | 272 | 2732 | yes | duckdb | 1.48 |  |
| Q7 | 200,000 | 6336 | 7040 | 6100 | yes | tie (spark~kore) | 1.04 |  |
| Q8 | 104,907 | 1764 | 1342 | 3386 | yes | duckdb | 1.31 |  |
| Q9 | 200,000 | 1180 | 690 | 3262 | yes | duckdb | 1.71 |  |
| Q10 | 599,676 | 1002 | 2308 | 1611 | yes | kore | 0.62 |  |
| Q11 | 1,232,050 | 702 | 480 | 1208 | yes | duckdb | 1.46 |  |
| Q12 | 599,676 | 132 | 134 | 585 | yes | tie (kore~duckdb) | 0.99 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 849.3 ms, duckdb 951.8 ms, spark 1635.4 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 849.3 ms, DuckDB 951.8 ms.
Winners: duckdb 7, kore 2, spark 1, tie (kore~duckdb) 1, tie (spark~kore) 1.

### AFTER
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
|---|---:|---:|---:|---:|---|---|---:|---|
| Q1 | 252 | 30.9 | 771 | 88.5 | yes | kore | 0.35 |  |
| Q2 | 59,816 | 731 | 2308 | 1277 | yes | kore | 0.57 |  |
| Q3 | 1,520,074 | 488 | 817 | 2736 | yes | kore | 0.60 |  |
| Q4 | 927,723 | 342 | 522 | 2392 | yes | kore | 0.65 |  |
| Q5 | 280,000 | 2580 | 3550 | 6246 | yes | kore | 0.73 |  |
| Q6 | 5,000 | 228 | 348 | 3083 | yes | kore | 0.66 |  |
| Q7 | 200,000 | 3272 | 8689 | 8622 | yes | kore | 0.38 |  |
| Q8 | 104,907 | 1466 | 1675 | 5123 | yes | kore | 0.88 |  |
| Q9 | 200,000 | 1035 | 793 | 4518 | yes | duckdb | 1.30 |  |
| Q10 | 599,676 | 1119 | 3541 | 1658 | yes | kore | 0.67 |  |
| Q11 | 1,232,050 | 757 | 556 | 1700 | yes | duckdb | 1.36 |  |
| Q12 | 599,676 | 88.4 | 159 | 1012 | yes | kore | 0.56 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 553.3 ms, duckdb 1106.7 ms, spark 2117.0 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 553.3 ms, DuckDB 1106.7 ms.
Winners: duckdb 2, kore 10.

Engine changes (profiled first with `KORE_PROF`; each with an off-switch in `kore_sql::testing` and a `KORE_NO_*`
variable; with all six switched off the answers of Q3-Q7, Q9, Q11, Q12 were identical to the new ones):
* `KORE_NO_TYPED_NULL_CAST`: a projected `CAST(NULL AS DOUBLE / BIGINT)` is a typed NULL column (it was an all-NULL
  text column, 24 bytes per row, which the UNION ALL then rescanned and retyped), and large constant columns are filled
  in parallel (Q5: the `ev` UNION ALL).
* `KORE_NO_DICT_RANK_SORT`: a dictionary text sort key whose values all have one length (ISO dates) compares by the
  rank of its dictionary entry instead of text per row pair (Q5 window ORDER BY d, also Q7 / Q3 / Q8 windows).
* `KORE_NO_PACKED_KEYS`: two or three GROUP BY key columns (integers, dictionary codes, interned ids) whose ranges fit
  in 62 bits are packed into one integer key in the fused GROUP BY (Q11, Q5's final GROUP BY d, security_id).
* `KORE_NO_PAR_GROUP_ORDER`: the partitioned fused GROUP BY restores first-appearance order by merging the
  partitions' ordered group lists per row range in parallel instead of one serial pass over a slot per row (Q11).
* `KORE_NO_COND_ACCUM`: `SUM / COUNT / MIN / MAX / AVG(CASE WHEN c THEN v END)` reads `v` where `c` holds, without
  building the CASE column (Q9).
* `KORE_NO_FAST_LN`: LN in the fused GROUP BY by the fdlibm algorithm in plain arithmetic (within 1 ulp; unit test
  `fast_ln_matches_platform_ln`) (Q9).

New test: `kore-sql/tests/workload_round5.rs` (all switches on vs off, same rows in the same order). Still lost to
DuckDB: Q9 (20 M LN evaluations over 200 K groups) and Q11 (2 M rows into 1.2 M groups).

### Round 5 checks

* `scripts/scoreboard/guard.py` base `f3d85b8e` vs `5b179803` (TPC-H SF1 22 + synthetic 14, both orders): GUARD: PASS,
  geomean base 18.2 ms, new 18.3 ms over 36 queries.
* Full suite (10 crates, one run): 779 passed, 0 failed, 14 ignored (base 777 / 0 / 14 plus `workload_round5` and the
  `fast_ln` unit test).

## Round 6 (pre-registered 2026-12-14, before any round-6 timing)

Branch `engine-round6`, base `e13419d3` (master-kore-engine). Written and committed before any round-6 measurement or
engine change; not edited afterwards (corrections go under "Round 6 amendments" with date and reason).

* Targets: Q9 (multi-horizon) and Q11 (daily flows), the two queries lost to DuckDB in the round-5 AFTER table. The
  other ten queries are measured too; they must keep correct answers and should be at least as fast as BEFORE.
* Data, queries, dialect rewrites, method, timed region, timeout and correctness rule: exactly as in rounds 1 to 5
  (same data directory, same `scripts/workload/run.py` command for BEFORE and AFTER). The KORE text of every query is
  unchanged.
* BEFORE = the base `e13419d3` engine, AFTER = the round-6 engine; both tables are run back to back on the same
  machine, and the machine load is noted with each.
* Win rule: the round-1 win rule, unchanged. Summary: per-engine geometric means for BEFORE and AFTER.
* Engine changes must be general features with an off-switch in `kore_sql::testing` (and a `KORE_NO_*` environment
  variable), profiled before they are written. Checks after the change: `scripts/scoreboard/guard.py` base vs new must
  pass; the full test suite (10 crates, one run) must pass with no existing test or golden changed.

## Round 6 results (2026-12-14)

BEFORE = base `e13419d3` engine (target built from a detached `e13419d3` worktree), AFTER = `619ce5a7`; same harness
command (`scripts/workload/run.py --data <full>`), run back to back (BEFORE then AFTER); all 12 answers equal in both.
The machine was shared (KORE load 9-10 s per round in both tables); single numbers move by tens of percent between
runs. Q1, Q2 and Q10 came out slower in AFTER; alternating KORE-only reruns (base, new, base, new) and Q2 with every
round-6 switch on vs off showed no consistent difference (load noise; those queries do not reach the changed paths).
An earlier BEFORE/AFTER pair on `8aac0d5d` (before the two gates below) is not reported as the result.

### BEFORE
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
|---|---:|---:|---:|---:|---|---|---:|---|
| Q1 | 252 | 14.1 | 340 | 55.6 | yes | kore | 0.25 |  |
| Q2 | 59,816 | 443 | 1173 | 860 | yes | kore | 0.52 |  |
| Q3 | 1,520,074 | 391 | 516 | 1657 | yes | kore | 0.76 |  |
| Q4 | 927,723 | 281 | 337 | 1657 | yes | kore | 0.83 |  |
| Q5 | 280,000 | 1690 | 1897 | 3845 | yes | kore | 0.89 |  |
| Q6 | 5,000 | 186 | 186 | 2140 | yes | tie (kore~duckdb) | 1.00 |  |
| Q7 | 200,000 | 2463 | 5367 | 5900 | yes | kore | 0.46 |  |
| Q8 | 104,907 | 794 | 1078 | 2979 | yes | kore | 0.74 |  |
| Q9 | 200,000 | 632 | 572 | 3023 | yes | duckdb | 1.10 |  |
| Q10 | 599,676 | 443 | 1708 | 1296 | yes | kore | 0.34 |  |
| Q11 | 1,232,050 | 474 | 336 | 1123 | yes | duckdb | 1.41 |  |
| Q12 | 599,676 | 55.8 | 95.0 | 553 | yes | kore | 0.59 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 347.6 ms, duckdb 636.6 ms, spark 1376.3 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 347.6 ms, DuckDB 636.6 ms.
Winners: duckdb 2, kore 9, tie (kore~duckdb) 1.

### AFTER
| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |
|---|---:|---:|---:|---:|---|---|---:|---|
| Q1 | 252 | 22.7 | 283 | 67.3 | yes | kore | 0.34 |  |
| Q2 | 59,816 | 579 | 1157 | 934 | yes | kore | 0.62 |  |
| Q3 | 1,520,074 | 385 | 586 | 1590 | yes | kore | 0.66 |  |
| Q4 | 927,723 | 302 | 363 | 1491 | yes | kore | 0.83 |  |
| Q5 | 280,000 | 1662 | 2084 | 3773 | yes | kore | 0.80 |  |
| Q6 | 5,000 | 180 | 188 | 2025 | yes | tie (kore~duckdb) | 0.96 |  |
| Q7 | 200,000 | 2443 | 5161 | 5954 | yes | kore | 0.47 |  |
| Q8 | 104,907 | 836 | 912 | 2952 | yes | kore | 0.92 |  |
| Q9 | 200,000 | 354 | 582 | 2831 | yes | kore | 0.61 |  |
| Q10 | 599,676 | 530 | 1574 | 1305 | yes | kore | 0.41 |  |
| Q11 | 1,232,050 | 246 | 343 | 996 | yes | kore | 0.72 |  |
| Q12 | 599,676 | 56.3 | 104 | 564 | yes | kore | 0.54 |  |
Geometric mean over the 12 queries where all three answers are equal: kore 340.3 ms, duckdb 633.8 ms, spark 1364.2 ms.
KORE vs DuckDB over the 12 queries where both are verified: KORE 340.3 ms, DuckDB 633.8 ms.
Winners: kore 11, tie (kore~duckdb) 1.

Engine changes (profiled first with `KORE_PROF` plus temporary per-phase CPU counters; each with an off-switch in
`kore_sql::testing` and a `KORE_NO_*` variable). Profile: Q9's fused GROUP BY spent most of its time allocating fresh
value buffers per window (page faults) and in a store-to-load chain per row; Q11 spent it in random key reads, per-
aggregate accumulator arrays, copying accumulators into group order, freeing intermediates and copying the filtered rows.
* `KORE_NO_POOLED_NODES`: computed inputs of the fused GROUP BY (arithmetic, LN / EXP, COALESCE, integer columns) reuse
  the per-thread buffer pool, and the partitioned path returns its buffers to it (Q9, Q11).
* `KORE_NO_BG_DROP`: large intermediates (partition rows and groups, a GROUP BY input block, finished group state)
  are freed on one background thread (Q11).
* `KORE_NO_FUSED_DENSE_FILTER`: a single-table GROUP BY with a DATE-literal WHERE aggregates the table in place when
  a sample shows the filter keeps at least half of the rows and they fall into many groups (Q11).
* `KORE_NO_PART_KEYS`: the partition pass reads group keys written in partition order, not at random rows (Q11).
* `KORE_NO_LAZY_GROUPS`: output columns come straight from the partitions' accumulators (Q11).
* `KORE_NO_ROW_ACC`: a group's (accumulator, count) pairs lie side by side in the partitioned path (Q11).
* `KORE_NO_RUN_ACCUM`: runs of rows of one group sum in registers, in windows where fewer than one row in eight
  changes group; same additions in the same order (Q9).
* `KORE_NO_SMALL_WINDOWS`: short vectorised projections are cut into two windows per thread (Q9's EXP(...) - 1).

The first guard run failed on TPC-H Q1 (1.26x: run-wise accumulation with 4 unclustered groups); fixed by the
one-in-eight gate, and the dense-filter route was limited to many groups. New test:
`kore-sql/tests/workload_round6.rs` (all switches off, each alone on, all on: same rows in the same order).

### Round 6 checks

* `scripts/scoreboard/guard.py` base `e13419d3` vs `619ce5a7` (TPC-H SF1 22 + synthetic 14, both orders): GUARD: PASS,
  geomean base 17.1 ms, new 16.8 ms over 36 queries.
* Full suite (10 crates, one run): 780 passed, 0 failed, 14 ignored (base 779 / 0 / 14 plus `workload_round6`).
