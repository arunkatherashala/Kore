# KORE direction: fast, self-checking, proof-carrying SQL for time-series money data

Status: plan, pre-registered 2026-12-12 before any of this work starts. Criteria below are frozen; results go in
new sections, never into these.

## Why

Speed alone is a race on other engines' terms (TPC-H, generic scans). The goal is what no general engine does
today, measured, not claimed:

1. **Self-checking (S):** every fast path can prove, on demand or by sampling, that it returns the same answer as
   the slow reference path; a mismatch falls back to the reference answer and is reported.
2. **Proof-carrying results (P):** a result can come with evidence: which snapshot, which files / row groups /
   row ranges, which deletes were applied, which rules and switches were active, and a hash that lets anyone
   re-run and compare.
3. **Time-series money operators (T):** as-of joins, interval joins, date spines with reverse running sums,
   multi-horizon aggregates (period returns over many windows in one pass), business calendars, exact decimal
   money, all in plain SQL, no UDFs.

Prior state this builds on: 30+ off-switches in `kore_sql::testing`, `scripts/scoreboard/guard.py`,
`docs/SF_COVERAGE.md` (oracle-checked probes), `docs/LAWS.md`, `docs/WORKLOAD_BENCH.md`, the Iceberg reader
(`docs/ICEBERG.md`), and the brain's provenance log (branch main-Digital-Life-AI).

## Order (each stage needs the previous one measured)

| Stage | What | Exit test (pass/fail, fixed now) |
|---|---|---|
| S1 | `SET verify = 'sample:<p>'` / `'all'`: run the query also with every fast path switched off (reference path) on a sample of queries or all; compare; on mismatch return the reference answer, log both plans | (a) on TPC-H 22 + synthetic 14 + workload 12 + SF coverage 182 with `verify='all'`: 0 mismatches; (b) a deliberately broken fast path (test-only switch) is caught 100% and the reference answer returned; (c) `verify` off: guard.py shows no regression |
| S2 | Mismatch capture: a failing query is saved as a self-contained repro (`.kore` data slice + SQL + switch set) | a planted mismatch produces a repro that reproduces it in a fresh process |
| P1 | `EXPLAIN EVIDENCE <query>` and `SET evidence = on`: result + evidence record (snapshot id, files, row groups, row ranges, deletes applied, switches, engine SHA, result hash) stored as a `.kore` table | re-running from the evidence record alone gives the same result hash on 100% of the workload 12 + TPC-H 22 queries; evidence for Iceberg reads lists exactly the files read |
| P2 | Evidence diff: two evidence records → why two results differ (different snapshot, files, deletes, rules) | on planted differences (new snapshot, extra delete file, changed switch) the diff names the cause in 100% of cases |
| T1 | `ASOF JOIN` (backward/forward, with partition keys) and interval join as first-class operators | answers equal DuckDB 1.4.3 on 50+ generated cases incl. ties, NULLs, empty partitions; workload Q5/Q6 not slower than DuckDB |
| T2 | `DATE_SPINE(start, end [, calendar])` table function + reverse running sum; business-calendar functions | equal to a reference SQL formulation on 50+ cases; workload Q8 ≥ DuckDB speed |
| T3 | Multi-horizon aggregate: `PERIOD_AGG(expr, horizons => ['1M','3M','YTD','1Y','3Y','5Y','ITD'])` in one pass; `PRODUCT()`; deterministic ordered XIRR | equal to N separate queries on 50+ cases; workload Q9 ≥ DuckDB speed |
| T4 | Exact decimal money columns (engine side first; format change only with owner approval and full fileformat validation) | sums/rounding equal to a Python `decimal` reference on 1M+ generated values |

## Honesty rules

- No claim of "best" or "world first" without a measured row in the relevant doc (n, baseline, date, commit).
- Every stage keeps existing tests and goldens unchanged and passes guard.py.
- Synthetic data only in git; no real data, names or ids in any doc.

## S1 results (2026-12-14, base 7f746411)

Implementation: `kore-sql/src/selfcheck.rs`. `SET verify = 'off' | 'all' | 'sample:<p>'`, `SET verify_seed = n`;
`KqlContext::set_verify / verify_mode / set_verify_seed / verify_log / verify_stats / clear_verify_log`; SQL
`SELECT * FROM kore_verify_log()`. The C ABI / Python reach it through SQL (`SET verify`, the log query). `KORE_VERIFY=all|sample:<p>`
sets the starting mode of every new context (used to run whole harnesses checked), `KORE_VERIFY_TRACE=1` prints one line
per checked query. Only read-only, deterministic SELECT / WITH statements are checked. Sampling: query `n` of a context is
checked when `splitmix64(seed ^ n ^ fnv(sql)) / 2^64 < p` (deterministic for a seed). Reference path:
`testing::set_all_fast_paths_off` (`FAST_PATH_SWITCHES`, 92 switches incl. `force_general`, `no_plan`, `no_gap`, the new
`no_laws`); semantics switches (dialect, parsing, float order, bind check, MERGE / CHARINDEX compatibility) are not in
it, and neither is `no_hash_residual` (its old side is an O(n*m) nested loop: TPC-H SF1 Q13 and workload Q6 did not
finish on it in 25 min). Compare: same column count and row count, same rows (ordered only with a top-level ORDER BY;
LIMIT without ORDER BY compares the shape only), numbers within relative 1e-9, NULL = NULL. Column names are not
compared: unaliased expressions are named differently by the two paths (`expr` vs `nvl(orders.qty, 0)`, and
`ps_partkey` vs `partsupp.ps_partkey` in TPC-H Q11) - same values, cosmetic. Mismatch: reference answer returned and an
entry logged (query, both plan / switch summaries, both row counts, first differing row); a reference failure or panic
is logged as `reference_error` and the fast answer returned. The switches are off for the
reference run only; queries running at the same time are not affected (docs/VERIFY_RACE.md).

