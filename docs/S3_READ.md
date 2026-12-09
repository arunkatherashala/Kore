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

## Results

(filled in after the implementation)
