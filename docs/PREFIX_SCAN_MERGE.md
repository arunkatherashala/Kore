# Prefix scan merge onto master-kore-engine (pre-registered)

Branch `engine-prefix-scan`, from `master-kore-engine` `a0d9d3d8`. Brings the prefix-scan work
(load a whole S3 or local folder of Parquet files as one table; S3 list paging; sync-safe S3
runtime; one-table `SELECT *` filters before copying) onto master's newer work (join chain,
typed text keys, u32 dictionary codes, prefix_fix, query_speed, text-mem).

Written and committed before any check was run. Results are added below in a later commit.

## Checks

- **M1** The full suites of kore-sql, kore-coord, kore-io, kore-core, kore-parquet, kore-ffi,
  kore-object-store and kore-join pass with 0 failed (`--release`), including `query_speed`
  (with `test_star_one_table_plan_equals_copy_first`), `join_speed`, `prefix_fix`, `sql_p0` and
  `pushdown`. Every existing off-switch is kept.
- **M2** The `kore-coord` `scan::tests` pass, and a local-folder prefix scan of many small Parquet
  files (the public NYC taxi file yellow_tripdata_2024-01, split into about 200 files with
  pyarrow) returns the same rows as DuckDB 1.4.3 `read_parquet('dir/*.parquet')` with the same
  filter (same count and same hash of the sorted rows).
- **M3** No employer- or work-specific identifiers anywhere in the diff (dataset, table, bucket,
  account, profile or path names; checked case-insensitively).

Numbers only (not a pass/fail): local prefix scan ms, KORE vs DuckDB.

## Results

Run 2026-12-10, `--release`, own target dir, offline.

- **M1 PASS.** `cargo test -p kore-sql -p kore-coord -p kore-io -p kore-core -p kore-parquet -p kore-ffi
  -p kore-object-store -p kore-join --no-fail-fast`: 54 test binaries, 559 passed, 0 failed,
  12 ignored. Of these: `query_speed` 6/0 (incl. `test_star_one_table_plan_equals_copy_first`),
  `join_speed` 3/0, `prefix_fix` 10/0, `sql_p0` 18/0, `kore-coord` lib 50/0 (6 `pushdown::tests`
  ok, 4 ignored are the existing opt-in data/perf tests), `kore-ffi` 5/0, `kore-object-store`
  11/0. The cherry-pick had no textual conflicts; the `SELECT *` plan sits beside master's
  join-chain / planned-tail code and is off for any query with a join. Every existing off-switch
  is kept; `set_no_star_plan` / `KORE_NO_STAR_PLAN` is new.
- `--features s3` compiles offline now: `kore-object-store --features s3` 11 passed, 0 failed,
  1 ignored (no network test was run).
- **M2 PASS.** `scan::tests` S1-S5 all ok. Local folder: the public NYC taxi file
  yellow_tripdata_2024-01 (2,964,624 rows) split by pyarrow into 200 files (one row group each,
  63 MB). Columns VendorID, PULocationID, DOLocationID, passenger_count, trip_distance,
  total_amount. Same row count and same SHA-256 of the sorted rows as DuckDB 1.4.3
  `read_parquet('dir/*.parquet')`:

| Filter | rows | KORE ms p50 (min-max) | DuckDB ms p50 (min-max) |
|---|---|---|---|
| `PULocationID IN (132, 138) AND trip_distance > 10` | 150,294 | 247 (238-276) | 313 (237-319) |
| `total_amount BETWEEN 100 AND 120 OR passenger_count IS NULL` | 167,806 | 193 (187-400) | 296 (273-424) |
| `VendorID = 2 AND DOLocationID = 1` | 5,746 | 274 (153-418) | 156 (155-176) |

  3 runs each, fresh KORE session per run, one DuckDB connection. KORE ms = `load_parquet_prefix`
  (list, footers, needed columns, exact filter, into a session table); DuckDB ms = query plus
  `fetchall()` into Python. KORE read 22.3 MB of 64.7 MB in 1,000 requests; no object was skipped
  (the file split is by row order, so these filters cannot be pruned by min/max). Machine shared
  with other work; numbers are indicative only.
- **M3 PASS.** The diff from `a0d9d3d8` was grepped case-insensitively for employer/work names
  (dataset, table, bucket, account id, profile, user and tool names); none remain. The source
  commit's real-dataset section in docs/PREFIX_SCAN.md was rewritten in neutral wording and is
  labelled as measured by the owner on a private dataset, not reproducible here; test column and
  table names were made generic (`ItemId`, `Amount`, `EventDate`, `items`).
