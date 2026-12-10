# Scoreboard: KORE vs DuckDB on this machine

This is one repeatable measurement for judging every speed change. Re-run it after each change with:

```
CARGO_TARGET_DIR=<your target dir> cargo build --offline --release -p kore-ffi
CARGO_TARGET_DIR=<your target dir> cargo build --offline --release -p kore-sql --example query_speed
CARGO_TARGET_DIR=<your target dir> python -I scripts/scoreboard/run.py --data <data dir outside git> --write-doc
```

`--write-doc` replaces only the block between the `scoreboard:begin` / `scoreboard:end` markers below. The profile
section further down is written by hand and must be updated by hand. The data (SF 1 Parquet, about 0.4 GB, plus
`synth.csv`, 138 MB) is generated into `--data` on first use and never goes in git. Raw numbers per run are saved as a
KORE table (`<data>/results/scoreboard_<stamp>.kore`); the `[prof]` lines of the 5 worst queries go to
`<data>/results/prof_<stamp>.txt`.

How it measures (see the docstring of `scripts/scoreboard/run.py`):
- Each engine runs in its own process and loads the same Parquet files into memory once.
- Each query gets 1 warm-up run, then 5 timed runs; the table shows the min and the median.
- Only the query is timed. KORE uses `kore_session_query_num_rows` (the result block is built, nothing is
  serialised). DuckDB uses `CREATE OR REPLACE TEMP TABLE __r AS <query>`.
- `fetch` is timed separately: the median of 5 runs of the full path that turns the rows into Python objects.
- Both engines use the same thread count: `RAYON_NUM_THREADS=N` for KORE, `SET threads=N` for DuckDB.
- Answers are compared on column names and the row multiset (text exact, numbers to 1e-6 relative). Where the query
  has ORDER BY, the sequence of ORDER BY key values must match too; rows tied on the key may come in any order.
- The 9-query synthetic harness (`kore-sql/examples/query_speed.rs` vs `scripts/query_speed/duck.py`, checked with
  `compare.py`) runs with the same thread count.

Commit: the run below is **a5d8b66f** (master-kore-engine after laws and prefix-scan), measured on a quiet machine.

<!-- scoreboard:begin -->

Run 2026-12-10 08:53 | commit `a5d8b66f` (branch `engine-prefix-scan`) | 8 logical CPUs (Intel64 Family 6 Model 189 Stepping 1, GenuineIntel), RAM 31.7 GB (11.8 GB free at start) | Windows-11-10.0.26100-SP0

TPC-H-shaped data (gen_data.py, not dbgen), SF 1.0, Parquet into memory in both engines. Threads: 8 (KORE rayon 8, DuckDB 8). kore (this commit) vs duckdb 1.4.3. Load: KORE 4.04 s, DuckDB 1.71 s. Per query 1 warm-up + 5 timed runs; query-only time (no transfer to Python); `fetch` = median of the full path including rows into Python. ratio = KORE median / DuckDB median (> 1: KORE slower).

