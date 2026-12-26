# Speed round 5: strings, finance arrays, writes with nulls

## Baseline (head 0edf6654, 1M rows, `scripts/bench_py_round5.py`, interleaved medians of 5, ms; shared machine, noisy)
KORE / Parquet zstd (pyarrow). "arrow" = Arrow on both sides; the others give or take Python lists on the KORE side,
while Parquet always reads and writes Arrow.

| dataset | write | write arrow | to_arrow | 1 col | 1 col arrow | read_arrays | arrays (buffers) |
|---|---|---|---|---|---|---|---|
| strings | 2166 / 1253 | 2055 / 1253 | 240 / 212 | 51 / 37 | 15 / 37 | 2.2 / 3.5 | 1.7 / 3.5 |
| nulls | 368 / 462 | 842 / 462 | 30 / 44 | 155 / 27 | 16 / 27 | 18 / 35 | 13 / 35 |
| finance | 424 / 468 | 1457 / 468 | 32 / 43 | 35 / 12 | 30 / 12 | 63 / 39 | 48 / 39 |
| classic | 329 / 446 | 184 / 446 | 16 / 58 | 13 / 40 | 6 / 40 | 26 / 44 | 20 / 44 |

Where the time goes:
- strings write: `uuid` and `url` take 1.2 s each in the encoder, of which zstd level 3 is 0.58 s (pyarrow's codec at
  the same level: the floor while the bytes stay identical; Parquet uses level 1). The rest is the dictionary probe,
  serial and with SipHash, one `String` per row, and copies. Filling is 0.05-0.12 s per column, before any encoding.
- strings to_arrow: `url` alone is 219-259 ms, zstd decode of its 62 MB is 169; checksum, UTF-8 check and page faults
  of the output run one after the other.
- 1 column of strings: native 11-15 ms, the rest builds the Python list.
- finance: `price` alone is 25-33 ms, 18 of it zstd (8 MB of f64; Parquet decodes a dictionary column in 12). The
  copies into array.array start only when the slowest column is done, and hold the GIL.
- nulls write: lists with None are scanned several times (bools: a Python loop). from_arrow turns bool columns into
  Python lists (0.64 s each).

## Design (no format change, same bytes)
1. kore-store: encoder over borrowed string rows (offsets + bytes, no `String`); keyed fast hash; distinct values
   counted in parallel before a dictionary is merged; fewer copies; per-column checksums in the column tasks.
2. kore-ffi: additive `kore_encode_*` / `kore_encoded_*` exports: each column is encoded as soon as its data is
   there, then the parts go to the file without joining them first.
3. Reader: checksum next to the decompression, output pages touched in parallel, ASCII check in parallel.
4. Python: number columns decoded per column into prepared arrays; numpy (when installed) builds the lists;
   Arrow bool columns written zero-copy. `KORE_PY_R5=0` switches the Python side off.

## Exit tests (fixed before any code; two runs of the script, medians of 5; met = met in both runs)
- S1 strings to_arrow <= 1.00x Parquet.
- S2 strings write <= 1.00x Parquet, from lists and from Arrow.
- S3 strings 1 column <= 1.00x Parquet, as list and as Arrow.
- F1 finance read_arrays <= 1.00x Parquet (default and buffers=True). F2 finance to_arrow <= 1.00x.
- N1 nulls write <= 0.60x the round 3 path (baseline build with KORE_PY_R4=0, same run).
- N2 nulls 1 column as list <= 0.60x baseline; as Arrow <= 1.00x Parquet.
- A1 write from Arrow <= 1.00x Parquet on all four datasets.
- R1 no metric on any dataset above 1.05x baseline (metrics under 5 ms: + 1 ms).
- B1 SHA-256 of the written files equal between baseline and this branch: the four datasets (lists and Arrow input)
  and edge tables (nulls, unicode, empty strings, int64 beyond 2^53, NaN, NUL inside a value, one row, empty table,
  65,535 to 131,073 rows around the dictionary limits). Existing fixtures unchanged.
- T1 kore-store (with and without zstd), kore-ffi, kore-python, conformance-v2, validate_kore and header checks pass.

Not targeted, expected to stay slower than Parquet: 1 column of finance (`price` would need a dictionary encoding for
f64, i.e. a new encoding id) and 1 column of nulls as a Python list (a million Python objects against an Arrow buffer).
