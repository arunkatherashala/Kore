# KORE FileFormat 1.9.0

Changes since 1.8.21. Benchmarks and review documents named below are in this repository.

## Read this before you upgrade

**The default `.kore` layout changed, and older readers refuse the new files.** Python `write_file` now
writes the canonical `kore-3` layout: the readable `KORE2` text header followed by a kore-3 payload.

- 1.9.0 reads files written by earlier versions.
- Python `kore-fileformat` 1.8.21 and older **cannot read** files written by 1.9.0. They stop with
  `unsupported .kore layout 'kore-3'`. That is a refusal, never wrong data. Upgrade the readers first.
- To keep writing files that 1.8.21 can read: `write_file(..., layout='native-1')`.
- The Node, Go, PHP, C# and Ruby bindings, **including 1.9.0**, read and write only the older raw container. They
  refuse every file with the `KORE2` text header, so also `kore-3` and `native-1`. Python reads the files they write.

**macOS uses the pure-Python fallback.** Native macOS wheels were never verified before this release. A macOS
wheel is published only if it was built and smoke-tested in the release run. If
[the file list on PyPI](https://pypi.org/project/kore-fileformat/1.9.0/#files) shows no `macosx` wheel, `pip`
installs the `py3-none-any` wheel on macOS: it works, but it is slower.

## What is new

### Format
- Canonical `kore-3`, with one specification: `docs/spec/KORE-FORMAT.md`. The two older specification documents
  are marked as superseded.
- `kore-3` includes the bit-packed transforms with ids 7, 8 and 9. The Rust, Python and Java readers decode them.
- Readers refuse, with the reason in the message: unknown layouts, unknown header-escape versions, a header that
  disagrees with the payload, truncated files and checksum errors.
- `.hkore` files can be compressed: `write_hybrid(..., compress='zlib')` or `'zstd'` (payload magic `K2RZ`). The
  default stays uncompressed. Older readers refuse compressed `.hkore` files.

### Python
- Wheels for **Linux x86_64 (manylinux)** and **Windows x64** contain the native library, so no Rust toolchain is
  needed there. Every other platform gets the pure-Python fallback wheel or the sdist.
- **Row previews are off by default.** The text header shows the schema only. Opt in with `preview_rows=N`
  (at most 100 rows).
- **`from_arrow` no longer changes data silently.** Null strings were written as the text `None`; they now stay
  null. Date, time, timestamp, duration, decimal, binary, nested and null-typed columns, and uint64 values above
  the int64 maximum, raise `TypeError` naming the column and the Arrow type.
- Zstandard is optional: `pip install 'kore-fileformat[zstd]'`. The native wheels need no extra for `.kore` files.
  The fallback needs it to read a zstd-compressed `.kore` file and says so when it is missing. This matters on
  macOS, because files written on Linux or Windows with the native library can be zstd-compressed.

### Rust, Java and the other bindings
- The Rust crate `kore_fileformat` (`kore-standalone`) is **deprecated**. It writes a different, incompatible format
  under the same magic. Use `kore-store`; see `docs/reviews/DEPRECATION_STANDALONE_CRATE.md` for migration.
- Rust: `kore_store::canonical` reads and writes the canonical format. In `kore-store` zstd is a cargo feature,
  off by default.
- Java: new `KoreCanonicalReader` for `kore-3` files. `Encryption.deriveKey` is now real PBKDF2, and
  `readAtVersion` throws instead of returning the latest version.
- Node, Go, PHP, C# and Ruby store string and boolean columns, with nulls. Column types they cannot store
  (array, struct, dictionary) raise an error naming the column; earlier versions could drop data silently.
- C ABI: a panic inside the library is returned as an error and no longer crosses the C boundary.

### Project
- CI now runs the tests of the Node, Go, PHP, C#, Ruby and Java bindings, a conformance suite for Rust, Python and
  Java, and a check that all package versions agree.
- Generated files and dependency trees were removed from version control.
- Unsupported claims were removed from the main README and several package descriptions.

## Size and speed

Measured on one shared Windows machine that was not idle. **Sizes are exact; timings are indicative.** Sources:
`docs/benchmarks/BENCH-MULTI-2026-12-24.md` (table below) and `docs/benchmarks/BENCH-2026-12-24.md` (an earlier state of
the code, where the same dataset took 9,079 KB). KB = 1024 bytes. Times are the medians of two runs.

Synthetic dataset, 1,000,000 rows: three integer columns and one string column with 5,000 distinct values.

| | Size KB | Write ms | Full read ms | Read 1 column ms |
|---|---|---|---|---|
| KORE default, native library | 6,650 | 246.9 / 223.2 | 146.9 / 118 | 15.6 / 18.4 |
| Parquet zstd (pyarrow) | 8,963 | 190.3 / 235.2 | 25 / 25 | 14.6 / 15.3 |
| ORC zstd (pyarrow) | 13,202 | 210.3 / 199.2 | 60.2 / 64.8 | 5.5 / 8 |
| Feather zstd (pyarrow) | 14,043 | 69 / 69.4 | 21 / 22 | 11.8 / 12.7 |

- **The read columns are not like for like.** KORE returned Python lists; pyarrow returned Arrow tables, which
  creates no Python objects.
- Size: KORE was the smallest on 6 of the 7 datasets measured, in two cases by only about 2% or 1 KB. On the string
  dataset it was larger (18,873 KB, against 18,437 KB for ORC and 18,458 KB for Parquet zstd).
- Speed: full reads were slower than Parquet, ORC and Feather on all six larger datasets. `to_arrow` was also slower
  than reading the Parquet file with pyarrow (`docs/reviews/PR_SPEED_R3.md`).
- These numbers are for the native library. The pure-Python fallback is slower.

## Known limitations

- The Rust and Python readers accept extra bytes after the end of a valid **version 2** file. `kore-3` files with
  trailing bytes are refused.
- Python files in the old `legacy` layout can read back wrong for extreme int64 values, and their string nulls are
  lost. Rewrite such data from its source.
- Node, Go, PHP, C# and Ruby need the native `kore-ffi` library, and their packages do not contain it. Build it with
  `cargo build --release -p kore-ffi`. The Java library is pure Java.
- `kore-3` has no row groups. `row_group_rows=N` writes the older `native-1` layout.

## Install

```bash
pip install kore-fileformat==1.9.0
```

The `.whl` attached to this GitHub Release is the pure-Python fallback. The native wheels are on PyPI. The attached
`-all.jar` contains the Java library with its dependencies.
