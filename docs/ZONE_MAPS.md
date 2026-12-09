# Wider row-group pruning (zone maps) for SQL over object-store Parquet

Status: pre-registered (criteria written before any code change).
Branch `engine-zone-maps`, from master-kore-engine 082153b3.

## The gap

`docs/PUSHDOWN.md` added `PushdownContext` (kore-coord/src/pushdown.rs). It
fetches only the referenced Parquet columns, and skips row groups only for
single-table WHERE conjuncts `col op int-literal` on INT32/INT64 when the
min/max statistics prove that no row matches. Filters like
`WHERE CONTRACTNO IN ('C1', 'C2')` or a date range read every row group.

## The change (additive)

Widen the statistics test in `kore-coord`, same query shapes as before (a
single-table SELECT with no CTE, join, set op, FROM subquery or subquery
expression):

- Types: text (byte-wise min/max), FLOAT/DOUBLE, DATE and TIMESTAMP (the
  engine decodes these to ISO text, docs/TYPES_FIX.md, so literals are
  compared in the domain the SQL compares in: byte order, plus the
  date/timestamp instant order that `kore_sql::scalar::cmp_str` uses for
  date-like strings of different lengths), BOOLEAN, and the integers as before.
- Predicates: `= < <= > >=` (either side), `BETWEEN`, `IN (literal list)`,
  `IS NULL` / `IS NOT NULL` (null counts), AND of these, and OR when every
  branch can be pruned.
- Conservative: a row group is skipped only when its statistics prove that no
  row can make the WHERE clause TRUE. Missing statistics, inexact (truncated)
  or deprecated byte-array min/max, an undefined column order, NaN min/max, a
  column type the engine does not decode faithfully, a literal of another
  type, or any expression shape not listed above all mean "keep the group".
  Float `>`/`>=` keep the group (NaN is not visible in the statistics and one
  engine path sorts NaN above every number).
- A switch to turn row-group pruning off, so results can be compared with
  pruning on and off.
- Optional, only if small and kept in a new module: zone maps (min/max per
  64K-row chunk) for in-memory KORE blocks for the same filter shapes; skipped
  if it needs changes to `kore-sql/src/executor.rs`.

No change to `kore-sql`, `kore-parquet`, `kore-io` or `kore-object-store`
code, and no change to the KORE format.

## Pass criteria

- **Z1**: for every test query, the result with pruning equals the result with
  pruning off (same column names and rows; same order where ORDER BY is
  given), and both equal a full load. DuckDB is a second reference for the
  test files.
- **Z2**: a counting object store shows that the skipped row groups' column
  chunks are not fetched: the bytes fetched equal exactly the referenced
  columns' chunks of the kept row groups, with the kept groups written by
  hand in the test from the known data layout.
- **Z3**: the existing kore-coord, kore-parquet, kore-object-store and
  kore-sql tests pass with 0 failed.

## Numbers to record

Numbers only: bytes fetched, requests and ms with pruning on and off, on
synthetic sorted/clustered Parquet files (a text id, a date) and on the public
NYC TLC yellow taxi 2024-01 file (its row groups overlap, so little pruning is
expected). `LocalStore` behind a counting wrapper stands in for S3. No
network.
