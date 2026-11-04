# Digital Life versioned log: OLD kore-store copy vs LATEST kore-store (`fileformat`), log formats 1 and 3

Question: if the owner's latest `kore-store` is brought into Digital Life, is log format 3 still worth it, and what is gained or lost?
Everything below is a measurement on one shared Windows machine in one paired run. Regressions are reported with the same prominence as gains. Nothing is claimed that was not measured.

## 1. What was compared

| | OLD | LATEST |
|---|---|---|
| tree | worktree `C:\Users\skathera\kw\fmt2-push` = `main-Digital-Life-AI` @ d8997ba8 (round 2) | worktree `C:\Users\skathera\kw\dl-latest-store`, branch `scratch-dl-latest-store` from d8997ba8, plus `git checkout origin/fileformat -- kore-store kore-core` (fileformat HEAD a980727d; last kore-store commit fe10e9fa). The checkout is staged but NOT committed on this branch; `Cargo.lock` gains the new store's dependencies (zstd, crc, aes-gcm, ...), resolved offline from the existing cache. |
| `kore-store` | old copy (LZ4) | latest: per column it compresses with BOTH LZ4 and zstd level 3 (`rayon::join`) and keeps the smaller; columns encoded in parallel (`par_iter`); per-column CRC32 and min/max stats; KRGP row groups exist but are opt-in and NOT used by the log (it calls `KoreWriter::to_bytes` / `KoreReader::from_bytes`) |
| `kore-core` | identical: `git diff d8997ba8 origin/fileformat -- kore-core` is empty | |
| `kore-self` | identical (same commit d8997ba8) | |
| build | `CARGO_TARGET_DIR=C:/Users/skathera/kw/target-dlold cargo build --release --offline -p kore-self --example bench_log_formats` | same with `target-dllatest` |

**Where `kore-store` is used by the log** (read from `kore-self/src/versioned/mod.rs`): only for format 1 segments (`encode_seg` / `decode_seg_bytes`: `enc == None` goes through `KoreWriter::to_bytes` / `KoreReader::from_bytes`). Format 2/3 segments are written and read by Digital Life's own codec (`codec.rs` + `hz.rs`). So the store swap changes format 1 bytes and speed, and can affect format 3 only indirectly (same process, allocator, rayon pool). The data confirms it: format 3 bytes are identical with both stores.

## 2. Tests on the LATEST-store worktree

`cd kore-self && CARGO_TARGET_DIR=C:/Users/skathera/kw/target-dllatest cargo test --offline --no-fail-fast` (debug): exit 0, **381 passed, 0 failed, 0 ignored** (unit tests 302; cli_bind 4; e2e_advisor 5; e2e_being 4; e2e_chat 3; e2e_ingest 1; e2e_learn 61; e2e_versioned 1). This includes the round-2 format 1/2/3 fixture, tamper, idempotence, forget, crash and compatibility tests.

## 3. Method

* Harness: `kore-self/examples/bench_log_formats.rs` (unchanged, round 2), dataset `rdata_N.jsonl` (realistic generator `benches/format_bench_gen_realistic.py`; the same files as round 2), batches of 1000 events = one version each, `--build-reps 2 --reps 5 --sql-lookups 5`, tamper 40 random bit flips at 10k and 100k (the harness skips tamper above 100k).
* Driver `kore-self/benches/run_latest_store_vs_old.sh`: per round o1, o3, l1, l3 back to back (o = OLD store, l = LATEST store, digit = log format), typeperf CPU sample (3 x 1 s) before and after every process. 10k and 100k: 5 rounds; 1M: 3 rounds (24 GB free on C: before the 1M run; threshold 15 GB). Tables: `kore-self/benches/latest_store_vs_old_tables.py`.
* Cells: median over rounds of the per-process median, [min-max] over rounds. Paired ratio A/B = value of A divided by value of B in the SAME round, median [min-max] over rounds. Below 1 = A is smaller/faster, except the bulk build rate row (events/s), where above 1 = A is faster.
* All 52 processes (40 at 10k/100k, 12 at 1M) exited 0. No run was repeated or dropped.
* **Load:** the machine was shared and busy. typeperf total CPU over all samples: 10k/100k set mean 87 % (min 49, max 100 %, 240 samples); 1M set mean 88 % (63-100 %, 72 samples). Absolute times are inflated; paired ratios are the more trustworthy numbers, and a ratio whose range straddles 1.00 is a tie / unresolved. Sizes, hashes, tamper and idempotence outcomes do not depend on load.
* `get_event` of format 1 vs format 3 is not a like-for-like lookup cost: format 1 `open()` decodes all segments eagerly so `get_event` is an in-memory lookup (sub-microsecond); format 3 opens lazily and `get_event` reads + verifies one segment and decodes one row (milliseconds), while its `open()` is much cheaper. The o3/o1 and l3/l1 get_event ratios (thousands) are listed only for completeness.

## 4. Main table (median [min-max]; paired ratios in section 5)

