# Text storage: dictionary columns beyond 254 values

Branch `engine-text-storage`, from master-kore-engine 082153b3.

## Problem

`ColumnData::StrDict { codes: Vec<u8>, dict }` holds at most 254 distinct
values (255 is the NULL code). Columns such as account ids, security ids, zip
codes or city names have thousands of distinct values, so they fall back to
`ColumnData::Str` (`Vec<Option<String>>`): one heap allocation per value
(24-byte `Option<String>` plus the heap block), and hashing / comparing whole
strings in GROUP BY, JOIN and DISTINCT. The CSV reader (docs/CSV_P0.md) builds
StrDict only for at most 254 distinct values in a column of at least 65,536 rows;
the Parquet reader never builds StrDict.

Goal: cheaper text storage for such columns with identical query results.

## Pass criteria (registered before any engine change)

- **X1 no regressions.** Every existing test of kore-core, kore-io, kore-sql,
  kore-coord and kore-parquet passes with 0 failed (this includes
  sql_correctness, sql_p0, csv_p0, types_fix and the TPC-shaped tests). kore-store
  tests too, because the on-disk StrDict block is touched if the code width
  changes. Baseline counts are taken on 082153b3 with the same command.
- **X2 wide dictionaries, same answers.** A dictionary text column with more
  than 254 distinct values (5,000 and 70,000) loads as a dictionary and gives the
  same SQL answers as the same data in a plain `Str` column for: `=`, `IN`,
  `LIKE`, `GROUP BY`, `COUNT(DISTINCT)`, `MIN`/`MAX`, `ORDER BY`, `JOIN` on it,
  window `PARTITION BY`, and `CAST`. Data includes NULLs. Checked in a kore-sql
  test that loads the same rows twice (dictionary and plain) and compares every
  result table cell by cell.
- **X3 against DuckDB.** On the synthetic CSV
  (`C:/Users/skathera/AppData/Local/Temp/claude/7f7596edcdf0d251/75ecfc96-88bb-4174-9290-83105f566c76/scratchpad/csvp0/synth.csv`,
  550,000 rows, generator committed at `scripts/csv_p0/gen.py`) the results of
  these four queries equal DuckDB 1.4.3 (`read_csv(..., all_varchar=true,
  null_padding=true)`, empty = NULL):
  1. `SELECT COUNT(*) FROM t`
  2. IN + GROUP BY on a wide text column (`city`, 1,500 distinct):
     `SELECT city, COUNT(*) FROM t WHERE city IN (...) GROUP BY city ORDER BY city`
  3. GROUP BY SUBSTR on a wide text column (`code_zip`, about 99,600 distinct):
     `SELECT SUBSTR(code_zip, 1, 3) AS p, COUNT(*) FROM t GROUP BY p ORDER BY p`
  4. LIKE on a wide text column (`descr`, about 2,950 distinct):
     `SELECT COUNT(*) FROM t WHERE descr LIKE '%hotel%'`
- **Numbers (recorded, no target):** CSV load ms and process peak commit for
  synth.csv before and after, and the time of each of the 4 queries before and
  after.

A .kore file written before this change must still read: if the on-disk StrDict
block encodes the codes, the old encoding stays readable and a test reads a
block in the old encoding.

## Design

(to be filled after the change)

## Results

(to be filled after the change)
