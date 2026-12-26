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

## Results (two runs, medians of 5, ms: baseline -> round 5, Parquet zstd; run 1 / run 2)
| dataset | write (lists) | write (Arrow) | to_arrow | read_arrays | 1 col (list) | 1 col (Arrow) |
|---|---|---|---|---|---|---|
| strings | 1534 -> 612, 837 / 1615 -> 611, 686 | 1479 -> 520 / 1475 -> 526 | 144 -> 134, 148 / 141 -> 108, 151 | 1.2 -> 1.1, 2.4 / 1.0 -> 0.9, 2.1 | 27 -> 18, 28 / 21 -> 17, 22 | 8.1 -> 6.4 / 7.9 -> 6.6 |
| nulls | 227 -> 145, 243 / 215 -> 113, 259 | 455 -> 58 / 456 -> 52 | 17 -> 15, 32 / 14 -> 12, 26 | 7.6 -> 7.5, 21 / 7.9 -> 8.2, 19 | 90 -> 37, 17 / 88 -> 51, 15 | 8.9 -> 7.1 / 9.8 -> 7.8 |
| finance | 262 -> 160, 235 / 231 -> 145, 213 | 844 -> 67 / 872 -> 57 | 21 -> 21, 33 / 19 -> 17, 29 | 33 -> 26.9, 26.4 / 35 -> 22.3, 22.6 | 17 -> 17, 8 / 16 -> 15, 7 | 15 -> 14 / 14 -> 16 |
| classic | 252 -> 138, 252 / 199 -> 107, 237 | 140 -> 63 / 108 -> 49 | 13 -> 13, 43 / 13 -> 12, 38 | 25 -> 20, 30 / 19 -> 19, 27 | 8.4 -> 8.1, 25 / 7.0 -> 7.6, 26 | 5.1 -> 3.6 / 4.2 -> 3.9 |

Parquet has one write figure (from Arrow) and one 1-column figure; they apply to both columns. Sizes unchanged (KB,
KORE / Parquet): strings 37,748 / 36,863, nulls 4,110 / 5,982, finance 4,883 / 6,855, classic 6,650 / 8,963.
The machine was about 1.5x faster in these runs than for the baseline table above; compare within a run only.

- S1 met (0.90x / 0.71x). S2 met (lists 0.73x / 0.89x, Arrow 0.62x / 0.77x). S3 met (list 0.64x / 0.77x, Arrow 0.23x / 0.31x).
- F1 MISSED: default read_arrays 1.02x / 0.99x, a tie; buffers=True 0.73x / 0.86x. `price` is most of it.
- F2 met (0.64x / 0.59x). N1 met (0.43x / 0.35x). N2 met (0.41x / 0.57x baseline; Arrow 0.41x / 0.52x Parquet).
- A1 met (worst 0.77x).
- R1 MISSED: met in run 1; in run 2 three short reads were over the limit: nulls read_arrays(buffers) 5.5 -> 7.0,
  finance 1 column as Arrow 13.7 -> 16.1, classic 1 column 7.0 -> 7.6. None was over it in run 1 (0.98x, 0.90x,
  0.96x), so this looks like noise, but it is not shown to be.
- B1 met: same SHA-256 on the four datasets and 19 edge tables against the baseline build, both run.
- T1 met: kore-store 147 (43 without zstd), kore-ffi 14, kore-python 409 passed / 2 skipped (384 with KORE_PY_R5=0),
  conformance-v2 exit 0, validate_kore 15/15, header check (81 exports).

Tried and dropped: preparing only the array of the slowest column (no measurable gain).

Still slower than Parquet: 1 column of finance (about 2x) and of nulls as a list (2.2x-3.4x); whole tables as
Python lists (strings 3x, nulls 5x, finance 1.4x-1.7x) against Arrow output of Parquet; size of strings (+2.4 %).
Beating Parquet on `price` needs a dictionary encoding for f64 (new encoding id, refused by v1.9.0 readers).
The verify-race reproducer (kore-sql/tests/verify_race.rs) is not on this branch and was not run; no engine crate changed.
