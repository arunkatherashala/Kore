# Page-level reads of Parquet (page index) for one-key / small-range reads

Status: PRE-REGISTERED. What is built, the test data, the metrics and the win rule below were committed before any
engine change and before any measurement; they are not changed after measuring (amendments, if any, are dated and
listed at the end, and never touch the win rule). Branch `engine-page-index`, from master-kore-engine `5e4915c1`.

## The gap

A read of one key (or a few keys, or one key over a date range) from big Parquet objects fetches whole column chunks
of every row group whose min/max statistics may hold the key. When the objects are sorted by `(date, key)` every row
group spans the whole key range, and even when sorted by `(key, date)` a row group of ~1 M rows is fetched to return
a few hundred rows. Observed on a bucket-partitioned Iceberg table: one key fetched ~85-165 MB from 10-16 data files.

## What is built

1. **Parquet page index** (kore-parquet + kore-coord). When an object has a ColumnIndex / OffsetIndex:
   * the ColumnIndex of the filter's columns and the OffsetIndex of the read columns are fetched (only the entries of
     the kept row groups, nearby ranges coalesced; usually inside the footer tail already fetched);
   * the filter (`=`, `IN`, `BETWEEN`, `<`, `<=`, `>`, `>=`, `IS [NOT] NULL`, AND / OR of these: the same prover as
     row-group pruning, `kore-coord/src/stats_prune.rs`) is evaluated per row segment (the rows between two
     consecutive page boundaries of any filter column, so every filter column has one page per segment);
   * the kept segments become a row selection; only the data pages of the read columns that overlap it (plus each
     column chunk's dictionary page) are fetched, ranges closer than 8 KiB coalesced, and decoded with that selection;
   * no page index, a nested (repeated) column, or any decode error = the unchanged whole-column-chunk read.
   * Off switch: `kore_coord::pageindex::set_no_page_index(true)` or env `KORE_NO_PAGE_INDEX=1`.
2. **IN-lists of any size** at row-group and page level (sorted-literal check instead of one comparison per literal
   per chunk); no size cap. Optional **bloom filters**: for `=` / `IN` on integer and text columns, a row group whose
   column chunk has a split-block bloom filter that rejects every literal is skipped (off switch
   `set_no_bloom(true)` / `KORE_NO_BLOOM=1`).
3. **Both paths**: prefix scans (`scan_parquet_prefix(es)`, local and object-store) and the Iceberg scan (after
   manifest / partition / file-bounds pruning). Position deletes keep absolute row positions: the delete positions,
   the page selection and the integer probe are intersected in the same row numbering.
4. **Object-store byte ranges**: every read goes through `ObjectStore::get_range`; the optional prefix cache
   (`PrefixScan::cache_dir`) is checked for whole-object downloads of objects the scan does not need, and fixed with
   a test if the problem is real.

## Test data (synthetic only, generated, not in git)

`scripts/pidx/gen_pidx.py --out C:/Users/skathera/kw/pidx-data` (numpy `default_rng(20261212)`), 24,000,000 rows:
`key` BIGINT (120,000 keys, 1,000,000 + i), `d` DATE (200 days from 2025-01-01, one row per key and day), `v1`
DOUBLE, `v2` DOUBLE (1 % NULL), `qty` BIGINT, `tag` VARCHAR (`T000`..`T999`), `note` VARCHAR (16 random letters).
Snappy, 8 objects of 3 M rows, row groups of 1 M rows. Layouts:

| layout | sort | page index | pages |
|---|---|---|---|
| `kd_pi` | (key, d) | yes | data_page_size 16 KiB, max_rows_per_page 4096 |
| `dk_pi` | (d, key) | yes | same |
| `kd_nopi` | (key, d) | no | pyarrow defaults |
| `ice_dk` | Iceberg v2 table: `bucket[16](key)`, 2 data files per bucket (date halves), each sorted (d, key), page index as `dk_pi`, Parquet field ids; position delete files remove 1 % of the rows of 4 data files | | |

The Iceberg metadata (metadata.json, Avro manifest list and manifests) is written by
`kore-coord/examples/pidx_iceberg.rs` around the pyarrow data files.

Queries (columns `key, d, v1, v2, tag`), per layout:
* **point**: `key = K` for 20 keys drawn with `random.Random(11)`;
* **range**: `key = K AND d BETWEEN A AND A + 29 days` for the same 20 keys, A drawn from the same generator;
* **in1k**: `key IN (<1,000 keys>)`, 3 lists drawn with `random.Random(12)`.

## Metrics

Per (layout, query shape), from the KORE scan report: **bytes fetched** and **range requests** (footer + page index
+ data; through the counting store wrapper, i.e. exactly the byte ranges an object store would be asked for), and
**wall time** (median of 5 timed runs after 1 warm-up, one process per build, 8 threads). Builds: BEFORE = `5e4915c1`,
AFTER = this branch, OFF = this branch with `KORE_NO_PAGE_INDEX=1 KORE_NO_BLOOM=1`. DuckDB 1.4.3 runs the same query
(`read_parquet(<dir>/*.parquet)`; Iceberg: the data files with the position deletes anti-joined on
`(filename, file_row_number)`), wall time as median of 5 after 1 warm-up. No real object store or cloud account is
used: S3-style range reads are measured through the store wrapper on local files.

Workload harness (docs/WORKLOAD_BENCH.md) Q1 / Q2: `scripts/workload/run.py --only Q1,Q2` with BEFORE and AFTER
builds, KORE vs DuckDB vs Spark (its data has no page index, so no change is expected there; reported as is).

## Correctness

* Every measured query: AFTER rows == BEFORE rows == KORE full read (`prune=False, probe=False`, page index off,
  then the same filter) == DuckDB rows (row multiset; floats to 1e-9 relative).
* Random sweep: 300 random filters over `kd_pi`, `dk_pi` and `ice_dk` (`=`, IN lists of 1..2,000 keys including
  misses, key ranges, date ranges, `v2 IS NULL`, OR of two shapes, `tag` equality), page index on vs off vs DuckDB.
* Unit tests: page selection vs full read on Rust-written files with tiny pages (dictionary and plain pages,
  NULLs, text, dates), position deletes with page selection, files without page index, IN with 5,000 values, bloom
  filters, cache fix.
* `scripts/scoreboard/guard.py` (BEFORE `5e4915c1` vs AFTER, both orders): must PASS.
* `cargo test --offline --release --no-fail-fast -p kore-sql -p kore-core -p kore-join -p kore-coord -p kore-ffi
  -p kore-io -p kore-parquet -p kore-store -p kore-object-store -p kore-iceberg`: base 761 passed, 0 failed,
  14 ignored; every existing test and golden unchanged.

## Win rule

The change is a **win** when all of the following hold:
1. all correctness checks above pass (any wrong row = fail, whatever the speed);
2. **point** and **range** on `dk_pi` and on `ice_dk`: AFTER bytes fetched <= 10 % of BEFORE, and AFTER median wall
   time <= BEFORE;
3. **point** and **range** on `kd_pi`: AFTER bytes fetched <= 25 % of BEFORE;
4. `kd_nopi` (no page index): AFTER bytes within 1 % of BEFORE and wall time not worse by more than 10 % (no regression
   without a page index);
5. **in1k**: AFTER bytes <= BEFORE on every layout;
6. guard PASS and the test totals above.

Anything else is reported as measured (including losses); nothing is re-run to change a number.

## Results

(filled in after measuring)
