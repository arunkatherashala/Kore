# Key-to-file index for many-object Parquet prefixes

## Why

Spark output spreads one key (e.g. an id) over hundreds of thousands of small objects with no layout to
prune by. Finding the rows of a few ids means opening every object: even with the probe and one shared
queue (docs/PREFIX_SCAN.md) that is about 7 minutes for 238,701 objects over a remote network, because
every object costs at least one request.

## What changed

| File | Change |
|---|---|
| `kore-coord/src/fileindex.rs` (new) | `build_file_index(store, prefixes, key_col, threads, tail_guess)`: reads only the integer key column of every object (all its chunks in one request) and records, per key, the (object, row group) pairs that hold it. A failed object is retried after the pass with 16, then 4 workers; a wrong column type stops the build. `FileIndex::save/load`: one `.kore` table written and read by kore-store (`KoreWriter` / `KoreReader`), columns `key, obj, rg, text, size, modified`; meta rows (`obj` NULL, `text` = `format=` / `source=` / `key_col=` / `prefix=`), then one row per object (path, size, modified time), then the sorted postings (key, object, row group), which the writer delta/RLE + LZ4 encodes. Written to a temp file and renamed. `scan_with_file_index(store, idx, keys, opts, verify)`: opens only the indexed pairs. With `verify`, the prefixes are listed again: new objects and objects whose size or modified time changed are scanned in full with the same filter, gone objects are dropped, so the result equals a full scan. |
| `kore-coord/src/scan.rs` | Split into `list_prefixes` + `scan_objects` (work items may name the row groups to read), shared by the prefix scan and the indexed scan. Up to 1,024 workers. |
| `kore-object-store/src/lib.rs` | S3 calls retry up to 5 times (100 ms to 3.2 s apart, about 6 s in all): over a long scan S3 drops connections ("dispatch failure", "streaming error"). The blocking constructor sets a 10 s connect timeout (`KORE_S3_CONNECT_TIMEOUT_MS`; the SDK default of 3.1 s failed two long scans over a slow link). Errors print their whole cause chain. Runtime workers = CPU count, or `KORE_S3_WORKERS`. |
| `kore-ffi/src/lib.rs`, `bindings/python/kore.py` | `kore_build_file_index` / `KoreSession.build_file_index(url, key_col, index_path)`; `kore_session_load_with_file_index` / `KoreSession.load_with_file_index(table, index_path, keys, columns=, where=, verify=True, hive_partitions=)`. |

## Tests

`fileindex::tests` (local store, 6 objects in 2 prefixes, 3 row groups each, NULL keys):
- F1: save/load round trip is identical; for several key lists (one key, several incl. a missing one,
  keys + an extra filter, no key) the indexed scan equals a full prefix scan, with and without verify; a
  key held by one object opens one object.
- F2: with verify, a new object written after the build is scanned and its rows returned; without verify it
  is not (documented); an indexed object whose modified time changed is scanned in full.
- F3: a non-integer key column is an error; a file that is not `.kore`, and a `.kore` table that is not an index, are rejected.

## Numbers (238,701 objects in 168 prefixes on S3, remote network)

| Step | Time | Requests | Bytes |
|---|---|---|---|
| Build (key column of every object, 256 workers, 0 retries) | 466.8-469.7 s | 350,327 | 3.8 GB |
| Index content | 26,152 keys, 28,033,826 postings, 40,844,357 rows read; `.kore` file 117.9 MB (482.9 MB as fixed 16-byte records) | | |
| Lookup of 6 ids, no verify | 10.0-14.2 s (scan 7.4-10.9 s) | 381-382 | 109-114 MB |
| Lookup of 6 ids, verify (re-list 168 prefixes: 7.8-9.5 s) | 17.4-21.2 s | 382 | 113 MB |

Same 2,274 rows (transaction key + partition) as the full scan in both cases. The 6 ids live in 150
objects; those are the larger objects, so the lookup is bandwidth-bound (114 MB).

Not a win: ids that occur in many objects. 60 ids touched 115,146 objects (1,550,574 rows) and took 699 s,
more than a full scan (416 s); one such id alone touched 34,794 objects (231 s). The index helps when the keys
are in few objects.

Limits: a lookup whose keys are in no object still reads one row group of the first object (to return the
right columns), which can take seconds on S3. Next: a local columnar copy sorted by key, so ids spread over
many objects are also answered from one place.
