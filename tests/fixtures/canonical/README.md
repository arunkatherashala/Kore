# Canonical kore-3 fixtures

Files in the canonical layout of `docs/spec/KORE-FORMAT.md` (KORE2 envelope + kore-store v3 payload,
`# Layout: kore-3`), written by `kore_store::canonical` with no `# Created:` line, so the bytes are a pure
function of the table. A reader is conformant for kore-3 when it decodes every file to the digest
in `expected.txt` (same digest as `conformance/README.md`; column names are written with the header
escape, so they never contain a space) and refuses the damaged variants listed in the spec, section 8.

| File | Exercises |
|---|---|
| `table_auto.kore` | the conformance table (3000 rows: `i` i64, `f` f64, `s` str, `b` bool, `q` i64; nulls, NaN, -0.0, i64 extremes, empty and non-ASCII strings), default writer (auto codec per column) |
| `table_plain.kore` | same table, every column transform Plain, no stage: the smallest decoder a new SDK needs |
| `table_lz4.kore` | same table, every column stage 1 (LZ4 block) |
| `table_hz.kore` | same table, every column stage 2 (hz) |
| `table_zstd.kore` | same table, every column stage 3 (Zstandard frame) |
| `transforms.kore` | i64 Delta (stage none), i64 Varint (LZ4), str Dict (hz), str HexFixed (Zstd), str Plain; nulls in each |
| `types_edge.kore` | i64 MIN/MAX and > 2^53, f64 NaN/-0.0/+-inf/MAX, bool, str with newline, `#`, U+2028, 300-byte value; an all-null column of every dtype |
| `empty.kore` | 0 rows, one column of each dtype |
| `preview_escape.kore` | opt-in preview of 3 rows; column names needing every escape (space, newline, `#`, `=`, `|`, `]`, leading `[`, backslash, U+2028) |
| `raw_kore3.kore` | the table as a raw kore-3 payload without envelope (allowed for machine pipelines) |

Checked by `kore-store/tests/canonical_fixtures.rs` (Rust: bytes and digests) and
`kore-python/test_canonical_kore3.py` (Python, pure and native paths: digests).

`packed/` holds four more files of the same table for the bit-packed transforms 7-9 (spec 6.3), checked by
`kore-store/tests/packed.rs` and the conformance v2 runners.

Regenerate only when the format changes on purpose:

    KORE_REGEN_CANONICAL=1 cargo test -p kore-store --features zstd --test canonical_fixtures
