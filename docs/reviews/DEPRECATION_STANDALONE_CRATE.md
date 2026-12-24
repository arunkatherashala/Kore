# Deprecation of the standalone crate `kore_fileformat`

Status: documentation and metadata only. Nothing here has been published,
yanked or version-bumped. Decision D3 (option b) from
`docs/reviews/REVIEW-2026-12-24.md` (section 3 item 3, section 8 decision 3).

## What is deprecated

The crates.io crate `kore_fileformat` (directory `kore-standalone/`, version
1.8.21 in its manifest). `kore-store` and the canonical format
(`docs/SPECIFICATION.md`) are the supported path.

## Why

The crate writes a different format under the same `KORE` magic and the same
"version 2" label as the canonical format:

| Item | `kore_fileformat` | canonical (`kore-store`) |
|---|---|---|
| dtype 1 | F64 | I64 |
| dtype 2 | I64 | F64 |
| dtype 3 | Str | Bool (Str is 4) |
| layout | flat header, per-column 8-byte values, trailing CRC32 | row groups, compression codes, stats |

Evidence:

- `kore-standalone/src/lib.rs`: `enum DataType { F64 = 1, I64 = 2, Str = 3 }`
  (about line 26-28); reader maps `1 => F64, 2 => I64` (about line 155-157);
  wire layout comment and `MAGIC`/`VERSION = 2` (about lines 65-78).
- `kore-store/src/lib.rs`: header comment "dtype: 1=i64 2=f64 3=bool 4=str"
  (line 14) and `I64 = 1, F64 = 2, Bool = 3, Str = 4` (line 58), parsed at
  lines 71-72.

A file from one implementation read by the other silently yields wrong types
(ints as floats and vice versa) or fails. This is a permanent interop hazard,
so the crate is retired rather than patched.

## Migration for users

1. Write all new data with `kore-store` (Rust) or the Python bindings, which
   produce canonical files.
2. Keep using `kore_fileformat` only to read existing files it wrote. Do not
   hand those files to canonical readers.
3. To convert: read with `kore_fileformat::read_file`, then write the columns
   with `kore-store` (map F64 columns to canonical f64 from the raw bits
   `f64::from_bits`, I64 columns to i64, and Str as appropriate). Verify row
   counts and a checksum of values before deleting the originals.
4. Update dependencies and docs to stop referencing `kore_fileformat` for new
   work.

Policy: no new features; security and bug fixes only.

## Maintainer commands (text only, NOT executed)

Run later by the owner, after review and after the metadata change is merged
to the release branch:

```
cd kore-standalone
cargo publish --dry-run
cargo publish          # notice release; needs a version bump first (owner decision)
```

Optional yank policy (owner decision): do not yank versions that existing
users depend on, since yanking only blocks new lockfile resolution. If an
older release has a security defect, yank that release only:

```
cargo yank --version <x.y.z>
cargo yank --version <x.y.z> --undo   # to reverse
```

## Verification notes

No reader/writer code, magic or dtype codes were changed. Only the crate
README, crate-level rustdoc, `Cargo.toml` description and badge, and this
document changed. No workflow files were touched and no `|| true` was added.
