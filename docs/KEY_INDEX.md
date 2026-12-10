# Key index: point lookups without scanning

Branch `engine-key-index` (from `master-kore-engine` b598fa27). Brought in from a local work
branch and adapted to master's prefix-scan code; nothing in the `.kore` on-disk format changes.

## What it does

A query like `SELECT ... FROM t WHERE id = 42` normally scans the whole `id` column (about
1-2 ms on 2M rows). The key index keeps, per column of a registered table, the sorted distinct
non-NULL values with the ascending list of rows holding each. A lookup binary-searches it and
touches only the matching rows.

Two ways in:

1. **SQL (automatic, BIGINT only).** For a registered table of at least 4,096 rows, the second
   `col = <int>` / `<int> = col` / `col IN (<ints>)` filter on the same BIGINT column builds the
   index once (parallel sort); later such filters use it. The first one still scans, so a one-off
   query never pays for the build. Any other conjunct of the WHERE clause runs on the candidate
   rows with the normal vectorised evaluator. The scan runs instead for: other literal types
   (`= 17.0`, `= '17'`), `NOT IN`, a NULL in the list, `OR`, derived/unregistered blocks, lists
   of more than 4,096 literals, and when the candidates exceed 1/16 of the table.
2. **Direct calls (no SQL).**
   - `KqlContext::lookup(table, key_col, keys: &[i64], columns: Option<&[&str]>)` (BIGINT key)
   - `KqlContext::lookup_text(table, key_col, keys: &[&str], columns)` (text key, plain `Str` or
     dictionary `StrDict` column; exact, case-sensitive match)

   Both return the same rows, in the same (ascending table) order, with the same bare column names
   as `SELECT <columns> FROM table WHERE key_col IN (keys)`; `columns = None` means all. They build
   the column's index on the first call (tables under 4,096 rows are scanned). Duplicate keys
   give each row once; missing keys give nothing; NULL never matches. Errors: unknown table,
   unknown key or output column, key column of the wrong type (`not BIGINT` / `not text`).
   Text keys are indexed only for these calls, not in the SQL path.

FFI / Python:

| C | Python |
|---|---|
| `kore_session_lookup(sess, table, key_col, const int64_t* keys, size_t n, columns)` | `KoreSession.lookup(table, key_col, [ints], columns=None)` |
| `kore_session_lookup_text(sess, table, key_col, const char* const* keys, size_t n, columns)` (a NULL entry matches nothing) | `KoreSession.lookup(table, key_col, [str or None], columns=None)` |

Both return the column-major result of `kore_session_query_columns` (`KoreResult` in Python).
`KORE_NO_KEY_INDEX=1` or `kore_sql::testing::set_no_key_index(true)` switches the index off (the
scan answers everything; used for A/B tests).

## When the index is built and invalidated

- Eligible blocks are registered when a table is registered or rebuilt (`register`, `register_mut`,
  `load_from_kore`, Delta tables, INSERT/UPDATE/DELETE/MERGE results), through the same hook as
  `dateaccel.rs`.
- The registry is keyed by the address of the registered `Arc<DataBlock>` and holds only a `Weak`.
  Tables are never changed in place: DML and re-registration create a new `Arc`, which starts
  with an empty (unbuilt) index, so an index never describes stale data. Dead entries are swept
  when the registry grows; an index is freed with its table.
- Memory: 4 bytes per non-NULL row plus 12 bytes per distinct key for a BIGINT index (16 bytes per
  row while building); a text index also keeps one copy of each distinct string.

## S3 prefix cache (optional, off by default)

`kore_coord::scan::PrefixScan::cache_dir` (FFI `kore_session_load_parquet_prefix_cached`, Python
`load_parquet_prefix(..., cache_dir=...)`). Default `None`: no file is written. The existing
`kore_session_load_parquet_prefix` keeps its signature and never caches.

- With a directory set, every object of at most 64 MiB (`cache_max_object`) whose listing has a
  modified time is fetched whole once and written to
  `<cache_dir>/<bucket>/<fnv64(key)>-<size>-<modified>.parquet` (temp file + rename). These are
  byte copies of the source Parquet objects; no JSON/JSONL is written. The bucket sub-directory
  keeps only `[A-Za-z0-9._-]` (`local` for non-S3 URLs).
- A later scan reads an object from the copy only if the listing shows the same size and modified
  time, so a rewritten object is fetched again. Objects without a listed modified time (for
  example the local store) are never cached.
- The scan report adds `cache_hits` and `cache_writes`; `requests` / `bytes_fetched` count only
  the real store.
- Choose a temp or cache directory (for example under the OS temp dir); never a repository.
  Nothing removes old copies; delete the directory to clear it.

## Tests

