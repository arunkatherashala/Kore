# SUM / AVG over text-numeric input stay numeric

Regression from 47367098: `SUM(x)` / `AVG(x)` over a TEXT column returned a TEXT value inside the engine, so
`ORDER BY`, top-k, window order, comparisons and MIN/MAX over the result compared digits as text
(`"5.5" < "4" < "20.5"`).

## Contract
1. Inside the engine the result of SUM / AVG over numeric text is a Float64 whenever a double reproduces the exact
   decimal at its scale (up to 15 integer digits). The sum itself is computed exactly in decimal, then converted once.
2. Only a result no double can reproduce stays exact decimal text (`100000000000000000000.00`); it must still order
   numerically.
3. Text with a fixed scale is formatted only at the output boundary (`KqlContext::query`), after all operators, and only
   for a DECIMAL argument: `CAST(.. AS DECIMAL(p,s))`, or a base-table text column whose values all have the same
   non-zero scale (the form Parquet DECIMAL columns arrive in).
4. `SUM(amount)` that gave 2175.0899999999997 (double accumulation) gives 2175.09: the double nearest to the exact sum.

## Exit tests (fixed before measuring; `kore-sql/tests/sum_text_numeric.rs`)
- E1 the reproducer: text and Float64 `amount` give the same rows in the same order (ORDER BY s DESC, with and without
  LIMIT and WHERE).
- E2 oracle (SQLite, CAST(amount AS REAL)) on '4','20.5','5.5','100','-3','1e2', NULLs, an all-NULL group and an empty
  input: ORDER BY asc/desc, ORDER BY SUM(..), LIMIT/top-k, HAVING, window ROW_NUMBER/RANK over the aggregate, running
  window SUM, derived table and CTE with WHERE / MIN / MAX / ORDER BY / SUM over the result, CASE, CAST, UNION ALL,
  join on the aggregate. 0 differences (order compared, values to 1e-9 relative).
- E3 `typeof(SUM(amount))` is the numeric type and the result column is Float64; it serialises as a JSON number.
- E4 a result set with sums no double can reproduce prints them exactly and orders numerically (direct and through a
  derived table).
- E5 the exact sum 2175.09 case returns 2175.09.
- E6 `decimal_exact_r2`, `decimal_exact_r3`, `sql_gaps3` pass unchanged.
- E7 all kore-sql, kore-join, kore-parquet, kore-coord tests pass with goldens unchanged, `verify_race` included.
