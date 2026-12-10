# PREFIX_FIX: qualified names of a registered query result

Branch `engine-prefix-fix`, from master-kore-engine 54cfda5d.

## The problem (docs/QUERY_SPEED.md, "Problems and limits")

Every query result names its columns with the table qualifier: `SELECT region, m FROM d GROUP BY
region, m` returns `d.region`, `d.m` (so does a plain `SELECT region FROM d`, `SELECT *`, DISTINCT; a
join returns `a.id`, `a.region`, `b.region`). When such a block is registered as a table
(`KqlContext::register`, FFI `kore_session_register_block`, CREATE TABLE AS) and read under an alias,
`c.region` does not match the stored `d.region`:

- `SELECT a.id FROM t a JOIN d2 c ON a.region = c.region` can return 0 rows with no error;
- `COUNT(c.region)` in a LEFT JOIN fails with `column not found`;
- `SELECT c.region FROM d2 c`, `WHERE c.region = ...`, `c.*` fail.

Names given an explicit alias in the producing query (`SELECT region AS region ...`) are bare and
already work; derived tables and CTEs already drop qualifiers (`general::strip_qualifiers`).

Test file: `kore-sql/tests/prefix_fix.rs` (small synthetic tables t, d; d2/d3/d4 = GROUP BY results
of d, j = a join result, all registered from `query` results).

## Pre-registered criteria

- **PF1** each case in `prefix_fix.rs` gives the same rows as DuckDB 1.4.3 on the same tables
  (built there with CREATE TABLE AS): GROUP BY result registered and joined (INNER, LEFT, implicit),
  `COUNT(c.col)`, `SELECT c.region`, `WHERE c.region = ...`, `ORDER BY c.region`, explicit alias in the
  GROUP BY (already worked: recorded), `c.*`, self-join, CTE, derived table, a JOIN result registered.
- **PF2** no query that used to return rows changes its answer: the full kore-sql, kore-coord,
  kore-io, kore-core, kore-parquet and kore-ffi suites pass with 0 failed (including sql_correctness,
  sql_p0, csv_p0, query_speed, the TPC-shaped tests and pushdown).
- **PF3** an ambiguous unqualified name (a registered table holding `a.x` and `b.x`, queried as `x`
  or `q.x`) gives a clear error, not a silent pick, unless the engine already has a documented rule.
  Record what it does.

## Before the fix (54cfda5d)

`cargo test -p kore-sql --release --test prefix_fix`: 2 passed, 7 failed.

- passed: `pf1_explicit_alias_already_worked`, `pf1_cte_and_derived_table`;
- failed: `pf1_group_by_result_joined` (`column not found: c.m`), `pf1_count_of_qualified_column`
  (`column not found: c.region`), `pf1_select_where_order_by_alias` (`column not found: c.region`),
  `pf1_star_and_self_join` (`cannot expand 'c.*'`), `pf1_join_result_registered`
  (`column not found: q.id`), `pf3_ambiguous_name_is_an_error` (`SELECT region FROM j` silently
  returned the `a.region` column), `pf_result_names_unchanged`.

Engine rule found for comparison: in a direct join (`SELECT x FROM a JOIN b ON ...`, both tables have
`x`) KORE silently takes the first match (`a.x`). That rule is not documented and is not changed here
(changing it could change answers of existing queries); PF3 covers registered tables.

## Results

(filled in after the fix)
