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

Commit: the run below is **7b1a95ee** (master-kore-engine after the wider dictionary text storage change, merged
fast-forward into `engine-bench-tpch`). c00d6217 was not measured: the merge happened before any timed run.

<!-- scoreboard:begin -->

Run 2026-12-09 22:43 | commit `7b1a95ee` (branch `engine-bench-tpch`) | 8 logical CPUs (Intel64 Family 6 Model 189 Stepping 1, GenuineIntel), RAM 31.7 GB (8.1 GB free at start) | Windows-11-10.0.26100-SP0

TPC-H-shaped data (gen_data.py, not dbgen), SF 1.0, Parquet into memory in both engines. Threads: 8 (KORE rayon 8, DuckDB 8). kore (this commit) vs duckdb 1.4.3. Load: KORE 9.68 s, DuckDB 5.17 s. Per query 1 warm-up + 5 timed runs; query-only time (no transfer to Python); `fetch` = median of the full path including rows into Python. ratio = KORE median / DuckDB median (> 1: KORE slower).

| query | KORE min | KORE med | DuckDB min | DuckDB med | ratio | KORE fetch | DuckDB fetch | answer |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| Q1 | 121 | 163 | 134 | 149 | 1.10 | 172 | 171 | ok |
| Q2 | 79.6 | 117 | 23.5 | 67.0 | 1.75 | 89.9 | 44.6 | ok |
| Q3 | 312 | 689 | 94.6 | 98.8 | 6.97 | 517 | 72.5 | ok |
| Q4 | 226 | 255 | 125 | 139 | 1.84 | 246 | 167 | ok |
| Q5 | 210 | 322 | 56.7 | 67.9 | 4.74 | 265 | 59.3 | ok |
| Q6 | 120 | 145 | 21.4 | 45.8 | 3.16 | 122 | 33.7 | ok |
| Q7 | 225 | 281 | 96.4 | 99.4 | 2.83 | 359 | 94.1 | ok |
| Q8 | 169 | 213 | 45.4 | 49.8 | 4.27 | 110 | 60.5 | ok |
| Q9 | 1799 | 1877 | 158 | 169 | 11.09 | 4001 | 153 | ok |
| Q10 | 913 | 1463 | 90.8 | 152 | 9.60 | 587 | 138 | ok |
| Q11 | 49.8 | 59.7 | 9.8 | 11.5 | 5.20 | 111 | 11.2 | ok |
| Q12 | 303 | 389 | 181 | 200 | 1.95 | 330 | 203 | ok |
| Q13 | 127 | 225 | 118 | 161 | 1.40 | 313 | 151 | ok |
| Q14 | 119 | 239 | 87.0 | 91.4 | 2.62 | 244 | 108 | ok |
| Q15 | 102 | 129 | 93.3 | 108 | 1.19 | 134 | 123 | ok |
| Q16 | 178 | 234 | 42.1 | 104 | 2.25 | 288 | 113 | ok |
| Q17 | 118 | 230 | 28.5 | 97.0 | 2.37 | 168 | 76.2 | ok |
| Q18 | 302 | 529 | 217 | 299 | 1.77 | 456 | 296 | ok |
| Q19 | 92.6 | 114 | 230 | 254 | 0.45 | 112 | 241 | ok |
| Q20 | 82.2 | 133 | 109 | 128 | 1.04 | 186 | 122 | ok |
| Q21 | 637 | 1204 | 367 | 426 | 2.82 | 802 | 543 | ok |
| Q22 | 148 | 167 | 31.4 | 35.1 | 4.75 | 230 | 76.0 | ok |

Answers equal: 22/22. Geometric mean of medians over the 22 queries with equal answers: KORE 271.9 ms, DuckDB 105.0 ms, ratio 2.59. KORE faster on 1 of 22.

Worst ratios: Q9 11.09x, Q10 9.60x, Q3 6.97x, Q11 5.20x, Q22 4.75x.

Synthetic harness (query_speed.rs vs duck.py, 550,000 x 25 synth.csv, first run + 30 timed runs, query-only; threads KORE 8 / DuckDB 8; ms):

| query | KORE first | KORE p50 | KORE p95 | DuckDB first | DuckDB p50 | DuckDB p95 | ratio p50 | answer |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| q1 | 14.9 | 2.3 | 61.5 | 1.0 | 1.0 | 3.5 | 2.30 | ok |
| q2 | 77.9 | 53.4 | 110 | 16.3 | 22.0 | 63.1 | 2.43 | ok |
| q2n | 51.1 | 31.2 | 76.1 | 21.2 | 17.6 | 124 | 1.77 | ok |
| q3 | 237 | 132 | 196 | 13.9 | 16.2 | 55.3 | 8.17 | ok |
| q4 | 21.1 | 1.3 | 5.1 | 5.7 | 6.2 | 60.1 | 0.21 | ok |
| q4b | 11.4 | 10.1 | 70.4 | 8.7 | 10.7 | 70.4 | 0.94 | ok |
| q5 | 177 | 128 | 235 | 49.9 | 56.5 | 136 | 2.26 | ok |
| q6 | 537 | 512 | 1308 | 336 | 296 | 433 | 1.73 | ok |
| q7 | 660 | 521 | 701 | 23.1 | 37.8 | 65.4 | 13.79 | ok |

Synthetic geometric mean of p50: KORE 39.4 ms, DuckDB 18.6 ms. compare.py: ALL EQUAL

<!-- scoreboard:end -->

## Read this before quoting a number

- **The machine was busy.** Two other agents were building and testing kore-sql in other worktrees at the same time.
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