| metric | N | OLD + fmt 1 | OLD + fmt 3 | LATEST + fmt 1 | LATEST + fmt 3 |
|---|---|---|---|---|---|
| bytes / event (total on disk) | 10k | 227.6 | 88.2 | 123.9 | 88.2 |
| | 100k | 229.8 | 89.1 | 126.3 | 89.1 |
| | 1M | 229.8 | 89.2 | 126.2 | 89.2 |
| bulk build, events/s | 10k | 51,767 [44,350-53,543] | 43,011 [41,194-44,476] | 39,414 [32,153-44,616] | 45,983 [40,187-51,722] |
| | 100k | 42,475 [41,147-46,934] | 39,726 [36,780-41,965] | 29,704 [11,917-33,275] | 40,102 [36,268-42,866] |
| | 1M | 36,140 [28,442-41,171] | 34,058 [26,405-41,154] | 22,904 [8,734-27,548] | 26,373 [25,961-36,960] |
| re-ingest same events (no-op) | 10k | 26.6 ms [21.6-37.4] | 26.3 ms [21.8-30.5] | 24.9 ms [23.6-35.3] | 24.3 ms [21.4-31.0] |
| | 100k | 364 ms [270-509] | 375 ms [319-381] | 385 ms [319-409] | 388 ms [339-417] |
| | 1M | 5.26 s [4.55-5.77] | 5.59 s [4.56-7.64] | 5.66 s [4.99-5.89] | 5.53 s [4.76-6.35] |
| commit, 1 event/commit | 10k | 7.89 ms [7.23-8.67] | 5.83 ms [5.07-6.16] | 8.47 ms [8.06-9.75] | 5.56 ms [4.99-5.61] |
| | 100k | 8.93 ms [7.90-9.35] | 6.05 ms [5.65-6.40] | 10.42 ms [9.23-14.10] | 6.02 ms [5.56-7.30] |
| | 1M | 17.70 ms [16.08-22.02] | 7.79 ms [5.96-7.82] | 22.97 ms [19.53-24.46] | 8.51 ms [7.85-8.53] |
| commit, 1000-event batch | 10k | 10.93 ms [9.42-12.62] | 9.17 ms [7.56-9.90] | 13.77 ms [10.69-17.25] | 8.59 ms [7.90-9.85] |
| | 100k | 11.81 ms [10.60-12.01] | 10.03 ms [9.33-12.37] | 15.16 ms [14.75-21.71] | 9.63 ms [9.29-11.56] |
| | 1M | 30.23 ms [23.42-34.53] | 16.97 ms [15.76-26.71] | 48.27 ms [39.16-50.10] | 18.72 ms [18.12-21.32] |
| open() | 10k | 11.7 ms [10.2-28.3] | 4.5 ms [3.1-7.1] | 18.4 ms [17.5-21.0] | 4.1 ms [2.7-4.5] |
| | 100k | 139 ms [99-177] | 34 ms [28-39] | 211 ms [202-223] | 36 ms [29-58] |
| | 1M | 5.49 s [3.98-5.92] | 0.51 s [0.47-0.54] | 31.02 s [15.09-33.19] | 0.59 s [0.43-0.60] |
| verify() | 1M | 1.83 s [1.30-1.95] | 2.59 s [2.57-2.82] | 11.51 s [8.37-12.48] | 2.33 s [2.15-2.82] |
| open_at(mid version) | 10k | 4.6 ms [4.1-19.0] | 4.7 ms [3.7-4.9] | 9.1 ms [6.8-21.4] | 4.3 ms [3.7-13.0] |
| | 100k | 37 ms [33-82] | 35 ms [30-88] | 74 ms [63-82] | 37 ms [33-52] |
| | 1M | 3.49 s [2.90-3.90] | 6.72 s [4.64-7.72] | 20.49 s [14.61-24.62] | 6.35 s [5.99-7.50] |
| get_event(id), per op (see method note) | 10k | 0.4 us | 906 us [826-1060] | 0.4 us | 921 us [799-1230] |
| | 100k | 0.5 us | 1.30 ms [1.05-1.76] | 0.5 us | 1.42 ms [1.33-1.67] |
| | 1M | 0.7 us | 2.41 ms [2.14-2.69] | 0.6 us | 2.03 ms [1.80-2.27] |
| query result hashes equal across all 4 | all | MATCH | MATCH | MATCH | MATCH |
| tamper, 40 bit flips: detected / silent | 10k, 100k | 40/40, 0 (every run) | 40/40, 0 | 40/40, 0 | 40/40, 0 |

## 5. Summary

