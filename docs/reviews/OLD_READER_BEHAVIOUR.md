# Old readers meeting a kore-3 file (written by kore-fileformat >= 1.9.0)

Measured on tag v1.8.21 (`kore-python/kore_fileformat.py`), reading every file in
`tests/fixtures/canonical` (recursively: `packed/`, `sdk/`) with the newest native library available
locally (`kore_ffi-37a9045b`) and again with an older one (`kore_ffi_base`, Oct 2026): identical results.
1.8.21 has no pure-Python fallback, so a native library is required.

## Verdict per entry point

| Entry point | Enveloped kore-3 files (14 of 18 fixtures, header `# Layout: kore-3`) | Raw kore-3 payloads (4 `raw_*` fixtures, no envelope) |
|---|---|---|
| `read_file` | LOUD but unhelpful: `ValueError: unsupported .kore layout 'kore-3'` (no hint to upgrade) | CRYPTIC: `AttributeError: function 'kore_block_add_f64_v' not found` (a symbol missing from the local libraries; with a matching library the result is not predictable) |
| `read_kore` | CRYPTIC: `UnicodeDecodeError: 'utf-8' codec can't decode byte ...` (the `KORE2` prefix passes the 4-byte `KORE` magic check, then the header is parsed as a schema) | CRYPTIC: `UnicodeDecodeError` |
| `read_hybrid` | SILENT WRONG RESULT: returns a block such as `rows=327683 cols=0` (garbage row count, no columns, no error) | loud: `ValueError: Not a valid .hkore file` |
| `kore inspect` (`_cli_inspect`) | works: prints the text header (includes `# Layout: kore-3`); informational, not wrong | CRYPTIC: same `AttributeError` as `read_file` |

Every enveloped fixture gives the same result per entry point (table_auto, table_plain, table_lz4, table_hz,
table_zstd, transforms, types_edge, empty, preview_escape, packed_*, sdk/py_written); only the numbers in the
garbage `read_hybrid` block differ (rows 262147, 327683 or 524291, always 0 columns).

## Older ranges

- 1.8.14 to 1.8.21: `read_file` has the `unsupported .kore layout` check (loud, no hint). The other
  entry points behave as in the table.
- 1.8.0 to 1.8.13 and 1.7.x (checked v1.7.30): no layout check. `read_kore` fails cryptically and
  `read_hybrid` silently returns an empty block (same as above). `read_file` with `kore_ffi_base` fails
  with a missing-symbol `AttributeError`, which is a library mismatch in this test setup, so its true
  behaviour on 1.7.x with the matching library is not verified.

## Consequence

A silent case (`read_hybrid`) and cryptic cases exist, so a patch was prepared on branch
`release/1.8.x-upgrade-hint` (from v1.8.21, one commit, no version bump, no tag). It detects `# Layout: kore-3`
and the `K2RZ`/`K2RN` payload magics before parsing and raises
`ValueError("This file was written by KORE >= 1.9.0 (layout kore-3). Upgrade: pip install -U kore-fileformat")`
from `read_file` (also with `columns=`), `read_kore` and `read_hybrid`. `kore inspect` is left as is.
Raw kore-3 payloads (no envelope) share the legacy `KORE` magic and cannot be told apart without the
version field, so they are not covered.

Limits: already installed versions never get the hint; only a published 1.8.22 would. The same helper
applies to 1.7.x if the owner wants a backport (`_load_v3` and `read_hybrid` exist since v1.7.0).
