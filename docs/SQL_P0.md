# SQL P0 correctness items (kore-sql, kore-core)

Branch `engine-sql-p0`, from `master-kore-engine` ece92def.

A list of SQL bugs was written against an old checkout. Each item below gets a
test on this branch first. If the test passes before any change, the item is
recorded as "already fixed" and no code changes for it. Otherwise it is fixed in
its own commit with its test.

Tests: `kore-sql/tests/sql_p0.rs`. Data is synthetic (built in the test);
expected values are written by hand in the test.

Pass criterion, every item: the item's tests pass on the new code, and the
behaviour of the old code (before this branch) is recorded here.

| # | Item | Pass criterion |
|---|------|----------------|
| 1 | Multi-column ORDER BY respects every key | Rows come back in the exact order given by all keys together: 2-3 keys, mixed ASC/DESC, NULLS FIRST/LAST and the default, plain text and dictionary (StrDict) text, ORDER BY aliases of grouped expressions, ORDER BY expressions, and the large-table top-N path. |
| 2 | Parser rejects leftover tokens | `SELECT a FROM t GROUP BY a garbage` (and the same after WHERE / ORDER BY / LIMIT, inside a CTE query and inside a subquery) returns an error that names the unexpected token. A trailing `;` stays accepted. The whole kore-sql test set still passes. |
| 3 | Other aggregate paths keep text as text | Window MIN/MAX over text and date-text columns, MIN/MAX inside correlated subqueries on text columns, and STRING_AGG over StrDict columns return the text values (not numbers, not NULL). |
| 4 | COUNT and COUNT(DISTINCT) are Int64 everywhere | GROUP BY, global, HAVING, ORDER BY on a count, window COUNT, scalar and correlated subqueries: the column type is Int64 and the value is right. |
| 5 | CAST never gives a silent wrong value | CAST to DOUBLE / BIGINT / VARCHAR / DATE either returns the right value or NULL / a clear error for bad input: text-to-number on bad input, number to text, text dates (valid, invalid, with a time part). |
| 6 | GROUP BY expression and GROUP BY ordinal | Both group correctly, alone and mixed, with the right values. |

## Results

(filled in as items are checked)
