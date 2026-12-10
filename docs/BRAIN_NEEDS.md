# Brain needs: two engine changes brought home

The brain (kore-self, on the Digital Life line) runs an older copy of the engine. Two things it needs were never in
this branch (master-kore-engine, f1e3347f), so a later engine sync into the brain would have to fork the engine. They
are brought here so the brain can copy the engine crates unchanged.

## 1. `kore_parquet::meta` and `kore_parquet::read_batches`

**What.** A footer-only metadata call and a capped, batch-wise reader that keeps timestamps as integers:

```rust
pub fn meta(path: impl AsRef<Path>) -> Result<(i64, Vec<(String, String)>), ParquetError>;
pub fn read_batches(path: impl AsRef<Path>, max_rows: usize, batch: usize,
                    f: impl FnMut(DataBlock) -> Result<(), String>) -> Result<usize, String>;
```

* `meta`: the footer's row count and (column name, `format!("{:?}", arrow DataType)`) per column; no data read.
* `read_batches`: refuses a file whose footer says more than `max_rows` rows (before decoding), decodes at most
  `batch` rows at a time, hands each batch to `f` as a DataBlock, refuses if more than `max_rows` rows are decoded,
  returns the number of rows read. Timestamp columns (any unit, with or without a time zone) become Int64 in the
  column's own unit (`read` turns them into ISO text). Int64 / Int32 become Int64, Float64 / Float32 Float64, Utf8 /
  LargeUtf8 plain text (`ColumnData::Str`); any other type is refused with an error naming the column.

**Where from.** Added by the brain in a8774cdc ("M3 (work in progress): World M3 from the NYC taxi file", +60 lines
in kore-parquet/src/lib.rs, nothing else of the crate changed); the November engine sync (main-Digital-Life-AI,
docs/engine_sync.md, deviation 2, sync commits cf0795d5 / facf3c4b, merged as 53ae6c7e) kept it on top of master
236ae86c's file by a clean 3-way merge. The same code is on origin/day6-w3 and origin/brain-query-fix.

**Callers in the brain** (signatures must stay as they are): kore-self/src/live/table.rs (`meta`, `read_batches(path,
max_rows, 65_536, ..)`), kore-self/src/being/world_m3/source.rs (`read_batches(path, MAX_ROWS_READ, 131_072, ..)`),
kore-self/src/live/demo.rs. They match on `ColumnData::Int64 | Float64 | Str` only and refuse anything else.

**One adaptation.** The brain's version decoded text with the brain's own `build_kore_column`, which always gives
plain `Str`. Master's `build_kore_column` turns a text column of at least 65,536 rows with few distinct values into a
dictionary column (`StrDict`, docs/TEXT_STORAGE.md); with the brain's batch sizes (65,536 / 131,072) a flag column
such as `store_and_fwd_flag` would arrive as `StrDict`, which every brain caller refuses ("an unsupported type"). So
`read_batches` decodes text itself, as plain `Str`, exactly as the brain's version did. Numbers go through master's
`build_kore_column` (the same code as the brain's for these four types). `read` and every existing caller are
untouched.

## 2. ORDER BY of -0.0 and 0.0

**What.** Master sorts doubles in several ORDER BY paths with `f64::total_cmp`, which puts -0.0 before 0.0. SQL treats
them as equal, so with a stable sort they must keep their input order (or be ordered by the next key).

**Where from.** Found by the brain's DuckDB ORDER BY oracle on the November sync (12 of 2,366 cases, group `floats`,
keys with a NULLS clause); fixed in facf3c4b (`sql_cmp_f64` in kore-sql/src/executor.rs: the NULL-aware sort
`sort_block_nulls` and the top-N path `top_n_indices_ex`), docs/engine_sync.md deviation 1. The oracle: dev commits
a80d3e86 (stable multi-key ORDER BY) and a064aa5e (DuckDB oracle: kore-sql/examples/order_by_oracle_gen.rs,
kore-sql/tests/oracle_duckdb/compare_order_by.py), adapted to the synced engine in 6ff789f9.

**DuckDB 1.4.3 facts** (run with `python -I`, scratch only):

