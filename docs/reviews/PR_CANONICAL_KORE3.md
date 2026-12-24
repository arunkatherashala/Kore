# PR: canonical `.kore` = KORE2 envelope + kore-store v3 payload (`# Layout: kore-3`)

Phase 1b of `docs/reviews/REVIEW-2026-12-24.md` (sections 7, 8, 9), owner decision D1.
This file is the pre-registration: exit tests and the fixture plan are fixed here and
committed **before** any implementation or measurement. They are not changed afterwards;
a test that fails is reported as failed.

## Scope

1. One spec, `docs/spec/KORE-FORMAT.md`, replacing `docs/KORE_FORMAT_SPEC_v3.md` and
   `docs/SPECIFICATION.md` (both get a "superseded" banner and a link; content kept).
2. Rust canonical writer + reader (envelope + kore-3), old writers kept and callable explicitly.
3. Python `write_file` default emits envelope + kore-3; pure-Python kore-3 encoder/decoder so the
   no-native-library path writes and reads kore-3 too; the old layouts stay writable explicitly
   (`layout="native-1" | "python-1" | "legacy"`) and readable forever.
4. Cross-language round trips (Rust -> Python, Python -> Rust).
5. Canonical fixtures with pinned digests under `tests/fixtures/canonical/` for the conformance suite.
6. Java canonical reader if time allows, else listed as follow-up.

Out of scope (other branches own them): `kore-ffi/` (the FFI v3 write/read API is designed in the
spec; binding follows after the FFI hardening branch lands), workflows, refusal fixtures of the
conformance suite v2, SDK loud-failure fixes, hygiene. Standing repository rule: `kore-store/` and
`kore-core/` sources are not edited; the canonical layer was first a new crate `kore-canonical` (now the `canonical` module of `kore-store`, see "Revision 2" below) built on
the public `kore-store` API (`kore_store::v3`, `KoreReader`).

## Definitions

- *Digest*: the conformance digest of `conformance/README.md` (`rows N`, then per column
  `name type nulls fnv64hex`, FNV-1a 64, NaN hashed as `0x7FF8000000000001`).
- *Refuse loudly*: return an error (Rust `Err`, Python exception) whose message names the reason
  (layout name, "checksum", "truncated", ...). Never `Ok` with data, never a panic/abort.

## Exit tests (pre-registered)

