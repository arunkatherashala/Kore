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

"Old" below means ece92def (this branch's base). Before any code change, every
test was run on the old code. Only the WHERE-correlated text MIN/MAX test failed.

| # | Result | Tests (`kore-sql/tests/sql_p0.rs`) | Old behaviour |
|---|--------|------------------------------------|---------------|
| 1 | already fixed | `p0_order_by_grouped_aliases_two_keys`, `p0_order_by_three_keys_mixed_directions`, `p0_order_by_nulls`, `p0_order_by_dictionary_text`, `p0_order_by_expression_keys`, `p0_order_by_large_top_n_and_full` | Correct. Plain-column keys without NULLs are sorted once with one multi-key comparator (`top_n_indices`). Other keys (NULLs, NULLS clause, expressions) use one stable sort per key, from the last key to the first, which also gives the right order. |
| 2 | already fixed | `p0_parser_rejects_trailing_tokens` | Error `invalid argument: unexpected Ident("garbage") after the end of the statement`. The message names the token but not its position. The position was not added, because the pre-registered test already passed. |
| 3a | already fixed | `p0_window_min_max_text` | Window MIN/MAX on text, date text and StrDict return the text. |
| 3b | **fixed** (2e445b56) | `p0_correlated_subquery_text_aggregates` | A correlated MIN/MAX of text in the SELECT list was correct. In WHERE it was wrong: `WHERE d = (SELECT MAX(d) FROM t t2 WHERE t2.code = t1.code)` returned 0 rows (expected 4, 6, 7). Both decorrelation paths (`correlated_scalar_values`, `decorrelate_expr`) keep one f64 per key, so the text became NULL or 0.0. Fix: a MIN/MAX whose argument is not numeric is left to the per-row evaluator. |
| 3c | already fixed | `p0_string_agg_dictionary` | STRING_AGG over StrDict (with and without NULL codes) returns the dictionary text. |
| 4 | already fixed | `p0_count_int64_group_global_having_order`, `p0_count_int64_window_and_subqueries` | Int64 with correct values in GROUP BY, global, HAVING, ORDER BY a count, window COUNT, scalar and correlated subqueries, derived tables and CTEs. The large-table group path (60k rows) is covered too. |
| 5 | already fixed | `p0_cast_text_to_number`, `p0_cast_number_to_number_and_text`, `p0_cast_text_dates` | Bad text gives NULL, never 0: 'abc', '12abc', '', '1.2.3', '--1', BIGINT overflow, 2021-02-30, 2021-13-01. Engine choices: `CAST('12.7' AS BIGINT)` = 12 (Spark truncates; DuckDB rounds to 13). `CAST('2021-3' AS DATE)` = 2021-03-01 (Spark accepts `yyyy-[m]m`; DuckDB gives NULL). `CAST(2.0 AS VARCHAR)` = '2.0'. A literal CAST that fails gives an all-NULL column typed Str, not Float64/Int64. |
| 6 | already fixed | `p0_group_by_expression_and_ordinal` | GROUP BY expression, ordinal, mixed, CASE, function of a StrDict column, and on 60k rows all work. Ordinals 0 and 3 (out of range) give an error such as `GROUP BY position 3 is not in the select list`. |
| review | already fixed | `p0_review_group_by_substr_code_27_groups`, `p0_review_min_max_date_text_and_count_distinct` | `GROUP BY SUBSTR(d,1,4), code` returns all 27 groups. `ORDER BY yr, code` sorts by both keys (also DESC and code-first). MIN/MAX of date text and COUNT(DISTINCT text) are right. |

### References

The expected constants are written by hand. They were then checked with DuckDB
1.4.3, which built the same synthetic tables (script kept outside the repo, in
the session scratchpad as `sqlp0/ref_duckdb.py`). Every DuckDB result matched
the constants. All test sort orders are fully determined: every ORDER BY ends
in a unique key, or the keys have no ties. The tests contain no sums of floats.
STRING_AGG without ORDER BY uses the engine's input order. The tests expect
table order, and DuckDB was given `ORDER BY id` to match.

### NULL ordering

The engine follows Spark: NULLS FIRST for ASC and NULLS LAST for DESC (checked
on Int64 and Str: `ORDER BY a` gives NULL, x). The SQL standard leaves the
default to the implementation. DuckDB and PostgreSQL default to NULLS LAST for
ASC, so the DuckDB cross-check states the NULL placement explicitly.

### Full suite

`cargo test --offline --release -p kore-sql -p kore-core -p kore-coord -p kore-io -p kore-parquet`
on 2e445b56: 43 test binaries (including doc-tests), 483 passed, 0 failed,
8 ignored. This includes every kore-sql test file (TPC-H/TPC-DS-shaped
`differential`, `ds_regress`, `p1_*`..`p5_*`), so no existing test depended on
trailing text.

### Latency check (extra, from review)

The engine library was called directly (`KqlContext`, no kore-self). One run
is: CSV load from bytes with `kore_io::CsvReader::from_bytes`, then 4 queries.
There were 30 runs. Input: the CSV agent's synthetic file `csvp0/synth.csv`
(550,000 rows, 25 columns, 138 MB). This machine was shared with other builds
during the run.

| phase | p50 ms | p95 ms | max ms |
|-------|-------:|-------:|-------:|
| load | 5161.6 | 8022.0 | 8367.2 |
| `COUNT(*)` | 6.4 | 61.5 | 63.7 |
| `WHERE code_x IN (10 values) GROUP BY category` with COUNT/MIN/MAX/COUNT DISTINCT/SUM | 1345.8 | 2219.0 | 2535.6 |
| `GROUP BY SUBSTR(ts_created,1,4), code_state` with SUM | 496.6 | 944.0 | 13979.6 |
| `WHERE name LIKE '%,%'` COUNT | 31.5 | 174.5 | 207.3 |
