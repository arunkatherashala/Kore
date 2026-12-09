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

### What changed

FFI (`kore-ffi/src/lib.rs`, `kore-ffi/include/kore.h`), all additive; every
existing function keeps its signature and behaviour:

- `kore_session_query_columns(sess, sql) -> char*`: column-major JSON
  `{"names":[..],"types":["int64"|"float64"|"bool"|"str"],"num_rows":N,"columns":[[..],..]}`.
  SELECT order and the engine's own names. No row limit. Ints are JSON integers.
  Finite floats use serde_json's shortest round-trip form, so `float(text)`
  gives back the same f64 bit for bit. NaN and +-inf are written as `NaN` /
  `Infinity` / `-Infinity`, which Python's `json` reads. NULL is `null`.
- `kore_session_query_num_rows(sess, sql) -> int64`: runs the query and returns
  only the row count. This times the engine without marshalling.
- `kore_session_load_csv_rfc(sess, table, path, strict) -> int64`: loads with the
  kore-io `CsvReader` from CSV P0 (RFC 4180, quoted line breaks, malformed-row
  report) and returns the malformed-row count. `strict` makes a malformed row an
  error. The old `kore_session_load_csv` (line-based) is unchanged.
- The header now also declares `kore_session_load_kore/save_kore/load_parquet`,
  which were already in the DLL.

Python (`kore-ffi/bindings/python/kore.py`):

- `KoreSession.load_csv(name, path, *, strict=False, reader="rfc")` returns the
  malformed-row count. `reader="line"` uses the old loader.
- `load_parquet(name, path)`, `load_kore(name, path)`, `save_kore(name, path)`.
- `query(sql)` returns a list of dicts, keys in SELECT order.
  `query_rows(sql)` returns a list of tuples. `query_columns(sql)` returns a dict
  of name -> list. `execute(sql)` returns a `KoreResult` with `.names`,
  `.engine_names`, `.types`, `.columns`, `.num_rows`.
  `query_num_rows(sql)` returns only the row count. `query_json(sql)` is the old
  row-JSON path (`kore_session_query`, keys sorted).
- Column names: the engine names columns `table.col`, and the qualifier is
  dropped (`synth.id` -> `id`) unless that would make two names equal. In that
  case the full name is kept, with a `_2` suffix if it is still a duplicate.
- `KoreError(RuntimeError)`: `.engine_message` is the engine's text and `.sql`
  is the statement. Using a closed session raises `KoreError`.
- `close()` can be called twice; `with KoreSession() as s:` works.
- Types: Int64 -> `int` (COUNT is Int64), Float64 -> `float`, Bool -> `bool`,
  text -> `str`, NULL -> `None`. **Dates and timestamps are ISO text** in this
  engine (for example `'2019-08-02 17:01:25.000'`), so they come back as `str`.
  DuckDB returns `datetime` for the same column. Compare as text, or
  `CAST(... AS VARCHAR)` on the DuckDB side.

Check script, committed:
`kore-ffi/bindings/python/examples/py_session_check.py REPO SYNTH_CSV WORKDIR --runs 10`.
It builds the two dimension CSVs in WORKDIR. Rust tests were added to
`kore-ffi/src/lib.rs` (`session_ffi_tests`):
- 150,000-row result with order, types, NULLs, exact floats and quotes;
- non-finite float tokens;
- RFC CSV with a quoted line break, plus the short-row count and strict mode.

### F1 PASS: 7/7 equal to DuckDB

KORE `query_rows` vs DuckDB `fetchall()`, both sides sorted. Every cell's Python
type must match. Text and ints are exact; floats are within 1e-6 relative.

| query | rows | result |
|---|---|---|
| Q1 `COUNT(*)` | 1 | equal (550,000) |
| Q2 `status IN (...)` + GROUP BY category, COUNT / SUM(qty) / AVG(price) | 13 | equal |
| Q3 GROUP BY `SUBSTR(sku, 1, 6)`, COUNT / SUM | 101 | equal |
| Q4 `name LIKE 'Ann%' AND descr LIKE '%hotel%'`, COUNT / SUM / MIN | 1 | equal |
| Q5 LEFT JOIN dim_region + `CASE WHEN d.mgr IS NULL` | 5 | equal (East and NULL region -> 'none') |
| Q6 `LAG(amount) OVER (PARTITION BY region ORDER BY id)`, id < 5000 | 4,996 | equal, NULLs included |
| Q7 synth JOIN dim_cat JOIN dim_region, GROUP BY group, mgr | 12 | equal |

