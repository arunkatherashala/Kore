# Projection pushdown for SQL over object-store Parquet

Status: pre-registered (criteria written before any code change).

## The gap

`docs/S3_READ.md` added `kore_parquet::read_ranged` and
`kore_coord::cloud::load_parquet_ranged`, which fetch the Parquet footer and
then only the chosen column chunks. But a SQL query over a table registered
from `s3://...` still loads the whole object first (`load_from_url_with_store`
+ `KqlContext::register`), because SQL never tells the range reader which
columns it needs.

## The change (additive)

A lazy registration for object-store Parquet tables in `kore-coord`. At
register time only the footer is fetched (schema + row-group metadata). At
query time the columns the query references (SELECT, WHERE, GROUP BY,
ORDER BY, HAVING, JOIN keys, function arguments, subqueries; `SELECT *` means
all) are worked out from the statement, and only those column chunks are
fetched through `read_ranged`. The engine then runs the unchanged SQL over the
narrower table.

Conservative by design: when the column set is not certain (statement kind
other than SELECT/WITH, parse failure, `*` / `t.*` outside `COUNT(*)`,
NATURAL JOIN, PIVOT/UNPIVOT, positional column aliases on a table, a view
name in the query), the table is loaded in full. If the pushed-down run
returns an error, the query is re-run over full loads and that result (or
error) is returned, so errors never change.

Optional, only if it stays simple: row-group skipping with min/max statistics
for `col op integer-literal` conjuncts of the WHERE clause of a single-table
query without subqueries. A row group is skipped only when its statistics
prove no row can match.

Nothing in `kore-parquet` or `kore-io` value decoding changes.

## Pass criteria

- **P1**: for every test query, the result with pushdown equals the result
  with a full load (same rows; same order where ORDER BY is given).
- **P2**: the bytes fetched equal only the referenced columns' chunks (plus
  the footer), checked by a counting object store.
- **P3**: queries referencing an unknown column still give the same error as
  before.
- **P4**: all existing kore-sql, kore-coord, kore-parquet and
  kore-object-store tests pass.

## Numbers to record

Numbers only: bytes fetched and ms, full load vs pushdown, on the public NYC
TLC yellow taxi 2024-01 Parquet file (a copy in a scratch dir, served through
`LocalStore` as the S3 stand-in). No network.

## Results (2026-12-09, `--release`, Windows, `LocalStore` as the S3 stand-in)

### What was added

- `kore-coord/src/pushdown.rs` (new): `PushdownContext` (a `KqlContext` named
  `base` for eager tables, plus lazy tables), `register_parquet(name, store, key)`,
  `register_url(name, "s3://bkt/key.parquet", store)`, `query`,
  `query_with_report`, `query_full`, `plan_columns`, `last_report`, and
  `LazyParquetTable`. Register fetches only the footer (2 requests) and keeps
  it. Every later range read gets its footer from that copy, so a query asks
  the store only for column chunks.
- Column set: every top-level column whose name appears in the SQL text as a
  word or quoted name (case-insensitive). This is a superset of the columns
  the query uses. A query that names no column (`SELECT COUNT(*) FROM t`)
  reads the column with the smallest chunks. Lazy tables the SQL does not name
  are not read.
- Full load when the column set is not certain: statement is not SELECT/WITH,
  parse error, or a view named in the query, then every lazy table is loaded.
  For `*` / `t.*` outside `COUNT(*)`, NATURAL JOIN, PIVOT/UNPIVOT, or
  positional table column aliases, only the lazy tables the query names are
  loaded. Any error in the pushed-down run means the query runs again over full
  loads of every lazy table, and that result or error is returned.
- Row-group skipping: only for a single-table SELECT with no CTE, join, set op,
  FROM subquery or subquery expression; only for WHERE conjuncts
  `col op int-literal` (`= < <= > >=`, either side) on plain signed INT32/INT64
  columns; a group is skipped only when its min/max statistics prove no row
  can match. If every group would be skipped, the smallest group is still read.
- `kore-coord/Cargo.toml`: `parquet` (workspace) as a dependency for footer
  metadata; `arrow-array`/`arrow-schema` as dev-dependencies (tests write
  multi-row-group files). No change to `kore-parquet`, `kore-io`, `kore-sql`
  or `kore-object-store`.

### P1-P4

