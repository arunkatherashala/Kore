# Scan a whole S3 prefix of Parquet files into one table

Branch `engine-recon-use` (local only, not pushed), from `origin/master-kore-engine` `c00d6217`.

## Why

Real use: the legacy Scala outputs on S3 are thousands of small Spark Parquet files per
partition (e.g. `AccountValuesVAParquet/AsOfDate=2025-12-31/`: 1,387 files, 65.6 MB, one row
group each). Checking a list of accounts meant a 40-60 minute pandas/boto3 scan. KORE could only
read one local Parquet file from Python, and its `s3` feature had never compiled.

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

Prefix: 1,387 objects, 65.6 MB. Query: 6 of 17 columns, `AccountId IN (200 ids)` (40,348 rows),
and the same `AND ActivityDate = '2025-12-31'` (123 rows). Every run in a fresh process (no
cache), 3 runs each, Windows laptop over VPN. Every run of every engine returned the same rows
(same hash).

| Engine | 200 ids p50 (min-max) | 200 ids + date p50 (min-max) |
|---|---|---|
| KORE, 128 threads, 16 KiB tail | **6.1 s** (5.7-6.7) | **5.4 s** (5.3-6.9) |
| KORE, 32 threads, 64 KiB tail | 8.4 s (8.4-13.2) | 8.7 s (8.5-13.8) |
| DuckDB 1.4.3 `read_parquet('s3://.../*.parquet')` | 112 s (95-150) | 75 s (72-87) |
| pyarrow dataset (one earlier run set) | 63-76 s | 41-43 s |

KORE fetched 46.7 MB in 2,135 requests with the 16 KiB tail (55.9 MB with 64 KiB). The date
filter skips 1,182 objects, but those are the small ones whose tail read already holds the
whole file, so bytes stay the same. AccountId is not clustered across files, so an IN list
cannot skip objects here.

DuckDB keeps fetched bytes in memory: in one long-lived process its second run of the same
query took 1.1-1.4 s. KORE has no such cache yet.

## In memory, 1.86M rows, one AccountId (p50, same process)

| Query | before | after |
|---|---|---|
| KORE `SELECT * ... WHERE AccountId = x` | 341-384 ms | 27 ms (machine at 96% CPU from other work) |
| KORE named columns, same filter | 2.0 ms | - |
| DuckDB `SELECT *`, same filter | 1.1 ms | 1.7 ms (same load) |

## Local cache of S3 objects

`PrefixScan::cache_dir` (FFI `cache_dir`, Python `load_parquet_prefix(..., cache_dir=...)`): each
object of at most 64 MiB is fetched whole once and kept as
`<cache_dir>/<bucket>/<fnv64(key)>-<size>-<modified>.parquet` (temp file + rename). A later scan
reads an object from the copy only when the listing shows the same size and modified time, so a
rewritten object is fetched again. Objects without a modified time in the listing are never cached.
The report gives `cache_hits` / `cache_writes`; `requests` / `bytes_fetched` count only the store.

Test `scan::tests::test_s6_cache_serves_unchanged_objects_and_refetches_changed_ones`: first scan 5
writes and 5 requests; second scan 5 hits, 0 requests, 0 bytes, same rows; after one object is
rewritten with a newer modified time, 4 hits + 1 write + 1 request, and the new values are returned.

Real S3 (same prefix and 200-account filter as above, same rows/hash every run):

| Run | s | requests | MB fetched |
|---|---|---|---|
| cold, fills the cache | 7.64 | 1,387 | 65.6 |
| cached | 1.32 | 0 | 0 |
| cached | 1.09 | 0 | 0 |
| whole table (1,860,933 rows) from the cache | 1.66 | 0 | 0 |

Of a cached run, 0.67-0.80 s is the S3 listing (2 pages), which is kept so changed objects are seen.

## Limits / next

- Point lookups: see docs/KEY_INDEX.md (adaptive key index, `lookup()`).
- The cache keeps whole objects; a cold cached scan fetches every object whole (no column ranges).
- S3 time is request-bound (one request per small object); the listing itself is ~0.8 s (2 pages).