| query | KORE min | KORE med | DuckDB min | DuckDB med | ratio | KORE fetch | DuckDB fetch | answer |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| Q1 | 46.9 | 48.7 | 68.6 | 71.4 | 0.68 | 43.9 | 84.4 | ok |
| Q2 | 12.2 | 12.5 | 20.0 | 22.2 | 0.56 | 13.2 | 21.4 | ok |
| Q3 | 48.3 | 49.4 | 48.0 | 50.0 | 0.99 | 64.6 | 43.5 | ok |
| Q4 | 34.5 | 35.3 | 68.1 | 69.3 | 0.51 | 40.6 | 70.4 | ok |
| Q5 | 30.9 | 31.6 | 32.9 | 36.8 | 0.86 | 31.6 | 33.5 | ok |
| Q6 | 19.5 | 19.9 | 19.4 | 21.1 | 0.94 | 18.8 | 19.5 | ok |
| Q7 | 23.3 | 24.2 | 43.7 | 47.0 | 0.52 | 24.4 | 45.9 | ok |
| Q8 | 21.2 | 21.9 | 35.2 | 38.0 | 0.58 | 22.3 | 38.0 | ok |
| Q9 | 116 | 124 | 112 | 113 | 1.10 | 121 | 121 | ok |
| Q10 | 53.6 | 58.3 | 69.3 | 73.4 | 0.79 | 54.0 | 78.2 | ok |
| Q11 | 11.6 | 13.4 | 9.5 | 10.4 | 1.29 | 13.0 | 10.6 | ok |
| Q12 | 61.4 | 67.1 | 70.8 | 79.6 | 0.84 | 67.2 | 72.2 | ok |
| Q13 | 20.5 | 21.8 | 79.3 | 81.2 | 0.27 | 23.9 | 88.1 | ok |
| Q14 | 20.0 | 21.8 | 38.4 | 39.5 | 0.55 | 22.2 | 44.0 | ok |
| Q15 | 23.9 | 25.4 | 27.4 | 32.4 | 0.78 | 24.0 | 27.9 | ok |
| Q16 | 35.4 | 36.4 | 37.4 | 40.2 | 0.91 | 46.7 | 56.5 | ok |
| Q17 | 8.0 | 8.6 | 27.2 | 28.1 | 0.31 | 8.5 | 26.8 | ok |
| Q18 | 43.1 | 45.5 | 122 | 128 | 0.35 | 46.0 | 120 | ok |
| Q19 | 21.9 | 22.5 | 77.9 | 83.9 | 0.27 | 24.2 | 79.8 | ok |
| Q20 | 9.6 | 10.6 | 43.4 | 46.4 | 0.23 | 11.0 | 48.4 | ok |
| Q21 | 86.3 | 89.1 | 170 | 176 | 0.51 | 92.4 | 172 | ok |
| Q22 | 19.1 | 20.9 | 30.4 | 34.0 | 0.62 | 21.0 | 28.5 | ok |

Answers equal: 22/22. Geometric mean of medians over the 22 queries with equal answers: KORE 29.2 ms, DuckDB 49.4 ms, ratio 0.59. KORE faster on 20 of 22.

Worst ratios: Q11 1.29x, Q9 1.10x, Q3 0.99x, Q6 0.94x, Q16 0.91x.

Synthetic harness (query_speed.rs vs duck.py, 550,000 x 25 synth.csv, first run + 30 timed runs, query-only; threads KORE 8 / DuckDB 8; ms):

| query | KORE first | KORE p50 | KORE p95 | DuckDB first | DuckDB p50 | DuckDB p95 | ratio p50 | answer |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| q1 | 0.9 | 0.4 | 0.7 | 1.0 | 0.6 | 1.1 | 0.67 | ok |
| q2 | 9.6 | 9.6 | 11.0 | 16.5 | 16.8 | 22.0 | 0.57 | ok |
| q2n | 3.0 | 2.9 | 4.1 | 21.3 | 19.0 | 21.7 | 0.15 | ok |
| q3 | 18.4 | 18.7 | 21.6 | 14.6 | 12.6 | 14.1 | 1.48 | ok |
| q4 | 0.7 | 0.5 | 0.8 | 5.3 | 5.6 | 6.7 | 0.09 | ok |
| q4b | 3.4 | 4.1 | 7.3 | 10.3 | 8.7 | 10.1 | 0.47 | ok |
| q5 | 36.4 | 30.5 | 33.9 | 27.9 | 30.5 | 42.7 | 1.00 | ok |
| q6 | 185 | 176 | 194 | 143 | 103 | 118 | 1.70 | ok |
| q7 | 12.3 | 13.5 | 15.5 | 20.5 | 21.8 | 23.8 | 0.62 | ok |
| q8 | 41.9 | 41.2 | 42.7 | 29.6 | 32.1 | 39.1 | 1.28 | ok |
| q9 | 7.6 | 7.0 | 8.3 | 9.5 | 10.4 | 13.2 | 0.67 | ok |
| q10 | 3.1 | 3.1 | 3.9 | 14.1 | 15.4 | 20.2 | 0.20 | ok |
| q11 | 7.5 | 9.7 | 10.9 | 17.6 | 16.2 | 17.6 | 0.60 | ok |
| q12 | 138 | 105 | 122 | 19.4 | 17.3 | 21.7 | 6.07 | ok |