| Criterion | Result | Tests |
|---|---|---|
| P1 pushdown == full load | PASS | `kore-coord pushdown::tests::test_p1_pushdown_equals_full_load`: 41 queries (projections, WHERE, GROUP BY, HAVING, ORDER BY, LIMIT, functions, CASE, quoted and case-folded names, `*`/`t.*`, inner/left joins of two lazy tables and of lazy + eager, IN/EXISTS/scalar subqueries, CTE, UNION ALL, FROM subquery, window functions, DISTINCT, LIKE, nulls, 11 row-group-skip candidates). Baseline is a plain `KqlContext` holding whole objects loaded through the store. Each query returns the same column names and rows, in the same order (one query without ORDER BY is compared as a multiset). 38 of 41 used pushdown and 12 skipped row groups. None needed the retry. Taxi: `pushdown::tests::test_taxi_pushdown_numbers` (6 queries x 2 runs, all equal) |
| P2 bytes = referenced chunks + footer | PASS | `pushdown::tests::test_p2_bytes_fetched_are_referenced_chunks_only`: a counting `ObjectStore` shows register = exactly the footer (8 + metadata bytes, 2 requests). Each of 8 queries then fetches exactly the byte ranges of the expected columns' chunks. The expected columns are written by hand in the test and the ranges come from the footer, not from the planner. Two of the queries also show row groups being skipped |
| P3 unknown column -> same error | PASS | `pushdown::tests::test_p3_unknown_column_same_error`: 9 bad queries (unknown column in SELECT / WHERE / qualified / aggregate / ORDER BY / JOIN ON / after a prunable conjunct, unknown table, syntax error) give the same error string as the baseline |
| P4 existing tests pass | PASS | kore-coord lib 40 passed, 2 ignored (36 + 1 ignored before; +4 new, +1 new ignored taxi test), kore-parquet 17/17, kore-object-store 11/11, kore-sql lib 141 passed / 2 ignored plus all its integration suites. The whole `cargo test -p kore-coord -p kore-parquet -p kore-object-store -p kore-sql` run: 413 passed, 0 failed, 8 ignored |

Also: `pushdown::tests::test_full_load_fallbacks_and_words` (fallback cases,
`SHOW TABLES` unchanged, quoted-name word extraction).

To run the taxi test:
`KORE_TAXI_PARQUET=<local copy> cargo test --release -p kore-coord --lib test_taxi_pushdown -- --ignored --nocapture`.

### Numbers (NYC yellow taxi 2024-01, 49,961,641 bytes, 2,964,624 rows, 19 columns, 3 row groups)

"full" is the old path: one whole-object GET, then decode, register and run the
query. "pushdown" is `PushdownContext::query`: column-chunk range reads, then
decode, register and run. Register (footer only) took 6,365 bytes, 2 requests
and 1.5 ms. That cost is paid once and is not in the pushdown columns below.
The ms include decoding and the query.

| Query | cols read | full bytes | pushdown bytes (requests) | full ms run 1 / 2 | pushdown ms run 1 / 2 |
|---|---|---|---|---|---|
| `payment_type, COUNT, SUM(fare_amount) GROUP BY ORDER BY` | 2 | 49,961,641 | 3,671,872 (6) | 1457.6 / 1853.5 | 138.2 / 152.9 |
| `COUNT, AVG(trip_distance) WHERE passenger_count > 2` | 2 | 49,961,641 | 4,602,838 (6) | 32733.7* / 1426.0 | 12183.5* / 137.2 |
| `PULocationID, SUM(total_amount) GROUP BY ORDER BY t DESC LIMIT 10` | 2 | 49,961,641 | 7,014,337 (6) | 125317.1* / 1175.0 | 4575.1* / 131.9 |
| `COUNT(*)` | 1 | 49,961,641 | 19,571 (3) | 30161.8* / 1167.7 | 570.3 / 220.0 |
| `VendorID, COUNT, SUM(tip_amount) WHERE VendorID >= 2 GROUP BY` | 2 | 49,961,641 | 3,752,744 (6) | 2744.7 / 1162.1 | 280.9 / 135.7 |
| `SELECT * ... WHERE fare_amount > 500 ORDER BY .. LIMIT 5` | 19 (fallback) | 49,961,641 | 49,951,108 (57) | 2633.4 / 1982.2 | 2929.5 / 2173.2 |

\* During run 1 the machine was loaded by other builds, so those ms are noise.
Run 2 is the cleaner run. The bytes match across the runs.

No row group was skipped on the taxi file. Its 3 row groups all span the same
integer value ranges (for example, VendorID 1..6 in each group). Skipping shows
up only in the synthetic tests, where row groups have disjoint `qty` ranges.

### Limits

- The column set is word-based, so it is a superset. A column whose name
  matches any word in the SQL is fetched, even when that word is an alias, a
  string literal or a comment.
- No caching between queries. Each query fetches its columns again. A
  fallback loads whole tables for each query, just as a fresh full load would.
- Row-group skipping covers only integer `col op int-literal` conjuncts of a
  single-table query. It does not cover floats, strings, dates, timestamps,
  BETWEEN, IN, OR, or joins and subqueries. Page indexes and bloom filters are
  not used.
- A failing query costs a pushed-down attempt plus a full-load re-run, because
  of the retry that keeps errors unchanged.
- Only `.parquet` keys can be registered lazily. CSV and `.kore` objects still
  go through `load_from_url_with_store`.
- `CloudTableRegistry` and `load_from_path` are unchanged and still do full
  loads. To get pushdown, callers have to use `PushdownContext`.
- Only `LocalStore`, through a counting wrapper, has been exercised; no real
  S3 and no network. As in S3_READ.md, the `s3` feature does not compile
  offline here. The byte and request counts carry over to S3. The ms do not.
