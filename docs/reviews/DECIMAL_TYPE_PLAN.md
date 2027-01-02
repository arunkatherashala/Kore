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