| # | Test | Pass condition |
|---|---|---|
| E1 | Spec | `docs/spec/KORE-FORMAT.md` exists and specifies byte-exact: offset line, header grammar, `# Layout:` dispatch, `# HeaderEscape: 1` escaping, preview opt-in, marker, kore-3 payload (directory, CRCs, exact length), dtype codes, transforms, stages, null bitmap, versioning, refusal rules, FFI v3 API design. Both old specs start with a "Superseded by docs/spec/KORE-FORMAT.md" banner. |
| E2 | Rust canonical write | Default output starts with `KORE2 offset=` + 10 digits + `\n`; the offset equals the byte after `\x00KORE_V3\x00`; header contains exactly one `# Layout: kore-3` and `# HeaderEscape: 1`, no preview line by default; payload is a kore-store v3 container (`kore_store::v3::is_v3`) and ends the file. |
| E3 | Rust round trip, all dtypes | I64 (incl. `i64::MIN`, `i64::MAX`, values > 2^53), F64 (incl. NaN, -0.0, +/-inf), Bool, Str (empty, non-ASCII, newline, `#`), nulls in every type, all-null column, 0-row table: canonical write -> read gives identical digest and identical dtypes. Also per forced codec: Plain/Delta/Varint/Dict/HexFixed x None/Lz4/Hz/Zstd where valid. |
| E4 | Rust reads every previously-readable file | `kore_store::canonical::read` on every file listed in `kore-store/tests/fixtures/old_files.digest` (not `needs-dicts`; `encrypted` via the password entry point) gives exactly the pinned digest. A Python `native-1` envelope file (when the native library is built) reads to the same digest as Python reads it. |
| E5 | Rust refusals | Refused loudly: unknown layout (`kore-9`, message contains `kore-9`); envelope with no `# Layout:` line or `legacy`/`python-1` layout (Python-only dialects, message names the dialect); duplicate `# Layout:` lines; kore-3 label over a non-v3 payload; malformed offset line; offset beyond file; missing marker; truncated payload (every cut point of a small file); one flipped payload byte (checksum); one trailing byte; a file written by the standalone crate (`kore-standalone`); a Python `write_kore` raw file. No panics. |
| E6 | Python kore-3 pure round trip | With the native library unavailable: `write_file` default writes `# Layout: kore-3`; `read_file` returns identical values and dtypes for I64 (incl. 2^53+1, `-2^63`, `2^63-1`), F64 (NaN, -0.0, inf, None), BOOL (incl. None), STR (empty, non-ASCII, newline, None), all-None columns, empty table (0 rows); `columns=` projection works. |
| E7 | Rust -> Python | Python (pure, no native library) decodes every canonical fixture in `tests/fixtures/canonical/` to its pinned digest, covering stages None, Lz4, Hz, Zstd and all five transforms. When the native library is available, the native path gives the same digests. |
| E8 | Python -> Rust | Files written by Python `write_file` (kore-3, pure path, each available stage) are read by `kore_store::canonical::read` to the same digest Python computes; check runs via the `kore-store` `kore_digest` example. |
| E9 | Header byte-identity | For the same block and no `# Created:` line, Rust and Python canonical writers produce byte-identical envelope headers (offset line + text + marker), including escaped names with space, newline, `#`, leading `[`, backslash, U+2028, and opt-in preview rows. |
| E10 | Old files unchanged in Python | `kore-python/test_conformance.py`, `test_old_fixtures.py` and the `old_files.digest` check in `compat_check.py` (where runnable) give the same results as on the base commit. |
| E11 | Nothing green turns red | `cargo test -p kore-store` and the Python test files in `kore-python/` have no test that passes on the base commit `36ae3ffc` and fails on this branch. Tests that pin the *old default layout* may be retargeted to request that layout explicitly (old behaviour still tested); every such edit is listed in the PR. |
| E12 | Fixtures deterministic | Regenerating `tests/fixtures/canonical/` with the generator reproduces every file byte for byte (sha256 pinned in `expected.txt`). |

## Fixture plan (`tests/fixtures/canonical/`)

All fixtures are written by the Rust canonical writer with no `# Created:` line (deterministic
bytes). The logical table for the "table" fixtures is the 3000-row conformance table
(`conformance/default.kore`: `i` i64, `f` f64, `s` str, `b` bool, `q` i64, with nulls, NaN, -0.0,
i64 extremes, empty and non-ASCII strings).

| File | Exercises |
|---|---|
| `table_auto.kore` | default canonical writer (auto codec per column) |
| `table_plain.kore` | every column Plain transform, no stage (simplest reimplementation target) |
| `table_lz4.kore` | every column stage Lz4 |
| `table_hz.kore` | every column stage Hz |
| `table_zstd.kore` | every column stage Zstd |
| `transforms.kore` | i64 Delta, i64 Varint, str Dict, str HexFixed, str Plain, with nulls |
| `types_edge.kore` | i64 > 2^53 and extremes, f64 NaN/-0.0/inf, bool, str with newline/`#`/U+2028, all-null column per type |
| `empty.kore` | 0 rows, one column of each dtype |
| `preview_escape.kore` | opt-in preview (3 rows) and column names needing escapes |
| `raw_kore3.kore` | raw kore-3 payload, no envelope (allowed for pipelines) |
| `expected.txt` | per file: `== name sha256 <hex>`, then the digest |
| `README.md` | what each file covers, how to regenerate |

Refusal fixtures (unknown layout, standalone, variants, truncated, bad CRC) belong to the
conformance-v2 branch; E5 tests them in-process here.

## Results (appended after measurement; the tests above are unchanged)

