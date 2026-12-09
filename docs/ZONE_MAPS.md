# Wider row-group pruning (zone maps) for SQL over object-store Parquet

Status: pre-registered (criteria written before any code change); results below.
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

## Results (2026-12-09, `--release`, Windows, `LocalStore` behind a counting wrapper as the S3 stand-in)

### What was added

- `kore-coord/src/stats_prune.rs` (new): the prover. `may_match(where, stats)`
  returns false only when the statistics prove that no row can make the WHERE
  clause TRUE. `Domain` is Int, Float (with a NaN-free flag), Bool, or Text
  (byte bounds plus instant bounds). Comparisons follow the engine's own
  rules: integers exact, int vs float literal as f64, text byte-wise, and two
  date-like strings of different lengths compared as `(days, secs, nanos)`
  (`kore_sql::scalar::cmp_str`). A comparison may match if either the byte
  path or the instant path may match.
- `prefix_instants` gives plain text its instant bounds from the common prefix
  of min and max: `dddd-` fixes the year, `dddd-dd-` the month, and
  `dddd-dd-dd` followed by a non-digit the day. Seconds and nanos stay open,
  because `datetime::parse` also accepts strings like
  `2024-01-1 00:00:00.-5`, which sort just before Jan 1.
- `kore-coord/src/pushdown.rs`: `rg_col_stats` maps Parquet chunk statistics
  to a `Domain`, using the Arrow type the reader decodes to (any embedded
  Arrow schema included, via `ArrowReaderMetadata`). Supported:
  - Int8 to Int64;
  - Float32/64, with a type-defined order; NaN min/max are dropped;
  - Boolean;
  - Utf8/LargeUtf8, only with unsigned type-defined order, non-deprecated
    stats, and `min_is_exact && max_is_exact`;
  - Date32 with the DATE logical type;
  - Timestamp ms/us/ns with the TIMESTAMP logical type on INT64.

  Dates and timestamps get exact instant bounds, plus byte bounds of the ISO
  text the engine sees. Null counts are used only for these types. This
  replaces the old `int_leaf`/`simple_pred` code.
  `PushdownContext::set_row_group_pruning(bool)` is new (on by default).
- Shapes: `= < <= > >=` (either side), `BETWEEN`, `IN (literals)`,
  `IS [NOT] NULL`, a bare boolean column and `NOT col`, AND, and OR (pruned
  only when every branch is). Literals: int, float, string, TRUE/FALSE,
  `DATE '..'`, `TIMESTAMP '..'`.
- These always keep the group: NOT IN, `<>`, LIKE, a NULL in an IN list, a
  string literal on a numeric column or a number on a text column, float
  `>`/`>=`, and a WHERE name that a SELECT alias of another expression
  shadows.
- `kore-coord/Cargo.toml`: `arrow-schema` (workspace, already a
  dev-dependency) is now also a normal dependency. No change to kore-sql,
  kore-parquet, kore-io, kore-object-store or the KORE format.
- `scripts/zone_maps_duck_compare.py`: the DuckDB compare script.
- Zone maps for in-memory KORE blocks: **not done**. They only pay off if the
  executor scans chunk ranges, and that needs edits to
  `kore-sql/src/executor.rs`. `stats_prune` takes any
  `Fn(&str) -> Option<ColStats>`, so a block zone map can reuse it later.

### Z1-Z3

| Criterion | Result | Tests |
|---|---|---|
| Z1 on == off == full load | PASS | `pushdown::tests::test_z1_pruning_on_equals_off` runs 54 queries on two files: `ids` (40,000 rows in 8 groups, sorted by the text `CONTRACTNO`) and `ev` (36,500 rows in 10 groups, sorted by date). The queries cover text, float, bool, null counts, Date32, Timestamp us and ms+UTC, text dates, DATE/TIMESTAMP literals, non-canonical date literals (`'2023-6-1'`, `'..T..'`), OR, BETWEEN and IN. All 54 return the same column names and rows, in order, with pruning on, with pruning off, and with a whole-object load. 42 of them pruned. 9 shapes are asserted to keep every group: truncated stats, float `>`, OR with an unprunable branch, LIKE, number vs text, NOT IN, alias shadowing, and 2 text-date cases. DuckDB (`test_zone_duckdb_counts` + compare script): 27 `COUNT(*)` WHERE clauses, **27/27 equal**. Taxi: 8 counts, all equal to DuckDB (77,033; 81,028; 5; 11,336; 0; 13; 140,162; 0). The same `ids` file rewritten by pyarrow 23.0.1 (`test_zone_pyarrow_file`): 31 queries, on == off, 24 pruned |
| Z2 skipped chunks not fetched | PASS | `pushdown::tests::test_z2_skipped_groups_not_fetched` runs 9 queries. The kept groups are written by hand from the layout, and the bytes fetched equal exactly the referenced columns' chunks in those groups. Example: `CONTRACTNO = 'C0012345'` reads group [2], 82,473 B in 1 request (off: 659,784 B in 8). The other cases: IN [0,7], `flag` [1,3,5,7], `note IS NULL` [2,5,6], BETWEEN [2,3], June date range [4], TIMESTAMP literal [0], OR of timestamp and date [0,9], text `>= '2023-12'` [9] |
| Z3 existing tests | PASS | `cargo test --offline --release -p kore-coord -p kore-parquet -p kore-object-store -p kore-sql`: **446 passed, 0 failed, 11 ignored** (before: 413 / 0 / 8). kore-coord lib: 45 passed, 5 ignored, including P1-P3 of PUSHDOWN.md |