| question | answer (measured) |
|---|---|
| Format 1 size with LATEST store | 0.54-0.55x OLD at all N (229.8 -> 126.2 B/event at 1M). events dir 0.53x; revisions dir got LARGER (1.20-1.25x), revision_causes 1.03x. The latest store's format 1 size is a few bytes non-deterministic between runs (e.g. 126,227,829-126,229,225 at 1M); OLD is deterministic. |
| Format 1 speed with LATEST store | slower almost everywhere, and worse with N. Paired l1/o1 at 10k / 100k / 1M: bulk build rate 0.75 / 0.67 / 0.76 (one 1M round 0.21); open() 1.56 / 1.61 / 5.24; verify() 1.37 / 1.40 / 6.41; open_at(mid) 1.95 / 1.92 / 5.88; 1000-event commit 1.37 / 1.26 / 1.60; 1-event commit 1.15 / 1.27 / 1.21. Re-ingest (no-op) about a tie (0.89 / 1.04 / 1.08). |
| Format 3 with LATEST store | unchanged bytes (size_bytes 881,987 / 8,905,695 / 89,156,589 in every run of both stores). Speed l3/o3 ties (ranges straddle 1.00) except at 1M: bulk build 0.90 [0.77-0.98] (slightly slower) and 1-event commit 1.09 [1.09-1.32] (slightly slower). Format 3 segments do not go through kore-store; the cause of these small 1M differences was not investigated (load drift is plausible with 3 rounds). |
| Format 3 vs format 1 on the LATEST store (l3/l1) | format 3 still wins on every measured axis except get_event (method note) and SQL query time (ties): size 0.70-0.71x; open() 0.21 / 0.18 / 0.02; verify() 0.60 / 0.60 / 0.20; open_at(mid) 0.49 / 0.50 / 0.31; 1-event commit 0.62 / 0.54 / 0.37; 1000-event commit 0.69 / 0.62 / 0.44; bulk build rate 1.13 / 1.28 / 1.13 (faster). The latest store narrows the size gap (format 3 is 0.39x of format 1 on the OLD store, 0.71x on the LATEST) and widens the speed gap. |
| Format 3 vs format 1 on the OLD store (o3/o1), for reference | size 0.39x; open() 0.44 / 0.25 / 0.10; 1-event commit 0.74 / 0.68 / 0.37; bulk build rate 0.85 / 0.94 / 0.94 (format 3 slightly slower); at 1M verify() 1.54 and open_at(mid) 1.72 (format 3 SLOWER than format 1 on the OLD store). |
| Correctness | Query result hashes (full aggregate, range SQL and native, lookup check, as-of query check at first/mid/last version) MATCH across all 4 variants in every round at every N. Re-ingest of identical events: 0 new versions, 0 bytes, verify ok, in all 52 runs. Revision replay: format 3 creates 0 versions; format 1 creates one per batch (10/100/1000) with both stores (known: format 1 is not content-idempotent for revisions). Tamper (10k, 100k): 40/40 detected by verify() in every run of every variant; 0 silent, 0 harmless. `append` verify-after true everywhere. |

### Causes (what is known, what is not)

* Format 1 size gain: the latest writer tries zstd (level 3) next to LZ4 per column and keeps the smaller (`kore-store/src/writer.rs`, `try_best_compression`). Read from code; the per-column codec chosen inside the log segments was not dumped.
* Revisions dir growing (1.20-1.25x): revisions segments are small (about 20 rows per 1000-event batch). Plausibly the new fixed per-column overhead (CRC32, stats) outweighs the compression gain on tiny segments. Not verified.
* Format 1 slower build/commit: the latest writer compresses every column twice (LZ4 and zstd) plus CRC32/stats. Read from code, not profiled.
* Format 1 open/verify/open_at regression that grows with N (about 1.6x at 100k, 5-6x at 1M): NOT explained. Per-byte decode cost would scale linearly; the superlinear growth suggests contention (the latest store uses rayon inside each segment encode/decode while the log already processes segments in parallel, on a machine at about 90 % CPU) or memory pressure, but neither was measured. A bare-process profile of `KoreReader::from_bytes` on one events segment, old vs latest, would settle it (not done).
* Format 1 size non-determinism with the latest store: not investigated (the earlier scratch-dlff run saw the same).
* As-of `snapshot_hash` values differ between every run, also between rounds of the same variant (15 distinct values over 5 runs x 3 versions): the MANIFEST entry hash covers `recorded_at` (wall clock of the commit), so it is run-dependent and is not a cross-process comparison. Query results (`check` hashes) are what is compared.

### Not measured

* Memory use (peak RSS) of any variant.
* Tamper at 1M (the harness skips it above 100k).
* A bare-process (no harness live data) open / open_at, and any profile explaining the format 1 regressions above.
* Format 2 (not in this interleave; its segments use the same own codec as format 3).
* Cross-reading: a format 1 log written by the LATEST store opened by the OLD binary (expected to fail on zstd columns), or an existing OLD-store format 1 log opened, appended and verified by the LATEST binary (beyond what the fixture tests cover).
* Opt-in features of the latest store (KRGP row groups, `KORE_SHUFFLE`, encryption): not used by the log.
* Any platform other than this Windows machine; a quiet machine.

## 6. Full tables

