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

Details (added with the fix; the exit tests are unchanged):
- Text without a common scale (a VARCHAR of numbers: '4', '20.5', '1e2') has no declared precision: its SUM / AVG is
  the nearest double unless it has more than 15 integer digits. A non-terminating AVG keeps full double precision
  there; over a DECIMAL argument it is rounded at scale + 4 as before.
- `+ - *` over a decimal-text column had the same defect and follows the same rules; nested arithmetic and a SUM / AVG
  around it still use the exact decimals.
- A column with values too wide for a double stays text and is ordered (ORDER BY, top-k, windows, MIN / MAX) by value,
  digit-only wide values included (a SUM past 15 digits, `CAST(.. AS DECIMAL(38,0))`): every value in such a column
  must parse as a plain decimal, and cell comparison already read that text numerically, so text ordering would have
  contradicted `WHERE`. Two decimal-text columns also compare cell by cell as numbers (`s < t` over derived SUM
  columns, in WHERE and in SELECT), even where neither cell is wide. Ordinary text keeps VARCHAR order, including
  digit-only text within a double's exact range (`'5' < '20'` is false), which may be an identifier.
- A DECIMAL-shaped column (every value with the same scale, `"0.10"`, `"0.20"`) still prints SUM / AVG as text (`"0.30"`)
  at the top level, so JSON shows a string there, exactly as for DECIMAL columns and `CAST(.. AS DECIMAL)`.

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