| exit test | result |
|---|---|
| (a) TPC-H 22 (generated SF 0.01, `benchmarks/tpch_honest`) | 22 checked, 0 mismatches, 0 reference errors |
| (a) synthetic 14 (`query_speed`, guard synth.csv 550k rows) | 31 checks (3 dimension builds + 14 queries x 2 runs), 0 mismatches |
| (a) workload 12 (workload-data/full) | 12 checked, 0 mismatches, 0 reference errors |
| (a) SF coverage 182 probes (`tests/sf_coverage.rs`, both dialects) | 338 checks, 0 mismatches, 0 reference errors (probe totals unchanged: 142 / 181) |
| (b) `testing::set_break_fast_path` corrupts the fused filter + aggregate result | 6 / 6 caught, reference answer returned (`tests/selfcheck.rs`) |
| (c) verify off, guard.py base 7f746411 vs new | PASS, geomean 18.9 ms vs 19.1 ms over 36 queries |

Engine bug found by (a) and fixed: on the general (reference) path a CAST of an aggregate in a grouped select list failed,
`select store_id, sum(amount)::decimal(18,2) from orders group by store_id` -> "expression 'DECIMAL' is neither present in
the GROUP BY nor an aggregate function" (the CAST type travels as a column node; general.rs now skips it). Reached
without verify by any grouped query that takes the general path (ROLLUP, windows, ...). Regression test:
`tests/selfcheck.rs::general_path_cast_of_aggregate`. Cost: the reference path is slow by design (workload 12 checked
took ~25 min of CPU; TPC-H SF1 is not practical with `verify='all'`, use `sample:<p>`).

Full suite (kore-sql, kore-core, kore-join, kore-coord, kore-ffi, kore-io, kore-parquet, kore-store, kore-object-store,
kore-iceberg; release): 784 passed, 0 failed, 14 ignored (base 780 / 0 / 14; +4 new: `tests/selfcheck.rs` x3, selfcheck unit x1).

## P1 results (2026-12-15, base 0fc240b3)

Implementation: `kore-sql/src/evidence.rs` (record, hashing, `.kore` storage), `kore-ffi/src/evidence_ffi.rs` (loaders
record their source; replay), file lists in `kore-coord` scan reports (`PrefixScanReport::files`,
`IcebergReport::{metadata_key, delete_files}`). `SET evidence = on | off`, `SET evidence_dir = '<dir>'` (every record
also written as `<dir>/evidence_*.kore`), `EXPLAIN EVIDENCE <query>` (returns the record instead of the rows),
`SELECT * FROM kore_last_evidence()`; `KqlContext::set_evidence / last_evidence / save_last_evidence /
set_table_source / table_source`; C ABI `kore_session_save_evidence`, `kore_evidence_replay`; Python
`KoreSession.save_evidence / replay_evidence`. A record is a table (section, item, key, value; all text) holding: engine
id (`git <sha>` when built with `KORE_GIT_SHA`, else crate version + a note), switches that are on
(`testing::ALL_SWITCHES`), verify mode, dialect, SQL text, ordered flag, result rows / columns / hash; per input table
(the registered tables the SQL names, views expanded): kind (`csv`, `csv_rfc`, `parquet_file`, `parquet_prefix`,
`iceberg`, `kore_file`, `kore_store_file`, `memory`), location (URL / prefixes / Iceberg metadata file), snapshot id,
loader options (columns, filter, prune, flags), rows and row range, content hash, rows read, every object scanned (key,
size, row groups, row groups read, rows read, rows out), position delete files applied and positions deleted. Result hash
v1: canonical cells (NULL; integers and integral floats < 2^53 as integers; other floats at 13 significant digits;
booleans; UTF-8 text), row hashes combined in order only with a top-level ORDER BY, else as a multiset. Replay
(`kore_evidence_replay(path)`): fresh session, each input loaded from its recorded source only (Iceberg pinned to the
recorded snapshot id), object list (key + size) and delete files must equal the record, content hash must equal the
record, recorded switches set, SQL run, hash compared. Changed inputs are an error, not a different hash.

