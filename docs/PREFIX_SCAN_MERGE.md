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

(pending)