| # | Result |
|---|---|
| E1 | done: `docs/spec/KORE-FORMAT.md`; banners on both old specs |
| E2, E3, E5 | pass: `kore-store/tests/canonical.rs` (10 tests) |
| E4 | pass: all 27 non-`needs-dicts` entries of `old_files.digest` (encrypted via password) read to the pinned digest; Python `native-1` files (plain and row groups) read by Rust to Python's digest |
| E6, E7, E9 | pass: `kore-python/test_canonical_kore3.py`, pure path; E7 native path with a `kore_ffi` built from the base commit |
| E8 | pass: stages auto/none/zstd (the `lz4` Python module is not installed here; LZ4 decode is covered by E7) |
| E10 | pass: `test_conformance.py`, `test_old_fixtures.py`, `compat_check.py fixtures/selftest` with the native library; "new files, old code": base module reads `native.kore`, `legacy_layout.kore`, `row_groups.kore`, `versions.kore` and refuses `kore3.kore` naming the layout |
| E11 | pass: `cargo test -p kore-store` 116/116 before and after; Python with native library: base 99/99, branch 139/139; without native library: the same 31 native-only tests fail on base and branch, no new failure. Retargeted tests (old default pinned explicitly): `test_native_fallback.py` (fixture), `test_preview_default.py` (fixture, layout patch helper), `test_kore_fileformat.py::TestNativeLayout::test_native_values_roundtrip`, `test_str_lengths.py` (baseline file), `compat_check.py` (`native.kore` written `native-1`, new `kore3.kore` case) |
| E12 | pass: `kore-store/tests/canonical_fixtures.rs` |
| Java | `KoreCanonicalReader` + `KoreCanonicalReaderTest` (3 tests: 10 fixtures, edge values, refusals) pass with javac/JUnit 4 offline |

## Revision 2 (owner decisions 2026-12-24; the exit tests above are unchanged)

1. **One crate.** The canonical writer/reader moved from the former crate `kore-canonical` into
   `kore-store` as the module `kore_store::canonical` (`mod.rs`, `header.rs`, `digest.rs`). The owner
   lifted the "do not edit `kore-store/`" rule for this move. `kore-store`'s public API, readers and
   writers are unchanged (the module is additive); every old fixture keeps its digest. The crate is
   removed from the workspace; tests moved to `kore-store/tests/canonical.rs`,
   `canonical_fixtures.rs` (helpers in `tests/common/canonical_helpers.rs`), data files in
   `kore-store/tests/data/`, the digest example is `kore-store/examples/kore_digest.rs`. Rows of the
   tables above that name `kore-canonical` were edited only to the new paths.
2. **Loud refusal.** Rust, Python and Java readers refuse, with a message that says why, a header
   whose layout, `# HeaderEscape:` version or format they do not know; a header that disagrees with
   the payload; and, in the old raw-container reader path (`KoreReader::from_bytes`), a kore-3
   envelope file ("canonical .kore file ... open it with kore_store::canonical::read"). Tests:
   `kore-store/tests/canonical_refusals.rs`, `kore-python/test_canonical_kore3.py`
   (`test_refusal_*`), `KoreCanonicalReaderTest.refusalFixturesAreRefusedLoudly`; shared refusal
   fixtures in `tests/fixtures/canonical/refusals/` (regenerate with the `write_refusal_fixtures`
   example).
3. **zstd is optional.** Rust: cargo feature `zstd` of `kore-store` (default off). Without it nothing is
   written with zstd (explicit zstd stage: error at write) and a zstd file is refused with
   "this file uses zstd compression, but this build of kore-store has no zstd support". Every other
   workspace crate depends on `kore-store` with the feature on, so the workspace behaves as before.
   Python: extra `pip install 'kore-fileformat[zstd]'` (`zstandard`); the default install has no
   compression dependency, writes uncompressed kore-3 (lz4 when that module is present) and reads a
   zstd file with the error "install the zstd extra". Canonical bytes of the auto writer depend on
   which compressors are available (the committed fixtures are written with zstd on).
   Tests: `kore-store/tests/no_zstd.rs` (default build), the zstd-dependent test binaries use
   `required-features = ["zstd"]`; Python `test_without_zstandard_...` and
   `test_with_zstandard_present_...`.

### Release note text (for the version that ships kore-3 as the default)

> `.kore` files are now written in the canonical `kore-3` layout by default. Files written by this
> version are read by this and later versions of the Rust, Python and Java packages. Installed
> Python `kore-fileformat` 1.8.21 and older cannot read them: they stop with the error
> `unsupported .kore layout 'kore-3'` (a loud refusal, never wrong data). This cannot be changed in
> releases already published; upgrade the reader, or write the older layout on purpose with
> `write_file(..., layout='native-1')`. Zstandard is optional: `pip install 'kore-fileformat[zstd]'`;
> without it Python writes uncompressed kore-3 files and tells you to install the extra when it meets a
> zstd-compressed file.
