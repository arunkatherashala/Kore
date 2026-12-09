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

(filled in after implementation)
