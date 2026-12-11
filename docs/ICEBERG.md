# Read Apache Iceberg tables

## Why

Tables written by Spark through a Glue/REST catalog are Apache Iceberg: a `*.metadata.json`, an Avro
manifest list per snapshot, Avro manifests, Parquet data files and, for merge-on-read tables, position
delete files. KORE could read Parquet prefixes, but a prefix scan of an Iceberg table's `data/` folder is
wrong: it returns rows of files that are no longer in the table, and rows that position delete files
removed. The `kore-iceberg` crate had only a small table format of its own (JSON manifests) that other
engines cannot write or read.

## What changed

| File | Change |
|---|---|
| `kore-iceberg/src/avro.rs` (new) | Avro object container reader and writer: `null` / `deflate` / `snappy` / `zstandard` codecs, records, enums, arrays, maps (negative block counts too), fixed, unions, named-type references. `read_blocks` streams records; `skip` moves past a value without building it. |
| `kore-iceberg/src/table.rs` (new) | `TableMetadata::parse` (format v1 and v2: schemas, partition specs, snapshots, snapshot log, refs); snapshot choice by current / id / time / branch or tag; manifest list and manifest parsing with sequence-number inheritance; DELETED entries dropped; data, position-delete and equality-delete files told apart. Partition transforms (identity, `bucket[N]` with the spec's murmur3 hash, `year` / `month` / `day` / `hour`, `truncate[W]`), single-value bound decoding, delete-file scoping (`applicable_deletes`), newest-metadata lookup for a table directory. A manifest entry's partition is read first: when the caller rejects the file, its column statistics are skipped without being decoded. Manifest lists and manifests can be kept in memory per process (they never change). |
| `kore-iceberg/examples/iceberg_plan.rs` (new) | Plans a snapshot and prints the planned totals next to the snapshot summary the writer recorded (data files, delete files, records, bytes, position deletes). |
| `kore-coord/src/iceberg.rs` (new) | `scan_iceberg(store, metadata_key, key_of, &IcebergScan)`: manifests skipped by their partition summaries, data files by partition values and column bounds; position delete files that may apply to a kept file are read and their positions dropped from it; equality deletes are refused; the kept files are scanned by the prefix-scan engine. Report: snapshot, manifests (skipped), data files (skipped), delete files read, positions applied, plan / delete / scan ms and the scan report. |
| `kore-coord/src/scan.rs` | `scan_objects_ext`: one read plan per object (`ObjExtra`): table columns matched to the object's columns by Parquet field id (by name when the object has none), absent columns filled with NULL or the identity-partition value, deleted row positions merged into the row selection (also with the integer probe). Statistics pruning and the probe are used for an object only when every filter column has the same name in it. Prefix scans pass no plans and take the unchanged path. |
| `kore-coord/src/pushdown.rs` | `LazyParquetTable::field_ids`, `row_group_rows`; `cheapest_column` crate-visible. |
| `kore-ffi/src/lib.rs` | `kore_session_load_iceberg(sess, table, location, snapshot_id, as_of_ms, columns, filter, threads, prune, flags)`: `location` is a `*.metadata.json` or a table directory (`s3://`, `s3a://`, local paths and `file:` URIs). Returns the JSON report. |
| `kore-ffi/bindings/python/kore.py` | `KoreSession.load_iceberg(table, location, columns=, where=, snapshot_id=, as_of_ms=, threads=, prune=, probe=)`. |

## Semantics

- The result equals `SELECT <columns> FROM <snapshot> WHERE <filter>` of Spark / Trino / Athena for
  Parquet data files and position deletes. Reading the current snapshot uses the current schema; time
  travel uses the schema the snapshot was written with.
- Column types as the Parquet reader gives them: int / long are integers, float / double floats,
  boolean booleans, string / date / timestamp text (`YYYY-MM-DD`, `YYYY-MM-DD HH:MM:SS[.ffffff]`).
- A position delete file applies to a data file when the partitions match (or the delete file is
  unpartitioned), its data sequence number is not below the data file's, and its `file_path` bounds
  hold the data file's path; only rows naming that path are applied.
- Not supported (clear error): equality deletes, ORC / Avro data files, format version 3, nested columns.

## Tests (all `--release`)

- `kore-iceberg`: Avro round trip for every codec, zigzag encodings, negative block counts, `skip`
  consuming exactly what `decode` reads, corrupt input; bucket hashes equal the spec's test vectors
  (int, long, date, time, timestamp, string, binary); transforms; bound decoding; v1 metadata and
  snapshot choice; delete scoping by partition, sequence number and path bounds.
- `kore-coord` `iceberg::tests` build real tables on disk (Avro manifests in the spec's layout, Parquet
  files with field ids, 7-row row groups) with two snapshots, a renamed and an added column, a file
  removed in the second snapshot, inherited sequence numbers, position deletes (one with a duplicate
  position, one older than its target that must not apply) and an identity partition column absent from
  its files. Every result is compared with an independent model, with pruning on and off: eight filters
  (IN, =, date ranges, OR, renamed column, IS NULL on an added column, a bare boolean), time travel by id
  and by time, the probe together with deletes, manifest skipping, equality deletes refused, unknown
  column, newest metadata of a directory.

## Numbers on real S3 (read only)

Planning the current snapshot of four production tables gave exactly the totals in their snapshot
summaries (data files, delete files, records, bytes, position deletes), e.g. 32,929 data files and
8,995 delete files holding 1,768,896,668 position deletes.

Reading one key (`WHERE key = k` on a `bucket[256]` partitioned table) from a laptop, against the same
query in the table's own SQL engine pinned to the same snapshot (`FOR VERSION AS OF`): 10 of 10 reads
(5 keys x 2 tables) returned identical rows, with up to 172,205 positions deleted per read; 34-60 of
21,573-24,169 data files were read.

| Step (one key, 3 columns) | 24,169-file table | 21,573-file table with 7,170 delete files |
|---|---|---|
| manifests (10 MB / 7.6 MB, cold) | 2.5 s | 1.9 s |
| delete files (30, 147,371 positions) | - | 0.4 s |
| data (47 / 49 files, 136 MB) | 5.8 s | 6.5 s |

Decoding the 24,203 manifest entries took 1.4 s with every column statistic built and 0.23 s when the
partition filter rejects the files first. The data step is bandwidth: one key's rows are spread through
whole row groups of every file of its bucket, so every engine reads the same column chunks.
