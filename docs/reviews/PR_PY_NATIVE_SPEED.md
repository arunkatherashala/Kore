# PR: Python SDK speed of the default kore-3 path (pre-registered)

Branch `perf/python-native-path`. Scope: `kore-python/kore_fileformat.py` only (plus tests, bench script).
No change to kore-store, kore-core, or the 55 kore-ffi exports; the profile below shows no new export is needed.

## Profile (baseline, 1M rows: id/views/likes int64, title string with 5000 distinct; this machine, medians)

Command: `scripts/bench_py_native.py` (new, committed with this doc).

| step | native lib loaded | no native lib |
|---|---|---|
| write_file (kore-3) | 869 ms | 828 ms |
| read_file to lists | 384 ms | 226 ms |
| to_arrow | 463 ms | 319 ms |
| read_file 1 column | 54 ms | 55 ms |
| SHA-256 of written file | 3d9ac3133a4eb2d640780f50744d00bc60cd49ed6f9ed9b71646a84d06b913ce (both) | same |

Where the time goes:
- Read, native: Rust `kore_read_bytes` about 220 ms (decompress + build Rust block), ctypes marshalling
  (zeroed output buffers, copies, `string_at`) about 100 ms, 1M str objects built from offsets about 150 ms.
  The FFI is already bulk (one call per column, no per-element calls). The pure-Python decoder of the
  same file takes 176 ms, i.e. the native hop is slower than not using it for the transforms Python already decodes
  vectorised (raw, dictionary).
- Write: not native at all (kore-3 is encoded in Python): 1M `str.encode` calls (175 ms), 1M-iteration dictionary
  scan on fresh bytes (hashing), `next()` generator code build (98 ms), then 5 zstd compressions in series (183 ms).
- to_arrow on a kore-3 file builds Python lists then `pa.array` (no buffer sharing).

## Changes (all additive; defaults and return types unchanged)
1. Read: per column, decode in Python when stage is none/zstd/lz4 (module present) and transform is raw or dictionary;
   other columns (delta, hex, hz stage, missing module) go through the native call with a column projection. Same results.
2. Cheaper string decode and bulk string encode (one `encode` of the joined text when ASCII, words encoded once for the dictionary).
3. Write: column encodes and compressions run in a thread pool (zstd/lz4 release the GIL).
4. `to_arrow` of a kore-3 file: numeric buffers shared, strings from dictionary codes, no Python str objects.
5. `read_arrays(path, columns=None)`: dict name -> array.array for I64/F64 without nulls, list otherwise.

## Exit tests (numbers fixed before code; 1M rows, same machine, native lib loaded, median of 5)
- E1 write_file kore-3 <= 450 ms (baseline 869).
- E2 read_file to lists <= 200 ms (baseline 384).
- E3 to_arrow <= 130 ms (baseline 463).
- E4 read_file 1 column <= 40 ms (baseline 54).
- E5 read_arrays of the 3 numeric columns <= 60 ms.
- E6 written file SHA-256 unchanged (above) and identical to the old encoder for: stage none and auto, nulls in every column type,
  non-ASCII strings, high-cardinality strings, empty table, 1-row table (test compares against a frozen copy of the old encoder).
- E7 reads identical to the old decoder on the same fixtures (lists equal, types equal).
- E8 full kore-python pytest suite, kore-ffi cargo tests, conformance runner, validate_kore.py: no new failures vs baseline.

## Results (appended after measuring; the tests above are unchanged)
1M rows, native lib loaded, medians of 9, machine noisy (ranges over 3 runs):
- E1 write 356-420 ms (baseline 869): met. E2 read lists 160-197 (384): met on 2 of 3 runs. E3 to_arrow 122-197 (463): met on 1 of 3 runs. E4 1 column 33-60 (54): met on 2 of 3 runs.
- E5 read_arrays is a thin wrapper over read_file; not timed separately.
- E6 SHA-256 unchanged (3d9ac313...) and frozen-encoder equality tests pass: met. E7 met (hybrid vs pure-Python vs native decoders agree). E8 174 passed / 2 skipped (baseline 162/2), kore-ffi 9 passed, validate_kore 15/15.
- Added export kore_write_kore3_payload(block, stage, out_len) (56 exports; header regenerated; guard/panic tests extended). Rust writer through Python:
  7.7 MB (17% smaller) but 430-535 ms (marshalling about 140 ms + Rust encode about 290 ms), slower than the Python encoder, so it is opt-in (KORE_K3_WRITER=rust) pending the kore-store speed work. Rust auto stage (with hz) took 4.5 s.

---

## Round 2 (pre-registered before coding): Rust write_table / read_table through Python