Variants: o1 = OLD store + format 1, o3 = OLD store + format 3, l1 = LATEST store + format 1, l3 = LATEST store + format 3. Generated by `python -I kore-self/benches/latest_store_vs_old_tables.py RESDIR rdata N...`. Raw JSON, per-process logs, `load.txt`, `exit.txt` and the test log are in `C:\Users\skathera\kw\dl-latest-raw\` (`small\`, `big\`, `tests_latest.txt`; not committed).

#### N=10,000: median [min-max] over rounds of per-process medians (runs: o1=5, o3=5, l1=5, l3=5)

| metric | OLD store, fmt 1 | OLD store, fmt 3 | LATEST store, fmt 1 | LATEST store, fmt 3 |
|---|---|---|---|---|
| total size on disk | 2.276 MB [2.276 MB-2.276 MB] | 0.882 MB [0.882 MB-0.882 MB] | 1.239 MB [1.239 MB-1.239 MB] | 0.882 MB [0.882 MB-0.882 MB] |
| bytes / event (total) | 227.6 [227.6-227.6] | 88.2 [88.2-88.2] | 123.9 [123.9-123.9] | 88.2 [88.2-88.2] |
|   events dir | 2.205 MB [2.205 MB-2.205 MB] | 0.845 MB [0.845 MB-0.845 MB] | 1.157 MB [1.157 MB-1.157 MB] | 0.845 MB [0.845 MB-0.845 MB] |
|   revisions dir | 0.036 MB [0.036 MB-0.036 MB] | 0.017 MB [0.017 MB-0.017 MB] | 0.045 MB [0.045 MB-0.045 MB] | 0.017 MB [0.017 MB-0.017 MB] |
|   revision_causes dir | 0.028 MB [0.028 MB-0.028 MB] | 0.013 MB [0.013 MB-0.013 MB] | 0.029 MB [0.029 MB-0.029 MB] | 0.013 MB [0.013 MB-0.013 MB] |
|   MANIFEST | 0.007 MB [0.007 MB-0.007 MB] | 0.007 MB [0.007 MB-0.007 MB] | 0.007 MB [0.007 MB-0.007 MB] | 0.007 MB [0.007 MB-0.007 MB] |
| bulk build (rate), batches of 1000 | 51,767/s [44,350/s-53,543/s] | 43,011/s [41,194/s-44,476/s] | 39,414/s [32,153/s-44,616/s] | 45,983/s [40,187/s-51,722/s] |
| re-ingest same events (no-op) | 26.55 ms [21.56 ms-37.36 ms] | 26.29 ms [21.84 ms-30.53 ms] | 24.89 ms [23.56 ms-35.33 ms] | 24.30 ms [21.36 ms-31.02 ms] |
| commit: append 1 event/commit, per commit | 7.89 ms [7.23 ms-8.67 ms] | 5.83 ms [5.07 ms-6.16 ms] | 8.47 ms [8.06 ms-9.75 ms] | 5.56 ms [4.99 ms-5.61 ms] |
| commit: append 1000-event batch | 10.93 ms [9.42 ms-12.62 ms] | 9.17 ms [7.56 ms-9.90 ms] | 13.77 ms [10.69 ms-17.25 ms] | 8.59 ms [7.90 ms-9.85 ms] |
| open() | 11.66 ms [10.24 ms-28.29 ms] | 4.47 ms [3.07 ms-7.09 ms] | 18.40 ms [17.45 ms-21.01 ms] | 4.10 ms [2.69 ms-4.46 ms] |
| open() + decode latest snapshot | 13.82 ms [13.02 ms-28.74 ms] | 15.23 ms [13.89 ms-38.35 ms] | 20.41 ms [20.09 ms-26.72 ms] | 13.97 ms [13.48 ms-20.93 ms] |
| verify() | 11.39 ms [7.13 ms-13.73 ms] | 9.59 ms [8.92 ms-15.01 ms] | 15.67 ms [14.26 ms-16.36 ms] | 9.75 ms [8.79 ms-11.50 ms] |
| open_at(mid version) | 4.61 ms [4.05 ms-19.00 ms] | 4.70 ms [3.72 ms-4.87 ms] | 9.11 ms [6.75 ms-21.36 ms] | 4.26 ms [3.70 ms-13.01 ms] |
| get_event(id), per op | 0.4 us [0.3 us-0.4 us] | 906.0 us [826.3 us-1.06 ms] | 0.4 us [0.3 us-0.4 us] | 920.5 us [798.8 us-1.23 ms] |
| lookup: SQL registered ctx, per op | 15.27 ms [13.83 ms-17.58 ms] | 17.36 ms [17.08 ms-19.35 ms] | 13.99 ms [12.28 ms-16.06 ms] | 16.73 ms [15.60 ms-17.28 ms] |
| range query, SQL registered ctx | 11.42 ms [10.71 ms-14.09 ms] | 10.53 ms [9.94 ms-13.01 ms] | 12.42 ms [12.21 ms-13.51 ms] | 11.58 ms [10.34 ms-13.54 ms] |

#### N=10,000: paired ratios, same round (median [min-max])

| metric | l1/o1 | l3/o3 | o3/o1 | l3/l1 |
|---|---|---|---|---|
| total size on disk | 0.54 [0.54-0.54] | 1.00 [1.00-1.00] | 0.39 [0.39-0.39] | 0.71 [0.71-0.71] |
| bytes / event (total) | 0.54 [0.54-0.54] | 1.00 [1.00-1.00] | 0.39 [0.39-0.39] | 0.71 [0.71-0.71] |
|   events dir | 0.52 [0.52-0.52] | 1.00 [1.00-1.00] | 0.38 [0.38-0.38] | 0.73 [0.73-0.73] |
|   revisions dir | 1.25 [1.25-1.25] | 1.00 [1.00-1.00] | 0.46 [0.46-0.46] | 0.37 [0.37-0.37] |
|   revision_causes dir | 1.03 [1.03-1.03] | 1.00 [1.00-1.00] | 0.48 [0.48-0.48] | 0.46 [0.46-0.46] |
|   MANIFEST | 1.00 [1.00-1.00] | 1.00 [1.00-1.00] | 1.04 [1.04-1.04] | 1.04 [1.04-1.04] |
| bulk build (rate), batches of 1000 | 0.75 [0.60-1.01] | 1.09 [0.90-1.17] | 0.85 [0.78-0.99] | 1.13 [1.04-1.43] |
| re-ingest same events (no-op) | 0.89 [0.67-1.46] | 0.98 [0.80-1.12] | 0.82 [0.81-1.29] | 0.98 [0.64-1.13] |
| commit: append 1 event/commit, per commit | 1.15 [0.93-1.24] | 0.96 [0.91-1.03] | 0.74 [0.58-0.83] | 0.62 [0.57-0.67] |
| commit: append 1000-event batch | 1.37 [0.98-1.65] | 1.03 [0.86-1.07] | 0.78 [0.69-1.03] | 0.69 [0.49-0.74] |
| open() | 1.56 [0.62-1.80] | 0.76 [0.58-1.22] | 0.44 [0.12-0.64] | 0.21 [0.15-0.24] |
| open() + decode latest snapshot | 1.50 [0.72-1.57] | 0.89 [0.36-1.39] | 1.09 [0.53-2.25] | 0.68 [0.51-1.04] |
| verify() | 1.37 [1.19-2.29] | 1.02 [0.63-1.10] | 0.94 [0.81-1.34] | 0.60 [0.56-0.81] |
| open_at(mid version) | 1.95 [0.36-4.92] | 0.89 [0.76-3.50] | 0.90 [0.25-1.20] | 0.49 [0.21-1.43] |
| get_event(id), per op | 0.96 [0.81-1.36] | 1.00 [0.96-1.32] | 2288.98 [2152.23-3254.61] | 2346.01 [1924.90-3265.19] |
| lookup: SQL registered ctx, per op | 0.93 [0.80-1.02] | 0.95 [0.86-1.00] | 1.18 [0.97-1.30] | 1.22 [1.04-1.34] |
| range query, SQL registered ctx | 1.08 [0.96-1.18] | 1.08 [0.80-1.30] | 0.96 [0.71-1.16] | 0.88 [0.84-1.11] |

Query result hashes (7 values: fullagg, range, range native, lookup, as-of query check per as-of version), all 4 variants x all rounds: MATCH. Values: {'fullagg': 'e48840f2cf96e13e', 'range': '4ef82399f57b7786', 'lookup': 23217, 'range_native': '4ef82399f57b7786', 'asof1.check': 'ff5e991879c1d24a', 'asof5.check': 'fcce7f41df8c1e04', 'asof10.check': '0a7e82bbc5ee6a59'}

- o1: 15 distinct as-of snapshot_hash values over 5 runs x 3 versions
- o3: 15 distinct as-of snapshot_hash values over 5 runs x 3 versions
- l1: 15 distinct as-of snapshot_hash values over 5 runs x 3 versions
- l3: 15 distinct as-of snapshot_hash values over 5 runs x 3 versions

| fact | o1 | o3 | l1 | l3 |
|---|---|---|---|---|
| re-ingest: new versions created | 0 | 0 | 0 | 0 |
| re-ingest: size delta bytes | 0 | 0 | 0 | 0 |
| re-ingest: verify ok | True | True | True | True |
| revision replay: new versions | 10 | 0 | 10 | 0 |
| file count | 32 | 32 | 32 | 32 |
| append: verify after | True | True | True | True |
| tamper trials | 40 | 40 | 40 | 40 |
| tamper detected by verify() | 40 | 40 | 40 | 40 |
| tamper detected only by open() | 0 | 0 | 0 | 0 |
| tamper silent data change | 0 | 0 | 0 | 0 |
| tamper harmless | 0 | 0 | 0 | 0 |
| size_bytes distinct values | 2,275,960 | 881,987 | 1,238,629, 1,238,631, 1,238,639 | 881,987 |

#### N=100,000: median [min-max] over rounds of per-process medians (runs: o1=5, o3=5, l1=5, l3=5)

| metric | OLD store, fmt 1 | OLD store, fmt 3 | LATEST store, fmt 1 | LATEST store, fmt 3 |
|---|---|---|---|---|
| total size on disk | 22.977 MB [22.977 MB-22.977 MB] | 8.906 MB [8.906 MB-8.906 MB] | 12.632 MB [12.632 MB-12.632 MB] | 8.906 MB [8.906 MB-8.906 MB] |
| bytes / event (total) | 229.8 [229.8-229.8] | 89.1 [89.1-89.1] | 126.3 [126.3-126.3] | 89.1 [89.1-89.1] |
|   events dir | 22.208 MB [22.208 MB-22.208 MB] | 8.509 MB [8.509 MB-8.509 MB] | 11.767 MB [11.766 MB-11.767 MB] | 8.509 MB [8.509 MB-8.509 MB] |
|   revisions dir | 0.424 MB [0.424 MB-0.424 MB] | 0.195 MB [0.195 MB-0.195 MB] | 0.511 MB [0.511 MB-0.511 MB] | 0.195 MB [0.195 MB-0.195 MB] |
|   revision_causes dir | 0.281 MB [0.281 MB-0.281 MB] | 0.134 MB [0.134 MB-0.134 MB] | 0.290 MB [0.290 MB-0.290 MB] | 0.134 MB [0.134 MB-0.134 MB] |
|   MANIFEST | 0.065 MB [0.065 MB-0.065 MB] | 0.067 MB [0.067 MB-0.067 MB] | 0.065 MB [0.065 MB-0.065 MB] | 0.067 MB [0.067 MB-0.067 MB] |
| bulk build (rate), batches of 1000 | 42,475/s [41,147/s-46,934/s] | 39,726/s [36,780/s-41,965/s] | 29,704/s [11,917/s-33,275/s] | 40,102/s [36,268/s-42,866/s] |
| re-ingest same events (no-op) | 363.71 ms [270.02 ms-509.39 ms] | 374.68 ms [319.43 ms-380.62 ms] | 384.93 ms [319.48 ms-408.82 ms] | 388.44 ms [339.30 ms-417.28 ms] |
| commit: append 1 event/commit, per commit | 8.93 ms [7.90 ms-9.35 ms] | 6.05 ms [5.65 ms-6.40 ms] | 10.42 ms [9.23 ms-14.10 ms] | 6.02 ms [5.56 ms-7.30 ms] |
| commit: append 1000-event batch | 11.81 ms [10.60 ms-12.01 ms] | 10.03 ms [9.33 ms-12.37 ms] | 15.16 ms [14.75 ms-21.71 ms] | 9.63 ms [9.29 ms-11.56 ms] |
| open() | 138.79 ms [99.03 ms-176.74 ms] | 34.27 ms [28.32 ms-39.40 ms] | 210.54 ms [201.66 ms-222.99 ms] | 35.52 ms [28.66 ms-58.41 ms] |
| open() + decode latest snapshot | 173.17 ms [153.56 ms-203.62 ms] | 150.94 ms [128.12 ms-183.77 ms] | 251.41 ms [220.58 ms-252.46 ms] | 159.67 ms [131.67 ms-207.02 ms] |
| verify() | 83.79 ms [59.72 ms-121.10 ms] | 67.91 ms [56.49 ms-78.48 ms] | 115.56 ms [107.24 ms-117.65 ms] | 64.52 ms [59.28 ms-101.82 ms] |
| open_at(mid version) | 37.16 ms [33.10 ms-82.07 ms] | 35.01 ms [30.11 ms-88.00 ms] | 74.44 ms [63.45 ms-81.86 ms] | 37.47 ms [32.80 ms-51.93 ms] |
| get_event(id), per op | 0.5 us [0.4 us-0.8 us] | 1.30 ms [1.05 ms-1.76 ms] | 0.5 us [0.4 us-0.7 us] | 1.42 ms [1.33 ms-1.67 ms] |
| lookup: SQL registered ctx, per op | 153.52 ms [110.64 ms-199.08 ms] | 126.57 ms [119.90 ms-186.65 ms] | 136.68 ms [117.57 ms-213.24 ms] | 157.68 ms [124.12 ms-217.22 ms] |
| range query, SQL registered ctx | 81.98 ms [75.44 ms-145.24 ms] | 88.34 ms [79.35 ms-205.83 ms] | 92.26 ms [77.42 ms-160.00 ms] | 91.44 ms [87.78 ms-130.58 ms] |

#### N=100,000: paired ratios, same round (median [min-max])

| metric | l1/o1 | l3/o3 | o3/o1 | l3/l1 |
|---|---|---|---|---|
| total size on disk | 0.55 [0.55-0.55] | 1.00 [1.00-1.00] | 0.39 [0.39-0.39] | 0.70 [0.70-0.70] |
| bytes / event (total) | 0.55 [0.55-0.55] | 1.00 [1.00-1.00] | 0.39 [0.39-0.39] | 0.70 [0.70-0.70] |
|   events dir | 0.53 [0.53-0.53] | 1.00 [1.00-1.00] | 0.38 [0.38-0.38] | 0.72 [0.72-0.72] |
|   revisions dir | 1.21 [1.21-1.21] | 1.00 [1.00-1.00] | 0.46 [0.46-0.46] | 0.38 [0.38-0.38] |
|   revision_causes dir | 1.03 [1.03-1.03] | 1.00 [1.00-1.00] | 0.48 [0.48-0.48] | 0.46 [0.46-0.46] |
|   MANIFEST | 1.00 [1.00-1.00] | 1.00 [1.00-1.00] | 1.04 [1.04-1.04] | 1.04 [1.04-1.04] |
| bulk build (rate), batches of 1000 | 0.67 [0.27-0.81] | 1.01 [0.86-1.17] | 0.94 [0.84-0.97] | 1.28 [1.19-3.60] |
| re-ingest same events (no-op) | 1.04 [0.80-1.18] | 1.06 [0.93-1.14] | 1.05 [0.72-1.18] | 1.02 [0.88-1.06] |
| commit: append 1 event/commit, per commit | 1.27 [1.11-1.51] | 1.01 [0.91-1.14] | 0.68 [0.64-0.78] | 0.54 [0.43-0.70] |
| commit: append 1000-event batch | 1.26 [1.23-1.85] | 0.96 [0.81-1.03] | 0.85 [0.78-1.09] | 0.62 [0.44-0.78] |
| open() | 1.61 [1.22-2.13] | 1.05 [0.84-1.48] | 0.25 [0.19-0.36] | 0.18 [0.13-0.27] |
| open() + decode latest snapshot | 1.44 [1.24-1.55] | 1.09 [1.03-1.33] | 0.87 [0.76-0.97] | 0.63 [0.60-0.83] |
| verify() | 1.40 [0.90-1.80] | 1.03 [0.87-1.80] | 0.76 [0.47-1.23] | 0.60 [0.51-0.94] |
| open_at(mid version) | 1.92 [0.95-2.20] | 1.09 [0.40-1.51] | 0.93 [0.63-1.07] | 0.50 [0.45-0.71] |
| get_event(id), per op | 0.93 [0.87-1.03] | 1.05 [0.81-1.59] | 2269.14 [2024.67-3266.17] | 2995.13 [1989.25-3347.28] |
| lookup: SQL registered ctx, per op | 1.07 [0.77-1.24] | 1.01 [0.68-1.72] | 0.94 [0.82-1.08] | 1.05 [0.65-1.85] |
| range query, SQL registered ctx | 1.06 [0.80-1.61] | 0.99 [0.44-1.52] | 1.05 [0.68-2.07] | 0.95 [0.57-1.69] |

Query result hashes (7 values: fullagg, range, range native, lookup, as-of query check per as-of version), all 4 variants x all rounds: MATCH. Values: {'fullagg': 'ce38e2a29fa1e289', 'range': '190a32589916e12d', 'lookup': 29534, 'range_native': '190a32589916e12d', 'asof1.check': 'ff5e991879c1d24a', 'asof50.check': '2650b25bc385eab1', 'asof100.check': '6252390b073b376f'}

- o1: 15 distinct as-of snapshot_hash values over 5 runs x 3 versions
- o3: 15 distinct as-of snapshot_hash values over 5 runs x 3 versions
- l1: 15 distinct as-of snapshot_hash values over 5 runs x 3 versions
- l3: 15 distinct as-of snapshot_hash values over 5 runs x 3 versions

| fact | o1 | o3 | l1 | l3 |
|---|---|---|---|---|
| re-ingest: new versions created | 0 | 0 | 0 | 0 |
| re-ingest: size delta bytes | 0 | 0 | 0 | 0 |
| re-ingest: verify ok | True | True | True | True |
| revision replay: new versions | 100 | 0 | 100 | 0 |
| file count | 302 | 302 | 302 | 302 |
| append: verify after | True | True | True | True |
| tamper trials | 40 | 40 | 40 | 40 |
| tamper detected by verify() | 40 | 40 | 40 | 40 |
| tamper detected only by open() | 0 | 0 | 0 | 0 |
| tamper silent data change | 0 | 0 | 0 | 0 |
| tamper harmless | 0 | 0 | 0 | 0 |
| size_bytes distinct values | 22,976,964 | 8,905,695 | 12,632,301, 12,632,319, 12,632,366, 12,632,383, 12,632,431 | 8,905,695 |

#### N=1,000,000: median [min-max] over rounds of per-process medians (runs: o1=3, o3=3, l1=3, l3=3)

| metric | OLD store, fmt 1 | OLD store, fmt 3 | LATEST store, fmt 1 | LATEST store, fmt 3 |
|---|---|---|---|---|
| total size on disk | 229.820 MB [229.820 MB-229.820 MB] | 89.157 MB [89.157 MB-89.157 MB] | 126.228 MB [126.228 MB-126.229 MB] | 89.157 MB [89.157 MB-89.157 MB] |
| bytes / event (total) | 229.8 [229.8-229.8] | 89.2 [89.2-89.2] | 126.2 [126.2-126.2] | 89.2 [89.2-89.2] |
|   events dir | 222.067 MB [222.067 MB-222.067 MB] | 85.167 MB [85.167 MB-85.167 MB] | 117.510 MB [117.510 MB-117.510 MB] | 85.167 MB [85.167 MB-85.167 MB] |
|   revisions dir | 4.299 MB [4.299 MB-4.299 MB] | 1.981 MB [1.981 MB-1.981 MB] | 5.176 MB [5.176 MB-5.177 MB] | 1.981 MB [1.981 MB-1.981 MB] |
|   revision_causes dir | 2.809 MB [2.809 MB-2.809 MB] | 1.340 MB [1.340 MB-1.340 MB] | 2.897 MB [2.897 MB-2.897 MB] | 1.340 MB [1.340 MB-1.340 MB] |
|   MANIFEST | 0.645 MB [0.645 MB-0.645 MB] | 0.669 MB [0.669 MB-0.669 MB] | 0.645 MB [0.645 MB-0.645 MB] | 0.669 MB [0.669 MB-0.669 MB] |
| bulk build (rate), batches of 1000 | 36,140/s [28,442/s-41,171/s] | 34,058/s [26,405/s-41,154/s] | 22,904/s [8,734/s-27,548/s] | 26,373/s [25,961/s-36,960/s] |
| re-ingest same events (no-op) | 5.26 s [4.55 s-5.77 s] | 5.59 s [4.56 s-7.64 s] | 5.66 s [4.99 s-5.89 s] | 5.53 s [4.76 s-6.35 s] |
| commit: append 1 event/commit, per commit | 17.70 ms [16.08 ms-22.02 ms] | 7.79 ms [5.96 ms-7.82 ms] | 22.97 ms [19.53 ms-24.46 ms] | 8.51 ms [7.85 ms-8.53 ms] |
| commit: append 1000-event batch | 30.23 ms [23.42 ms-34.53 ms] | 16.97 ms [15.76 ms-26.71 ms] | 48.27 ms [39.16 ms-50.10 ms] | 18.72 ms [18.12 ms-21.32 ms] |
| open() | 5.49 s [3.98 s-5.92 s] | 508.69 ms [468.78 ms-543.15 ms] | 31.02 s [15.09 s-33.19 s] | 585.54 ms [428.70 ms-596.20 ms] |
| open() + decode latest snapshot | 2.78 s [2.49 s-2.94 s] | 3.22 s [3.04 s-3.29 s] | 5.89 s [4.95 s-6.08 s] | 3.16 s [3.00 s-3.62 s] |
| verify() | 1.83 s [1.30 s-1.95 s] | 2.59 s [2.57 s-2.82 s] | 11.51 s [8.37 s-12.48 s] | 2.33 s [2.15 s-2.82 s] |
| open_at(mid version) | 3.49 s [2.90 s-3.90 s] | 6.72 s [4.64 s-7.72 s] | 20.49 s [14.61 s-24.62 s] | 6.35 s [5.99 s-7.50 s] |
| get_event(id), per op | 0.7 us [0.4 us-0.7 us] | 2.41 ms [2.14 ms-2.69 ms] | 0.6 us [0.5 us-0.9 us] | 2.03 ms [1.80 ms-2.27 ms] |
| lookup: SQL registered ctx, per op | 2.17 s [1.91 s-2.28 s] | 1.94 s [1.93 s-2.45 s] | 2.16 s [2.09 s-2.51 s] | 2.13 s [1.62 s-2.56 s] |
| range query, SQL registered ctx | 986.36 ms [886.14 ms-1.24 s] | 1.11 s [1.06 s-1.23 s] | 1.20 s [1.16 s-1.57 s] | 1.23 s [977.22 ms-1.35 s] |

#### N=1,000,000: paired ratios, same round (median [min-max])

| metric | l1/o1 | l3/o3 | o3/o1 | l3/l1 |
|---|---|---|---|---|
| total size on disk | 0.55 [0.55-0.55] | 1.00 [1.00-1.00] | 0.39 [0.39-0.39] | 0.71 [0.71-0.71] |
| bytes / event (total) | 0.55 [0.55-0.55] | 1.00 [1.00-1.00] | 0.39 [0.39-0.39] | 0.71 [0.71-0.71] |
|   events dir | 0.53 [0.53-0.53] | 1.00 [1.00-1.00] | 0.38 [0.38-0.38] | 0.72 [0.72-0.72] |
|   revisions dir | 1.20 [1.20-1.20] | 1.00 [1.00-1.00] | 0.46 [0.46-0.46] | 0.38 [0.38-0.38] |
|   revision_causes dir | 1.03 [1.03-1.03] | 1.00 [1.00-1.00] | 0.48 [0.48-0.48] | 0.46 [0.46-0.46] |
|   MANIFEST | 1.00 [1.00-1.00] | 1.00 [1.00-1.00] | 1.04 [1.04-1.04] | 1.04 [1.04-1.04] |
| bulk build (rate), batches of 1000 | 0.76 [0.21-0.81] | 0.90 [0.77-0.98] | 0.94 [0.93-1.00] | 1.13 [0.96-4.23] |
| re-ingest same events (no-op) | 1.08 [1.02-1.10] | 1.14 [0.62-1.21] | 0.97 [0.87-1.68] | 0.98 [0.95-1.08] |
| commit: append 1 event/commit, per commit | 1.21 [1.04-1.38] | 1.09 [1.09-1.32] | 0.37 [0.35-0.44] | 0.37 [0.35-0.40] |
| commit: append 1000-event batch | 1.60 [1.45-1.67] | 1.07 [0.70-1.35] | 0.72 [0.52-0.77] | 0.44 [0.37-0.46] |
| open() | 5.24 [3.79-6.05] | 1.10 [0.84-1.25] | 0.10 [0.08-0.13] | 0.02 [0.02-0.03] |
| open() + decode latest snapshot | 2.00 [1.99-2.19] | 1.04 [0.91-1.12] | 1.10 [1.09-1.32] | 0.61 [0.52-0.61] |
| verify() | 6.41 [6.28-6.44] | 0.83 [0.82-1.10] | 1.54 [1.33-1.98] | 0.20 [0.17-0.34] |
| open_at(mid version) | 5.88 [5.04-6.31] | 1.12 [0.82-1.29] | 1.72 [1.60-2.22] | 0.31 [0.30-0.41] |
| get_event(id), per op | 1.12 [0.88-1.27] | 0.94 [0.67-0.95] | 3399.75 [3080.58-6038.02] | 3606.81 [2306.85-3645.24] |
| lookup: SQL registered ctx, per op | 1.10 [1.00-1.10] | 1.04 [0.84-1.10] | 1.01 [0.89-1.08] | 0.98 [0.77-1.02] |
| range query, SQL registered ctx | 1.22 [0.93-1.77] | 1.10 [0.92-1.11] | 1.13 [0.99-1.20] | 1.02 [0.62-1.17] |

Query result hashes (7 values: fullagg, range, range native, lookup, as-of query check per as-of version), all 4 variants x all rounds: MATCH. Values: {'fullagg': 'd561709188a27bc3', 'range': 'ba51af61a17e1790', 'lookup': 45218, 'range_native': 'ba51af61a17e1790', 'asof1.check': 'ff5e991879c1d24a', 'asof500.check': '1173929795fa3c82', 'asof1000.check': '4b45d7a8dd2e6637'}

- o1: 9 distinct as-of snapshot_hash values over 3 runs x 3 versions
- o3: 9 distinct as-of snapshot_hash values over 3 runs x 3 versions
- l1: 9 distinct as-of snapshot_hash values over 3 runs x 3 versions
- l3: 9 distinct as-of snapshot_hash values over 3 runs x 3 versions

| fact | o1 | o3 | l1 | l3 |
|---|---|---|---|---|
| re-ingest: new versions created | 0 | 0 | 0 | 0 |
| re-ingest: size delta bytes | 0 | 0 | 0 | 0 |
| re-ingest: verify ok | True | True | True | True |
| revision replay: new versions | 1000 | 0 | 1000 | 0 |
| file count | 3002 | 3002 | 3002 | 3002 |
| append: verify after | True | True | True | True |
| tamper trials | None | None | None | None |
| tamper detected by verify() | None | None | None | None |
| tamper detected only by open() | None | None | None | None |
| tamper silent data change | None | None | None | None |
| tamper harmless | None | None | None | None |
| size_bytes distinct values | 229,819,558 | 89,156,589 | 126,227,829, 126,228,043, 126,229,225 | 89,156,589 |

