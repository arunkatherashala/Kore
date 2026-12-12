# SF_COVERAGE: warehouse-dialect probes against an oracle

Goal: measure, then close, the SQL-dialect gaps that ordinary warehouse SQL (Snowflake style, much of it ported
from SQL Server) needs from KORE. Data is synthetic only (generated with a fixed seed by
`scripts/sf_coverage/oracle.py`); nothing real is used anywhere.

## Pre-registration (written and committed before any KORE result was looked at)

### Files

| file | role |
|---|---|
| `scripts/sf_coverage/probes.py` | the probe list: id, group, the SQL KORE runs (Snowflake dialect), and the DuckDB translation where needed |
| `scripts/sf_coverage/oracle.py` | generates the synthetic tables, runs every probe in DuckDB 1.4.3, writes the expected answers |
| `kore-sql/tests/sf_coverage_data.rs` | generated: tables, probes, expected answers |
| `kore-sql/tests/sf_coverage.rs` | the cargo test: runs every probe in KORE, compares, prints the pass count per group |

Regenerate: `python -I scripts/sf_coverage/oracle.py` (DuckDB 1.4.3, no other packages).

### Oracle

DuckDB 1.4.3 (Python package). Where DuckDB's spelling or semantics differ from Snowflake's, the probe carries a
DuckDB translation that encodes the Snowflake meaning; the translation is part of the frozen probe list. Known,
deliberate translations:

* `NVL`, `IFNULL`, `ZEROIFNULL` -> `COALESCE`; `NVL2`, `IFF` -> `CASE`.
* `CONCAT(a, b, ...)` -> `a || b || ...` (Snowflake's CONCAT returns NULL when any argument is NULL; DuckDB's skips NULLs).
* `REGEXP_LIKE(s, p)` -> `regexp_full_match` (Snowflake anchors the pattern at both ends).
* `REGEXP_REPLACE(s, p, r)` -> with the `'g'` flag (Snowflake replaces every occurrence).
* `REGEXP_SUBSTR` -> `nullif(regexp_extract(..), '')` (no match is NULL in Snowflake).
* `CHARINDEX(sub, s[, start])` -> `instr`; `TO_CHAR(d, fmt)` -> `strftime`; `STARTSWITH` -> `starts_with`; `LEN` -> `length`.
* `TRY_TO_NUMBER(s)` -> `TRY_CAST(s AS DECIMAL(38,0))`; `TRY_TO_NUMBER(s, p, s)` / `TRY_TO_DECIMAL(s, p, s)` ->
  `TRY_CAST(s AS DECIMAL(p,s))`; `TRY_TO_TIMESTAMP` -> `TRY_CAST(.. AS TIMESTAMP)`; `TO_DATE(s)` / `DATE(ts)` -> `CAST(.. AS DATE)`.
* `DATEADD(DAY, n, d)` -> `d + n`; `DATEADD(MONTH|YEAR, ..)` -> `CAST(d + INTERVAL .. AS DATE)` (Snowflake keeps DATE).
* `DATE_TRUNC('MONTH', date)` -> cast back to DATE; `DATE_TRUNC('DAY', timestamp)` -> cast back to TIMESTAMP (Snowflake keeps the input type).
* `DATEDIFF(DAY, a, b)` -> `datediff('day', a, b)`; `MINUS` -> `EXCEPT`.
* `TABLE(GENERATOR(ROWCOUNT => n))` with `SEQ4()` -> `range(n)`.
* String literals in `M/D/YYYY` form compared with / coalesced into DATE values (`'1/1/1900'`, `'12/31/2099'`) -> DATE literals
  (Snowflake converts them to DATE; DuckDB refuses that format).
* NULL ordering: DuckDB runs with `default_null_order = 'nulls_last_on_asc_first_on_desc'`, which is Snowflake's default.
* `'P' || int_col` -> explicit cast (Snowflake casts implicitly).