Synthetic geometric mean of p50: KORE 9.1 ms, DuckDB 14.0 ms. compare.py: ALL EQUAL

<!-- scoreboard:end -->

First quiet run, same commit, 2026-12-10 08:49 (the block above is the second, 08:53): TPC-H geomean KORE 36.1 ms, DuckDB 54.0 ms, ratio 0.67, KORE faster on 18 of 22, answers 22/22; synthetic geomean p50 KORE 23.3 ms, DuckDB 15.3 ms (that run had large KORE p95 spikes: q6 2057 ms, q8 707 ms, q12 1084 ms). The earlier 2026-12-09 run on commit 7b1a95ee (geomean 271.9 vs 105.0) was taken while the machine was heavily loaded by other builds. Limits: one machine, one DuckDB version, TPC-H-shaped data from gen_data.py (not dbgen), so this is not an official TPC-H result. Consistently slow: synthetic q12 (6.1x and 18.7x), q6 (1.7x and 9.1x); TPC-H Q11 (1.29x and 1.87x).


## Read this before quoting a number

- **(2026-12-09 run on 7b1a95ee, kept for history; the 2026-12-10 runs above were on a quiet machine.) The machine was busy.** Two other agents were building and testing kore-sql in other worktrees at the same time.
  8.1 GB of the 31.7 GB RAM was free at the start. Both engines' numbers are inflated, and KORE's more than DuckDB's.
  KORE's min-to-median spread is wide (Q3 312 vs 689 ms, Q10 913 vs 1463, Q21 637 vs 1204), and in some rows the
  separately timed fetch path is faster than the query-only median (Q3, Q8, Q10). Both are signs of CPU contention,
  not of engine work.
- A smoke test of the same build about 10 minutes earlier gave Q1 KORE 107 / DuckDB 122 ms and Q16 149 / 50 ms. An
  earlier probe on c00d6217 gave Q9 at 143-340 ms in KORE. The full run's Q9 (1877 ms) is therefore much worse than
  what KORE usually measures on this machine.
- So the 2.59x geometric-mean ratio holds for this one run under load. It is not a stable figure. The older
  idle-machine runs in `benchmarks/tpch_honest/README.md` (KORE about level with DuckDB at SF 1) used another harness
  (best of 3, rows converted to Python inside the timer, CSV input for KORE), so the two are not directly comparable.
- Only one round was run. Free disk fell to the 15-16 GB limit set for this task, so no second round was started.
  The disk was being filled by other agents' builds; this run wrote less than 1 GB.
- The answer check is the strong part: **22/22 TPC-H and 9/9 synthetic answers equal DuckDB** (plus the 3 synthetic
  dimension tables).

## The 5 worst ratios: where KORE spends the time

These come from the engine's own `KORE_PROF=1` timing lines (`[prof]` on stderr, `kore-sql/src/executor.rs`), one
run of each query after its warm-up, on the same busy machine. The ms figures are cumulative points inside one
execution. `EXPLAIN` only shows the parsed shape, not the executor's choices, so it was not used.

1. **Q9 (11.1x; 1877 vs 169 ms).** Six-table join; the part filter (`p_name LIKE '%green%'`) leaves 10,602 parts and
   318,283 lineitem rows. Time in the profiled run (1658 ms total):
   - pre-join SIP phase: 283 ms, of which the `o_orderkey` key set over 1.5M orders is about 150 ms;
   - `lineitem.l_orderkey = orders.o_orderkey` join: 360 ms;
   - packed two-key join `(l_suppkey, l_partkey) = (ps_suppkey, ps_partkey)`: 626 ms. This is the largest step: it
     probes 318k rows into 800k partsupp rows, even though partsupp already has a SIP set;
   - lazy gathers: about 100 ms;
   - the `amount` expression projection: 139 ms;
   - the final group-by: 23 ms.

   Fix first: the packed multi-key join, then the orders join.