- `kore-sql` unit: `keyindex::tests::index_rows_are_ascending_and_skip_nulls`,
  `keyindex::tests::text_index_rows_are_ascending_and_skip_nulls_plain_and_dict`.
- `query_speed::test_key_index_equals_scan`: 21 SQL shapes (`=` both sides, IN with duplicates and
  misses, IN + other conjuncts, OR, IN with NULL, `= NULL`, `IS NULL`, NOT IN, other case, alias +
  conjunct, COUNT/SUM, GROUP BY, JOIN, a non-key filter, no match, float and text literals,
  ORDER BY + LIMIT), each run 3 times so the index is built and used, compared with the scan
  (names, order, values, or the same error). Repeated after re-registering new data and after an
  INSERT; checks that the index was built and used.
- `query_speed::test_direct_lookup_equals_sql`: `lookup` and `lookup_text` equal the SQL IN query
  (index off) for an indexed (30,000 rows) and a small (scanned) table: hit, miss, duplicates,
  empty list, NULL key rows, integer, plain text and dictionary text keys, case sensitivity,
  several column lists; again after re-registering both tables with other data and after an
  INSERT (the old index does not answer); the errors above.
- `kore-coord` `scan::tests::test_s6_cache_serves_unchanged_objects_and_refetches_changed_ones`:
  first scan 5 writes / 5 requests; second 5 hits, 0 requests, 0 bytes, same rows; after one
  object is rewritten with a newer modified time, 4 hits + 1 write + 1 request and the new values.
- Python (generated 2M-row Parquet, not in the repo): `KoreSession.lookup` vs KORE SQL vs DuckDB
  1.4.3 (`ORDER BY rowid`) on 30 cases (int/text, hit, miss, duplicates, NULL in the list, empty
  list, wrong case, 3 column lists), before and after reloading the table with other data: 0
  mismatches.

## Numbers

Generated table, 2,000,000 rows: `id` BIGINT (2,000 distinct, about 1,000 rows each, some NULL),
`code` text key (same shape), `amt` DOUBLE, `day` text. Release build, Windows; **the machine was
shared with another build running in parallel**, so treat these as rough. Rust:
`cargo test --release -p kore-sql --test key_index_bench -- --ignored --nocapture`.

| Rust, in process | min | median |
|---|---|---|
| scan, `SELECT amt FROM t WHERE id = x` | 982 us | 1,757 us |
| key index, same SQL | 21.6 us | 24.9 us |
| scan, `SELECT * FROM t WHERE id = x` | 1,128 us | 1,612 us |
| key index, same SQL | 190 us | 265 us |
| scan, `SELECT amt FROM t WHERE code = 'x'` | 2,296 us | 3,986 us |
| `lookup()` id, no columns (index probe) | 2.6 us | 2.9 us |
| `lookup()` id, key absent | 2.3 us | 2.8 us |
| `lookup()` id, 1 column (~1,000 rows) | 9.5 us | 11.5 us |
| `lookup_text()` code, 1 column (~1,000 rows) | 9.7 us | 12.2 us |
| `lookup()` id, all 4 columns | 289 us | 361 us |
| first `lookup()` on a new table (builds the id index) | 394 ms | |
| first `lookup_text()` on a new table (builds the code index) | 530 ms | |

Through Python (`KoreSession`, JSON result of ~1,000 rows, same data):

| Python | min | median |
|---|---|---|
| `lookup()` id, 1 column | 131 us | 141 us |
| `lookup()` code, 1 column | 133 us | 154 us |
| KORE SQL `WHERE id = x` (index) | 139 us | 187 us |
| KORE SQL `WHERE code = 'x'` (scan) | 1,099 us | 1,539 us |
| DuckDB `WHERE id = x` (table in memory) | 3,455 us | 5,014 us |
| DuckDB `WHERE code = 'x'` | 5,718 us | 7,415 us |

Most of a many-row Python answer is JSON marshalling; the text columns of `SELECT *` cost one
string copy per returned row.

## Limits

- SQL path: BIGINT equality / IN only; no ranges, no text, no OR, no index for joins.
- The index is built in memory per process and per registered table; it is not persisted
  (nothing is written to `.kore` files). Building costs a parallel sort of the column
  (~0.4-0.5 s for 2M rows here).
- The adaptive build waits for the second lookup on a column; a workload of only one lookup per
  table stays on the scan.
- Row numbers are `u32`: blocks above 4 G rows are never indexed (they scan).
- Cache: whole objects only (a cold cached scan fetches each object whole, no column ranges);
  file names use a 64-bit FNV hash of the key plus size and modified time, so a hash collision
  between two keys of identical size and time would serve the wrong copy (not handled); no size
  limit or eviction for the directory.
