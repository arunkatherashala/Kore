# Text storage: dictionary columns beyond 254 values

Branch `engine-text-storage`, from master-kore-engine 082153b3.

> On `engine-text-mem` (docs/TEXT_MEM.md) only the in-memory part of this work is taken. The .kore
> dtype 6 `StrDictWide` described below is NOT part of that branch: a dictionary of more than 254
> values is written there in the existing plain text encoding (dtype Str). dtype 6 waits for the
> `fileformat` branch and the owner's approval.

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

**Choice: always-u32 codes.** `ColumnData::StrDict { codes: Vec<u32>, dict: Vec<String> }`,
NULL = `u32::MAX` (`kore_core::DICT_NULL`).

Options weighed, by the size of the executor diff (another agent is editing
kore-sql/src/executor.rs):

- *Accessor methods* (`code_at(i) -> u32`, `dict()`): every site that destructures
  `ColumnData::StrDict { codes, dict }` and loops over `codes` (33 in executor.rs, about 200 in the
  workspace) would have to be rewritten into accessor calls: a large, non-mechanical diff.
- *Enum of u8/u16/u32 code vectors*: the same sites break, plus a 3-way match in every hot loop.
- *Always u32*: the pattern `ColumnData::StrDict { codes, dict }` and every loop over `codes` stay as
  they are; the compiler flags exactly the places that spelled the old width. The executor diff is
  token-level: `u8::MAX` -> `u32::MAX` (22 lines), `Vec<u8>`/`HashMap<&str, u8>`/`as u8` -> u32 in
  the two local dictionary builders (`small_dict`, `substr_dict_at`, which keep their own 250/254-value
  limits), one `&[u8]` -> `&[u32]` in the top-N key enum, and `merge_single_row` (nested-loop join,
  one row at a time) now emits a one-row `Str` instead of cloning the whole dictionary per row pair.
  Two small additions found by measurement: the vectorised SUBSTR projection maps a dictionary column
  once per entry (`kore_core::dict::dict_map_text`) instead of falling back to the row-by-row evaluator,
  and the selectivity sample uses `take_rows_compact` (below). executor.rs: 42 lines added, 38 removed.
  To re-apply on top of other executor work: replace `u8::MAX` by `u32::MAX` and fix what the compiler
  reports.

Cost of always-u32: 4 bytes per row instead of 1 for columns that already fit in u8 (about +3 bytes
x rows per such column; +1.6 MB per low-cardinality column of synth.csv). Still far below `Str`
(24-byte `Option<String>` plus a 16-32 byte heap block per row).

The Arrow-style `Str` layout (one byte buffer + offsets) is skipped: it would change the `Str` variant
that about 400 sites match as `Vec<Option<String>>`.

Places that depended on codes being below 255 (found by review, not by the compiler):

- `fusedagg.rs` direct group table (`code0 | code1 << 8`, 65,536 slots): `KeyPart::D` now carries
  "dictionary below 255 values"; wider dictionaries use the hashed group path.
- `kore-jit` Q1 fast path (one accumulator per code pair): only for dictionaries below 255 values.
- `DataBlock::concat` merged two dictionaries with linear `contains`/`position` (quadratic) and fell
  back to text past 255 values; it now merges with hash maps and keeps the dictionary.
- `ColumnData::append_value` still turns a dictionary column into `Str` past 255 values (its lookup is
  linear), as before.
- kore-parquet writer: a NULL code indexed the dictionary (panic on any NULL); now written as a NULL.

Places where a wide dictionary made per-query work proportional to the dictionary (found by measurement):

- `vecexpr.rs` `=`/`<`/... against a literal and LIKE on a dictionary built a full per-entry table for
  every 65,536-row window (9 x 100,000 LIKE tests for a 550,000-row column with 100,000 values). Now a
  lazy memo per window (`dict_map`): each distinct code met in the window is tested once.
- Row samples (`take_rows` of 64 rows in `fusedagg::try_fused`, the selectivity sample in executor.rs)
  cloned every dictionary whole: about 9 ms per query on synth.csv, even for `COUNT(*)`.
  `ColumnData::take_rows_compact` keeps only the entries the sampled rows use.
- `exprkey.rs` (SUBSTR as a join key) runs SUBSTR once per dictionary entry.

**Shared rule** (`kore_core::dict`): a text column of at least 65,536 rows is a dictionary when its
distinct values are at most 50% of its rows. The builder stops early when the first 65,536 rows of a
longer column are more than 90% distinct (ids, e-mails), so near-unique columns cost one probe.
Used by the CSV reader (`CsvReader::dict_max_percent(p)` overrides; 0 = off) and the Parquet reader
(Utf8 / LargeUtf8 columns; it never built dictionaries before).

