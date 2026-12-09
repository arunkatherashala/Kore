# Python KoreSession: load once, query many, every row, real types

Branch `engine-ffi-session`, from master-kore-engine 082153b3.

## Why

The owner checks real data by running the same SQL in Spark, DuckDB and KORE.
Today KORE is driven through `kore-self.exe arun` (JSON-RPC): one new process per
call, a text table with numbers printed to 4 decimals, and at most 100 rows.
That cannot be compared value by value with DuckDB or Spark.

Goal: a Python `KoreSession` (ctypes over `kore_ffi.dll`) that loads tables
once, runs many queries, and returns every row with real Python types.

## Scope

Only `kore-ffi` (Rust + `bindings/python/kore.py`) and docs. Existing FFI
functions keep their signature and behaviour; anything new is added next to them.
`kore-sql` / `kore-core` are not changed.

Starting point (checked before any change): `kore.py` already has a
`KoreSession` with `load_csv`, `load_table`, `register_block`, `query`,
`row_count`, `close` and a context manager. Its `query` uses
`kore_session_query`, which returns JSON with no row limit and full float
precision (serde_json shortest round-trip), but the keys of every row are
sorted alphabetically (the SELECT order is lost), qualified names collapse
(`a.x` and `b.x` both become `x`), NaN/Inf become `null`, and errors are a
generic `RuntimeError`. `load_parquet` / `load_kore` exist in the DLL but not in
Python. `kore_session_load_csv` uses kore-ffi's own line-based CSV loader, which
does not handle quoted line breaks (the kore-io `CsvReader` from CSV P0 does).

## Planned API

- `load_csv(name, path)`, `load_parquet(name, path)`, `load_kore(name, path)`
- `query(sql)` -> list of dicts in SELECT column order, all rows; int, float,
  str, bool, None
- `query_columns(sql)` -> dict of column name -> list
- `close()`, `with KoreSession() as s:`
- `KoreError` (a `RuntimeError` subclass) carrying the engine's message

## Pass criteria (registered before implementation)

Data: the synthetic CSV from CSV P0 (550,000 rows x 25 columns, generator
`scripts/csv_p0/gen.py`, fixed seed; quoted commas, quoted line breaks, 30 short
rows, about 1% empty values). Session copy:
`C:/Users/skathera/AppData/Local/Temp/claude/7f7596edcdf0d251/75ecfc96-88bb-4174-9290-83105f566c76/scratchpad/csvp0/synth.csv`.
Two small dimension tables are built from it by the test script (category ->
group; region -> manager, with one region left out so the LEFT JOIN has
misses). DuckDB 1.4.3 reads the same files with `null_padding=true` (KORE pads
short rows with NULL; DuckDB would otherwise drop them).

- **F1 equality.** 7 queries, run through `KoreSession.query` and DuckDB in the
  same Python process, give the same rows (sorted both sides; same row count;
  text and ints exact, including type: an int must be a Python `int`; floats
  within 1e-6 relative, NULL = None both sides):
  1. `COUNT(*)`
  2. `IN` list + `GROUP BY` with COUNT / SUM(int) / AVG
  3. `GROUP BY SUBSTR(...)`
  4. `LIKE` filters with COUNT / SUM
  5. `LEFT JOIN` + `CASE`
  6. `LAG` window (`PARTITION BY ... ORDER BY ...`), which has NULLs
  7. a 3-table join with GROUP BY
- **F2 no row limit.** A query returning more than 100,000 rows (a projection of
  the synthetic table, 550,000 rows) returns every row, and those rows equal
  DuckDB's.
- **F3 types and errors.** `COUNT(*)` comes back as a Python `int`; a NULL cell
  is `None`; a bad query (unknown table / bad syntax) raises `KoreError` whose
  text contains the engine's message.
- **F4 no regressions.** `cargo test --offline --release -p kore-ffi` 0 failed;
  `cargo build --offline --release --workspace` succeeds.

## Numbers to record (no pass bar)

- Load time of the synthetic CSV: KORE `load_csv` vs DuckDB
  `CREATE TABLE ... AS SELECT * FROM read_csv(...)`.
- Per-query time measured in Python, data loaded once, 10 runs per query
  (min and median), KORE `query` vs DuckDB `execute(...).fetchall()`.

## Results

(filled in after implementation)
