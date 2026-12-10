# Key index: point lookups without scanning

Branch `engine-recon-use` (local only, not pushed).

## Why

Recon work asks for one account at a time: `WHERE AccountId = x` on a 1.86M-row table. Every such
query scanned the whole BIGINT column (2.6 ms), and a one-table `SELECT *` first copied the whole
table (341-384 ms, fixed in docs/PREFIX_SCAN.md).

## What changed

| File | Change |
|---|---|
| `kore-sql/src/keyindex.rs` (new) | Adaptive key index. For a registered table (>= 4,096 rows), the 2nd `col = int` / `col IN (ints)` lookup on the same BIGINT column builds, once, sorted keys + ascending row lists (parallel sort). Later lookups binary-search it. Other WHERE conjuncts run on the candidate rows with the normal evaluator. Not used (scan runs) for: another literal type, NOT IN, NULL in the list, OR, unregistered/derived blocks, more than 1/16 of the table as candidates. Cache keyed by the `Arc<DataBlock>` address with a `Weak`, like `dateaccel.rs`: DML / re-registration build a new `Arc`, so an index never describes stale data. |
| `kore-sql/src/keyindex.rs` | `KqlContext::lookup(table, key_col, keys, columns)`: the same rows and order as `SELECT cols FROM t WHERE key_col IN (keys)`, without SQL (index built on the first call). |
| `kore-sql/src/executor.rs` | `load_table_sets` asks the key index before the vectorised scan. |
| `kore-sql/src/dateaccel.rs` | `arc()` also registers the block with the key index. |
| `kore-sql/src/testing.rs` | `set_no_key_index` / `KORE_NO_KEY_INDEX` switches it off (A/B tests). |
| `kore-ffi/src/lib.rs`, `bindings/python/kore.py` | `kore_session_lookup` / `KoreSession.lookup(table, key_col, keys, columns=None)` returning a `KoreResult`. |

## Tests

- `kore-sql` `keyindex::tests::index_rows_are_ascending_and_skip_nulls`.
- `query_speed::test_key_index_equals_scan`: 15 shapes (`=` both sides, IN with duplicates and
  misses, IN + other conjuncts, OR, IN with NULL, NOT IN, other case, alias + conjunct, COUNT/SUM,
  GROUP BY, JOIN, IS NULL, a non-key filter, no match), each run 3 times so the index is built and
  used, compared with the scan (names, order, values). Repeated after re-registering new data and
  after an INSERT. Checks that the index was built and used.
- `query_speed::test_direct_lookup_equals_sql`: `lookup` equals the SQL IN query for an indexed and a
  small (scanned) table, several key lists (duplicates, none, missing) and column lists; errors for an
  unknown table / column and a non-BIGINT key.
- `key_index_bench.rs` (opt-in, `#[ignore]`, `KORE_AV_PARQUET=<file>`): timings below.

## Numbers (1,860,933 rows, `AccountValuesVAParquet/AsOfDate=2025-12-31`, Windows laptop)

In the engine (Rust, p50):

| Lookup | ns |
|---|---|
| scan, `SELECT EndingMarketValue ... WHERE AccountId = x` | 2,587,800 |
| key index, same SQL | 7,400 - 7,800 |
| SQL parse alone | 2,200 |
| `lookup()` index probe, key absent | 300 |
| `lookup()` index probe, key with 2,349 rows (no columns) | 1,300 |
| `lookup()` 1 column, 2,349 rows | 3,100 |

Through Python (`KoreSession`, JSON result, p50, 300 different accounts):

| Lookup | us |
|---|---|
| `lookup()` 1 column | 9.2 |
| `lookup()` 6 columns | 23.2 |
| SQL `WHERE AccountId = x`, 6 columns | 58.2 |
| DuckDB 1.4.3 same query on a table in memory | 1,051 |

All results equal the scan's (tests above). Text columns (`ActivityDate` is plain text here) cost one
string copy per returned row; that is the largest part of a many-row answer.
