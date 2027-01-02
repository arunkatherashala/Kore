# KORE against DuckDB, Spark, Polars, DataFusion and pandas: pre-registered method

Written and committed before any benchmark result existed. The exit rules below are not changed after results are seen.
If a rule turns out to be wrong, the results produced under it are kept and the change is recorded in a new section.

Amended once before any result existed (no KORE run, no CI run): the current KORE commit moved from 0644589f to
25d0a870 (NaN fix), the two KORE commits became workflow inputs, and "What cannot be measured evenly" was added.
Only self-test smoke runs of other engines at tiny scale had been made.

KORE may lose. The report shows losses, failures and KORE's slowest queries as plainly as its wins.

## Where it runs

GitHub Actions, `.github/workflows/bench-engines.yml`, `ubuntu-latest`, on push to branch `bench-engines` or by hand.
Every job prints CPU, RAM, disk and versions. The harness is `benchmarks/engines/`.

There are four benchmark jobs: {Suite A, Suite B} x {memory, file}. Each job is one machine and runs every engine of its
suite on it, one process at a time. Times are only compared within one job. Memory-mode and file-mode times are never
compared across engines.

## Engines and versions

| Engine | Version | Interface |
|---|---|---|
| KORE | commit 25d0a870 (workflow input `kore_ref`), release build | SQL through the C API (`kore-ffi`) |
| KORE before the correctness fixes (`kore-old`) | commit ab0964f4 (input `kore_old_ref`), same toolchain | same |
| DuckDB | 2.0.1 | SQL |
| Apache Spark | PySpark 4.3.0, local mode, Temurin 21 | Spark SQL |
| Polars | 2.2.0 | Suite A: SQL interface. Suite B: lazy DataFrame API |
| DataFusion | datafusion (Python) 56.0.0 | SQL |
| pandas | 3.1.2 | Suite B only: it has no SQL engine |

Also pinned: Python 3.13, pyarrow 27.0.0, numpy 2.6.0, psutil 7.2.2. These were the latest releases found on the
projects' release pages on 2027-01-02. Each job records CPU model, RAM, thread count and free disk, and the report
prints them with the engine versions actually loaded and the KORE commits actually built. A rerun with other
`kore_ref` values uses the same rules, and the report names the commits.

**Polars in Suite A runs through its SQL interface. Its DataFrame API may be faster**, and may run queries the SQL
interface rejects.

## Suite A: TPC-H

* Data: DuckDB's `tpch` extension (`dbgen`), written once to Parquet by DuckDB (default compression and row groups) with
  the extension's own types (DECIMAL, DATE). Every engine reads these same files.
* Queries: the 22 texts returned by the extension's `tpch_queries()`.
* Scale: SF 1. SF 10 only if the machine has at least 60 GiB of RAM and 40 GB of free disk; otherwise the report says
  it was not run.
* **This is not an official TPC-H result.** It follows none of the TPC's run rules or auditing.
* DuckDB's results are checked against the extension's `tpch_answers()` for the same scale factor, when present.

### Dialect rewrites

Every engine is first given the original text, with only the trailing semicolon removed. Only if it raises an error is the query retried with the textual
rewrites below, applied cumulatively. The same rules are available to every engine, KORE included. Each use is recorded
per engine and query, with the original error. No other rewrite is made.

1. `substring(x FROM a FOR b)` to `substring(x, a, b)`.
2. `extract(year FROM x)` to `year(x)`.
3. Q13's derived-table column list: `) AS c_orders (c_custkey, c_count)` to `) AS c_orders`, with
   `count(o_orderkey)` given the alias `c_count`.

## Suite B: group-by and join, in the style of db-benchmark

* Data: generated with numpy from a fixed seed, shaped like db-benchmark's G1 and join sets (K = 100). It is not the
  original R generator, so times are not comparable with published db-benchmark numbers.
* 10 million rows if the machine has at least 14 GiB of RAM, otherwise 1 million, and the report says which.
* 10 group-by questions (`g1` to `g10`) and 5 joins (`j1` to `j5`).
* Engines: all six plus `kore-old`. KORE, DuckDB, Spark and DataFusion use SQL; Polars uses its lazy DataFrame API;
  pandas uses `groupby` and `merge`.
* Integer columns are 64-bit in the files.

## Two timings

* **memory**: tables are loaded first (not timed as part of the query), then each run executes the query.
* **file**: each run reads the Parquet files and executes the query. The operating system's page cache is warm; this is
  not a cold-disk measurement. DuckDB, Polars and DataFusion read lazily and prune columns and row groups. Spark does
  the same through views. pandas passes `columns=` to `read_parquet`. **KORE loads every column of every table the
  query names** (`load_parquet`) into a new session and then runs the query.

## What is inside the timed region

