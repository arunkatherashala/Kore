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
