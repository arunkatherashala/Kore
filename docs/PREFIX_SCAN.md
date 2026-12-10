# Scan a whole S3 prefix of Parquet files into one table

Merged onto `master-kore-engine` on branch `engine-prefix-scan` (see docs/PREFIX_SCAN_MERGE.md).

## Why

A common layout is a production-style S3 prefix of many small Spark-written Parquet files
(for example 1,387 files, 65.6 MB, one row group each). Looking up a list of keys in it with a
plain pandas/boto3 loop took tens of minutes. KORE could only read one local Parquet file from
Python, and its `s3` feature had never compiled.

## What changed

| File | Change |
|---|---|
| `kore-object-store/src/lib.rs` | `S3Store::list` follows the continuation token (S3 returns at most 1,000 keys per call; a larger prefix was silently cut short). The blocking `ObjectStore` methods run on an own runtime through `block_on_s3`, which works with no Tokio runtime (FFI, Python) and inside one (where `Handle::block_on` panics). `from_parts` resolves the region from the default chain with the given region as fallback. New `S3Store::connect` (blocking constructor). |
| `kore-coord/src/pushdown.rs` | `LazyParquetTable::open_sized(store, key, len, tail_guess)`: one range request for the tail holds the footer of most files; the bytes are kept so column chunks inside them are not fetched again (a small file costs one request in total). `open` is unchanged (now shares `from_footer`). `row_groups_may_match` (crate): kept row groups for a WHERE expression, may be empty. `single_table_stmt` made crate-visible. |
| `kore-coord/src/scan.rs` (new) | `scan_parquet_prefix(store, prefix, &PrefixScan)`: list, then per object in parallel: footer, statistics pruning of row groups / whole objects (`stats_prune`), range read of the needed columns only, exact filter with the SQL engine; concatenated in key order. Report: objects, skipped, row groups, rows, bytes, requests, ms. Errors name the object; nothing is skipped because of an error. |
| `kore-coord/Cargo.toml`, `kore-ffi/Cargo.toml` | Optional `s3` feature passes through to `kore-object-store/s3`; `kore-ffi` depends on `kore-coord` and `kore-object-store`. Default builds are unchanged. |
| `kore-ffi/src/lib.rs` | `kore_session_load_parquet_prefix(sess, table, url, columns, filter, threads, prune, tail_guess)` returns the JSON report. `url` = `s3://bucket/prefix` or a local directory. |
| `kore-ffi/bindings/python/kore.py` | `KoreSession.load_parquet_prefix(table, url, columns=, where=, threads=, prune=, tail_guess=)`. |
| `kore-sql/src/executor.rs`, `kore-sql/src/testing.rs` | A one-table `SELECT *` is planned like a named-column query: the WHERE runs on the borrowed table and only surviving rows are copied (it used to copy the whole table first). Switch `set_no_star_plan` / `KORE_NO_STAR_PLAN` restores the old path. |

## Tests (all `--release`)

- `kore-coord` `scan::tests` S1-S5 (5 objects, 2 row groups each, plus a `_SUCCESS` key):
  S1 an IN list reads only the 2 matching row groups (3 objects skipped), result equals a full
  load + SQL; S2 six filters (IN, BETWEEN, OR, text date, IS NULL, unprunable `%`) give the same
  rows with pruning on, off and a full load; S3 column projection is case-insensitive and keeps
  the asked order; S4 no match returns 0 rows with the right columns, an unknown column is an
  error naming it; S5 one request per small object, and a tail too small for the footer still
  gives the same rows.
- `kore-sql` `query_speed::test_star_one_table_plan_equals_copy_first`: 9 `SELECT *` shapes
  (point, IN + ORDER BY, alias, `t.*`, `*` + expression, LIKE + LIMIT, no match, ORDER BY LIMIT,
  DISTINCT) give the same names, order and values with the new path and the old one.
- Regression: `kore-sql` every suite 0 failed; `kore-coord` 50 passed 0 failed;
  `kore-object-store` 11/0, and 11/0 with `--features s3`.

## Numbers on real S3 (read only, 2026-12-09)

Measured by the owner on a private dataset; not reproducible here.

Prefix: 1,387 objects, 65.6 MB. Query: 6 of 17 columns, `<id column> IN (200 ids)` (40,348 rows),
and the same `AND <date column> = '<one date>'` (123 rows). Every run in a fresh process (no
cache), 3 runs each, a Windows machine over a remote network link. Every run of every engine returned the same rows
(same hash).

