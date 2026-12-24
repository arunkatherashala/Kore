# PR: kore-3 speed and size (Rust kore-store)

Status: profile done, exit tests registered, **no kore-store code changed yet**.

## Evidence (before)
Harness: `scripts/kore3_speed` (outside the product workspace, public API only). 1M rows, same column
shapes as `scripts/bench_formats.py` (own generator, so not the same bytes), 8 threads, median of 5,
in memory, shared machine (not idle). Two runs.

| | size KB | write ms | read ms | 1-col ms |
|---|---|---|---|---|
| Rust kore-store, auto codecs | 7,499 | 4,350 / 6,185 | 108 / 106 | 31 / 64 |

- The published kore-3 row (9,079 KB, 1,351 / 545 / 74 ms) is **not kore-store**. `kore_fileformat.py`
  encodes and decodes kore-3 in Python; with native loading blocked it writes the same size. It stores
  integers as Plain + zstd only. No change in kore-store can move that row until the binding calls it.
- Write: `encode_column` runs every transform through every stage; the hz stage costs 0.2-1.8 s per
  integer candidate and saves at most about 1% against zstd on this data (run 1).
- Size: random integers cost whole varint bytes; the entropy stage recovers only part of it.
- Read (run 1): title 82 ms, of which 67 ms is Dict decode (one String allocation per row, one thread);
  views 43 ms, of which 27 ms is hz decoding.
- Prototypes (run 1, in the harness, round trip asserted, no nulls and no CRC): bit packing in blocks
  of 4096: id 3 KB (0 KB with zstd), views 2,932 KB, likes 2,077 KB, title 1,636 KB; encode 6-42 ms per
  column; decode 2-5 ms per integer column, title 21 ms to strings.

## Planned changes
1. New additive transform ids for bit-packed integers, delta bit-packed integers and bit-packed dictionary codes.
2. Auto stage choice stops trying hz where zstd is available; explicit hz stays; hz files stay readable.
3. Parallel block decode, including strings.

## Exit tests (pre-registered, fixed)
- X1 Size: harness table at most 6,900 KB.
- X2 Write: harness median at most 200 ms.
- X3 Full read to `Str`: harness median at most 60 ms.
- X4 1-column read (`views`): harness median at most 12 ms.
- X5 Every existing fixture (old layouts and kore-3) decodes to the same digest as before.
- X6 Exact round trip: nulls, all-null, unicode, integers beyond 2^53, i64 min/max, 0 rows, plus a
  seeded randomized test comparing the values from the new and old transforms.
- X7 Unknown transform or stage ids, truncated and damaged new payloads are refused with an error.
- X8 Spec updated and one conformance fixture per new encoding.
- X9 kore-store tests (with and without zstd) and `tests/conformance-v2/run_all.py` pass.
- X2-X4 are judged on the median of three harness runs; all three are reported.

## Known conflict to settle first
The spec requires byte-identical Rust and Python envelopes, and an older Python reader refuses new
transform ids. The Python side must gain the new ids before a Rust writer emits them by default.