Load: KORE found 550,000 rows and 30 malformed (short) rows. DuckDB
(`null_padding=true`) also found 550,000 rows.

### F2 PASS: no row limit

`SELECT id, amount, rate, name, flag, qty FROM synth` returns 550,000 rows in
KORE and 550,000 in DuckDB, and every row is equal with the same types. The
result is 31 MB of JSON.

### F3 PASS: types and errors

- `COUNT(*)` is an `int` (550000).
- The first `LAG` value is `None`. `WHERE name IS NULL` gives a column that is
  all `None`.
- `flag` values are `bool`.
- `rate` for id 0 is bit-equal to DuckDB (`0.8488187416311165`).
- Each bad query raises `KoreError` (also a `RuntimeError`) with the engine's
  message:
  - `SELECT x FROM no_such_table` -> `invalid argument: unknown table: no_such_table`
  - `SELEC 1 FROM synth` -> `invalid argument: expected Select, got Ident("SELEC")`
  - `SELECT no_such_col FROM synth` -> `invalid argument: column not found: no_such_col; available columns: synth.id, ...`

### F4: kore-ffi PASS; workspace build FAIL, in crates this change does not touch

- `cargo test --offline --release -p kore-ffi`: 5 passed, 0 failed (2 existing
  tests + 3 new ones).