| query | DuckDB 1.4.3 |
|---|---|
| `-0.0 = 0.0`, `-0.0 < 0.0`, `-0.0 > 0.0` | true, false, false |
| `'nan'::double = 'nan'::double`, `nan > 'inf'::double` | true, true (NaN equals NaN and is above every number) |
| table id 1..8 = -0.0, 0.0, -0.0, 0.0, NaN, NULL, -1.0, 1.0: `ORDER BY f, id` | 7, 1, 2, 3, 4, 8, 5, 6 (-0.0 and 0.0 tie, `id` decides) |
| same, `ORDER BY f DESC, id` | 5, 8, 1, 2, 3, 4, 7, 6 |
| same, `ORDER BY f NULLS FIRST, id` / `f DESC NULLS LAST, id` | 6, 7, 1, 2, 3, 4, 8, 5 / 5, 8, 1, 2, 3, 4, 7, 6 |
| `ORDER BY f LIMIT 4` (no tie breaker) | 7, 2, 3, 4 (DuckDB's sort is not stable: ties come in any order) |
| `RANK() OVER (ORDER BY f)` | ids 1-4 all rank 2 (peers) |
| `GROUP BY f`, `COUNT(DISTINCT f)` | -0.0 and 0.0 one group (4 rows), 4 distinct (-1, 0, 1, NaN) |
| `MIN(f), MAX(f) WHERE f = 0` | -0.0, -0.0 (the first value seen) |
| default NULL placement | NULLS LAST for ASC and DESC (KORE follows Spark: first ASC, last DESC; the oracle spells KORE's default out) |

So the rule followed: -0.0 = 0.0 in every ORDER BY comparison (a tie), NaN = NaN and NaN after every number (before
NULL when NULLS LAST), NULL placement unchanged. Values are not rewritten: a -0.0 stays -0.0 in the output.

**Paths that sort doubles for ORDER BY** (all listed; the change and the result are in section 4):

1. kore-sql/src/executor.rs `sort_block_nulls`: the NULL-aware single-key sort (per key, last key first, stable).
2. kore-sql/src/executor.rs `top_n_indices_ex`: ORDER BY .. LIMIT k on large inputs, and the full multi-key
   permutation over NULL-free keys (`top_n_indices`).
3. kore-sql/src/executor.rs `sort_block_nulls` fallback `DataBlock::sort_by` (kore-core) and `kore_spill::ExternalSort`
   for NULL-free columns without a NULLS clause.
4. kore-sql/src/spill_ops.rs `cmp_key`: the external multi-key sort under a memory limit (NULL-free keys only).
5. kore-sql/src/window.rs `cmp_keys` and `KCol::cmp`: window ORDER BY (ROW_NUMBER, RANK peers, frames) and the general
   path's ORDER BY (kore-sql/src/general.rs, also set operations), with the typed comparator and the generic one.

Not ORDER BY and not changed: MIN / MAX (`aggs::total_cmp`), GROUP BY / DISTINCT keys, joins.

**Off switch.** `kore_sql::testing::set_old_float_order(true)` restores the old comparisons (A/B oracle, existing
pattern of `kore_sql::testing`).

## 3. Pass rule (written before the code)

1. Every existing test of kore-sql, kore-core, kore-join, kore-coord, kore-ffi, kore-io, kore-parquet, kore-store,
   kore-object-store passes unchanged (release, `--offline --no-fail-fast`). No golden / expected-output file
   changes, except where section 4 lists it as the -0.0 fix.
2. `meta` / `read_batches`: new tests on files written by this crate and by DuckDB 1.4.3, covering an empty file,
   several row groups (batches crossing row-group borders), NULLs in every column, the column types the brain uses
   (Int64, Int32, Float64, Float32, text, timestamps in s / ms / us / ns, with and without a time zone), the row cap
   (footer check and decoded rows), and an unsupported type. Values must equal the existing `ParquetReader::read`
   output for every non-timestamp column, and for timestamps the integer must be exactly the stored value (compared
   with `read`'s ISO text and with DuckDB's epoch value in the column's unit). Text must arrive as plain `Str`.
   DuckDB's own values for the DuckDB-written files must equal `read_batches` cell by cell.
3. ORDER BY: on queries with -0.0 / 0.0 / NaN / NULL (and +-inf) keys, ASC / DESC, NULLS FIRST / LAST and the default,
   one key and several keys, with ties, with and without LIMIT, on small and large tables (so the top-N, full
   permutation, NULL-aware, general-path and window paths all run), and under a memory limit (external sort), KORE
   must equal DuckDB 1.4.3 row by row (with `, id` appended in DuckDB as the tie breaker, since KORE's sort is stable
   and DuckDB's is not), and equal SQLite (3.51.2, from the same Python) on the tables without NaN (SQLite has no
   NaN), as master's existing SQLite oracle (kore-sql/tests/oracle) does for its queries. The brain's oracle (all of
   its groups) is ported and must also agree 0 disagreements. With the off switch on, the -0.0 cases must disagree
   again (shows the oracle sees the bug).

## 4. What was done and the result

### kore-parquet

`meta` and `read_batches` added after `read_ranged_rows` in kore-parquet/src/lib.rs (the brain's code, with the text
adaptation of section 1; timestamps through the existing `prim_values`). Nothing else of the crate changed.

New tests, kore-parquet/tests/read_batches.rs (7 run by default, 1 ignored oracle):

* `meta_gives_rows_and_arrow_types_from_the_footer`: row count and the exact type strings the brain parses
  (`Int64`, `Int32`, `Float64`, `Float32`, `Utf8`, `LargeUtf8`, `Timestamp(Second, None)`,
  `Timestamp(Millisecond, Some("UTC"))`, `Timestamp(Microsecond, None)`, `Timestamp(Nanosecond, Some("+02:00"))`).
* `every_batch_size_gives_the_source_values_and_reads_output`: 3,500 rows in 4 row groups, NULLs in every column,
  NaN / -0.0 / +-inf / 1e300 doubles, non-ASCII text with tabs and newlines; batch sizes 1, 7, 700, 999, 1000, 1024,
  3499, 3500, 100000 (batches cross row-group borders): numbers and text equal `read` cell by cell (doubles by bit
  pattern), timestamps equal the stored integers and the instant of `read`'s ISO text.
* `text_stays_plain_where_read_builds_a_dictionary`: 150,000-row Y/N/NULL column: `read` gives `StrDict`,
  `read_batches` (65,536 / 131,072) gives `Str` with the same values.
* `empty_file_reads_zero_rows_and_never_calls_back`, `row_cap_is_checked_on_the_footer_before_any_batch`,
  `callback_error_stops_the_read`, `unsupported_types_are_refused_with_the_column_name` (Boolean, Date32, missing file).
* `duckdb_files_match_duckdb_values` (ignored; `KORE_PARQUET_DUCKDB_DIR` = output of
  kore-parquet/tests/oracle_duckdb/make_files.py): DuckDB 1.4.3 writes `types` (10,000 rows, 5 row groups: BIGINT,
  INTEGER, DOUBLE with NaN / -0.0 / +-inf, FLOAT, VARCHAR, TIMESTAMP, TIMESTAMP_MS, TIMESTAMP_NS, TIMESTAMP_S,
  TIMESTAMPTZ, all with NULLs), `empty` (0 rows), `one_group` (300 rows) and `flags` (150,000 rows, 2 row groups) and
  its own values read back; with batch sizes 1000 / 65,536 / 131,072: **1,209,000 cells equal, 0 differ**
  (timestamps: KORE's integer times its unit = DuckDB's epoch_ns), and every non-timestamp column equals `read`.

### kore-sql: every ORDER BY path that compares doubles

`aggs::order_cmp_f64` (-0.0 = 0.0, NaN = NaN after every number) and `aggs::order_cmp` (the same for two doubles,
else `total_cmp`) are the one comparison now used by:

| # | path | before | now |
|---|---|---|---|
| 1 | executor.rs `sort_block_nulls`, NULL-aware branch (a key with NULLs or a NULLS clause; also ORDER BY an expression) | `total_cmp`: -0.0 < 0.0 | `order_cmp_f64` |
| 1b | executor.rs `sort_block_nulls`, a NULL-free double key with NaN | went to kore-core `DataBlock::sort_by` (`partial_cmp`, NaN equal to every value: not an order) | takes the NULL-aware branch (`order_cmp_f64`); kore-core not changed |
| 2 | executor.rs `top_n_indices_ex` (ORDER BY .. LIMIT on > 50,000 rows; the full multi-key permutation over NULL-free keys) | `total_cmp` with NULLs, `partial_cmp` without; a NaN key refused the path | `order_cmp_f64`; NaN keys handled here too |
| 3 | kore-core `DataBlock::sort_by`, `kore_spill::ExternalSort` (NULL-free single key, no NULLS clause) | `partial_cmp`: -0.0 = 0.0 already; NaN broken | unchanged code; now only reached by NaN-free doubles (1b), where it is right |
| 4 | spill_ops.rs `cmp_key` (external multi-key sort under a memory limit) | `partial_cmp`: NaN unordered | `order_cmp_f64` |
| 5 | window.rs `cmp_keys` (generic comparator: window ORDER BY / peers, general-path ORDER BY incl. set operations) and `KCol::cmp` (typed: `Flt`, `Gen`) | `total_cmp` | `order_cmp` / `order_cmp_f64` |

Unchanged on purpose: MIN / MAX (`aggs::total_cmp`, typedagg.rs, rollup.rs, window MIN/MAX), percentiles / medians
(their own value sorts), GROUP BY / DISTINCT keys, sort-merge join (kore-vectorized). The off switch
`kore_sql::testing::set_old_float_order(true)` restores rows 1, 1b, 2, 4 and 5 exactly.

### Oracle

kore-sql/examples/order_by_oracle_gen.rs and kore-sql/tests/oracle_duckdb/compare_order_by.py brought from the brain
(6ff789f9; u32 dictionary codes; SQLite added; new `zeros_*` groups, see the generator's header). 317 tables, 4,412
queries; 40 of them asserted to run the external sort.

| run | DuckDB 1.4.3 disagreements | SQLite 3.51.2 disagreements (2,852 queries on NaN-free tables) |
|---|---|---|
| this branch | **0** of 4,412 | **0** |
| this branch with `--old-float-order` (master's behaviour) | 988: `floats` 12 (the brain's 12 of November), `zeros_mix` 200, `zeros_mix_window` 24, `zeros_mix_general` 78, `zeros_mix_generic` 90, `zeros_plain_window` 12, `zeros_nan` 342, `zeros_nan_spill` 156, `zeros_big` 38, `zeros_big_full` 36 | 12 (`zeros_plain_window`: RANK / ROW_NUMBER) |

The brain's groups (`rand_orderby*`, `rand_grouptop3`, `ties`, `window`, `m3_text`) agree in both runs. The old run
also shows a second, older bug: NaN in a NULL-free double key (`zeros_nan`, `zeros_nan_spill`) came out in no
defined order; fixed by the same comparison (rows 1b and 4).

New cargo test kore-sql/tests/order_by_zeros.rs (5 tests, DuckDB's answers written in): single and multi-key,
ASC / DESC, NULLS FIRST / LAST / default, LIMIT .. OFFSET, ORDER BY an expression, the general path with both
comparators, NULL-free keys (full permutation, core sort, external sort), window ROW_NUMBER / RANK with and without
PARTITION BY, top-N on 60,000 rows, and the off switch giving the old order back.

### Tests (pass rule 1)

`cargo test --offline --release --no-fail-fast -p kore-sql -p kore-core -p kore-join -p kore-coord -p kore-ffi -p kore-io
-p kore-parquet -p kore-store -p kore-object-store` (CARGO_TARGET_DIR of this worktree): 62 result lines,
**606 passed, 0 failed, 14 ignored** (12 of the new: 7 read_batches + 5 order_by_zeros passed; 1 new ignored: the
DuckDB Parquet oracle, run separately with `--ignored`: passed). No existing test file, golden file or expected-output
file was changed (git diff lists only the source files of section 4 and new files); none had to change for the -0.0
fix, so no expected output is affected. kore-core and kore-store are not edited.