The query runs to a complete result in the engine's own in-memory form: an Arrow table (DuckDB, Spark `toArrow`),
Arrow batches (DataFusion), a DataFrame (Polars, pandas), a KORE result block (`kore_session_query_num_rows`).
KORE's C API hands rows to a caller only as JSON, so the cost of that is measured separately (one more call,
including the parse) and shown as `kore + JSON export`. Engine start-up (including Spark's) and memory-mode load time are
reported separately and are not in query times.

## Settings

Threads: the number of CPUs available to the job, the same for every engine. Everything else is the engine's default,
except exactly these:

| Engine | Setting |
|---|---|
| KORE | `RAYON_NUM_THREADS=N` |
| DuckDB | `SET threads=N` |
| Polars | `POLARS_MAX_THREADS=N` |
| DataFusion | `target_partitions=N`; in memory mode the loaded table is split into N partitions |
| Spark | `master=local[N]`; `spark.driver.memory` = 60% of RAM; `spark.driver.maxResultSize=0` (large results may be collected); memory mode caches and counts each table first |
| pandas | none (single-threaded; pyarrow may use threads to read) |

No engine gets indexes, sorting, statistics collection or hand-tuned plans. Default caches stay on (for example
DuckDB's external file cache, which can help its file mode).

## Runs

* Each engine runs in its own process. There are as many rounds as engines (6 in Suite A, 7 in Suite B, never fewer
  than 5), and the engine order is rotated by one each round.
* In each process, each query gets one untimed warm-up and then one timed run. So every (engine, query, mode) has one
  timed run per round.
* A query that fails (any status other than `ok`) is not retried in later rounds.
* A job always completes at least 5 rounds unless GitHub's time limit stops it; only rounds beyond 5 are skipped when
  the time budget runs out. A number from fewer than 5 runs is marked `(n=k)` and does not meet this method's bar.
* Limits: 300 s without finishing a query (warm-up, timed run and export together) and 1800 s to load.

## Metrics

Per engine, query and mode: median, minimum, spread (maximum minus minimum) of the timed runs in milliseconds, and peak
resident memory in MB of the engine's process tree during the query (on Linux: the sum of `VmHWM` after resetting it
before the run; it includes loaded tables and memory the allocator kept from earlier queries).

## What cannot be measured evenly

* **Result hand-over.** KORE's C API returns rows only as JSON. The main KORE number excludes that, the `+ JSON export`
  number includes it; neither is exactly what the other engines do (they build Arrow or DataFrames).
* **File mode.** KORE reads all columns of the named tables, the others can skip columns and row groups. This is what
  each offers through the interface used, so the gap is real for a user, but it is not the same work.
* **Peak memory.** It is the resident size of the process tree, not the memory a query needs. It includes the language
  runtime, loaded tables and freed memory not yet returned to the system. Spark's figure follows its JVM heap setting
  and garbage collector more than the query. Compare it only roughly.
* **Start-up.** Spark's is a JVM launch; the others' is a library import. It is reported, never added to query times.
* **Threads.** N limits each engine's query workers, not every helper thread (JVM garbage collector, async runtimes).
* **pandas** is single-threaded for computation; it is not a parallel engine and is shown as it is.
* **A shared runner** can be slowed by neighbours. Rotation and the spread make this visible but cannot remove it.

## Validation

Reference: DuckDB's result on the same data. Columns are compared by position, not by name.

* Row count and column count must match. Every round checks the row count; the first round of each (engine, query, mode)
  compares every value.
* Integers, and any column where the reference is an integer: exact.
* Strings, booleans: exact. Dates and timestamps: compared as ISO text (KORE has no date type).
* Floats: relative 1e-8 or absolute 1e-9. DuckDB DECIMAL against an engine's float uses the same tolerance.
* A DECIMAL of scale s returned where the reference is a float (Spark and DataFusion `avg`) may differ by up to 10^-s.
  DECIMAL against DECIMAL is exact.
* A number returned as text is accepted only if the text parses as a number (KORE keeps decimals as text).
* NULL matches only NULL. NaN matches NaN. For pandas only, which has no separate NULL, NaN matches NULL.
* Order: rows are compared as a sorted multiset. If the query has a top-level `ORDER BY` over output columns, the
  ordering columns must additionally match the reference row by row (so ties may come out in any order).

## Statuses, wins, ties and losses

* `ok`: a correct answer in every run.
* `wrong`: a result that does not match the reference.
* `unsupported`: the engine raised an error for the query (after any rewrite). The message is recorded.
* `error`: the process crashed or was killed (for example out of memory). `timeout`: a limit above was hit.
* Only `ok` gets speed credit. No query is dropped: every query of every engine has a row.
* A **tie** between two engines on a query: their [min, max] ranges overlap, or their medians differ by less than 1 ms.
  Otherwise the lower median **wins** and the other **loses**.
* If one engine is `ok` and the other is not, it is listed as "only X correct", not counted as a timed win.
* Geometric mean of medians: only over queries that every compared engine answered correctly, with the count shown.
  Because one engine's failures shrink that set, pairwise geometric means (KORE against each engine, over the queries
  both answered) are shown with their counts too.
* The report always lists KORE's slowest queries and largest gaps to the best engine.

## KORE before and after the correctness fixes

`kore-old` (ab0964f4) and `kore` (0644589f) run in the same job under the same rules. Per query, the tie rule above
decides "slower", "faster" or "no measurable change". If ab0964f4 cannot be built, the report says so.

## Self-test

`benchmarks/engines/selftest.py` checks the validator on constructed cases, including answers that are deliberately
wrong and must be caught. `run.py --fast` runs SF 0.01 (Suite A) or 10 000 rows (Suite B) with one run. CI runs both
before the benchmark jobs. Fast-mode times are not results.

## Limits of any conclusion

One shared cloud virtual machine, small data that fits in memory, no concurrency, no cluster, no spilling study. This
says nothing about Spark's strengths at scale. Suite A exercises SQL joins and aggregation; Suite B exercises group-by and
join primitives.
