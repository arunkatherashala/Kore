# Changelog

All notable changes to KORE FileFormat will be documented in this file.

Format based on [Keep a Changelog](https://keepachangelog.com/).

## Note on missing entries

Entries for releases 1.7.17 through 1.8.21 were never written and are not backfilled here; the history of those releases is in the git log and tags only. The `[Unreleased]` section below collects changes since 1.7.16 and is not an exact per-release record.

## [Unreleased]

Next release: 1.9.0. What changed since 1.8.21, with upgrade notes and known limitations, is in [docs/releases/RELEASE-NOTES-1.9.0.md](docs/releases/RELEASE-NOTES-1.9.0.md).

### Changed
- Python `write_file` writes the canonical `kore-3` layout by default. Python 1.8.21 and older refuse such files with an error; `layout='native-1'` writes a file they can read
- Row previews in the text header are off by default; opt in with `preview_rows=N`
- PyPI gets platform wheels with the native library for Linux x86_64 and Windows x64, plus the sdist and a pure-Python fallback wheel (used on macOS unless a macOS wheel passed its smoke test in the release run)
- Zstandard is an optional extra (`kore-fileformat[zstd]`)

### Deprecated
- Rust crate `kore_fileformat` (`kore-standalone`): use `kore-store`

### Added
- KORE MCP server (`pip install kore-fileformat && kore-mcp`): header-only `kore_inspect` (zero row leak), projection `kore_query` with aggregates by default, proof hashes on every answer, `kore_verify`/`kore_convert`/`kore_migrate`/`kore_benchmark`. Hot paths avoid per-value `repr`/list copies and cache the file SHA-256 by file identity; on a 1M-row file (this machine, pure-Python reader) repeat inspect 12.5 ms -> 0.08 ms, aggregate query 1020 -> 186 -> 28 ms, filter query 197 -> 123 -> 6 ms, verify 1277 -> 237 -> 74 ms (repeat calls on an unchanged file; decoded-column cache + optional numpy vectorization, exactness-guarded). Round 3 (cold calls, caches cleared, same 1M-row file): proof SHA-256 overlaps decode, large multi-column kore-3 decode and verify column hashes run in parallel (`KORE_K3_PARALLEL=0` disables), float sums accumulate in numpy longdouble; cold aggregate query ~95 -> ~63-75 ms, cold verify ~234 -> ~185-191 ms, repeat verify 74 -> ~53 ms, repeat aggregate query 28 -> ~21 ms (shared-CPU machine, medians vary run to run; no format change). Round 4: string aggregates read dictionary codes directly (no per-row Python strings; native dictify only as fallback for plain transforms), unfiltered aggregates cached by file identity; cold string query on the same 1M-row file ~137 -> ~24 ms pure-Python, ~190 -> ~17 ms with the native library present, repeat ~0.3 ms. Opt-in `write_file(..., header_stats=True)` adds per-column null/distinct counts to the kore-3 header (counts only, never values; off by default, older readers ignore the lines, payload unchanged) and `kore_inspect` reports them as header-declared. Round 5: sorted numeric columns aggregate distinct/min/max from a monotonic scan instead of a sort, dictionary-string decode materializes via numpy object take when available, verify hashes and null-counts run as separate parallel tasks, proof SHA uses `hashlib.file_digest`; cold on the same 1M-row file (pure-Python, shared CPU, ranges over repeated medians): aggregate query ~71 -> ~61-68 ms, string query ~26 -> ~17-18 ms, verify ~188 -> ~162-169 ms, inspect ~12.7 ms unchanged (whole-file proof SHA bound), filter query unchanged within noise (decode-bound). `kore_query` gains explicit opt-in `trust_header_stats=true` (default false): count/nulls/distinct answered from header stats without decoding, labelled header-declared in the result; by default stats are never trusted
- MCP speed round 6: cold kore-3 query/verify read the file once (proof SHA-256 hashes the in-memory bytes instead of re-reading; native mmap decode still preferred when the library is present), ascending filter columns aggregate a contiguous span instead of a boolean mask + gather, `kore_verify` hashes dictionary string columns from codes + sorted dictionary (canonical: same values hash identically regardless of writer dictionary order; this changes the string-column hash value versus earlier rounds) and caches the proof by file identity, inspect hashes files >= 1 MiB via mmap, missing-native-library checks are cached instead of retrying dlopen per call. New FFI `kore_aggregate_f64/i64` (exact distinct/min/max; used by the MCP server when numpy is absent — with numpy present, `np.unique` measured faster on this machine). Cold, 1M-row 14.3 MB file, pure-Python reader, shared CPU, repeated medians: aggregate query ~62-66 -> ~51-62 ms, filter query ~82-94 -> ~62-67 ms, verify ~181-193 -> ~105-119 ms, repeat verify ~70 -> ~0.02 ms (cached proof), inspect ~17 ms unchanged (whole-file proof SHA bound), string query unchanged within noise. No format change
- MCP speed round 7: native distinct hash is one multiply + xor-shift instead of the splitmix64 finalizer (1M random f64 distinct ~14.6 -> ~12.1 ms standalone, low-cardinality ~8.0 -> ~4.4 ms; parallel hash partitioning measured and rejected — 2x slower under this machine's ~1.5-CPU quota), and the MCP aggregate now prefers that native distinct over `np.unique`'s sort for large unsorted columns when the library is present (sorted columns keep the monotonic scan; sum stays longdouble-exact, running in parallel). `kore_crc32` FFI now uses kore-store's slice-by-16 table CRC instead of a bit-at-a-time loop (14.3 MB: ~62 -> ~9.8 ms, same checksum as zlib). `kore_inspect` starts the proof SHA-256 before parsing the header so they overlap; inspect stays whole-file-SHA bound (~17.5 ms on the 14.3 MB file, unchanged within noise — a chunk/tree hash would change proof semantics and was not done). End-to-end native, same 1M-row file, shared CPU, repeated medians (bimodal under quota): aggregate query ~40-56 ms vs ~65 ms pure-Python same session. No format change
- MCP speed round 8: native distinct hash xor-shift 29 -> 32 (integer-valued floats — amounts/counts, 50k distinct in 1M rows — clustered at ~41 ms, now ~10 ms standalone; sequential ~22 -> ~9-11 ms; random bits ~14.5 -> ~16 ms, worst case over best case; radix sort and parallel partitioning measured and rejected again), `kore_verify` dictionary hash sorts UTF-8 bytes with numpy for large dictionaries (UTF-8 order is codepoint order, so the hash value is unchanged; NUL/long-word dictionaries keep the exact Python path; 50k-word dictionary ~46 -> ~36 ms), stage-0 numeric kore-3 columns decode from a memoryview instead of two payload slice copies (1M f64 column decode ~4.4 -> ~3.0 ms). Cold, same 1M-row 14.3 MB file, pure-Python reader, shared CPU, repeated medians: verify ~113 -> ~75-80 ms, string query ~33 -> ~27-29 ms, aggregate query ~53 ms unchanged within noise (distinct/sum/SHA-bound), inspect ~17.5 ms unchanged (whole-file proof SHA bound). No format change, hash values unchanged
- Compressed `.hkore` payloads (`write_hybrid(..., compress='zlib'|'zstd')`, magic `K2RZ`)
- Java `KoreCanonicalReader`; typed string and boolean columns with nulls in the Node, Go, PHP, C# and Ruby bindings
- Time travel: append-only version log (`kore-store::versioned`), FFI `kore_version_append/select`, Python `append_version/list_versions/read_at_version`
- FFI `kore_encrypt_bytes/kore_decrypt_bytes` (AES-256-GCM); Python `encrypt_aes256/decrypt_aes256/get_column_stats/get_bloom_filter`
- Reader verifies per-column CRC32 when the stats section is present
- Ruby, PHP and C# bindings: `Crypto` (encrypt/decrypt) and `Versions` (append/select) wrappers over the new FFI calls; Ruby finalizers fixed for Ruby 3.3, PHP uses instance `FFI::new` (static form is deprecated in 8.4)
- Native layout (`# Layout: native-1`): the Python writer stores strings, bools and nulls in the binary section instead of the text header (string dictionaries and null positions used to live there as text, so unique strings made the header huge). String nulls now survive. Files in the old layout are still read; `KORE_LEGACY_LAYOUT=1` writes it. New FFI: `kore_block_add_*_v`, `kore_block_get_*_v`, dictionary variants
- Rust float codecs keep NaN distinct from NULL (files written before this read exactly as before)
- Opt-in row groups (`KRGP` container, `write_file(..., row_group_rows=N)` or `KORE_ROW_GROUP_ROWS`): each group is a normal .kore block with a footer index of per-column min/max. `read_file(path, where=(col, lo, hi))` decodes only groups that can match (rows inside surviving groups are not filtered). 10M rows, 20 groups, range query: 763 ms -> 113 ms. Readers without row-group support reject these files, so it is off by default. Not yet: streaming/append writes, string statistics
- Column projection: `KoreReader::from_bytes_columns`, FFI `kore_read_bytes_columns`, Python `read_file(path, columns=[...])` and `to_arrow(path, columns=[...])`. Unrequested columns are not checksummed or decompressed (3 of 16 TPC-H lineitem columns: Arrow read 35 ms -> 7.6 ms)
- `conformance/`: fixtures for every on-disk variant (default, shuffle, string lengths, encrypted, version log) with language-neutral digests; checked by Rust and Python tests
- Python `read_file` on a raw Rust KORE file (no text header) now returns string and bool columns too
- Opt-in `KORE_STR_LENGTHS=1`: length-prefixed string layout (codec 8) instead of absolute offsets. On TPC-H lineitem (60k rows) the file shrinks from 1922 KB to 1250 KB (Parquet ZSTD: 1331 KB). Readers without codec 8 reject such files, so it is off by default
- Opt-in `KORE_SHUFFLE=1`: byte-plane shuffle + ZSTD (codec 7) on fixed-width columns, about 15% smaller on mixed numeric data. Readers without codec 7 (e.g. other-language native readers) reject such files, so it is off by default
- Stress tests: large roundtrip, truncation, bit flips, garbage decoders, concurrency

### Fixed
- Silent column drop: a damaged/missing/unknown `# Layout:` line over a kore-3 payload no longer falls back to the legacy reader (which returned only the numeric columns); `read_file`, `to_pandas`, `to_arrow`, `kore inspect` and MCP `kore_inspect` now raise a loud error, as does a header schema that disagrees with the payload. Pre-Layout legacy envelopes stay readable
- Python `to_pandas` preserves `None` as pandas missing values (nullable Int64/Float64/boolean) instead of failing; `from_pandas` stores missing strings as `None`, not the literal `'nan'`
- Python `from_arrow` keeps null strings as nulls (they were written as the text `None`)
- Python `from_arrow` no longer turns date, timestamp, time, duration, decimal, binary, nested or null columns into strings: it raises `TypeError` naming the column and Arrow type (uint64 above the int64 maximum too); dictionary-of-string is decoded
- Corrupt or truncated files no longer abort the process (bounds-checked parsing, size limits, column length check)
- ZSTD decode failure returned zeros; now an error
- RLE decoder read past the buffer; string decoder panicked on inverted offsets
- Shuffle `distributed_group_by`: COUNT/AVG were re-aggregated incorrectly
- Python: strings containing quotes, newlines or backslashes were corrupted; float `None` came back as NaN
- phase3 BOOL encoder was a generator

## [1.7.16] - 2026-08-11
### Changed
- Auto-bump version 1.7.15 → 1.7.16

## [1.7.15] - 2026-08-11
### Added
- Hive SerDe + Athena Lambda integration
- Spark write support + column pruning
- Docker deployment support
- DuckDB scanner extension
- Website + format spec v3.0 + benchmark suite
- Trino Connector SPI — native .kore file read
- Go publish support
- Spark DataSourceV2 connector
- kore-arrow — Apache Arrow RecordBatch bridge
- kore-store — 11 features for 100% Iceberg parity
- ClickHouse MergeTree-style storage engine

### Fixed
- Go publish — skip vet for CGo types

## [1.6.x] - 2026-06
### Added
- 8 language SDKs (Python, Node.js, Rust, Ruby, Java, C#, Go, PHP)
- CRC32 integrity checks
- SIMD-accelerated columnar operations
- SQL query engine
- Kafka connector
- GPU acceleration support
- Distributed processing framework
- JIT compilation support
