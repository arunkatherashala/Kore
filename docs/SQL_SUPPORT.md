# KORE SQL: what is supported

This matrix is derived from the regression suites in `kore-sql/tests` (`sql_coverage.rs`, `sql_coverage2.rs`,
`sql_correctness.rs`, `differential.rs`, which compares against SQLite) and from hand-derived probes against Spark SQL
semantics. "Supported" means a test with a hand-derived expected value passes. Anything not listed is not tested and
should be assumed unsupported. The engine's rule is that unsupported syntax must be an **error**, never a silently
different answer; a query that is accepted but gives a different result than Spark is a bug, please report it.

Entry points: `KqlContext::query` (read-only statements) and `KqlContext::execute_dml` (statements that change the
catalog or tables). `query` also answers `SHOW TABLES`, `DESCRIBE t` and `EXPLAIN`.

## Data model limits (affect many rows below)

* Column types are BIGINT, DOUBLE, BOOLEAN and STRING only. DATE / TIMESTAMP values are ISO strings. A decimal is stored
  as a double when the double reproduces it exactly at its scale, otherwise as exact decimal text. Decimal literals,
  `+ - *`, and SUM / AVG over decimals are exact or raise an error (`kore-sql/tests/decimal_exact_r3.rs`).
  `CAST(x AS DECIMAL(p,s))` rounds half-up to the scale and raises an error on overflow of the precision (TRY_CAST
  returns NULL); as a *top-level select item* it prints exactly `s` fractional digits (`1.50`, `3.00`), and
  `typeof(CAST(.. AS DECIMAL(p,s)))` reports `decimal(p,s)`. DOUBLE columns keep IEEE double arithmetic.
* ARRAY, MAP and STRUCT values exist inside a query and print as Spark does (`[1, 2]`, `{a -> 1}`, `{1, x}`); they are
  carried as text, so they cannot be stored in a registered table column with a native composite type.
* No INTERVAL type as a value (INTERVAL literals work as operands of `+` / `-` with dates and timestamps).
* Whole tables live in memory.

## Query features

| Area | Status | Notes |
|---|---|---|
| SELECT, WHERE, DISTINCT, aliases, `*`, `t.*`, expressions | supported | |
| Identifiers case-insensitive, backtick and double-quote quoting (`"x"` is a name, not a string; docs/DQUOTE_IDENT.md) | supported | Spark reading (`"x"` = string literal) per session: `SET dquote = 'string'` or `KqlContext::set_dquote_strings(true)` |
| Joins: inner, left, right, full, cross, natural, USING, semi, anti, implicit (comma) | supported | |
| Non-equi and multi-condition ON | supported | nested loop or residual filter after a hash join |
| Subqueries: scalar, IN, NOT IN, EXISTS, ANY/SOME/ALL, correlated | supported | scalar subquery with several rows is an error |
| UNION / UNION ALL / INTERSECT / EXCEPT (+ ALL), precedence, ORDER BY/LIMIT on the result | supported | |
| CTEs, column-aliased CTEs | supported | |
| WITH RECURSIVE | supported | anchor `UNION [ALL]` step; stops at 1000 rounds / 5M rows with an error |
| GROUP BY expressions, ordinals, aliases, HAVING | supported | |
| ROLLUP, CUBE, GROUPING SETS, `WITH ROLLUP/CUBE`, mixed `GROUP BY a, ROLLUP(b)`, `grouping()`, `grouping_id()` | supported | |
| GROUP BY ALL | supported | |
| ORDER BY column / ordinal / alias / expression, NULLS FIRST/LAST | supported | NULLs first ascending, last descending (Spark default) |
| LIMIT / OFFSET / FETCH FIRST | supported | LIMIT and OFFSET accept constant expressions (`LIMIT 1 + 1`, `LIMIT cast('3' as int)`); non-constant is an error |
| Window functions: row_number, rank, dense_rank, ntile, percent_rank, cume_dist, lag, lead, first/last/nth_value, aggregates | supported | ranking columns are BIGINT |
| Window frames ROWS / RANGE with numeric or INTERVAL offsets, named windows `WINDOW w AS (...)`, `OVER (w ...)` | supported | |
| `GROUPS` frames | supported | frame measured in peer groups (not in Spark itself, which has no GROUPS frames) |
| Window query without outer ORDER BY | partial | rows come out in the order of the last window (partition keys, then its ORDER BY). Spark's order is unspecified; do not depend on it |
| QUALIFY | supported | |
| PIVOT / UNPIVOT | supported | |
| LATERAL VIEW explode / posexplode / explode_outer / posexplode_outer, `explode(map)`, `inline`, `inline_outer`, `stack`, `json_tuple` | supported | also as select-list generators; the LATERAL VIEW column alias list is optional |
| TABLESAMPLE `(n ROWS)`, `(p PERCENT)`, `(BUCKET x OUT OF y)`, `REPEATABLE (seed)` | supported | `n ROWS` is a LIMIT as in Spark. PERCENT / BUCKET keep rows by a seeded hash of the row position: deterministic with REPEATABLE (same seed, same rows), but not the same rows Spark would pick |
| CLUSTER BY / SORT BY / DISTRIBUTE BY | supported | CLUSTER BY and SORT BY are an ORDER BY (one partition, so the sort is global); DISTRIBUTE BY is parsed and ignored |
| Query hints (`/*+ BROADCAST(t) */`) | partial | parsed; only some influence the plan |
| `EXPLAIN [EXTENDED / FORMATTED / COST / CODEGEN]` | partial | `== Physical Plan ==` with Spark-shaped operator names nested by `+- `, derived from the parsed statement (scan, filter, join, aggregate, window, project, sort, limit); no exchanges, no expression ids, EXTENDED repeats the same tree for the logical sections |
| `SHOW TABLES`, `DESCRIBE t` | partial | KORE's own output shape (table_name; column_name, data_type, rows) |
| `USE db`, `SET key=value` | accepted, no effect | one catalog, no session configuration; `SET k=v` echoes `(key, value)` through `query` |
| `SHOW COLUMNS IN`, `ANALYZE TABLE` options | unsupported | `ANALYZE TABLE t` works |

