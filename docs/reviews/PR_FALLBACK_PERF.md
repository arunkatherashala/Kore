# PR: pure-Python fallback performance (python-1 layout)

Scope: `kore-python/` only (kore_fileformat.py, tests, README). No format, layout or byte changes.

## Evidence (before)
Seeded 1M rows (id/views/likes/title), no native library, `layout='python-1'`:
write 3,687 ms, read 787 ms, 1-column read 762 ms (no column pruning).
`write_kore` path: 604 ms write / 14.7 ms for a 1-column read.

## Changes planned
1. `read_file(path, columns=[...])` on python-1 files decodes only the requested columns
   (the others are skipped by header offsets, never decompressed or decoded). API unchanged.
2. python-1 writer and reader hot paths use C-level primitives (map/join/struct/array) instead of
   per-element Python loops and temp files. zlib level stays 6 so bytes do not change.
3. Benchmark before/after, median of 5, on a seeded 1M-row dataset.

## Exit tests (pre-registered, fixed)
- E1 Byte identity: for a seeded fixture set (ints, floats, strings incl. unicode/empty/None,
  bool with nulls, 0-row, 1M-row bench dataset), SHA-256 of the python-1 file written after the
  change equals the SHA-256 written before (the `# Created:` timestamp line is normalised, length
  is constant). Digests are recorded from the pre-change code and pinned in the test file.
- E2 Old fixtures: `kore-python/fixtures/legacy_v3.kore` and every other fixture read by the
  existing suite give the same digest of decoded content as before; full existing suite passes.
- E3 Round trip: read_file of each python-1 fixture equals the input values and types as before.
- E4 Pruning: reading 1 of 4 columns returns the same values as the full read for that column,
  and does not decompress/decode the other columns (test patches the decoders and asserts
  they are not called for skipped columns); unknown column raises KeyError as before.
- E5 Speed (1M rows, median of 5, no native lib): 1-column (`views`) read at least 10x faster
  than the 787 ms baseline measured on this machine in the same run (before code, same script);
  full read at least 1.5x faster; write at least 1.5x faster.
- E6 Full kore-python suite passes with KORE_FFI_LIB set and with it unset.
