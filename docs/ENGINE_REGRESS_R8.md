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

## Findings

**None of R1-R4 reproduces on 36d06039**, neither through kore-sql nor through a release `kore_ffi.dll` built from that
commit, and neither 36d06039 nor 54a08c74 introduced any of them. The bisect ran the same four queries on synthetic
Parquet files through `kore_ffi.dll` builds:

| build | date | R1 `IS NOT NULL` (3) | R2 self join (3 rows) | R3 subquery join (1 row) |
|---|---|---|---|---|
| 2f68cd41 | 2026-08-07 | `0.0` | 5 rows | `unknown table: pp` |
| 68998015 (v1.8.0) | 2026-09-10 | `0.0` | 0 rows | `column not found: pp.k` |
| ddf2583a | 2026-10-03 | `0.0` | 0 rows | right |
| da7fe294 | 2026-12-09 | `0` | 0 rows | right |
| 54a08c74, 36d06039 | 2026-12-25 | `3` | 3 rows | right |

Only a build older than v1.8.0 gives the reported answers, and it gives all of them, with the same error text. The
likely cause is that the tester's process loaded an old library; which file it loaded was not checked here. R2 follows
from R1 there: every DATE reads as NULL and that engine matches NULL = NULL, so `a = 1, 1, 2` gives 4 + 1 = 5 rows.

What ended each one: R4 28ff8082 (from its message; its parent still answers `5.0`), R1 the Parquet date decoding of abb66ff1, R3 by ddf2583a, R2's
5 rows by 68998015.

**One real defect found by X5 and fixed**: a grouped COUNT with no groups, on the general path, came back as an empty
text column instead of Int64 (`general.rs` took the type from the values, and there were none). The default path was
right for the tested shapes; the values were never wrong.

The tests of X1 and X3-X5 are `kore-sql/tests/regress_r8.rs` (fixtures from `regress_r8/gen.py`).
