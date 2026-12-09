# Reading Parquet, CSV and .kore directly from S3

Status: pre-registered (criteria written before any code change).

## The change

Today `kore-coord/src/cloud.rs::load_from_path` reads only `.kore` from an
`s3://` path (`kore_object_store::read_block` -> `KoreReader::from_bytes`).
Parquet is read only from local files, and CSV is not reachable from the cloud
loader at all.

This change is additive:

1. `kore-parquet`: a `ParquetReader` can be built from bytes held in memory.
   `ParquetReader::new(path)` stays as it is.
2. `kore-io`: a `CsvReader` can parse bytes held in memory.
   `CsvReader::new(path)` stays as it is.
3. `kore-coord/src/cloud.rs`: for an `s3://` path, the reader is picked from the
   key's extension (`.parquet`, `.csv`, `.kore`). Old behaviour is kept for
   `.kore`. An unknown extension gives a clear error.
4. `kore-object-store`: the `ObjectStore` trait gets `get_range(path, start, len)`
   with a default impl (get, then slice), so existing impls still compile. It is
   implemented for the local store, the memory store and the AWS SDK S3 store
   (HTTP `Range: bytes=a-b`). Parquet over an object store can read the footer
   first, then fetch only the column chunks / row groups it needs.

No network and no real AWS are used in tests. The local object store stands in
for S3. Test data is public: the NYC TLC yellow taxi 2024-01 Parquet file
(copied to a scratch dir), plus small synthetic CSV and .kore files.

## Pass criteria

- **E1**: for the same file, reading through the object store gives a DataBlock
  identical to reading the local file (same row count, same column names, same
  values), for Parquet, CSV and .kore.
- **E2**: SQL over a table registered as `s3://...` gives the same result as
  the same SQL over the table loaded from the local path.
- **E3**: a range read of only the needed columns or row groups gives the same
  values as the matching part of a full read.
- **E4**: all existing tests of the touched crates pass, and nothing changes
  for existing paths (local `.parquet`, local `.kore`, `s3://` `.kore`).

## Numbers to record

Numbers only, no speed claims beyond them: bytes fetched and ms for a full read
vs a range read of the same file through the object store.

## Results (2026-12-09, `--release`, Windows, local store as the S3 stand-in)

### What was added

- `kore-parquet`: `ParquetReader::from_bytes(impl Into<Bytes>)` (`read()` and
  `read_with_stats()` work on it); `read_ranged(file_len, fetch, columns,
  row_groups) -> (DataBlock, RangedReadStats)`. The range reader fetches the
  8-byte tail, then the footer, then only the byte ranges of the chosen
  column chunks (adjacent ranges merged). It decodes through the normal Arrow
  reader over a sparse buffer, and reading any byte that was not fetched is an
  error, never zero-filled.
- `kore-io`: `CsvReader::from_bytes(&[u8])` and `CsvReader::read_bytes(&self,
  &[u8])`. These use the same parser as `read()`.
- `kore-object-store`: `ObjectStore::get_range(path, start, len)` and
  `ObjectStore::object_size(path)`, both with default impls (get, then
  slice/measure). They are overridden for `LocalStore` (seek + read_exact /
  fs metadata), `MemoryStore`, and the AWS SDK `S3Store` (`get_object().range("bytes=a-b")`,
  `head_object().content_length()`).
- `kore-coord/src/cloud.rs`: `load_from_store`, `load_from_url_with_store`,
  `load_parquet_ranged`, `s3_key`, `object_format`. For `s3://` paths,
  `load_from_path` now picks the reader by extension (`.parquet`, `.csv`,
  `.kore`). A key with any other extension still loads if its bytes are KORE
  (this keeps the old behaviour, which read every s3 object as KORE).
  Otherwise the error says the extension must be `.parquet, .csv or .kore`.

### E1-E4