| Engine | 200 ids p50 (min-max) | 200 ids + date p50 (min-max) |
|---|---|---|
| KORE, 128 threads, 16 KiB tail | **6.1 s** (5.7-6.7) | **5.4 s** (5.3-6.9) |
| KORE, 32 threads, 64 KiB tail | 8.4 s (8.4-13.2) | 8.7 s (8.5-13.8) |
| DuckDB 1.4.3 `read_parquet('s3://.../*.parquet')` | 112 s (95-150) | 75 s (72-87) |
| pyarrow dataset (one earlier run set) | 63-76 s | 41-43 s |

KORE fetched 46.7 MB in 2,135 requests with the 16 KiB tail (55.9 MB with 64 KiB). The date
filter skips 1,182 objects, but those are the small ones whose tail read already holds the
whole file, so bytes stay the same. The id column is not clustered across files, so an IN list
cannot skip objects here.

DuckDB keeps fetched bytes in memory: in one long-lived process its second run of the same
query took 1.1-1.4 s. KORE now has an optional on-disk object cache (next section).

## In memory, 1.86M rows, one id (p50, same process; same private dataset, not reproducible here)

| Query | before | after |
|---|---|---|
| KORE `SELECT * ... WHERE <id column> = x` | 341-384 ms | 27 ms (machine at 96% CPU from other work) |
| KORE named columns, same filter | 2.0 ms | - |
| DuckDB `SELECT *`, same filter | 1.1 ms | 1.7 ms (same load) |

## Local cache of S3 objects (optional, off by default)

`PrefixScan::cache_dir` (FFI `kore_session_load_parquet_prefix_cached`, Python
`load_parquet_prefix(..., cache_dir=...)`; the plain FFI call and the default keep no cache):
each object of at most 64 MiB whose listing has a modified time is fetched whole once and kept as
`<cache_dir>/<bucket>/<fnv64(key)>-<size>-<modified>.parquet` (temp file + rename). A later scan
reads an object from the copy only when the listing shows the same size and modified time, so a
rewritten object is fetched again. Objects without a modified time in the listing are never
cached. The report gives `cache_hits` / `cache_writes`; `requests` / `bytes_fetched` count only
the store. Put `cache_dir` under a temp/cache directory, never inside a repository. Details and
limits: docs/KEY_INDEX.md.

Test `scan::tests::test_s6_cache_serves_unchanged_objects_and_refetches_changed_ones` (local
store with listed modified times): first scan 5 writes and 5 requests; second scan 5 hits, 0
requests, 0 bytes, same rows; after one object is rewritten with a newer modified time, 4 hits +
1 write + 1 request, and the new values are returned.

## Probe, row selection and one queue for many prefixes

- **Probe:** when the filter has AND-parts on integer columns only (e.g. `ItemId IN (..)`), those columns
  are decoded first. An object where no row passes is skipped; otherwise the other columns are decoded **only
  for the passing rows** (`kore_parquet::read_ranged_rows`, Parquet row selection). Until 64 objects have been
  probed, or while at least half of the objects are rejected, the probe has its own read; otherwise all needed
  chunks are fetched once (`LazyParquetTable::prefetch`, chunks closer than 8 KiB merged) and both reads are
  served from memory, so no byte is fetched twice. `probe=False` switches it off.
- **Several prefixes:** `scan_parquet_prefixes` lists them in parallel and puts every object in one work queue.
  `hive_partitions=True` adds a text column per `name=value` directory.
- Tests: `scan::tests` S7 (probe on = probe off = full load; objects skipped as expected; a text-only filter is
  not probed), S8 (two prefixes, one queue, Hive column values per row), `kore-parquet`
  `test_read_ranged_rows_decodes_only_selected_rows`.

Numbers (same 600-object partition, 35 ids, every object holds matching rows; fresh process each, 3 runs, same
770 rows / hash for every engine):

| Engine | local files | S3 |
|---|---|---|
| KORE before | 1.2-1.5 s | 12.6-20 s |
| KORE with probe + row selection | **0.31-0.36 s** | 14-17 s (160 MB) |
| DuckDB 1.4.3 | 0.52-0.66 s | 94-126 s |
| Spark 4.2 local | 16 s start + 9.7 s first, 1.5-2.0 s warm | (no S3 jars) |

One queue over 168 prefixes (238,701 small objects, 6 ids, cold S3): **415.7 s**, down from 1,839 s prefix by
prefix. 238,551 objects returned no row (189,831 rejected by the probe), 350,202 requests, 3.9 GB (mostly the
16 KiB tail read of each object, which holds the whole object for most). Same 2,274 rows as the per-prefix run.

## Limits / next

- Point lookups: see docs/KEY_INDEX.md (adaptive key index, `lookup()` / `lookup_text()`).
- The cache keeps whole objects; a cold cached scan fetches every object whole (no column ranges).
- S3 time is request-bound (one request per small object); the listing itself is ~0.8 s (2 pages).
