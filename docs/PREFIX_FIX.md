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

## Root cause

`prefix_columns` (the scan of a table under its alias) qualifies only names without a dot, so a stored
`d.region` stays `d.region` under alias `c`, and the resolvers (`find_col`, `find_col_in_block`, the
column-at-a-time evaluator, pruning) match a reference `c.region` against the exact name or a
`.c.region` suffix: neither matches. On the paths tested here that is `column not found`;
docs/QUERY_SPEED.md recorded a shape where it was 0 rows with no error.

## The fix

Options considered:

1. Resolution side: teach every resolver that `alias.col` may match `<other>.col` for the table bound
   to `alias`. The resolvers work on combined blocks by name only and do not know which alias a column
   came from; there are at least six of them (plus pruning and the lazy loader), so the change would be
   wide and easy to get partly wrong.
2. Strip the prefix from every final result. That changes the column names of every query result
   (`d.region` -> `region`) for every caller, and the engine itself re-reads some results by their
   qualified names (grouping sets, LATERAL VIEW, the outer row of a correlated subquery).
3. (chosen) Normalise at the point where a result becomes a table: `KqlContext::register` /
   `register_mut` (used by FFI `kore_session_register_block`, CREATE TABLE AS, CREATE TEMP TABLE AS, the
   DML rewrites) and a view's result. A qualified name whose bare part is unique in the block is stored
   bare (`general::unqualify_registered`), the rule CTEs and derived tables already follow
   (`strip_qualifiers`). The new alias then qualifies it like a base-table column, so every existing
   path works unchanged. A block without dotted names (every base table) is returned as is. The
   engine's own intermediate tables use the new `register_raw` and keep their names.

   Least likely to change existing answers: base tables, CTEs and derived tables do not change at all;
   only tables registered from a result with qualified names change, and for those alias-qualified
   references were an error or a wrong empty result before.

PF3: a bare name shared by two qualified columns (`a.region`, `b.region` of a stored join) keeps both
stored names. `check_ambiguous_refs` (start of `execute_select`) reports
`ambiguous column reference: region (table j has a.region, b.region; name one of them)` for `region`
or `q.region`; `a.region` / `b.region` still resolve. It only inspects registered tables that have such
a shared name; for other queries it is one pass over the FROM list.

## Results (after the fix)

- **PF1 pass.** `prefix_fix.rs`: 10 passed, 0 failed. Every expected row list is DuckDB 1.4.3's answer
  on the same tables (`CREATE TABLE d2 AS SELECT region, m FROM d GROUP BY region, m` etc.):
  `pf1_group_by_result_joined` (INNER, LEFT, implicit join, LEFT + `IS NULL`),
  `pf1_count_of_qualified_column`, `pf1_select_where_order_by_alias`,
  `pf1_explicit_alias_already_worked`, `pf1_star_and_self_join` (`c.*`, two self-joins),
  `pf1_cte_and_derived_table`, `pf1_join_result_registered`, `pf1_ctas_and_view` (CREATE TABLE AS,
  CREATE VIEW). One query orders a NULL group and states `NULLS LAST`: KORE sorts NULL first ascending,
  DuckDB last (an existing, separate difference, not part of this fix).
- **PF2 pass.** `cargo test -p kore-sql -p kore-coord -p kore-io -p kore-core -p kore-parquet -p kore-ffi
  --release --no-fail-fast`: 48 test binaries, 518 passed, 0 failed, 11 ignored (tests marked ignore,
  e.g. pushdown tests that need external zone/taxi files). Includes sql_correctness 26, sql_p0 18,
  csv_p0 4, csv_p0_identity 3, query_speed 5, the TPC-shaped tests (`tpch_shaped_chains`,
  `tpch_corpus_binds`, `tpcds_corpus_binds`, `q95_shape_both_in_contexts`, ds_regress 7) and the
  kore-parquet pushdown tests (6 run).
- **PF3 pass.** `pf3_ambiguous_name_is_an_error`: `SELECT region FROM j`, `SELECT q.region FROM j q`,
  `WHERE q.region = ...` and `ON a.region = q.region` return the ambiguity error (before: the first
  query silently returned the `a.region` column). DuckDB has no case to compare: its CREATE TABLE AS
  renames the second column to `region_1`.

## Changed output names

- A query over a registered result now names its columns with the alias it reads them under:
  `SELECT * FROM d2` gives `d2.region`, `d2.m` (before: `d.region`, `d.m`); `SELECT c.region FROM d2 c`
  gives `c.region` (before: error). Recorded in `pf_result_names`.
- `ctx.get("d2")` returns the stored block with bare names (`region`, `m`).
- Unchanged: names of queries over base tables, CTEs, derived tables; FFI `kore_session_query` JSON
  (it already keys rows by the bare name, so `region` before and after).
- kore-self is not in this workspace. If it shows `DataBlock` column names of queries over tables it
  registered from earlier results, those now show the alias-qualified names above.

## Limits

- A reference through the producing query's qualifier (`SELECT d.region FROM d2`), which only worked by
  accident before, is now `column not found` (an error, not a wrong answer).
- A user column whose own name contains a dot (`price.usd`), registered directly, is stored as `usd`
  when that is unique. It was already reachable as `usd` (suffix rule); `SELECT *` now shows it as
  `t.usd` instead of `price.usd`.
- PF3 covers registered tables only. A view over a join with `a.x` and `b.x` keeps both names and is
  not checked; a direct join (`SELECT x FROM a JOIN b`) keeps the existing first-match rule.
