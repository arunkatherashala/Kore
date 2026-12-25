# Engine regressions, round 8: pre-registered exit tests

Written and committed before any fix. Synthetic data only. Reports came from a tester's build of 36d06039.

| # | Report |
|---|---|
| R1 | Parquet DATE columns read back as NULL (`count(*) .. where d is not null` = 0, expected 3) |
| R2 | an equi-join matches NULL = NULL (self join on `a.a = b.a and a.d = b.d`: 5 rows, expected 3) |
| R3 | a grouped subquery in FROM as a join input: `unknown table: pp` |
| R4 | `count(*)` comes back as a float (`5.0`) |

## Exit tests (fixed; not changed after measuring)

- X1 NULL-key matrix: inner / left / right / full / semi (EXISTS, IN) / anti (NOT EXISTS), one and two keys, NULL on
  the left, right and both sides, int / float / text / dictionary keys, `SELECT` rows and `COUNT(*)`, below and above
  the fast-path row threshold, default and reference (fast paths off) runs: 0 differences from a brute-force answer.
- X2 the same small cases replayed in SQLite (the existing oracle's second engine): 0 differences.
- X3 subquery join inputs: grouped, filtered, nested, aliased with and without AS, left side, right side, both sides,
  with ORDER BY / LIMIT inside, inner and left join: all run and equal the brute-force answer.
- X4 Parquet written by pyarrow, date32 and timestamp columns, with and without NULLs: `IS NOT NULL` / `IS NULL`
  counts, equality with a DATE literal and the text of each value are right on every reader, 3 rows and 5000 rows.
- X5 `COUNT(*)`, `COUNT(col)`, `COUNT(DISTINCT col)` are Int64 in the result block and JSON integers through the FFI,
  on empty, small and large inputs, plain / filtered / grouped / joined / over a subquery.
- X6 kore-sql, kore-join, kore-parquet, kore-coord, kore-mcp, kore-ffi tests: no failure that the base does not have.
- X7 the verify race reproducer passes 50 of 50 repeats.
- X8 golden digests unchanged (a changed golden is a stop, not an edit).
- X9 the 36d06039 fast paths still run for the shapes where they are right.

For R2 and R3 the culprit commit is named from a bisect with the same tests.
