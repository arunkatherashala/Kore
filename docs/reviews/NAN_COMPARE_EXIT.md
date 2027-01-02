# One NaN rule for DOUBLE: pre-registered exit tests

Committed before the fix, on 0644589f.

Rule (Spark and DuckDB): NaN = NaN is true, NaN is greater than every non-NaN value including +Infinity,
-0.0 = 0.0, NULL stays unknown. Min/max statistics pruning must never skip a matching NaN row.

Exit tests (all must pass after the fix, none edited):
- kore-sql/tests/nan_compare.rs
- kore-prune/tests/nan_prune.rs
- kore-parquet/tests/nan_skip.rs