| Criterion | Result | Tests |
|---|---|---|
| E1 store read == local read | PASS | `kore-coord cloud::tests::test_e1_store_read_matches_local_read_all_formats` (synthetic Parquet 50 rows, CSV 5 rows, .kore 50 rows); `kore-parquet tests::test_from_bytes_matches_file_read`; `kore-io tests::test_csv_from_bytes_matches_file_read`; taxi: `cloud::tests::test_taxi_s3_read_e1_e2_e3_with_numbers` (2,964,624 rows x 19 cols, every column equal) |
| E2 SQL over `s3://` == local | PASS | `cloud::tests::test_e2_sql_over_s3_table_matches_local` (3 queries x Parquet/CSV/.kore); taxi test (GROUP BY payment_type 5 rows; filtered COUNT/AVG 1 row; GROUP BY PULocationID ORDER BY LIMIT 10) |
| E3 range read == full read | PASS | `kore-parquet tests::test_read_ranged_full_and_projected` (20 rows, 4 row groups: all, and 1 column x row groups {1,3}); `cloud::tests::test_e3_range_read_columns_matches_full_read`; taxi test (all columns; 2 columns; 2 columns of the last row group) |
| E4 existing tests pass, old paths unchanged | PASS | kore-io 3/3, kore-parquet 17/17, kore-object-store 11/11, kore-coord 36 passed + 1 ignored (the opt-in taxi test), kore-sql all suites pass (141 lib tests, 2 ignored as before), kore-hdfs 23/23 (implements `ObjectStore` and compiles unchanged through the default methods). `cloud::tests::test_unknown_extension_kore_still_loads_else_clear_error` pins the old `s3://` KORE behaviour |

The taxi test is `#[ignore]` because the file is not in the repo. To run it:
`KORE_TAXI_PARQUET=<local copy> cargo test --release -p kore-coord --lib test_taxi -- --ignored --nocapture`.

### Numbers (NYC yellow taxi 2024-01, 49,961,641 bytes, 3 row groups)

Two runs. The store is the local disk, so the ms show decode plus local I/O
only, with no network latency.

| Read | bytes fetched | requests | ms run 1 | ms run 2 |
|---|---|---|---|---|
| local file, `ParquetReader::new(path)` | 49,961,641 | - | 1741.0 | 1284.8 |
| store full `get` + `from_bytes` | 49,961,641 | 1 | 1325.8 | 1321.3 |
| range read, all 19 columns, 3 row groups | 49,957,473 | 59 | 1374.8 | 1400.1 |
| range read, 2 columns (`fare_amount`, `trip_distance`), 3 row groups | 7,380,104 | 8 | 110.6 | 134.7 |
| range read, same 2 columns, last row group only (867,472 rows) | 2,236,970 | 4 | 28.8 | 33.7 |

Each range read includes 2 footer requests (8 bytes, then the metadata).

### Limits

- The `s3` feature does **not** compile here:
  `cargo build --offline -p kore-object-store --features s3` fails with
  `failed to download allocator-api2 v0.2.21 ... --offline was specified`.
  The aws crates are in `Cargo.lock` but not in the local cargo cache. Nothing
  was downloaded. So the `S3Store::get_range` / `object_size` code (HTTP Range,
  HEAD) has not been compiled or run, and the S3 path was tested only through
  the trait with `LocalStore`/`MemoryStore`.
- No real S3 or network was used, so no latency numbers for S3 exist. Request
  counts and bytes are the numbers that carry over to S3. The ms figures do not.
- The raw-HTTP `S3Store` stub (feature off) keeps the default `get_range`
  (whole GET, then slice). It sends no Range header.
- `load_from_path("s3://...")` for a full table does one whole-object GET.
  Range reads are used only through `load_parquet_ranged`. SQL does not push
  its column or row-group needs down to it yet.
- The range reader does not prune row groups by statistics on its own. The
  caller passes the row-group indices.
- Pre-existing reader behaviour is unchanged and shared by both paths:
  Parquet timestamp and boolean columns decode as all-null `Str`. E1 compares
  identical output, not type coverage.
- Local `.csv` paths in `load_from_path` (not `s3://`) still go to the KORE
  reader as before. Only `s3://` gained CSV.
