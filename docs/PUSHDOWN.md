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
