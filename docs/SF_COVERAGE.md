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
| `kore-sql/tests/sf_cov/data.rs` | generated: tables, probes, expected answers |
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

Before = base commit 24ecafea (pre-registration commit df80900c). After = this branch. "default" is a plain
`KqlContext` (Spark semantics); "snowflake" is the same context with `set_sf_dialect(true)` /
`SET dialect = 'snowflake'`. The test prints both (`cargo test -p kore-sql --test sf_coverage -- --nocapture`) and
keeps them as regression floors (181 / 142).

| group | n | before | after, default | after, snowflake |
|---|---|---|---|---|
| join | 30 | 29 | 29 | 30 |
| nullfn | 18 | 14 | 16 | 17 |
| caseagg | 12 | 11 | 11 | 12 |
| cast | 20 | 8 | 12 | 20 |
| setop | 11 | 9 | 11 | 11 |
| groupby | 12 | 11 | 11 | 12 |
| window | 12 | 8 | 8 | 12 |
| strdate | 9 | 1 | 1 | 9 |
| lateral | 5 | 0 | 5 | 5 |
| datefn | 17 | 5 | 7 | 17 |
| strfn | 30 | 24 | 25 | 30 |
| merge | 6 | 0 | 6 | 6 |
| **total** | **182** | **120** | **142** | **181** |

### What changed

Always on (each was a parse error / unknown function before; off: `testing::set_no_sf_syntax(true)`):

* `CAST(x AS NUMBER[(p, s)])` (= `DECIMAL(38,0)` unless given), `TIMESTAMP_LTZ/TZ`.
* `IFF`, `ZEROIFNULL`, `NULLIFZERO`; `TRY_TO_NUMBER/DECIMAL/NUMERIC(x[, p[, s]])`, `TO_NUMBER/DECIMAL/NUMERIC`
  (rounded half away from zero to the scale; NULL / error when not a number or too wide; format strings refused);
  `TRY_TO_TIMESTAMP`, `TRY_TO_DATE` (one argument).
* `TABLE(GENERATOR(ROWCOUNT => n))` with `SEQ1/2/4/8()` (0, 1, ..; only valid over a generator).
* `WITH ..` inside parentheses: `(WITH a AS (..) SELECT ..) UNION ALL (WITH a AS (..) SELECT ..)`, FROM / scalar /
  IN / EXISTS subqueries. The CTEs are renamed apart (`__wcteN_name`) and lifted to the statement.
* `[INNER | LEFT | CROSS] JOIN LATERAL (subquery) x [ON ..]` and `, LATERAL (subquery) x`: the FROM items before it
  are evaluated once with a row id; each arm of the subquery reads them; `LIMIT n` inside becomes top-n per outer
  row. Not supported (clear error): aggregates / `*` in an arm, ORDER BY / LIMIT over a set operation inside it.

Fixes of wrong results, each with an off switch:

* MERGE INTO rewritten (`dml.rs`; `testing::set_no_merge_v2`): any ON condition, target / source aliases, source
  subquery, `WHEN MATCHED [AND p] THEN UPDATE SET <expressions> | DELETE`, `WHEN NOT MATCHED [AND p] THEN INSERT
  [(cols)] VALUES (..)`, first qualifying clause wins, error when a target row matches two source rows (Snowflake's
  default). The old code used only the first `a = b` key, ignored predicates, stored SET text as literals.
* `CHARINDEX(sub, s, start)` honours `start` (`testing::set_no_charindex_start`).

Snowflake dialect (opt-in per session, AST rewrite in `sfdialect.rs`, `testing::set_no_sf_dialect` forces it off).
Each is a place where Snowflake and Spark (KORE's default) disagree, so the default stays Spark:

* `x::type[(p, s)]` postfix cast (binds tighter than every operator). Dialect-only because existing tests pin
  `::` as a syntax error in the default dialect.

* NULL ordering: NULLS LAST for ASC, NULLS FIRST for DESC (ORDER BY and window ORDER BY), unless written.
* `'M/D/YYYY'` string literals (valid dates only) used in a comparison, BETWEEN, IN, COALESCE/NVL/IFNULL/NVL2,
  GREATEST/LEAST or a CASE result become ISO dates (KORE stores dates as ISO text).
* `DAYOFWEEK` 0 = Sunday .. 6; `DATE_TRUNC` keeps a DATE a DATE; `REGEXP_LIKE` / `RLIKE` match the whole string and
  take parameters `i c s m`; `TO_CHAR(date, fmt)` uses Snowflake elements (YYYY YY MM MON MMMM DD DY HH24 HH12 MI SS FF
  AM, "quoted text"); `LTRIM / RTRIM(s, chars)` argument order; CAST / TRY_CAST to an integer type rounds half away
  from zero (`'12.7'::int` = 13; Spark truncates).

### Remaining gap

* N07 `NVL(int_col, '')`: Snowflake and DuckDB refuse (the empty string is not a number); KORE returns text. Making
  it an error would change the result of an existing query in the default dialect, and the column type is only known
  at run time, so it is left as is.
* Not modelled: Snowflake's 6-decimal rounding of `NUMBER / NUMBER` (KORE divides in double precision, as DuckDB).