2. **Q10 (9.6x; 1463 vs 152 ms).** In the 3 profiled executions (450-784 ms):
   - the `l_returnflag = 'R'` filter over 6M lineitem rows: 90-170 ms;
   - `orders.o_orderkey = lineitem.l_orderkey`: 50-260 ms;
   - the fused group-by on 7 keys, 5 of them text (c_name, c_address, c_comment, c_phone, n_name), plus gathering its
     key columns: 70-270 ms;
   - the remaining 28-57 ms between the group-by and the final top-20: the ORDER BY over all 38,648 groups.

   The spread between executions is large, which points to contention. Fix first: the text-keyed group-by and the
   lineitem filter scan.
3. **Q3 (7.0x; 689 vs 99 ms).** 548 ms in the profiled run:
   - lineitem filter (`l_shipdate > '1995-03-15'` plus a SIP set of 145k order keys over 6M rows): 233 ms;
   - `customer.c_custkey = orders.o_custkey` join: 120 ms;
   - orders join: 27 ms;
   - group-by: 4 ms;
   - sort for top-10: 27 ms.

   Fix first: the filter scan on the 6M-row date and key columns. DuckDB's whole query takes 99 ms.
4. **Q11 (5.2x; 60 vs 11.5 ms).** The `HAVING sum(...) > (SELECT sum(...) * fraction ...)` subquery runs the same
   partsupp ⋈ supplier ⋈ nation(GERMANY) join a second time:
   - each copy builds a SIP set over 800k partsupp rows (48-86 ms in the profiled runs, which are slower than the
     timed medians) and then joins;
   - total in the profiled run: about 394 ms, made up of the outer join and group-by at about 180 ms, the scalar
     subquery at about 160 ms, and the HAVING filter.

   Fix first: compute the shared join once, or reuse it for the scalar.
5. **Q22 (4.75x; 167 vs 35 ms).** Runs on `run_old_path decorrelate_principled`; 174 ms in the profiled run:
   - two customer scans with `substr(c_phone,1,2) IN (...)`: 31 ms and 11 ms;
   - the NOT EXISTS anti-join scan over 1.5M orders (`semi scan`): 90 ms;
   - a further 80 ms between the scan and `after where` (6,163 rows kept), which looks like filtering and gathering the
     outer rows after the semi scan.

   Fix first: the anti-join's scan and the post-scan filter.

The synthetic harness's worst ratios are:

| query | ratio (p50) | shape |
|---|---:|---|
| q7 | 13.8x | 2 LEFT JOINs to dimension tables + group-by |
| q3 | 8.2x | GROUP BY `SUBSTR(ts_created,1,4)`, `code_state` |

Both match the open items listed in `docs/QUERY_SPEED.md` (per-row String copies when loading a table, Value-per-row
aggregate inputs). They were not profiled here.

## Limits

- One machine (8 logical CPUs, 31.7 GB, Windows 11), shared with other agents' builds. One round only.
- TPC-H-shaped data from `gen_data.py`, not dbgen. SF 1 only, warm in-memory runs.
- DuckDB 1.4.3 from the miniconda env. Spark was not run.
- Not measured: peak memory, cold runs, SF 3, concurrency.
- The DuckDB query-only timing includes writing a temp table and the KORE timing includes building the result block.
  Neither includes the transfer to Python, which is the `fetch` column.
- Raw results are a `.kore` table. The intermediate per-engine result files (pickles in the results dir) are deleted
  after each run. The console log, the `scoreboard_*.md` copy and `prof_*.txt` are text logs, not `.kore`.