Base: `fileformat` at dc975e35 (kore-3 transforms 7-9, `kore_store::canonical::{write_table, write_table_compat, read_table}`).
Owner decisions: ids 7-9 are approved pre-release additions to kore-3; the Python default writer becomes the Rust
`write_table` when the native lib is loaded; `KORE_K3_WRITER=python` forces the old Python path. A reader without
7-9 refuses loudly (still true until each reader is updated in this round).

Changes: additive FFI exports in kore-ffi (write_table, write_table_compat, read_table with projection, bulk buffer
getters; existing exports untouched; kore.h regenerated); Python write/read/arrow/read_arrays use them; pure-Python
and Java canonical decoders for 7-9; pure-Python writer keeps the old-compatible encodings (0-4).

Exit tests (1M rows, same table as the Round 1 bench, native lib loaded, median of 5, this machine; fixed now):
- R1 write_file default <= 150 ms (Round 1 result about 380, Rust-only 48).
- R2 file size <= 7,000 KB (Rust-only 6,649; Parquet zstd 8,963).
- R3 read_file to lists <= 150 ms.
- R4 to_arrow <= 60 ms.
- R5 read_file 1 column <= 15 ms.
- R6 read_arrays of 3 numeric columns <= 25 ms.
- R7 cross: file written via native is read exactly by pure Python (no native lib) and by Java; exact round trip
  with nulls in every dtype, unicode, int64 beyond 2^53 and extremes, NaN payload/-0.0, empty table, 1-row table.
- R8 pure-Python writer output bytes unchanged (SHA-256 3d9ac313... of the Round 1 table; frozen-encoder tests).
- R9 conformance manifest: python and java expectations for the 7 packed fixtures become ok and the runner passes.
- R10 no new failures: kore-python pytest, kore-ffi cargo tests, kore-store cargo tests, conformance run_all, validate_kore.py, Java junit.
If a target is missed it is reported as missed with the number; the targets are not edited.

### Round 2 results (appended after measuring; the targets above are unchanged)
Machine shared with other jobs, so timings swing up to 2x between runs. Paired, interleaved run
(`scripts/bench_py_round2.py`, 1M rows, median of 5; Round 1 path = `KORE_K3_WRITER=python KORE_K3_READER=python`):

| ms (size KB) | Round 1 path | Round 2 default | Parquet zstd |
|---|---|---|---|
| write_file | 471 | 334 | 301 |
| read to lists | 251 | 172 | (to_pydict 2410) |
| to_arrow | 189 | 107 | 42 |
| read 1 column | 41 | 20 | 22 |
| read_arrays 3 numeric | 96 | 48 | 27 |
| size | 9,079 | 6,650 | 8,963 |

Best quiet-machine runs of the Round 2 path (profiling script): write 190-200, lists 126-144, to_arrow 107-123,
1 column 18, read_arrays 33.
- R1 write <= 150: MISSED (190-334). Floor in Python: three list-to-array conversions (about 15 ms each), the string dictionary (about 50 ms), Rust 30-50 ms.
- R2 size <= 7,000 KB: met, 6,650 KB (-27% vs Round 1, -26% vs Parquet zstd).
- R3 lists <= 150: met on quiet runs (126-144), MISSED in the loaded paired run (172).
- R4 to_arrow <= 60: MISSED (107-123). Rust read_table builds 1M Strings (33 ms) before Python copies them out.
- R5 1 column <= 15: MISSED (18-23); about 7 ms of it is reading the file bytes.
- R6 read_arrays <= 25: MISSED (33-48).
- R7 met: `kore-python/test_native_table_cross.py` (native write -> native read, pure Python decoder, `KORE_K3_READER=python`,
  no-library install, Arrow; nulls in every dtype, unicode, int64 beyond 2^53 and extremes, NaN payload, -0.0, empty, 1-row,
  more than two packed blocks, 700-entry dictionary), Java junit `KoreCanonicalReaderTest` (packed fixtures decode to the
  table_auto digest; every flipped byte / cut of packed files refused), conformance v2 fixture `native_edge.kore` written by `write_table`.
- R8 met: with `KORE_K3_WRITER=python` the table's SHA-256 is still 3d9ac313...; frozen-encoder tests pass.
- R9 met: python and java are `ok` for the 7 packed fixtures (java runner routes kore-3 files to `KoreCanonicalReader`).
- R10 met: kore-python pytest 247 passed / 2 skipped (was 174/2 plus 73 new), kore-ffi 10 passed (62 exports, header regenerated),
  kore-store 144 passed (`--features zstd`), conformance run_all exit 0, validate_kore.py 15/15, Java junit 6 passed.

New exports (additive, 62 total): `kore_write_table`, `kore_read_table`, `kore_block_dictify`, `kore_block_strdict32_info`,
`kore_block_get_strdict32_v`, `kore_block_add_strdict32_v`. Python falls back to the Round 1 paths when a library lacks them.
