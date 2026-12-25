# PR: compressed .hkore profile + open-anywhere viewer

## Pre-registered exit tests (committed before any measurement; never edited afterwards)

Dataset: `scripts/bench_formats.py` generator `gen(1_000_000)` (seed 20261224: id, views, likes i64; title
str with 5000 distinct values). Size = bytes of the `.hkore` file written by `write_hybrid`.

- T1 size (zlib, stdlib, always available): compressed size <= 0.50 x uncompressed size.
- T2 size (zstd, only when `zstandard` is installed): compressed size <= 0.40 x uncompressed size.
- T3 round trip: `read_hybrid` of a compressed file returns every value identical to the input for
  every codec, including `columns=` projection, on the bench table and on a small table with LIST and
  empty-string columns.
- T4 compatibility: `write_hybrid(path, block)` without `compress=` writes the same bytes as before
  (apart from the existing `# Created:` line); the text header of a compressed file is readable by
  `read_hybrid_header` and differs from the uncompressed header only by one `# Payload:` line.
- T5 loud refusal: a compressed payload starts with magic `K2RZ` (not `K2RW`), so every released reader
  fails on the `K2RW` magic check; the new reader refuses an unknown codec id, a corrupt/truncated
  compressed body, a CRC mismatch and zstd-without-`zstandard` with a clear `ValueError`.
- T6 fixtures: conformance fixtures for .hkore (uncompressed, zlib, zstd, refusals) with sha256 and
  digest rows in a manifest; the Python reader decodes each to the pinned digest.
- T7 viewer: `docs/kore-header.js` (pure JS, no DOM) is re-implemented in Python in a golden test;
  both outputs agree on every `.kore`/`.hkore` fixture (canonical, packed, refusals, conformance,
  hkore) for schema, row count, preview rows, and rejection of malformed envelopes.
- T8 viewer safety: `docs/viewer.html` has no network reference, no server dependency, renders every
  file-derived string via `textContent` (no `innerHTML` with file data), and states that binary payload
  decode needs the WASM reader (Phase 3) without decoding it.
- Not claimed: node execution of the JS (node is not installed here); a node test file is provided for CI.