## Statements (`execute_dml`)

| Statement | Status | Notes |
|---|---|---|
| `INSERT INTO [TABLE] t VALUES (...), (...)` / `SELECT ...` / `(col list)` | supported | values run through the normal expression engine; `''` escapes work; type mismatches (1.5 into BIGINT, text into BIGINT) are errors; unlisted columns get NULL |
| `INSERT OVERWRITE [TABLE] t ...` | supported | |
| `UPDATE t SET c = expr[, ...] [WHERE ...]` | supported | expressions may refer to the row; NULL predicate leaves the row alone |
| `DELETE FROM t [WHERE ...]` | supported | rows whose predicate is NULL are kept; schema is kept when all rows go |
| `TRUNCATE TABLE t` | supported | |
| `CREATE [OR REPLACE] [TEMP[ORARY]] TABLE [IF NOT EXISTS] t AS SELECT`, `CREATE TABLE t (cols)` | supported | column types map to BIGINT/DOUBLE/STRING/BOOLEAN |
| `CREATE [OR REPLACE] [TEMP[ORARY]] VIEW [IF NOT EXISTS] v AS SELECT` | supported | view text is stored and run on use |
| `DROP TABLE|VIEW [IF EXISTS]` | supported | dropping a missing object without IF EXISTS is an error |
| `MERGE INTO`, `COPY`, `LOAD DATA`, `CREATE TABLE ... STORED AS PARQUET`, `COPY ... TO` | supported (KORE-specific) | not Spark syntax |
| `ALTER TABLE t ADD COLUMN[S] (c type, ..)`, `RENAME TO`, `RENAME COLUMN a TO b`, `DROP COLUMN[S]` | supported | new columns are NULL; other ALTER actions are errors |
| `CREATE INDEX`, transactions | unsupported | error |

## Functions