**On disk (.kore, kore-store).** The original StrDict block (dtype 5: u16 dict count, u16 entry
lengths, u8 codes, 0xFF = NULL) is unchanged and still written when the dictionary has at most 254
values (byte-identical files). Larger dictionaries use a new dtype 6 `StrDictWide`: code width byte
(2 or 4), u32 dict count, u32 entry lengths, u16 or u32 little-endian codes (all-ones = NULL). Old
files read as before (`reads_old_u8_strdict_block` reads a hand-built old block); an older reader
rejects dtype 6 with "unknown dtype 6" rather than misreading it. The file VERSION stays 2.
Spill files (kore-sql/src/spill.rs, transient) store u32 codes.

Found on the way (kore-store, pre-existing): a plain `Str` column of more than 1000 rows with at most
254 distinct values was written as a dictionary block under the `Str` dtype, and read back as an empty
column. The writer now declares such a block as StrDict (reads back as a dictionary column, same
values), and the reader recovers old files of that shape
(`reads_old_str_column_holding_a_dictionary_block`).

## Results

Machine shared with other builds and agents: times are noisy; numbers below are medians of
interleaved runs. Build and tests: `CARGO_TARGET_DIR=C:/Users/skathera/kw/target-eng-text cargo ...
--offline --release`.

- **X1 PASS.** `cargo test --offline --release -p kore-core -p kore-io -p kore-sql -p kore-coord
  -p kore-parquet -p kore-store --no-fail-fast`: 48 test binaries, 505 passed, 0 failed, 8 ignored.
  (The last full run had one failure, a slicing bug in the new test `dict::tests::rule_and_encode`
  itself; after fixing that test line, `cargo test -p kore-core` gives 52 passed, 0 failed. No engine
  code changed after the full run.)
  Baseline on 082153b3, same command: 47 test binaries, 495 passed, 0 failed, 8 ignored.
  New tests: kore-core 2 (`dict::tests::rule_and_encode`, `str_dict_wide_codes_and_concat_merge`),
  kore-store 4 (old u8 block read, small dictionary still written byte-identical, wide u16/u32
  roundtrip, old Str-declared dictionary block recovered), kore-parquet 1 (wide dictionary roundtrip
  with NULLs), kore-sql 3 (`tests/text_storage.rs`).
  Existing tests changed: two assertions in `kore-io/tests/csv_p0_identity.rs` pinned the old limit
  (`city`, 400 distinct values, and `late`, about 1,000, "must be Str"); they now assert a dictionary.
  The identity check itself (every value equal to the old reader) is unchanged and passes. Mechanical
  `u8` -> `u32` code types in 15 kore-sql test files. Other workspace crates that use StrDict (29,
  with their tests) pass `cargo check --release --tests`; kore-api is excluded because its dependency
  axum-server 0.6.0 does not compile offline (unrelated, before and after).
- **X2 PASS.** `kore-sql/tests/text_storage.rs`: 5,000 distinct values over 60,000 rows and 70,000
  over 160,000 rows, about 1% NULLs, tables `t(id, k, kn, v)` and `d(k, label)` registered once with
  dictionary columns (u32 codes; `d.k` has its own dictionary) and once with plain `Str`. 39 queries
  compared cell by cell (all equal, at least 35 non-empty): `=`, `<>`, IN, NOT IN, LIKE, NOT LIKE,
  GROUP BY (one and two keys, SUBSTR, HAVING), COUNT(DISTINCT), MIN/MAX, ORDER BY (ASC/DESC, NULLS
  FIRST/LAST, multi-key), JOIN (dictionary-dictionary with different dictionaries, dictionary-plain,
  LEFT both ways, self join), window PARTITION BY (ROW_NUMBER, SUM/COUNT OVER, RANK), CAST (to BIGINT
  in SELECT/WHERE/GROUP BY, to VARCHAR), UPPER/LENGTH/COALESCE/DISTINCT. COUNT(DISTINCT k) is also
  checked against a HashSet. A CSV with 70,000 distinct values over 160,000 rows loads as a dictionary
  (CsvReader and COPY) and 5 queries equal the plain table.
- **X3 PASS.** `scripts/text_storage/duck_x3.py` against DuckDB 1.4.3 on synth.csv: all 4 results
  equal (q1 1 row, q2 5 rows, q3 1,001 rows, q4 1 row); also PASS on the baseline build.

synth.csv text columns after load (old rule: <= 254 values):