- `python -I kore.py` (the bindings' own smoke test) passes.
- `cargo build --offline --release --workspace --keep-going` fails in 4 places:
  - `axum-server` 0.6.0, the registry dependency of `kore-api` (trait bound
    `BodyData: Buf`);
  - `kore-vectors` (`rand` crate not declared; invalid `&&f32` cast);
  - `kore-streaming`;
  - `kore-rl`.
  This change only touches `kore-ffi`, and no workspace crate depends on
  `kore-ffi`, so these failures come from the starting code 082153b3, not from
  this branch. `kore-pyo3` also needs `PYO3_PYTHON` set to a Python
  interpreter to build. The criterion as written ("workspace builds") is
  **not met**; it was not met before this change either.

### Numbers

Synthetic CSV, 550,000 x 25, 138 MB, plus two small dimension CSVs. Python 3
(miniconda, `-I`), DuckDB 1.4.3, same process. Each query had 1 warm-up run and
then 10 timed runs. This is a shared machine: another build was running at the
same time, so the medians are noisy and the minimums are the better guide.

Load, once: KORE `load_csv` 1,298 ms. DuckDB `CREATE TABLE AS read_csv` 974 ms.

Per query, in ms. "KORE query" is the full `query_rows` call. "engine" is
`query_num_rows` (no marshalling). "+JSON" is the FFI call that runs the query
and builds the JSON. "py parse" is `json.loads` plus building the tuples.

| query | KORE query min / med | engine med | engine+JSON med | py parse med | DuckDB min / med |
|---|---|---|---|---|---|
| Q1 count | 1.6 / 3.6 | 2.7 | 8.8 | 0.1 | 0.7 / 0.8 |
| Q2 IN + group | 13.9 / 30.4 | 25.4 | 26.3 | 0.1 | 10.5 / 11.5 |
| Q3 group SUBSTR | 289 / 507 | 508 | 497 | 0.1 | 8.0 / 13.2 |
| Q4 LIKE | 36 / 71 | 72 | 83 | 0.1 | 6.6 / 8.0 |
| Q5 LEFT JOIN + CASE | 240 / 301 | 304 | 297 | 0.1 | 11.9 / 12.8 |
| Q6 LAG (4,996 rows) | 7.4 / 11.1 | 9.0 | 10.3 | 2.2 | 5.2 / 5.5 |
| Q7 3-table join | 520 / 671 | 755 | 637 | 0.1 | 19.5 / 24.3 |
| F2 550,000 rows x 6 | 814 / 935 | 16 | 129 | 735 | 461 / 511 |

How to read this:
- For small results, marshalling is negligible (0.1 ms), and the time is the
  engine's. KORE is 20-60x slower than DuckDB on Q3, Q5 and Q7. That is engine
  work (kore-sql), which is out of scope here.
- For the 550,000-row result, the engine takes 16 ms. The Rust JSON build adds
  about 110 ms. Python `json.loads` plus building tuples takes about 735 ms, and
  that dominates.

### Limits

- Results travel as JSON text. That is exact for ints and floats (round-trip
  form), but large results cost about 1.3 us per cell in Python. A binary
  column transfer (Arrow or raw buffers) would remove most of that and is the
  next step if large extracts matter.
- The result is built fully in memory three times at peak: the engine block,
  the JSON string, and the Python objects. For 31 MB of JSON that is fine, but
  tens of millions of rows will be heavy.
- Dates and timestamps are text, and Decimal does not exist: CSV decimals load
  as Float64, while Spark/DuckDB may use DECIMAL. Ints larger than i64 are not
  representable.
- The column name shown is the engine's name with its qualifier dropped.
  Expression columns without an alias carry whatever name the engine gives
  them, which may differ from DuckDB's, so use aliases when comparing by name.
- The default CSV reader is now the kore-io RFC reader. Old behaviour is
  available with `load_csv(..., reader="line")`. On this file the old loader
  reads 550,060 rows instead of 550,000, because quoted line breaks start new
  rows.
- One session is not thread-safe: use one session per thread. The error text
  lives in thread-local storage and is read on the calling thread.

## How to use (Windows)

1. Build the DLL (own target dir, offline, release):

   ```
   cd C:\Users\skathera\kw\eng-push
   set CARGO_TARGET_DIR=C:\Users\skathera\kw\target-eng-push
   cargo build --offline --release -p kore-ffi
   ```

   In Git Bash, the same build is:
   `CARGO_TARGET_DIR=C:/Users/skathera/kw/target-eng-push cargo build --offline --release -p kore-ffi`.
   Output: `C:\Users\skathera\kw\target-eng-push\release\kore_ffi.dll`. Copy it
   elsewhere if a later build must not replace it while it is in use.

2. Point Python at the DLL with KORE_LIB (cmd: `set`, PowerShell: `$env:`):

   ```
   set KORE_LIB=C:\Users\skathera\kw\target-eng-push\release\kore_ffi.dll
   $env:KORE_LIB = "C:\Users\skathera\kw\target-eng-push\release\kore_ffi.dll"
   ```

   Or, inside the script, set `os.environ["KORE_LIB"]` before `import kore`.

3. Make `kore.py` importable. With `python -I`, PYTHONPATH is ignored, so add
   it to `sys.path` in the script. Without `-I`, use
   `set PYTHONPATH=C:\Users\skathera\kw\eng-push\kore-ffi\bindings\python`.

4. Example (CSV + Parquet, one query, every row, typed):

   ```python
   import os, sys
   os.environ.setdefault("KORE_LIB", r"C:\Users\skathera\kw\target-eng-push\release\kore_ffi.dll")
   sys.path.insert(0, r"C:\Users\skathera\kw\eng-push\kore-ffi\bindings\python")
   import kore

   with kore.KoreSession() as s:
       bad = s.load_csv("synth", r"C:\data\synth.csv")        # malformed-row count
       s.load_parquet("w", r"C:\data\cat_weight.parquet")
       rows = s.query("SELECT s.category AS category, w.weight AS weight, COUNT(*) AS n "
                      "FROM synth s JOIN w ON s.category = w.category GROUP BY s.category, w.weight")
       print(bad, rows)    # [{'category': 'Books', 'weight': 1.5, 'n': 45592}, ...]
   ```

   Errors: `except kore.KoreError as e: print(e.engine_message)`. Column lists:
   `s.query_columns(sql)`. The `.kore` format: `s.save_kore("w", path)` /
   `s.load_kore("w2", path)`.

   Verified on the synthetic data (paths in the session scratchpad). Output:
   - `30`;
   - Books 1.5 45592, Pets None 45137, Toys 2.25 45485;
   - a `.kore` save/load round trip returned the same rows;
   - `ts_created` came back as `'2019-08-02 17:01:25.000'` and `code_zip` as `'79498'`;
   - `strict=True` raised `Parse error: CSV row 15464 (line 15467): 12 fields, expected 25`.

5. Run the full check:

   ```
   C:\Users\skathera\AppData\Local\miniconda3\python.exe -I kore-ffi\bindings\python\examples\py_session_check.py ^
       C:\Users\skathera\kw\eng-push <synth.csv> <workdir> --runs 10
   ```
