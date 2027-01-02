# DECIMAL column type: design note (not started)

## Today
`ColumnData` has BIGINT, DOUBLE, BOOLEAN and STRING. A Parquet DECIMAL column is loaded as exact fixed-scale text.
Arithmetic and SUM / AVG parse that text. Because the type is lost, each consumer has to guess or be told:

* `KqlContext::mark_decimal_columns` (set by `kore_session_load_parquet`) tells ORDER BY which columns are numbers
  (`kore-sql/src/deckeys.rs`). It follows names, so it gives up (text order, as before) when a name is also used for
  something else, and it is not set by the prefix / Iceberg / file-index loaders, by views, CREATE TABLE AS, or after
  saving to `.kore` and loading again.
* SUM / AVG of `+ - *` over such columns leaves the numeric fast paths and runs row by row on the general path.

## Proposal
Add `ColumnData::Decimal { unscaled: Vec<Option<i128>>, precision: u8, scale: u8 }` (i64 storage for precision <= 18
can follow as an optimisation). Loader, comparisons, sort, hash keys, SUM / MIN / MAX work on the integers; text is
produced only at the output boundary; the C API can hand over a real Arrow decimal.

## Size and risk
* `kore-core` type and `.kore` file format change (needs the format owner's agreement; old readers must still load).
* Every exhaustive `match ColumnData` in the workspace (kore-sql alone has several hundred sites), the spill codec,
  joins, Parquet writer, Python and C bindings.
* Estimate: 2 to 4 weeks, in steps: type + loader + output (converting to text at every unhandled site), then sort and
  comparisons, then aggregates and fast paths, then the file format.
* Main risk: a fast path that silently reads a scaled integer as a plain integer (wrong by 10^scale). Mitigate with
  the reference-path self-check and differential tests against DuckDB.

## AVG typing (TPC-H q1)
KORE rounds a decimal AVG at scale + 4 like Spark (`DECIMAL(19,6)`), DuckDB returns a DOUBLE. Options:
1. Keep as is; it is Spark-compatible. The benchmark validator sees a double or text, not a DECIMAL.
2. Hand the declared type over at the boundary (result decimal metadata or Arrow decimal in the C API). Small part of
   the plan above; no rounding change.
3. Return the full-precision double like DuckDB. Changes the documented Spark rule; not recommended.

## What decimal text costs (TPC-H SF 1)
Measured through the C API on one slow Windows PC, loading only the tables a query names: the same query over the
DECIMAL files and over a copy with those columns cast to DOUBLE. The DOUBLE time stands in for what a scaled-integer
column would leave (same numeric fast paths). It is an estimate, not a profile of a DECIMAL implementation.
Median of 3 runs for q9, q15, q19; 1 run for q18, q20.

| query | DECIMAL | DOUBLE | share due to decimal text | likely cause (from code) |
|---|---|---|---|---|
| q9 | 648 ms | 155 ms | about 75% | SUM of `price*(1-disc) - cost*qty` row by row on the general path |
| q15 | 537 ms | 60 ms | about 90% | SUM of `price*(1-disc)` on the general path |
| q18 | 8541 ms | 521 ms | about 95% | SUM(l_quantity) over every order parses text, no typed aggregate |
| q19 | 2867 ms | 28 ms | about 99% | quantity ranges compare text per row; SUM of products on the general path |
| q20 | 17075 ms | 150468 ms | not measurable | the DOUBLE run is far slower than the DECIMAL run; not explained, needs its own look |

A DECIMAL with precision up to 18 in i64 should land near the DOUBLE column. i128 storage or products that need i128
would cost somewhat more.

## Files outside kore-sql a DECIMAL type touches
(`ColumnData::` uses today: kore-sql 886, kore-store 185, kore-parquet 76, kore-core 43, kore-ffi 34, kore-join 33.)
* kore-core: `src/types.rs` (the enum, select / concat / sort), `src/dict.rs`, `src/lib.rs`.
* kore-store (file format): `src/writer.rs`, `src/reader.rs`, `src/codec.rs`, `src/compress.rs`, `src/v4.rs`,
  `src/rowgroups.rs`, `src/keyindex.rs`, `src/rules/{mod,within,cross,stream}.rs`.
* kore-parquet: `src/lib.rs` (reader, ranged reader, writer, statistics pruning).
* Also kore-join and kore-ffi (C API hand-over).

## Also still double
A correlated scalar `AVG` / `SUM` (q17, q20) is accumulated in DOUBLE, not in exact decimal; a comparison that ties
to the last digit could differ from an exact engine.
