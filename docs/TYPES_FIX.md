# Type fidelity fix: CSV inference and Parquet bool/timestamp/date

Branch `engine-types`, from master-kore-engine 32ad2bdc.

## Bugs (confirmed on 32ad2bdc)

1. CSV (`kore-io` `infer_type` / `CsvReader`):
   - codes with leading zeros ("01", "23") are inferred as Int64, so "01" becomes 1
     and `WHERE code = '01'` matches 0 rows;
   - type is inferred from the first 1,000 rows only; a later text value ("XO" at
     row 1200 of a numeric column) silently becomes NULL.
2. Parquet (`kore-parquet` `build_kore_column`): BOOLEAN, TIMESTAMP and DATE columns
   fall to the `_` arm and come back as all-NULL strings. This affects the path
   reader, `from_bytes`, and `read_ranged` (all share `build_kore_column`).

## Planned fix

- CSV: `has_leading_zero(s)` (after an optional +/-, length > 1, starts with '0',
  next char is a digit; so "0" and "0.5" stay numeric). `infer_type` returns Str if
  any non-empty sample has a leading zero. If the sampled type is not Str and the
  sample is smaller than the column, re-infer from the full column. `read`,
  `from_bytes`, `read_bytes` share `read_from`, so all get it.
- Parquet: Boolean -> `ColumnData::Bool`. kore-core has no date/timestamp type, so
  timestamps become ISO-8601 UTC strings `YYYY-MM-DD HH:MM:SS[.ffffff]` (fraction
  only when non-zero, fixed width per unit so text ordering equals time ordering
  within a column) and DATE becomes `YYYY-MM-DD`. INT96 is decoded by the Arrow
  reader as Timestamp(ns) and is covered by the same arm. Only value decoding
  changes; no reader signatures change.

## Pre-registered criteria

- T1: "01" stays "01" (Str); `WHERE code='01'` count is correct (750 of 1,500 in
  the probe). "0" and "0.5" columns stay numeric.
- T2: a late text value is kept, not NULL: in the 1,500-row probe, `kind` row 1200
  is "XO" (column becomes Str) and the other rows keep their values.
- T3: Parquet bool/timestamp/date values equal the source values on synthetic
  files (millis, micros, nanos, with and without timezone, DATE, BOOLEAN with
  NULLs), for the path reader, `from_bytes`, and `read_ranged`. On the NYC taxi
  file (yellow_tripdata_2024-01.parquet), pickup MIN/MAX and
  `COUNT(*) WHERE tpep_pickup_datetime < '2024-01-02'` match an independent
  reference. pyarrow is not available (`python -I -c "import pyarrow"` fails), so
  the reference is derived in the test from the raw INT64 micros read through the
  low-level parquet API and decoded separately.
- T4: existing tests of kore-io, kore-parquet, kore-coord and kore-sql pass; TPC-H
  answers unchanged if a quick check exists.

## Results

Build: `cargo test --offline --release`, own target dir. All criteria met.

**Choice for timestamps:** kore-core has no date/timestamp type, so they are
ISO-8601 UTC text. Format: `YYYY-MM-DD HH:MM:SS`, plus `.fff` (millis), `.ffffff`
(micros) or `.fffffffff` (nanos, also INT96) only when the fraction is non-zero.
DATE (Date32) and Date64 become `YYYY-MM-DD`. BOOLEAN becomes `ColumnData::Bool`.
Also added: Int8/Int16/UInt8/UInt16/UInt32 become Int64 (before, they were also
all-NULL text).

- **T1 PASS.** `kore-io::tests::test_types_leading_zero_and_late_text_file_and_bytes`
  (probe through `read`, `from_bytes`, `read_bytes`): code is Str, row0 = "01",
  750 rows have "01"; "0" stays Int64 and "0.5" stays Float64.
  `kore-sql/tests/types_fix.rs::types_csv_leading_zero_and_late_text_via_sql`:
  `WHERE code = '01'` gives 750 and `'23'` gives 750 (before the fix: 0).
  `test_has_leading_zero` covers the edge cases ("0", "-0", "0.5", "0e5" are numeric;
  "01", "-01", "+01", "00.5" are codes).
- **T2 PASS.** Same probe: kind row 1200 = "XO", row 1199 = "1199", 0 NULLs.
  `test_types_late_float_and_late_leading_zero`: an integer column with "2.5" at row
  1100 becomes Float64 (not NULL); a "007" after the sample turns the column into Str.
  SQL: `kind WHERE id = 1200` = "XO", `kind IS NULL` = 0.
- **T3 PASS.**
  - Synthetic (`kore-parquet::tests::test_types_bool_timestamp_date_all_readers`):
    bool with NULL; ms/us(UTC)/ns/s(+05:30) timestamps, including negative
    (1969-12-31 23:59:59.500), 9999-12-31 and leap days; Date32. The path reader,
    `from_bytes` and `read_ranged` (full, and projected plus one row group) all
    give the exact expected values.
  - `test_types_int96_timestamp`: INT96 written with the low-level writer comes back
    as 1970-01-01 00:00:00 / NULL / 2024-01-01 00:57:55.123456000.
  - `test_types_text_order_equals_time_order`: text order equals time order. Every
    day from 1900 to 2099 checks against a separate year/month day-count decoder.
  - Taxi (`test_types_taxi_pickup_vs_raw_micros`; pyarrow not available). The
    reference is the raw INT64 read with the low-level parquet column reader
    (INT64, TIMESTAMP(MICROS, isAdjustedToUTC=false)) and decoded by the separate
    test decoder. Rows 2,964,624, 0 NULLs. MIN = 2002-12-31 22:59:39
    (1041375579000000 us). MAX = 2024-02-01 00:01:15 (1706745675000000 us).
    `< '2024-01-02'` count = 81,028 (reference 81,028). Every row-group-0 value from
    `read_ranged` decodes back to its raw micros.
  - SQL (`types_taxi_pickup_via_sql`): `MIN`/`MAX(tpep_pickup_datetime)` and
    `COUNT(*) WHERE tpep_pickup_datetime < '2024-01-02'` = 81,028 match the reference.
- **T4 PASS.** `cargo test -p kore-io -p kore-parquet -p kore-coord -p kore-sql`:
  411 passed, 0 failed, 7 ignored (already ignored before this change). This
  includes `sql_correctness.rs` (TPC-H regression shapes). There is no quick
  TPC-H answer check in-tree: benchmarks/tpch_honest is a Python harness with
  external data, and kore-tpch's Parquet path only writes and reads
  Int64/Double/UTF8/Bool. So TPC-H decoding is unchanged by construction and
  was not re-run.

Limits:
- Timestamps are text, not a native type. Date arithmetic and `EXTRACT` on them
  depend on the SQL layer's string-date handling.
- Values are printed in UTC (the stored instant). Local-time timestamps
  (isAdjustedToUTC=false, as in the taxi file) are printed as stored, with no
  shift.
- Years before 0000 or after 9999 do not sort correctly as text.
- Re-inference scans the whole column only when the sampled type is not Str. It
  costs one extra parse pass per numeric column for files with more than 1,000
  rows.
- A numeric column with one stray text value now becomes Str as a whole. That
  keeps the value, but numeric comparisons on that column become text
  comparisons.
- UInt64, decimal, time-of-day and nested types are still unhandled. They still
  come back as all-NULL text, as before.
