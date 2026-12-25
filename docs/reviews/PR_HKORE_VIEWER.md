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

## Results (appended after measuring; the tests above are unchanged)

Measured with `python -I scripts/bench_hkore_size.py` (1,000,000 rows):

| profile | bytes | ratio vs uncompressed | round trip |
|---|---|---|---|
| uncompressed K2RW | 48,779,385 | 1.000 | exact |
| zlib (K2RZ) | 16,697,718 | 0.342 | exact |
| zstd level 3 (K2RZ, optional extra) | 10,585,693 | 0.217 | exact |

- T1 pass (0.342 <= 0.50). T2 pass (0.217 <= 0.40). For reference kore-3 on the same data was 6.6 MB, so
  compressed .hkore is still larger than kore-3; it keeps the K2RW layout and the readable header.
- T3 pass, T4 pass (the `KORE2 offset=` line differs because the offset moves; it is the envelope, not the text header),
  T5 pass (refusal fixtures: unknown codec, bad CRC, truncated body, unknown magic), T6 pass.
- T7 pass: Python golden equals pinned expectations on all 38 fixtures; the JS module run in headless Edge
  gave the same result on all 38 (node itself not available; `docs/kore-header.test.js` is for CI).
- T8 pass: no network/innerHTML, CSP `default-src 'none'`; an XSS-shaped header rendered as inert text in headless Edge.
- Pre-existing failures unchanged by this branch: 9 in test_kore_fileformat.py and 11 in test_canonical_kore3.py/test_conformance.py
  (native library not present in this environment; identical counts before the change).
- Owner decisions open: register `application/vnd.kore` with IANA (or keep it a convention); whether the
  Rust FFI writer should also gain `compress=` (currently K2RW only).
