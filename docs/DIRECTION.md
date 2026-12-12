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
