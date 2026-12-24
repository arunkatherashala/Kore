# PR: preview rows off by default, loud layout rejection, header escaping

Scope: kore-python/kore_fileformat.py, tests, README only. No change to
kore-store/ or kore-core/. Source: docs/reviews/REVIEW-2026-12-24.md (3, 4.4, 7, 8),
owner decision D2.

## Changes (registered before code)

1. `preview_rows` default becomes 0 in write_file (native-1, python-1, legacy
   dialect) and write_hybrid. Opt-in `preview_rows=5` behaves as before.
   `None` means "no preview" (never "all rows"); negative means 0; an explicit
   number is capped at MAX_PREVIEW_ROWS = 100.
2. Readers: a present but unknown `# Layout:` marker raises ValueError naming
   the layout; files with no marker keep reading as before. read_hybrid checks
   the K2RW magic and refuses other payloads (native-1 etc.) with a clear error.
   read_kore refuses a KORE2 envelope file and points to read_file.
3. Header escaping: names in header lines are backslash-escaped (backslash,
   whitespace, control characters, `#`, leading `[`). Gated by a new header line
   `# HeaderEscape: 1`; files without it decode names verbatim, so old files
   read identically.

Legacy dialect note: its `# StringDictJ` lines hold the unique strings that the
binary ids decode through. Decoding needs them, so they stay; flagged to owner
as a format question (not fixable without a new layout).

## Exit tests (fixed; not to be changed after measuring)

E1. Default write (native-1 when library present, python-1, legacy dialect,
    hybrid): header contains none of the sample string/number values of the
    data; (legacy: only the StringDictJ strings are allowed, asserted explicitly).
E2. `preview_rows=5` shows 5 rows; `preview_rows=None` shows none; a huge value
    is capped at 100 rows in the header.
E3. kore-python/fixtures and test_old_fixtures.py pass unchanged (digests
    unchanged); fixture files are not modified.
E4. Foreign/unknown layout file -> ValueError naming the layout (read_file with
    and without columns=); native-1 file via read_hybrid -> ValueError;
    KORE2 file via read_kore -> ValueError mentioning read_file; marker-less
    legacy file still reads.
E5. Injection: a column named "a\n# Layout: evil" round-trips in python-1,
    native-1 (when available), and legacy dialect; the header gains no extra
    `# Layout:` line.
E6. Full pytest suite in kore-python green with the native library and with it
    unavailable (KORE_FFI_LIB pointing nowhere), including the 7 fallback tests
    in test_native_fallback.py.