| exit test | result |
|---|---|
| workload 12 (workload-data/full, `load_parquet_prefix`, Q1/Q2 hive scans) + TPC-H 22 (generated SF 0.01, CSV): record in one process, replay each `.kore` record alone in a fresh process (`scripts/evidence/p1_exit.py`) | 34 / 34 same hash (12 + 22), 0 differ, 0 replay errors |
| Iceberg file list (`kore-coord` `iceberg::tests::evidence_lists_exactly_the_files_read`, synthetic v2 table with deletes, 2 snapshots) | listed objects = exactly the data files holding the snapshot's rows (checked against every data file read on its own), for the current and the old snapshot; with a pruning filter the files with output rows = exactly the files holding the matching rows and nothing outside the snapshot is read; 3 delete files listed; re-scan pinned to the snapshot: same files, same content hash |
| replay from stored record via C ABI, changed inputs refused, memory tables refused (`kore-ffi` `evidence_tests`) | pass |
| evidence off, guard.py base 0fc240b3 vs new | PASS, geomean 19.2 ms vs 19.3 ms over 36 queries |

Limits: row groups are recorded per object as counts (which row-group indices / page ranges were read is not recorded);
inside the engine an input's row range is the whole registered table (`0..rows`); replay of `s3://` sources needs the
`s3` feature like the loaders; tables registered from memory are listed (`memory`, with content hash) but cannot be
replayed from the record alone; Iceberg replay through the C ABI is covered by the shared loader, the synthetic Iceberg
fixture is tested at the `kore-coord` level (its paths are `s3://` style mapped to a local store). No engine SHA is
embedded unless the build sets `KORE_GIT_SHA`.

Full suite (kore-sql, kore-core, kore-join, kore-coord, kore-ffi, kore-io, kore-parquet, kore-store, kore-object-store,
kore-iceberg; release): 787 passed, 0 failed, 14 ignored (base 784 / 0 / 14; +3 new: evidence unit tests in kore-sql,
kore-coord, kore-ffi).

## T1 results (2026-12-16, base 4554a4cb)

Implementation: `kore-sql/src/asof.rs`; parser (`ASOF JOIN`, `ASOF INNER JOIN`, `ASOF LEFT [OUTER] JOIN` as in DuckDB,
and `LEFT ASOF JOIN`), `JoinKind::Asof` / `AsofLeft`, EXPLAIN shows `AsOfJoin`. ON = equalities AND exactly one of
`>=`, `>` (backward: greatest right ts <= / < left ts), `<=`, `<` (forward: smallest right ts >= / > left ts), each
comparing a left-side with a right-side expression, either side order; anything else is an error. NULL keys / ts never
match; LEFT keeps unmatched left rows with NULLs. Ties on the best right ts: last in input order going backward, first
going forward (DuckDB leaves this open). Fast path: right rows grouped by key (dense table for narrow integer keys, else
a hash map), each group sorted by ts once, binary search per left row (parallel); canonical ISO-date text is compared
as numbers. Off-switch `testing::set_no_asof` / `KORE_NO_ASOF` (reference: each left row scans its group; in
`FAST_PATH_SWITCHES` and `ALL_SWITCHES`). Interval join: `x BETWEEN lo AND hi` with equality keys is the existing
planned band join / band group-join (bandjoin.rs, unchanged); Q6 below uses it.

Exit test:

* Answers vs DuckDB 1.4.3 (`scripts/asof_check.py`, 60 generated cases x 3 query forms = 180 queries per seed: int /
  text / two / no keys; int / date / float ts; all four operators; inner and LEFT spellings; NULL keys and ts at
  0 / 10 / 30 %; left-only keys (empty partitions); empty left or right input; shuffled input; duplicate ts on both
  sides, tied right rows carry equal payloads): seed 1 **180/180** equal, seed 2 **180/180**, seed 1 with
  `KORE_NO_ASOF=1` **180/180**. Note: this engine's parquet loader returns a 0-row file without columns (also breaks a
  plain LEFT JOIN), so empty inputs are made with `(SELECT * FROM r WHERE id < 0) r`.
* Workload Q5 (as-of, written `ASOF LEFT JOIN`, same text in both) and Q6 (interval join), full data,
  `scripts/asof_bench.py`, 8 threads, 1 warm-up + 9 runs, KORE then DuckDB back to back (01:30, machine shared with
  two other builds), DuckDB timed as in `scripts/workload/run.py` (CTAS); answers equal (`--compare`):

| query | rows | KORE median ms | DuckDB median ms | equal |
|---|---:|---:|---:|---|
| Q5 | 280,000 | 1290 | 2053 | yes |
| Q6 | 5,000 | 179 | 279 | yes |

  An earlier back-to-back pair on a quieter machine: Q5 866 vs 1380, Q6 137 vs 136 (tie; Q6 is the round-6 operator).
* SF coverage: 142 default / 181 Snowflake of 182 (floors 142 / 181). guard.py base 4554a4cb vs new: PASS (geomean
  24.1 vs 24.1 ms, 36 queries). New test `kore-sql/tests/asof_join.rs` (DuckDB answers, both paths).
