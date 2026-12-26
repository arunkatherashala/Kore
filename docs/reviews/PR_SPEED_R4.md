# Speed round 4: string columns as offsets + one buffer

## Baseline (head 025a575b, 1M rows per dataset, interleaved medians of 5, ms; shared machine, noisy)
Script: `scripts/bench_py_round4.py --profile`. KORE is the round 3 path, Parquet is zstd through pyarrow.

| dataset | to_arrow KORE / Parquet | read_arrays (numeric) | 1 column | read lists | write | size KB |
|---|---|---|---|---|---|---|
| classic | 90 / 68 | 46 / 44 | 18 / 38 | 230 | 371 / 421 | 6,650 / 8,963 |
| strings | 572 / 229 | 2.3 / 3.7 | 120 / 40 | 1,447 | 1,895 / 1,230 | 37,748 / 36,863 |
| nulls | 79 / 41 | 20 / 34 | 183 / 30 | 604 | 614 / 411 | 4,110 / 5,982 |
| finance | 117 / 47 | 71 / 47 | 39 / 13 | 329 | 423 / 399 | 4,883 / 6,855 |

Parts: Rust table read incl. free 39 / 438 / 37 / 67 (of which free 13 / 154 / 8 / 48); the rest of to_arrow is the
per-row export. Write: the dictionary build is not the top cost. Handing the columns to Rust is (197 / 686 / 511 /
290; a string column with nulls alone 470, pure Python), then the Rust encode (76 / 1,300 / 97 / 77).

## Design
1. The Arrow-layout decoder lives in kore-ffi (`src/arrow_read.rs`), not in kore-store: this round may not edit
   kore-store. It uses kore-store's public API for authentication and stages, and decodes the kore-3 transforms into
   values / offsets + one data buffer / validity bitmap. Anything it does not handle is refused and the caller uses
   `kore_read_table` as before.
2. Additive exports `kore_arrow_*`: read, shape, column pointers, take one column, free.
3. Python wraps the buffers with `pyarrow.foreign_buffer` (no copy; each column frees its own memory). List output
   uses the dictionary codes stored in the file. `KORE_PY_R4=0` switches all of it off.
4. Write: a list of strings with nulls goes through one pyarrow array. The Rust encoder is unchanged.

## Exit tests (fixed before the code was measured; same script, medians of 5, KORE and Parquet in the same run)
- T1 to_arrow <= 1.0x Parquet on classic, nulls and finance; <= 1.3x on strings.
- T2 read_arrays <= 1.0x Parquet on classic, nulls and finance.
- T3 read 1 column and read lists: not slower than round 3 on any dataset (<= 1.05x).
- T4 write of the nulls dataset <= 0.6x round 3; the other datasets <= 1.05x round 3.
- T5 written bytes identical with KORE_PY_R4=0 and =1 on all datasets and on edge tables (nulls, unicode, empty
  strings, int64 beyond 2^53, extremes, NaN, empty table, one row); old fixtures keep their digests.
- T6 both Rust decoders agree on every transform and stage, and on mutated payloads (same accept / refuse, same values).
- T7 kore-ffi, kore-store and kore-python suites, conformance-v2 and header check pass.

## Results (final of three runs, interleaved medians of 5, ms: round 3 -> round 4, Parquet zstd in the same run)
| dataset | to_arrow | read_arrays | read_arrays(buffers=True) | 1 column | read lists | write |
|---|---|---|---|---|---|---|
| classic | 105 -> 18, 74 | 44 -> 34, 46 | 41 -> 18 | 17 -> 13, 44 | 264 -> 131 | 386 -> 393, 496 |
| strings | 479 -> 216, 193 | 1.7 -> 1.7, 3.5 | 1.1 -> 1.4 | 117 -> 42, 34 | 1,391 -> 903 | 1,860 -> 1,664, 1,300 |
| nulls | 56 -> 26, 35 | 21 -> 16, 33 | 16 -> 11 | 167 -> 113, 32 | 604 -> 480 | 540 -> 335, 458 |
| finance | 84 -> 30, 52 | 64 -> 58, 42 | 59 -> 39 | 36 -> 37, 14 | 410 -> 359 | 384 -> 400, 482 |

Sizes unchanged. The two earlier runs are quoted where they disagree; the first was before the in-place f64 change.
- T1 met: 0.24x / 0.74x / 0.56x, strings 1.12x (all three runs met it).
- T2 MISSED: finance 1.38x (1.26x and 2.6x before). classic 0.73x here, but 1.13x in the second run. nulls met. The
  default returns array.array, whose fill (about 4 ms per 8 MB column, GIL-bound) is about half of the call.
- T3 met in this run (worst 1.02x); not stable: finance 1.17x (1 column) and 1.09x (lists) in run 1, nulls 1.07x
  (1 column) in run 2.
- T4 MISSED: nulls 0.62x (0.59x and 0.57x before). Others <= 1.04x here, finance 1.06x and 1.22x before; the write
  path of a table without null strings is not changed by this round.
- T5 met. T6 met: 8 transforms, 4 stages, mutated payloads.
- T7 met: kore-ffi 14, kore-store 40, kore-python 383 passed / 2 skipped (366 with KORE_PY_R4=0), MCP server 50 / 1
  skipped, conformance-v2 runners exit 0, validate_kore 15/15, header check (75 exports).

Still slower than Parquet: strings (to_arrow, 1 column, write), 1 column of nulls and finance (Python lists or
array.array output against Arrow), read_arrays of finance. The strings write is the Rust encoder in kore-store,
not touched here.

## Notes
- Regenerating kore.h moved the two kore_aggregate_* prototypes inside extern "C" (they were outside it: C++ callers
  could not link them).
- arrow_read.rs is a second decoder of the kore-3 transforms: a new transform must be added there too, or it falls back.