| column | distinct | before | after |
|---|---|---|---|
| code_zip | 99,583 | Str | StrDict |
| code_x | 901 | Str | StrDict |
| note / descr | 2,984 / 2,954 | Str | StrDict |
| city | 1,500 | Str | StrDict |
| code_state, name, category, status, region | 4-157 | StrDict | StrDict |
| sku, email (near-unique), ts_created, ts_updated | 420k-530k | Str | Str |

**Numbers** (`kore-sql/examples/text_storage_bench.rs`: one load, then each query 7 times; 4 base
and 4 new processes, alternated; peak = Windows process peak commit):

| metric | before (082153b3) | after | change |
|---|---|---|---|
| load ms (median of 4) | 2,004 | 1,627 | -19% |
| peak commit MB | 418 | 346 | -17% |
| q1 COUNT(*) ms p50 / min | 5.8 / 1.6 | 4.8 / 1.9 | same |
| q2 IN + GROUP BY city ms | 49.0 / 28.0 | 19.9 / 13.8 | about 2x faster |
| q3 GROUP BY SUBSTR(code_zip) ms | 475 / 396 | 592 / 429 | 8-25% slower |
| q4 LIKE descr ms | 27.3 / 15.1 | 13.1 / 11.2 | faster |

q3 goes through the general (row-at-a-time) GROUP BY evaluator in both builds; with the dictionary each
row's SUBSTR reads a dictionary entry at random instead of the row's own string.

**Dictionary rule** (`kore-io/examples/text_dict_rule.rs`, 3 loads per process; its peak holds two
loaded blocks, so it is higher than the table above; text MB = estimated heap of the text columns):

| rule | load ms p50 | text MB | peak MB | dictionary columns |
|---|---|---|---|---|
| no dictionaries (pct 0) | 1,643 | 332.9 | 984 | none |
| <= 12% (about 2^16 values here) | 1,639 | 160.4 | 617 | 9 (code_zip stays Str) |
| **<= 50% (chosen)** | 1,862 | 145.4 | 619 | 10 |
| <= 100% | 2,277 | 145.4 | 609 | 10 (same; the probe rejects sku/email) |

Choice: at most 50% of the rows. A dictionary saves memory at any ratio well below 100% (4 bytes per
row instead of about 40-56), and code_zip (18% distinct, 99,583 values) is a dictionary under 50% but
not under a 2^16 cap. 50% bounds the wasted build work for a column that is 50-90% distinct (it gives up
after n/2 distinct values), and the 90% probe on the first 65,536 rows rejects ids and e-mails at the
cost of hashing 65,536 values. Load-time differences between 12% and 50% are within the noise here.

Limits:
- u32 codes take 4 bytes per row also for columns that fit in u8 (before: 1 byte).
- GROUP BY on an expression over a wide dictionary through the general evaluator (q3) is somewhat slower.
- A .kore file with a dictionary of more than 254 values (dtype 6) cannot be read by builds before this
  branch ("unknown dtype 6").
- `append_value` (row-at-a-time INSERT) still turns a dictionary column into `Str` past 255 values.
- `small_dict` / `substr_dict_at` in executor.rs keep their own 250/254-value limits (unchanged).
- Arrow-style `Str` layout not done.

## Dates, timestamps and many-object scans (agg-v3)

- **Parquet dates and timestamps** (`DATE32`, `DATE64`, `TIMESTAMP` of any unit, INT96) are text in KORE. They now follow
  the same rule as text columns: at least `DICT_MIN_ROWS` rows with at most `dict_max_distinct` distinct values become
  a dictionary column, keyed on the integer value, so each distinct value is formatted once instead of once per row;
  near-unique timestamps give up after the first `DICT_MIN_ROWS` rows (as `dict_encode` does) and stay plain text.
  The text of every row is unchanged. Test: `kore-parquet` `test_dates_and_timestamps_become_dictionary_columns`.
- **Prefix scans** read objects one by one, so a column of many small objects arrived as plain text (each object is
  below `DICT_MIN_ROWS`) or as a mix that `DataBlock::concat` turns into plain text. The scan now applies the reader's
  rule to each text column of the concatenated table. Test: `kore-coord` `scan::tests::test_s9_small_objects_give_dictionary_columns`.
- Check on 98 Parquet objects, 22,369,746 rows, 9 columns (a date with about 9,000 values, a timestamp, two
  low-cardinality text columns, a near-unique key): load 48 s before, 16-28 s after (busy machine); copying the date
  column into a query 1,770 ms before, 34 ms after.
- Limit: a `.kore` file keeps a dictionary only up to 254 values (`kore-store` writer, docs/TEXT_MEM.md); larger
  dictionaries are written as plain text and read back as plain text.