| Group | Status | Notes |
|---|---|---|
| Aggregates: count, sum, avg, min, max, stddev/variance (samp/pop), median, percentile(_approx), mode, first/last, any_value, max_by/min_by, count_if, bool_and/or, every, corr, covar_*, skewness, kurtosis, approx_count_distinct, collect_list/set, string_agg/listagg, DISTINCT, FILTER (WHERE) | supported | integer SUM/MIN/MAX stay BIGINT and are exact beyond 2^53 |
| `bit_and`, `bit_or`, `bit_xor`, `regr_count/avgx/avgy/r2/slope/intercept/sxx/syy/sxy`, `histogram_numeric(x, nb)` | supported | `histogram_numeric` uses the Hive/Spark online algorithm and returns `array<struct<x,y>>` with DOUBLE `x` (Spark 4 keeps the input type for `x`) |
| Strings: upper/lower, trim family, substr, concat(_ws), replace, lpad/rpad, repeat, initcap, translate, split, split_part, locate/instr, left/right, ascii/chr, levenshtein, base64/hex/md5/sha1/sha2/crc32, format_string/printf, format_number | supported | `format_number` rounds HALF_EVEN as Spark documents; `%e` prints Java style (`1.234568e+04`) |
| `soundex`, `hash`, `xxhash64` | supported | bit-exact with Spark for strings, doubles, booleans, arrays, structs and integer literals. Spark hashes INT and BIGINT differently and values carry no INT/BIGINT distinction here: integer literals in INT range and `CAST(.. AS INT)` hash as INT, every other integer (columns included) as BIGINT; a decimal literal such as `2.5` hashes from its unscaled value as in Spark; `hash(map)` is an error as in Spark |
| `sentences`, `iff`, `gcd` | unsupported | error (`iff` and `gcd` are not Spark functions) |
| Regex: regexp_replace, regexp_extract, regexp_extract_all, regexp_like/count/instr/substr, RLIKE | supported | Rust regex syntax (no look-around or back-references) |
| Math, bitwise, conv, bin, width_bucket, round/bround, pmod, try_* | supported | integer division by zero gives NULL |
| Conditional: CASE, IF, coalesce, nvl, nvl2, ifnull, nullif, greatest, least, decode | supported | |
| CAST / TRY_CAST to int, bigint, double, string, boolean, date, timestamp, decimal(p,s) | supported | float to string follows Spark (`1.0E8`); out-of-range casts follow the non-ANSI rules |
| Dates and timestamps: date_add/sub, add_months, last_day, next_day, datediff, months_between, date_trunc, trunc, year..second, dayofweek, weekofyear, quarter, date_format, to_date, to_timestamp, make_date, make_timestamp, unix_timestamp, from_unixtime, unix_millis/micros/seconds, extract, date_part, timestampadd/diff, sequence over dates | supported | session time zone is UTC; `current_timezone()` returns UTC |
| `date +/- n` (days), `date + INTERVAL ..` | supported | |
| `date - date`, `timestamp - timestamp` | unsupported | Spark returns an INTERVAL value, which does not exist here: KORE raises an error (use `datediff` / `unix_timestamp`). It never returns an integer, which would not be Spark's answer |
| `date '2024-02-30'`, `timestamp '2024-13-01 ..'` | error | as in Spark the malformed typed literal is rejected when the statement is parsed; `CAST('2024-02-30' AS DATE)` and `to_date('2024-02-30')` are NULL (Spark's non-ANSI default) |
| `from_utc_timestamp`, `to_utc_timestamp` | supported with a built-in zone table | UTC / GMT / fixed offsets (`+05:30`, `UTC+2`) and common region names with their current rules (US 2007+, EU 1996+, Australia/Sydney 2008+, fixed-offset zones such as Asia/Kolkata, Asia/Tokyo from the year their offset last changed). No tz database is bundled: an unknown name, or a year outside a zone's supported range, is an error. Overlaps resolve to the earlier instant and gaps shift forward, as in Spark |
| `window(ts, '10 minutes' [, slide [, start]])` | partial | tumbling windows (slide equal to the duration) returning `struct<start, end>`, usable in `GROUP BY window(..)` with `window.start` / `window.end` in the select list; sliding windows and month/year durations are errors |
| Comparing DATE, TIMESTAMP and ISO strings (`date '2024-03-15' = timestamp '2024-03-15 00:00:00'`, `ts > '2024-03-15'`) | supported | follows Spark: a date is midnight when compared with a timestamp, a string operand is read as the other side's type. Values are plain strings, so the rule is applied when the two texts differ in length and both parse as ISO dates / timestamps; two ordinary string columns that happen to hold such values compare the same way (Spark would compare them as strings). `date '2024-03-15' = '2024-03-15 10:00:00'` is false here (Spark casts the string to DATE and says true) |
| `timestamp +/- INTERVAL`, `date_trunc`, `trunc`, `CAST(date AS TIMESTAMP)`, `CAST(ts AS DATE)` | supported | tested against Spark's results |
| Arrays: array(), size, element_at, `arr[i]`, array_contains/position/join/sort/distinct/union/intersect/except/max/min/remove/compact/append/prepend/repeat, slice, flatten, reverse, sequence, split, sort_array, collect_list/set | supported | |
| Higher-order functions with lambdas `x -> ..`, `(x, i) -> ..`: transform, filter, exists, forall, aggregate/reduce, zip_with, array_sort(comparator), map_filter, transform_keys/values, map_zip_with | supported | lambda bodies may use any scalar expression and columns of the row |
| MAP: `map(k, v, ..)`, `m[k]`, element_at, size, map_keys/values/entries, map_contains_key, map_from_arrays/entries, map_concat, str_to_map | supported | duplicate keys: last wins; NULL key is an error; `CAST(.. AS MAP<..>)` unsupported |
| STRUCT: `struct()`, `named_struct()`, `s.field`, `s.a.b`, `f(..).field` | supported | `struct(col)` takes the column name, otherwise `col1, col2, ..`; field names match case-insensitively; an unknown field is an error. Stored as text like arrays and maps. `s.*` expansion is unsupported |
| JSON: get_json_object, json_array_length, json_tuple, to_json (arrays, maps, structs, scalars), from_json with `ARRAY<..>` / `MAP<..>` / `STRUCT<..>` / DDL (`'a INT, b STRING'`) schema | supported | `to_json` omits NULL struct fields (Spark default); `from_json` gives NULL for malformed or non-object input and for fields whose JSON type does not fit; `schema_of_json` is an error |
| UDFs registered from Rust (`register_udf`) | supported | |
| Unknown function names | error | never silently NULL |

## DOUBLE comparisons: NaN and -0.0

One rule everywhere, as in Spark and DuckDB:

* NaN = NaN is true, whatever the NaN's sign or payload.
* NaN is greater than every other value, including `+Infinity`.
* `-0.0 = 0.0`.
* NULL stays unknown.

It covers `= <> < <= > >= <=>`, BETWEEN, IN / NOT IN, the CASE operand, MIN / MAX, ORDER BY, GROUP BY, DISTINCT,
JOIN ON (equality and other conditions, ASOF included) and min/max statistics pruning
(`kore-sql/tests/nan_compare.rs`). One limit: `kore_store::rowgroups::matching_groups` (a library call that the SQL
engine does not make) still prunes float groups by statistics that leave NaN out.

## Known semantic differences (accepted, so be aware)

* There is no DECIMAL column type: a decimal is a double when that is exact at its scale, otherwise exact decimal text. Literals, `+ - *`, SUM / AVG and CAST are exact; DOUBLE columns stay IEEE. Columns declared DECIMAL in a Parquet file loaded with `kore_session_load_parquet` also ORDER BY as numbers (docs/reviews/DECIMAL_TYPE_PLAN.md lists where this is not yet carried).
* Date / timestamp / string comparisons are promoted by the shape of the text (see above), not by a declared column type.
* Window / unordered query output order is deterministic here and unspecified in Spark.
* `EXPLAIN` / `DESCRIBE` / `SHOW` output formats differ from Spark's.
* `INSERT` is stricter than Spark's non-ANSI mode: it will not narrow DOUBLE to BIGINT or parse text into numbers.

## Changes for users of older engine copies (NULL semantics)

Older copies of `kore-sql`, such as the one on `main-Digital-Life-AI`, differ from this engine in three ways. These are
bug fixes, and query results change when you move to this engine:

* **`COUNT(col)` output changes for columns that contain NULLs.** It counts only the non-NULL values of `col`. The
  older copy counted every row. `COUNT(*)` and `COUNT(1)` still count rows, including rows whose columns are all
  NULL. The same rule holds for `COUNT(DISTINCT col)` (NULL is not a value), for `COUNT` in `GROUP BY` and `HAVING`,
  and for `COUNT(col) OVER (...)`.
* An unknown function name is an error (`unknown function: <name>`) when the query is planned. It is no longer NULL on
  every row.
* A window function with no value returns NULL, never NaN. This covers `LAG` and `LEAD` past the edge of the partition
  without a default, and `SUM`, `AVG`, `MIN`, `MAX` or `FIRST_VALUE` over an empty frame. `COUNT` over an empty frame
  is 0.

On this branch these rules are pinned on every execution path and checked against SQLite by
`kore-sql/tests/null_semantics.rs` (`oracle_dump`, run by `tests/oracle/run_gate.sh`).

## How to extend the matrix

Add a case to `kore-sql/tests/sql_coverage2.rs` (`(sql, expected)` pairs, `ERR` for must-be-rejected) with an expected
value worked out by hand from Spark semantics, make it pass, and update the row here.
