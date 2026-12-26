# Pre-registered exit tests: native-library SDKs read and write canonical kore-3

Registered before any code change. These tests are not edited after this commit.

Context: since v1.9.0 the Python SDK writes canonical kore-3 (KORE2 text envelope plus a kore-store
version-3 payload) by default. Node, Go, PHP, C# and Ruby bind the native library through the typed
FFI and so far only handled the older native layout (`kore_write_file` / `kore_read_file`). Java reads
canonical without the native library.

Design (identical in every SDK, same shape as the verified Ruby binding):

- write: the columns are validated and packed first (nothing is created on error), added with the
  typed validity-aware exports (`kore_block_add_{i64,f64,bool,str}_v`), serialised by
  `kore_write_table(block, compat = 0)` (complete kore-3 envelope, the Python default writer) and the
  bytes are written to the path.
- read: the whole file is read and decoded by `kore_read_table(bytes, len, NULL, 0)`, the same canonical
  reader Python uses (envelope + kore-3 transforms 0-9, raw kore-3 payloads, native-1 and raw v2
  containers; every damaged or foreign file is an error), then the typed getters
  (`kore_block_get_*_v`, `kore_block_get_str_v`) copy the columns out. A NULL result raises with
  `kore_last_error()`.
- public APIs stay as they are; Phase 3 methods keep refusing; unsupported column types keep raising.

Verification status: Ruby is run for real on the build machine (native library built from this tree),
and the Python side of the cross checks and the Java conformance runner are run too. Node, Go, PHP and
C# have no toolchain here: their tests are written in each SDK's own format and are UNVERIFIED until
GitHub CI `sdk-ci.yml` runs them (the only verifier). `sdk-ci.yml` gets additive steps only.

## Exit tests (per SDK: Ruby, Node, Go, PHP, C#)

- S1  Fixture reads. Every accept fixture the canonical reader supports decodes to its pinned digest
      (FNV-1a 64 scheme of `conformance/README.md`):
      (a) every row of `tests/conformance-v2/manifest.tsv` whose `sdk` column is `ok`
          (digest from `digests.tsv`), `either` rows must refuse or decode exactly;
      (b) every file listed in `tests/fixtures/canonical/expected.txt` (table_*, types_edge, empty,
          preview_escape, raw_kore3) and `tests/fixtures/canonical/sdk/expected.txt`.
- S2  Exact round trip. A 7-row table with I64 (incl. 2^53+1, int64 max and min, nulls), F64 (incl. -0.0,
      1e300, nulls), BOOL (with nulls), STR (empty, multi-byte, newline, nulls) is written, the file
      starts with the canonical envelope (`KORE2 offset=` and `# Layout: kore-3`), and reads back equal
      in values, nulls, column order and dtype. -0.0 keeps its sign.
- S3  Cross language. The file written by Python (`tests/fixtures/canonical/sdk/py_written.kore`,
      committed with `git add -f`) reads in the SDK with the exact S2 table; and the file the SDK writes
      (`KORE_SDK_OUT_DIR/<sdk>_written.kore` when the variable is set) reads in Python
      (`tests/sdk_crosscheck.py`, pure canonical reader) with the same digest. CI runs the cross check
      after each SDK job; locally it is run for Ruby.
- S4  Refusals. Every `tests/fixtures/canonical/refusals/*.kore` and every manifest row with `sdk` =
      `refuse` raises a loud error (bad CRC, truncated, truncated envelope, future layout,
      standalone-crate file, unknown magic, empty file, python-only dialects). Never partial data.
- S5  Unsupported types and old behaviour. Writing ARRAY / STRUCT / STR_DICT (or a value that does not
      fit its dtype) still raises naming the column and the type and creates no file; Phase 3
      methods still raise "not supported". The SDK's existing tests still pass.

## Manifest `sdk` column (registered ideal, per `conformance-v2/README.md`)

A new column `sdk` (ideal outcome for the native-library SDK readers, one expectation for all five):
`ok` for every accept fixture the canonical Rust reader decodes (raw v2 family, row groups, version log,
native-1 envelope, canonical envelopes incl. packed and native_edge), `refuse` for everything the
canonical reader refuses (legacy/python-1 envelopes, hybrid files, all refusal fixtures including
trailing garbage), `either` for java_legacy, `na` for encrypted rows (password) and the
`#read_hybrid` / `#read_kore` Python entry-point rows. Where the measured behaviour is worse than the
ideal, the row gets `known_fail` = `sdk` (a work item, never weakened).
