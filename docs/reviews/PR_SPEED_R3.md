# Speed round 3: Arrow buffers, mmap, zero-copy write

## Profile (1M rows id/views/likes/title(5000 distinct), native lib, medians; machine noisy, so ranges)

Script: scripts/profile_r3.py (parts) and scripts/bench_py_round3.py (interleaved, medians of 7).

Baseline (Round 2 code, same run): write 321, read lists 171-210, to_arrow 104-115, read 1 column 20-26,
read_arrays 3 numeric 41-43, size 6,650 KB. Parquet zstd same run: write 227, to_arrow 44, 1 column 21,
read_arrays 28, size 8,963 KB.

Where the time goes (loaded run, so absolute values are about 1.5x the quiet ones):
- Write (583 total): Python+ctypes column fill 386 (of which title 283: Python dictionary build; each int column
  41-45, mostly list-to-array.array conversion), Rust write_table incl. result copy 120, disk 11.
  Rust already encodes columns in parallel (rayon in kore-store v3::write).
- to_arrow (123-170): Rust read_table 93 (about 75 of it decoding 1M title Strings in kore-store, which this round
  may not edit; numeric columns 6 each), export into buffers 40-75 (per-row Option unwrap, byte validity, strings
  exported serially after a separate size pass), pyarrow wrap about 0.
- 1 column (22-24): reading the whole file 7, copying the payload out of the envelope 3.4, zero-filling the output
  buffer 4.4, Rust decode 8 (CRC of the whole payload included), rest Python.

## Changes
1. Additive FFI: Arrow-layout bulk export (values, offsets+data, bit-packed validity, null count) and bulk import
   (strings from offsets+data+bitmap built in parallel in Rust, fixed-width from raw buffers + bitmap).
2. Python: to_arrow / read_arrays(arrow=...) use them; columns exported in threads (ctypes releases the GIL).
3. mmap the file and decode in place (no payload copy, no whole-file read into Python bytes); output buffers
   allocated without zero fill.
4. write_file accepts numpy arrays, pyarrow arrays and array.array without conversion; string columns of list
   input go through pyarrow (when importable) or one join/encode, dictionary left to the Rust writer.
5. KORE_PY_R3=0 switches all of it off (the Round 2 path); default return types unchanged.

## Exit tests (numbers fixed before code; 1M rows, interleaved medians of 7, same run, native lib)
- T1 write <= 220 ms (baseline 321; Parquet zstd 227).
- T2 to_arrow <= 80 ms (baseline 104-115; Parquet 44). Floor: kore-store String decode of the title column.
- T3 read 1 column <= 12 ms (baseline 20-26; Parquet 21).
- T4 read_arrays 3 numeric <= 25 ms (baseline 41-43; Parquet 28).
- T5 written bytes of the Rust writer identical to the Round 2 path (KORE_PY_R3=0) for the benchmark table and for
  nulls in every dtype, unicode, int64 beyond 2^53, extremes, NaN / -0.0, empty table, 1-row table;
  size stays 6,650 KB.
- T6 exact round trip through the new paths, and files written by them decode in pure Python (KORE_K3_READER=python,
  no library) and Java (conformance v2).
- T7 no regression: kore-python suite, kore-ffi, kore-store, conformance-v2, validate_kore all pass; export count
  62 + new, header regenerated and header test updated.

## Results (interleaved medians of 9, three runs; machine noisy: run 1 was loaded, run 2 quiet)

Quiet run (run 2), ms: KORE round 2 path -> round 3 path, Parquet zstd in the same run:
| | Round 2 | Round 3 | Parquet zstd |
|---|---|---|---|
| size KB | 6,650 | 6,650 | 8,963 |
| write | 289 | 249 | 245 |
| to_arrow | 96 | 70 | 59 |
| read 1 column | 21.5 | 10.9 | 21.8 |
| read_arrays 3 numeric | 44 | 29 | 31 |
| read lists | 171 | 150 | 2,088 (to_pydict) |
Runs 1 and 3 (round 3): write 392 / 278, to_arrow 93 / 76, 1 column 18.8 / 13.3, read_arrays 49 / 33 (Parquet 434 / 346, 96 / 62, 40 / 24, 47 / 32).

- T1 write <= 220: MISSED (249-392; 0.85-0.9x of round 2). Floor: a million small Strings are built and freed in Rust
  (kore-store's DataBlock holds Vec<Option<String>>; about 60 ms to build in parallel + 30 to free, heap-bound on
  Windows) and three list-to-array.array conversions (about 30 ms each, GIL-bound). Zero-copy inputs (numpy /
  pyarrow) skip the conversions.
- T2 to_arrow <= 80: met on quiet runs (70, 76), missed when loaded (93). Parquet 59-62: still about 15% slower,
  because kore-store decodes the title column into 1M Strings (about 60 ms) before the export.
- T3 1 column <= 12: met on the quiet run (10.9), missed on two others (13.3, 18.8).
- T4 read_arrays <= 25: MISSED (29-49). Floor: one 8 MB array.array allocation and copy per column (about 4 ms each)
  because the default return type stays array.array; read_arrays(buffers=True) returns pyarrow arrays instead.
- T5 met: written bytes identical to the round 2 path for 15 tables (all dtypes with nulls, unicode, int64 beyond
  2^53, extremes, NaN payload / -0.0, empty, 1 row, NUL inside a string, non-str values, 70k-row mixed table) and the
  benchmark file; size 6,650 KB. T6 met: values identical through block / Arrow / dictionary Arrow / arrays paths,
  pure-Python decode of round 3 files, Java and Rust via conformance-v2.
- T7: kore-python 271 passed / 2 skipped, kore-ffi 11 passed (68 exports), conformance-v2 all runners exit 0,
  validate_kore 15/15. kore-store tests NOT re-run: free disk fell below the 15 GB rule during the round (kore-store
  is untouched).

## Notes
- from_arrow null strings: pre-existing bug on origin/fileformat (str(None) written as text "None"); fixed, nulls stay null.
- New: to_arrow(..., dictionary=True), read_arrays(..., buffers=True), KORE_PY_R3=0 switch.