### Numbers (pruning off vs on, run 2 of 2)

Synthetic files written by `test_zone_numbers`:
- `ids_big`: 4,000,000 rows, 62 groups of 65,536.
- `ev_big`: 3,650,000 rows, 56 groups, 10,000 rows per day of 2023.

| Query | groups read | off bytes (req) | on bytes (req) | off ms | on ms |
|---|---|---|---|---|---|
| ids `CONTRACTNO = 'C1234567'` | 1/62 | 61,368,605 (62) | 1,005,353 (1) | 2101.0 | 27.4 |
| ids `CONTRACTNO IN (3 ids)`, SUM(amt) | 3/62 | 95,513,700 (124) | 3,182,833 (6) | 1325.8 | 63.0 |
| ids `CONTRACTNO BETWEEN` (100K ids), GROUP BY region | 2/62 | 56,874,161 (124) | 1,863,684 (4) | 2454.3 | 76.9 |
| ids `CONTRACTNO = .. OR qty = 5` (not prunable) | 62/62 | 61,368,605 (62) | 61,368,605 (62) | 1082.8 | 917.6 |
| ev `ev_date` in June, SUM(val) | 5/56 | 4,808,851 (112) | 431,608 (10) | 1921.5 | 149.0 |
| ev `ev_ts` one day, GROUP BY kind | 1/56 | 36,840,204 (112) | 661,482 (2) | 3679.2 | 110.8 |
| ev text date `ev_day_txt >= '2023-12-01'` | 16/56 | 13,175 (56) | 3,764 (16) | 498.4 | 96.3 |
| ev `val < 10` (values overlap) | 56/56 | 4,799,988 (56) | 4,799,988 (56) | 114.0 | 84.7 |

NYC taxi 2024-01 (49,961,641 B, 3 row groups): **no group was skipped** in
any of the 8 queries:
- pickup-day range;
- pickup `< '2024-01-02'`;
- pickup `< '2023-01-01'`;
- `store_and_fwd_flag = 'Y'`;
- `store_and_fwd_flag > 'Y'`;
- `fare_amount < -500`;
- `Airport_fee IS NULL`;
- `VendorID IN (6) AND passenger_count BETWEEN 1 AND 2`.

Bytes and requests were the same with pruning on and off. Example, the
pickup-day range: 12,795,757 B in 3 requests, 1910.6 ms off and 2132.9 ms on
(the ms difference is noise). Each group spans the whole month (pickup min is
in 2002), so the min/max ranges overlap.

The ms include decoding and the query. Other work loaded the machine during
the runs, so the ms are rough. Bytes and requests are exact.

### Limits

- Same query shapes as before: single-table SELECT only. Joins, CTEs, set
  ops and subqueries read every group.
- Plain-text dates against a date-like literal: the instant path is bounded
  only by the common prefix of min and max. A group that crosses a month
  boundary gets year bounds and is kept. For example, `ev_day_txt >=
  '2023-10-01'` reads all 10 small groups, while the 6.5-day groups of
  `ev_big` prune 40 of 56. A literal that is not date-like (`'2023-12'`)
  prunes byte-wise.
- Byte-array min/max are used only when the file marks them exact. parquet-rs
  and pyarrow 23.0.1 do. The taxi file's text stats were not usable
  (`store_and_fwd_flag > 'Y'` read all 3 groups), most likely because its
  writer did not set the exact flags. Files from such writers get no text
  pruning.
- Float `>`/`>=` never prune, because NaN does not show in the statistics.
  INT96 timestamps, Date64, unsigned ints, decimals, and dictionary- or
  view-typed Arrow columns are not pruned.
- Page indexes and bloom filters are not used. Only whole row groups are
  skipped.
- No zone maps for in-memory KORE blocks: that needs executor work.
- Only `LocalStore` was used; no S3 and no network. Bytes and requests carry
  over to S3. The ms do not.
