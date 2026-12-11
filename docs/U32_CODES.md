# kore-store with u32 dictionary codes (no on-disk change)

Branch `format-u32-codes`, from `fileformat` 5c17c157.

## What

kore-core's home (`master-kore-engine`, 2b78aab2) changed `ColumnData::StrDict` codes from
`Vec<u8>` (NULL = 0xFF) to `Vec<u32>` (NULL = `kore_core::DICT_NULL` = `u32::MAX`). This branch
copies master's kore-core unchanged and adapts kore-store (whose home is this branch) to it.

Rule: not one byte that kore-store writes or reads for data the old build could represent may
change. No new dtype, codec, transform, container version or flag.

## Pass criteria (registered before any code change)

Old build = 5c17c157 untouched. New build = this branch. Each build runs the same harness
(`kore-store/examples/u32_identity.rs`, written to compile against both the u8 and the u32 kore-core)
in its own target dir.

- **U1 existing tests unchanged.** `cargo test --offline --release -p kore-store --no-fail-fast`:
  0 failed. Every golden / digest / fixture test passes without changing its expected bytes or
  digests (tests/old_files.rs with fixtures/old_files.digest, fixtures/*.kore incl. rules_v6.kore,
  v3 / v4 / v5 / v6 byte tests, conformance, compact, codecs, rules, v4_rows). Test code may only
  change where it builds or inspects codes (u8 -> u32, `u8::MAX` -> `DICT_NULL`); no expected
  byte string, digest, length or fixture changes.
- **U2 byte identity.** For a set of DataBlocks — StrDict columns with 0 (empty), 1, 2, 254, 255
  distinct values, with and without NULLs, 0 rows, more than 1,000 rows; plain Str columns with
  more than 1,000 rows and at most / more than 254 values (the fileformat Str-as-dictionary path);
  mixed blocks with i64 / f64 / bool — the old and the new build write the bytes for every writer:
  `to_bytes` (v2; readable trailer modes preview / none / full), `write_file`, `to_bytes_with`
  (v3, auto and plain), `to_bytes_compact` (v4, default and quick), compact directory (v5),
  `to_bytes_rules` (v6 or its v4 fallback), `rowgroups::write`, `to_bytes_encrypted` (random salt
  and nonce: compared after decryption, plus each build decrypts the other's file),
  `to_bytes_versioned` (compared with the timestamp field masked). Pass = every file written by the
  old build is byte-identical to the new build's file for the same case.
- **U3 dictionaries the old build cannot hold** (a StrDict code of 255 or more, i.e. more than 255
  distinct values: 256, 300, 5,000, 70,000; and dictionaries that the old block cannot frame: more
  than 65,535 entries or an entry of 64 KiB or more). Not representable in the old in-memory type,
  so no old bytes exist. Expected new behaviour, stated before the change: such a column is written
  exactly as the same column held as plain `Str` (the dictionary expanded to its values) would be
  written by the same writer — same bytes, for every writer in U2 — so the file uses only existing
  dtypes / codecs and the old build can read it. Pass = (a) new bytes equal the new build's bytes
  for the expanded plain-Str block, (b) reading it back with the new build gives the same values
  (as `Str`), (c) the old build reads the new file to the same values.
- **U4 read-back.** Every file written by the old build in U2 is read by the new build (`from_bytes`,
  and for v4/v5/v6 also `from_bytes_rows_with_dicts` over all rows; rowgroups via `from_bytes`)
  and gives the same values the old build read from it (canonical text dump of every column: name,
  variant, each value, compared as text). Plus the existing fixtures in U1.

Not a pass mark: writer / reader speed.

## What changed

kore-core: `git checkout origin/master-kore-engine -- kore-core` (f1e3347f), unchanged. Cargo.lock
follows (kore-core 0.1.0 -> 1.0.0; cargo also rewrote the stale kore_fileformat lock entry
1.8.16 -> 1.8.21, the version its Cargo.toml already has).

kore-store (the 14 compiler sites plus the writer entry points):

- `compress.rs`: `encode_strdict(&[u32], ..)` narrows (DICT_NULL -> 0xFF, else the low byte);
  `decode_strdict` returns `Vec<u32>` and widens (0xFF -> DICT_NULL). Same block layout, same
  short-input behaviour as before. New `strdict_fits(codes, dict)`: every code is NULL or below 255,
  at most 65,535 entries, every entry below 64 KiB. New `storable(block)`: the block with every
  dictionary column that does not fit replaced by the same values as plain `Str` (borrowed when
  there is none).
- `storable` is applied first by every writer: `KoreWriter::write_to_mode` (to_bytes, write_to,
  write_file, encrypted, versioned, version log), `v3::write`, `v4::write_impl` (write, write_many,
  write_reference, write_threads, v5), `rules::write_explained` / `cross_candidates` (v6),
  `rowgroups::write`.
- `writer.rs`: the Str-as-dictionary path (more than 1,000 rows, at most 254 values) builds u32
  codes; it now also requires `strdict_fits` (entries below 64 KiB), else plain text. Trailer cell
  printer: DICT_NULL.
- `codec.rs` (v3/v4 Plain transform of StrDict): refuses a column that does not fit (`strdict_fits`;
  before: only dictionary / entry size). Reached only by direct callers; writers pass `storable`.
- `rowgroups.rs` null count and text fallback, `rules/stream.rs` digest: DICT_NULL.
- reader.rs and the codec.rs read sites: no edit beyond the type (codes come widened from
  `decode_strdict`).
- Tests / examples: u8 -> u32 and `u8::MAX` -> `DICT_NULL` where they build or inspect codes (codecs,
  common/compat_data, compact, conformance, old_files, v4_rows, examples/bench_codecs). No expected
  bytes, digest or fixture changed. New: tests/u32_codes.rs, examples/u32_identity.rs.

## Decisions

- **Which dictionaries keep the StrDict block.** Decided by the codes, not by the dictionary size:
  a column fits when every code is NULL or below 255 (and the block can frame the dictionary). That
  is exactly the set of columns the u8 type could hold and the old writer wrote correctly, so their
  bytes stay identical. Master's rule (2b78aab2) is `dict.len() <= 254`: it would write a dictionary
  of exactly 255 values (codes 0..254, legal in u8), or a longer dictionary whose used codes are
  below 255, as plain text, i.e. other bytes than fileformat wrote. Not taken.
- **Wider dictionaries** (a code of 255 or more) are stored as plain text, as on master: no new dtype,
  codec or version (dtype 6 stays the existing `Array` placeholder, untouched). Unlike master, which
  adds `encode_strdict_as_strs` to the v2 writer only, this branch converts the column before every
  writer, so the file is byte for byte the file of the same column held as plain `Str` for every
  writer (v2 incl. KORE_STR_LENGTHS / KORE_SHUFFLE / trailer, v3, v4, v5, v6, rowgroups; the trailer
  schema line then says `str`). It reads back as `Str` with the same values in both builds. Cost: the
  writer materialises that column's strings once (the memory of a plain Str column).
- **Master's Str mislabel fix (dtype 4 -> 5 for a Str column written as a dictionary block)** is not
  needed here: fileformat fixed the same bug in ddc9c7f7 by marking that block with compression
  `Dict` under dtype Str, and its reader decodes that. Taking master's version would change the dtype
  byte of every such file. Not taken; fileformat's bytes kept.
- **Master's reader recovery** (dtype Str, compression Raw, block is a dictionary) is not taken.
  fileformat has not written that layout since ddc9c7f7, and its reader rejects such a block with
  "column has X values, expected n" (it does not read it back empty, the data loss master fixed).
  Recovering files written by the engine copies of kore-store would change what the reader returns
  for existing (now rejected) files: a separate owner decision, not needed for u32 codes.
- **Entries of 64 KiB or more.** The block stores entry lengths as u16. The old build wrote such a
  column with a truncated length (v2: reads back wrong; v3/v4/v6: refused). With `strdict_fits` they
  are written as plain text and read back losslessly. This is the only case where bytes differ from
  the old build, and only for files the old build could not read back correctly (x_ cases below).
  The same holds for the Str-as-dictionary path (a Str column of more than 1,000 rows, at most 254
  values, one of them 64 KiB or more).

## Results

Harness `kore-store/examples/u32_identity.rs`, built at 5c17c157 (u8 kore-core) and on this branch
(u32 kore-core). 26 cases (18 representable, 2 x_ with a 70,000-byte entry, 6 wide) x 18 writers
(v2 preview / none / full / KORE_STR_LENGTHS / KORE_SHUFFLE, write_file, v3 auto / plain, v4 /
quick / many, v5, v6 / within-only, rowgroups, version log, encrypted, versioned) = 468 files.
The old build is deterministic (two runs, identical digests).

- **U1 PASS.** `cargo test --offline --release -p kore-store --no-fail-fast`: 17 test binaries +
  doc-tests, 116 passed, 0 failed, 0 ignored (113 existing + 3 new in tests/u32_codes.rs). Fixtures
  and digests unchanged.
- **U2 PASS.** 18 representable cases x 18 writers = 324 files: 324 byte-identical, 0 differ
  (encrypted compared after decryption, versioned with the timestamp masked). Cases: StrDict with
  0 rows, 1 value, 1 value + NULLs over 3,000 rows, 2 values, 254, 255 (with and without NULLs),
  all NULL, empty dictionary, 300-entry dictionary with codes below 255, empty / unicode / comma /
  newline entries, an out-of-range code, 40 values over 70,000 rows; Str with 3 values over 1,500
  rows, 254 and 255 values over 2,000 rows, 600 rows; a mixed block (i64 sorted / unsorted / affine,
  f64 dictionary / plain, bool, Str, StrDict of 10 and of 255 values).
- **U3 PASS.** Wide cases (256 values, 300, 5,000, 70,000 values over 140,017 rows, one code of
  255 in a 256-entry dictionary, a mixed block with a 1,500-value dictionary) x 18 = 108 files: each
  equals its plain-Str twin from the same writer and reads back losslessly; the old build reads all
  of them to the new build's dump. x_ cases x 18 = 36 files: equal their plain twin and read back
  losslessly; old bytes differ in 27 of 36, all files the old build wrote wrongly (v2 family) or
  refused (v3+ StrDict); the 9 equal ones are Str files the old writer did not dictionary-encode
  (v3 / v4 / v5 / v6 / rowgroups of 700 rows).
- **U4 PASS.** The new build reads all 324 old files to exactly the old build's dump (variant,
  dictionary, codes, values); `from_bytes_rows_with_dicts` over all rows gives the same values. The
  old build reads all 468 new files to the new build's dump. tests/old_files.rs (committed fixtures,
  old_files.digest) passes unchanged.

## Other crates of the workspace

fileformat's own version of every crate is kept (nothing copied from master); each gets the
smallest edit for u32 codes, after master's 2b78aab2 where it has the same site:

- `u8::MAX` -> `kore_core::DICT_NULL` (and `as u8` -> `as u32` for codes built in tests / generators):
  kore-aqe, kore-arrow, kore-bloom, kore-catalog, kore-connect, kore-gpu, kore-io, kore-join,
  kore-parallel, kore-prune, kore-shuffle, kore-window, kore-sql (executor.rs), kore-vectorized,
  kore-codegen, kore-subquery, kore-mcp, kore-optimize, kore-api, kore-sql-v2, kore-dist-net,
  kore-tpch, kore-parquet examples dump_kore / verify_parquet_kore.
- kore-jit: u32 codes; the Q1 fast path only for dictionaries below 255 values (as master).
- `Value::Array` / `Value::Map` arms (master's kore-core added them): kore-kafka, kore-node,
  kore-python, kore-ffi (same arms as master).
- kore-ffi, published C ABI unchanged (kore.h untouched): `kore_block_add_strdict_v` and
  `kore_block_get_strdict_v` keep one byte per row (255 = null), widened / narrowed at the boundary;
  the CSV loader keeps its one-byte builder and widens when the column is built. A dictionary column
  whose codes do not fit one byte (a code of 255 or more: possible in memory, never read from a
  .kore file, whose StrDict block is one byte per row) is presented to C as a plain string column:
  `kore_block_col_type` 3, `kore_block_strdict_info` 0 ("others"), `kore_block_get_strdict_v` -1 with
  the existing "column is not dictionary-encoded" error; `kore_block_str_bytes` / `kore_block_get_str_v`
  return its values. The Python binding (and the others) choose the getter by `kore_block_col_type`,
  so they read such a column as text. New test `wide_in_memory_dictionary_is_a_string_column_to_c`.

## CI, locally, against 5c17c157

Every ci.yml push job that runs offline, on this machine (Windows), both revisions, same commands:

| job / step | 5c17c157 | this branch |
|---|---|---|
| format-validate: `cargo build --release -p kore-ffi` | ok | ok |
| format-validate: `python -I -X utf8 validate_kore.py` | 14/14 | 14/14 (same output lines) |
| python: `pytest kore-python -q` | 79 passed | 79 passed |
| compat: `scripts/check_versions.py` | 1.8.21 all agree | same |
| compat: `cargo test -p kore-store --test old_files` | 2 passed | 2 passed |
| compat: `compat_check.py fixtures --local` / `write --local` | PASS / PASS | PASS / PASS |
| tests: `cargo build --release --workspace` | ok | ok |
| tests: core crates (`-p kore-store -p kore-sql -p kore-ffi -p kore-iceberg -p kore-delta -p kore-prune -p kore-compress`) | 147 passed, 0 failed | 151 passed, 0 failed |
| tests: `cargo test --release --workspace` | 359 passed, 0 failed, 2 ignored | 415 passed, 0 failed, 2 ignored |
| clippy `-- -D errors` (CI: `|| true`, informational) | 1 error (kore-kafka `3.14`) | same 1 error |

Per test binary the only differences are additions: tests/u32_codes.rs (+3), kore-ffi (+1), and
kore-core's own unit tests (master's kore-core has 52; fileformat's had 0). Files written by the
Python package (`compat_check.py write`) are byte-identical before and after except the
"Created: <time>" text header (two runs of 5c17c157 differ in the same bytes). Not run here: the
Linux / macOS runners, other Python versions, the PyPI / old-tag steps (network).