Not modelled (DuckDB's answer is used as is): Snowflake rounds `NUMBER / NUMBER` to 6 decimals; the oracle gives the
exact quotient (within tolerance KORE's double answer equals DuckDB's).

Spark 4.2 is the fallback oracle where DuckDB lacks a function; every probe in this list has a DuckDB translation,
so Spark is not used.

### Pass rule (frozen)

A probe **passes** when KORE's result equals the oracle's result, or when both refuse (return an error):

1. Same number of rows and columns.
2. Row order is compared only when the probe's SQL ends with a top-level `ORDER BY` (the last `ORDER BY` in the
   statement is not followed by a closing parenthesis); otherwise the rows are compared as a multiset.
3. A cell whose oracle value is numeric (integer, double, decimal) matches when KORE's cell parses as a number within
   `1e-9` relative difference (`|a-b| <= 1e-9 * max(|a|,|b|)`, or `|a-b| <= 1e-12`). Every other cell compares as
   text: NULL is `NULL`, booleans `true`/`false`, dates `YYYY-MM-DD`, timestamps `YYYY-MM-DD HH:MM:SS[.ffffff]`.
4. A KORE panic counts as a failure. A KORE error passes only when the oracle refused as well.

The probe list, the translations and this rule are not changed after this commit. Results are reported as pass
counts per group, before and after the fixes.

### Groups (182 probes)

| group | n | covers |
|---|---|---|
| join | 30 | 13-lookup LEFT JOIN chain, INNER chains, composite keys, TRIM/LOWER/UPPER/CONCAT/CASE/`||` in ON, SCD date-range join, anti-join (NOT EXISTS, LEFT JOIN .. IS NULL, NOT IN), EXISTS, correlated scalar subqueries in SELECT wrapped in NVL, `LIMIT 1` scalar subquery inside CASE |
| nullfn | 18 | NVL, COALESCE, IFNULL, NULLIF, NVL2, IFF, ZEROIFNULL, mixed number/string `NVL(num, '')` |
| caseagg | 12 | CASE nested in aggregates, CASE over an aggregate result, CASE as GROUP BY key |
| cast | 20 | CAST and `::` to INT/VARCHAR/DECIMAL(p,s)/DATE, `ROUND(x::DECIMAL(18,2),2)`, TRY_CAST, TRY_TO_NUMBER, TRY_TO_DECIMAL, TRY_TO_TIMESTAMP, TO_DATE |
| setop | 11 | UNION ALL, UNION, MINUS, INTERSECT, `(WITH .. SELECT) UNION ALL (WITH .. SELECT)` |
| groupby | 12 | wide GROUP BY with MIN/MAX, DISTINCT with GROUP BY, ordinals, expression keys, HAVING |
| window | 12 | ROW_NUMBER rn=1, QUALIFY (ROW_NUMBER, RANK), running sums, LAG/LEAD, FIRST_VALUE |
| strdate | 9 | `'1/1/1900'`, `'12/31/2099'` in BETWEEN / IFNULL / NVL / CASE against DATE values |
| lateral | 5 | JOIN LATERAL / `, LATERAL` over a correlated UNION ALL of several SELECTs |
| datefn | 17 | TABLE(GENERATOR(ROWCOUNT=>n)) with SEQ4(), DAYOFWEEK (0 = Sunday), DATEADD, DATE_TRUNC, DATE(), CURRENT_DATE, DATEDIFF, LAST_DAY |
| strfn | 30 | TRIM/LTRIM/RTRIM, CONCAT and `||`, LPAD/RPAD, SUBSTR/LEFT/RIGHT, UPPER/LOWER, CHARINDEX/POSITION, LIKE/ILIKE, REGEXP_LIKE, REGEXP_REPLACE, REGEXP_SUBSTR, TO_CHAR, SPLIT_PART |
| merge | 6 | MERGE INTO with composite ON, WHEN MATCHED [AND pred] THEN UPDATE SET list / DELETE, WHEN NOT MATCHED THEN INSERT |

Data: an `orders` fact (60 rows, nullable keys, padded / mixed-case codes, numeric and timestamp text) and 17 small
dimension / lookup tables, all generated by `oracle.py` with seed 20261211; dates are `YYYY-MM-DD` text in KORE
(KORE has no DATE column type) and DATE in DuckDB.

## Results

(filled in after the pre-registration commit)
