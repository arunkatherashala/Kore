# Owner's newer `kore-store` (branch `fileformat`) vs the Digital Life copy, measured on the versioned log

Read-only comparison. Everything below is a measurement on one shared, saturated machine; nothing is claimed beyond the numbers shown. Regressions and ties are reported with the same prominence as gains. No "fastest" claim is made without the paired data next to it.

## 1. What was compared

| | OLD | NEW |
|---|---|---|
| tree | `self-b6` @ 5bcf3f68, detached worktree `C:\Users\skathera\kw\scratch-old` | worktree `C:\Users\skathera\kw\scratch-dlff` (branch `scratch-dl-on-fileformat`): the same `self-b6` plus `kore-store` and `kore-core` checked out from `origin/fileformat` (staged, uncommitted) |
| `kore-store` | 0.1.0, format v2 (Raw/Rle/Delta/Dict/NanRaw/Lz4) | 1.6.0 (adds Zstd, ZstdShuffle, StrLen codecs, per-chunk CRC32, rayon parallel encode/decode, ...) |
| `kore-core` | identical in both trees (`git diff` of `kore-core` between the two trees is empty) | |
| `kore-self/src/versioned/*` | identical in both trees (`diff -rq` empty) | |
| build | `CARGO_TARGET_DIR=C:/Users/skathera/kw/target-scratchold`, release, `--offline` | `CARGO_TARGET_DIR=C:/Users/skathera/kw/target-scratchff`, release, `--offline` |

The log code is byte-for-byte the same on both sides; only the segment encoder/decoder underneath it (`kore_store::KoreWriter::to_bytes` / `KoreReader::from_bytes`) differs. The new `kore-store` pulls in `zstd`, `crc`, `aes-gcm`, `sha2`, `pbkdf2`, `rand`, `rayon`, `memmap2`; they resolved offline from the existing lock/cache, nothing was added by this benchmark.

Harness: the existing `kore-self/examples/bench_log_formats.rs` (unchanged), `benches/format_bench_gen.py` (uniform text, seed 20261031) and `benches/format_bench_gen_realistic.py` (realistic mix, seed 20261101), method from `docs/format_bench.md`. New files, all in `kore-self/` of the scratch-dlff branch (committed there, not pushed): `benches/run_ff_vs_old.sh` (interleaving driver), `benches/ff_vs_old_tables.py` (tables), `examples/xcompat.rs` (cross-compat probe; the same file was copied untracked into the old tree).

Datasets (SHA-256 identical to those recorded in `docs/format_bench.md`): `data_10000` 0ab905ae..1a61, `data_100000` a7c1611c..c797, `rdata_10000` 9063a507..c11f, `rdata_100000` 2118d09a..8577. Events: 8 sources, 5 kinds, unique text, one revision per 50 events; loaded in batches of 1000 (one version per batch).

## 2. Commands

```
# builds (Git Bash)
cd C:\Users\skathera\kw\scratch-old   # OLD
CARGO_TARGET_DIR=C:/Users/skathera/kw/target-scratchold cargo build --release --offline -p kore-self --example bench_log_formats --example xcompat
cd C:\Users\skathera\kw\scratch-dlff  # NEW
CARGO_TARGET_DIR=C:/Users/skathera/kw/target-scratchff  cargo build --release --offline -p kore-self --example bench_log_formats --example xcompat

# data (temp dir only)
python -I kore-self/benches/format_bench_gen.py data_N.jsonl N            # seed 20261031
python -I kore-self/benches/format_bench_gen_realistic.py rdata_N.jsonl N # seed 20261101

# main run: for each dataset and N, 5 repetitions; each repetition runs OLD and NEW back to back,
# alternating which goes first (odd reps old first, even reps new first)
sh kore-self/benches/run_ff_vs_old.sh <resdir> "10000 100000" 5
#   per process:  bench_log_formats --data D --n N --work W --out R.json --build-reps 2 --reps 5 --tamper-trials T
#   T = 100 at N=10k, 40 at N=100k (random bit flips; positions are seeded by file sizes so old and new flip different bytes)

python -I kore-self/benches/ff_vs_old_tables.py <resdir>
```

Raw JSON, per-process logs, `load.txt` and the generated `tables.md` are in `C:\Users\skathera\AppData\Local\Temp\ffcmp\res\` (not in the repo).

N = 1,000,000 was NOT run: the machine was saturated and one 100k run already took 3 to 10 minutes per process.

How the table cells are built: each process run already reports a median over 5 timed repetitions (build: 2 repetitions). The tables take those per-process medians for the 5 (or 3, see below) paired process runs and give the median and [min-max] across them, plus the median [min-max] of the per-pair ratio new/old (from the pair run back to back). A ratio above 1.00 means NEW is slower or larger. For throughput rows (events/s) the ratio is also new/old, so below 1.00 means NEW is slower.

## 3. Run conditions and load (important)

- Machine: Windows 11 Enterprise, 8 logical CPUs, C: drive 99 to 100 % full (1.5 to 7.5 GB free during the run).
- The machine was NOT idle. Sibling `cargo`/`rustc`/`python` jobs (another agent's builds/benchmarks) ran throughout. Spot checks with `typeperf` while the benchmark was running showed 100 % total CPU.
- The `cpu_before/cpu_after` values in `load.txt` are WRONG by a constant factor: my `load()` helper averaged lines 2-4 of the `typeperf` output, and line 2 is the CSV header (parses as 0), so the printed value is (s1+s2)/3, i.e. real = printed x 1.5. Printed 66-67 % (almost every sample from the 100k phase) means about 100 % real; the lowest printed values (25 %, 36 %, 38 %, 40 %, 41 %, 42 %) mean about 38 to 63 % real. So load was between roughly 40 % and 100 %, and at saturation for most of the 100k phase. The sampling bug was found after the run; it was not re-run.
- Consequences: absolute times are inflated and noisy (min-max ranges below show it, e.g. N=100k open 284 to 772 ms for OLD alone). The NEW build uses rayon threads for encode/decode, which are expected to be hurt more than a single-threaded path when the CPU is already saturated by others; I did not measure that interaction. Interleaving old/new back to back reduces but does not remove load drift. The paired-ratio column is the more trustworthy number; treat anything with a [min-max] range that straddles 1.00 as a tie or unresolved.
- Failed runs: N=100k realistic, rep 2 (both builds) failed with `StorageFull` (disk full from other processes on C:). N=100k realistic rep 3 OLD failed because I deleted its work directory while it was running (my own error while cleaning the disk-full leftovers); rep 3 NEW completed but is unpaired and excluded. So realistic N=100k has 3 paired runs (reps 1, 4, 5); all other cells have 5. No reruns were done.
- Exit codes: every other run exited 0 (37 of 40 runs).

## 4. Results

Sizes are deterministic for OLD (identical across runs). NEW sizes vary by a few bytes between runs on the same input (e.g. N=100k uniform 9,892,144 to 9,892,399), so the NEW encoder is not fully deterministic (cause not investigated; plausibly a choice between codecs by size, or thread-dependent; unverified).

"single-event commit (b=1)" is the mean ms per `append_events` of one event over 100 commits (includes fsync of segments + MANIFEST; on this Windows machine fsync dominates, so OLD and NEW are expected to be close). "bulk load" is 1000-event batches into a fresh log, 2 builds per process. "open" is `VersionedLog::open` (reads and sha256-verifies every segment, rebuilds the hash index). "id lookup" has no id-to-row API in the log; the rows are native scan of the snapshot and `SELECT ... WHERE event_id = ...` through `kore-sql` on a registered context (see `docs/format_bench.md`). "range aggregate" is `SELECT kind, COUNT(*) ... WHERE occurred_at >= t1 AND occurred_at < t2 GROUP BY kind` through SQL, plus a native Rust loop. "as-of" is `open_at(AsOf::Version(v))` at the first, middle and last version, alone and with SQL registration plus two queries.


### uniform text, N=10,000, 5 paired process runs

| metric | unit | old median [min-max] | new median [min-max] | new/old median of paired ratios [min-max] |
|---|---|---|---|---|
| on-disk size | bytes | 1,618,643 [1,618,643-1,618,643] | 985,323 [985,317-985,333] | 0.61 [0.61-0.61] |
| file count | files | 32.0 [32.0-32.0] | 32.0 [32.0-32.0] | 1.00 [1.00-1.00] |
| size: events dir | bytes | 1,547,358 [1,547,358-1,547,358] | 903,578 [903,574-903,588] | 0.58 [0.58-0.58] |
| size: revisions dir | bytes | 36,282 [36,282-36,282] | 45,551 [45,545-45,561] | 1.26 [1.26-1.26] |
| size: MANIFEST | bytes | 6,804 [6,804-6,804] | 6,804 [6,804-6,804] | 1.00 [1.00-1.00] |
| bulk load, batch 1000 | events/s | 39,400 [34,693-41,365] | 28,119 [12,563-35,309] | 0.70 [0.32-1.01] |
| open (verify all segments) | ms | 36.8 [31.7-43.3] | 48.3 [40.0-111.6] | 1.38 [1.08-3.34] |
| verify() | ms | 30.8 [27.3-38.9] | 46.0 [38.6-63.4] | 1.41 [1.12-2.06] |
| has_event per op | us | 0.041 [0.034-0.046] | 0.042 [0.036-0.047] | 0.95 [0.91-1.38] |
| id lookup, native scan per op | us | 24.4 [19.9-33.6] | 28.4 [22.5-78.7] | 1.13 [0.85-3.94] |
| id lookup, SQL registered per op | us | 17,557 [13,534-28,464] | 13,885 [13,397-18,595] | 0.92 [0.47-1.06] |
| register_into (snapshot->SQL) | ms | 9.225 [6.564-10.9] | 9.044 [8.671-10.4] | 0.94 [0.89-1.56] |
| range agg, SQL registered | ms | 17.3 [12.9-23.3] | 15.4 [13.3-16.0] | 0.88 [0.69-1.03] |
| range agg, native loop | ms | 0.286 [0.174-0.405] | 0.164 [0.139-0.313] | 0.77 [0.43-0.93] |
| full agg, SQL registered | ms | 8.234 [5.737-10.1] | 7.234 [6.606-8.225] | 0.87 [0.82-1.15] |
| single-event commit (b=1) | ms | 14.6 [11.7-14.7] | 16.4 [12.9-21.7] | 1.13 [1.00-1.48] |
| 1000-event commit | ms | 21.3 [16.1-21.7] | 24.0 [17.6-43.4] | 1.13 [0.97-2.00] |
| as-of v1: open_at | ms | 3.697 [1.504-4.082] | 3.727 [3.253-4.314] | 1.17 [0.92-2.16] |
| as-of v1: open_at+register+queries | ms | 5.765 [3.070-6.332] | 5.474 [5.366-5.992] | 1.04 [0.86-1.75] |
| as-of v10: open_at | ms | 30.8 [22.4-35.7] | 36.4 [35.6-55.0] | 1.30 [1.15-1.63] |
| as-of v10: open_at+register+queries | ms | 51.9 [39.7-62.0] | 57.6 [53.5-77.2] | 1.12 [0.96-1.35] |
| as-of v5: open_at | ms | 16.2 [9.598-17.8] | 18.3 [17.0-23.0] | 1.16 [1.02-1.78] |
| as-of v5: open_at+register+queries | ms | 28.4 [17.5-29.9] | 27.5 [25.2-34.5] | 1.05 [0.92-1.44] |

Result-hash equality, all runs old and new: lookup/check: EQUAL; range/check: EQUAL; fullagg/check: EQUAL; range/native_rust_check: EQUAL; fullagg/native_rust_check: EQUAL
- asof v1: check EQUAL, events_in_snapshot [1000]
- asof v10: check EQUAL, events_in_snapshot [10000]
- asof v5: check EQUAL, events_in_snapshot [5000]
- tamper old: trials=500, detected by verify=500, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'MANIFEST:verify_detected': 10, 'events:verify_detected': 455, 'revision_causes:verify_detected': 30, 'revisions:verify_detected': 5}
- tamper new: trials=500, detected by verify=500, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'MANIFEST:verify_detected': 4, 'events:verify_detected': 467, 'revision_causes:verify_detected': 9, 'revisions:verify_detected': 20}
- re-ingest old: new versions created=[0], event rows before/after=10000/10000, size delta=[0], verify_ok=True, seconds median=0.057; revisions replay new versions=[10]
- re-ingest new: new versions created=[0], event rows before/after=10000/10000, size delta=[0], verify_ok=True, seconds median=0.042; revisions replay new versions=[10]
- append verify_after: old=True new=True
- bytes per event (size_bytes / N, includes revisions + MANIFEST): old 161.9, new 98.5

### uniform text, N=100,000, 5 paired process runs

| metric | unit | old median [min-max] | new median [min-max] | new/old median of paired ratios [min-max] |
|---|---|---|---|---|
| on-disk size | bytes | 16,177,799 [16,177,799-16,177,799] | 9,892,327 [9,892,144-9,892,399] | 0.61 [0.61-0.61] |
| file count | files | 302.0 [302.0-302.0] | 302.0 [302.0-302.0] | 1.00 [1.00-1.00] |
| size: events dir | bytes | 15,408,127 [15,408,127-15,408,127] | 9,026,115 [9,026,023-9,026,176] | 0.59 [0.59-0.59] |
| size: revisions dir | bytes | 423,892 [423,892-423,892] | 511,371 [511,248-511,374] | 1.21 [1.21-1.21] |
| size: MANIFEST | bytes | 64,765 [64,765-64,765] | 64,765 [64,765-64,765] | 1.00 [1.00-1.00] |
| bulk load, batch 1000 | events/s | 25,582 [19,674-30,674] | 14,432 [11,626-28,869] | 0.60 [0.48-0.95] |
| open (verify all segments) | ms | 497.1 [284.5-772.1] | 1,533 [436.8-2,142] | 1.99 [1.05-6.30] |
| verify() | ms | 487.8 [214.6-593.9] | 1,230 [359.8-1,426] | 2.20 [0.92-6.06] |
| has_event per op | us | 0.044 [0.031-0.049] | 0.048 [0.040-0.057] | 0.98 [0.91-1.84] |
| id lookup, native scan per op | us | 1,308 [699.0-2,155] | 1,319 [786.3-1,821] | 0.86 [0.70-1.89] |
| id lookup, SQL registered per op | us | 130,725 [123,313-342,777] | 264,068 [109,192-427,278] | 1.02 [0.77-3.37] |
| register_into (snapshot->SQL) | ms | 146.0 [78.8-213.1] | 127.5 [89.7-173.6] | 0.81 [0.66-1.49] |
| range agg, SQL registered | ms | 96.6 [84.1-210.2] | 132.3 [86.9-207.3] | 0.99 [0.90-2.06] |
| range agg, native loop | ms | 3.583 [3.330-5.973] | 4.451 [3.015-5.533] | 0.93 [0.88-1.34] |
| full agg, SQL registered | ms | 75.0 [62.2-147.0] | 112.1 [60.7-124.1] | 0.98 [0.82-1.52] |
| single-event commit (b=1) | ms | 30.8 [24.6-36.4] | 34.0 [23.2-39.5] | 1.10 [0.90-1.22] |
| 1000-event commit | ms | 35.9 [28.7-43.4] | 45.3 [32.5-91.8] | 1.26 [1.13-2.11] |
| as-of v1: open_at | ms | 2.221 [1.599-4.212] | 10.2 [4.444-28.0] | 3.57 [2.50-12.62] |
| as-of v1: open_at+register+queries | ms | 3.645 [2.856-7.574] | 12.9 [6.324-30.4] | 2.58 [2.04-8.35] |
| as-of v100: open_at | ms | 281.3 [244.7-611.5] | 1,274 [438.3-1,602] | 2.15 [1.67-4.53] |
| as-of v100: open_at+register+queries | ms | 557.7 [467.0-1,134] | 1,689 [635.5-2,100] | 1.85 [1.34-3.03] |
| as-of v50: open_at | ms | 131.5 [100.7-303.5] | 458.2 [211.4-583.2] | 2.41 [1.92-3.48] |
| as-of v50: open_at+register+queries | ms | 240.4 [206.0-503.1] | 656.2 [310.5-771.8] | 1.68 [1.50-2.73] |

Result-hash equality, all runs old and new: lookup/check: EQUAL; range/check: EQUAL; fullagg/check: EQUAL; range/native_rust_check: EQUAL; fullagg/native_rust_check: EQUAL
- asof v1: check EQUAL, events_in_snapshot [1000]
- asof v100: check EQUAL, events_in_snapshot [100000]
- asof v50: check EQUAL, events_in_snapshot [50000]
- tamper old: trials=200, detected by verify=200, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'events:verify_detected': 195, 'revisions:verify_detected': 5}
- tamper new: trials=200, detected by verify=200, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'MANIFEST:verify_detected': 2, 'events:verify_detected': 183, 'revision_causes:verify_detected': 7, 'revisions:verify_detected': 8}
- re-ingest old: new versions created=[0], event rows before/after=100000/100000, size delta=[0], verify_ok=True, seconds median=1.832; revisions replay new versions=[100]
- re-ingest new: new versions created=[0], event rows before/after=100000/100000, size delta=[0], verify_ok=True, seconds median=3.265; revisions replay new versions=[100]
- append verify_after: old=True new=True
- bytes per event (size_bytes / N, includes revisions + MANIFEST): old 161.8, new 98.9

### realistic text, N=10,000, 5 paired process runs

| metric | unit | old median [min-max] | new median [min-max] | new/old median of paired ratios [min-max] |
|---|---|---|---|---|
| on-disk size | bytes | 2,275,960 [2,275,960-2,275,960] | 1,238,639 [1,238,629-1,238,642] | 0.54 [0.54-0.54] |
| file count | files | 32.0 [32.0-32.0] | 32.0 [32.0-32.0] | 1.00 [1.00-1.00] |
| size: events dir | bytes | 2,204,656 [2,204,656-2,204,656] | 1,157,020 [1,157,020-1,157,020] | 0.52 [0.52-0.52] |
| size: revisions dir | bytes | 36,301 [36,301-36,301] | 45,425 [45,415-45,428] | 1.25 [1.25-1.25] |
| size: MANIFEST | bytes | 6,804 [6,804-6,804] | 6,804 [6,804-6,804] | 1.00 [1.00-1.00] |
| bulk load, batch 1000 | events/s | 28,273 [17,942-31,970] | 11,050 [7,992-13,253] | 0.35 [0.28-0.74] |
| open (verify all segments) | ms | 68.8 [54.7-89.3] | 160.7 [132.4-253.0] | 2.71 [1.50-3.68] |
| verify() | ms | 54.1 [48.1-71.5] | 134.7 [119.2-222.5] | 2.70 [1.68-3.56] |
| has_event per op | us | 0.047 [0.043-0.053] | 0.048 [0.042-0.050] | 1.00 [0.86-1.12] |
| id lookup, native scan per op | us | 37.4 [22.9-79.6] | 36.2 [24.6-62.6] | 0.93 [0.45-1.67] |
| id lookup, SQL registered per op | us | 26,026 [24,270-40,699] | 29,547 [27,476-37,172] | 1.12 [0.90-1.31] |
| register_into (snapshot->SQL) | ms | 14.9 [12.7-35.2] | 19.9 [15.0-24.8] | 1.18 [0.57-1.67] |
| range agg, SQL registered | ms | 20.7 [18.3-28.0] | 24.1 [21.7-32.0] | 1.19 [0.88-1.55] |
| range agg, native loop | ms | 0.384 [0.187-0.564] | 0.182 [0.171-0.256] | 0.47 [0.33-1.36] |
| full agg, SQL registered | ms | 9.965 [9.482-12.9] | 12.2 [10.7-12.7] | 1.11 [0.98-1.29] |
| single-event commit (b=1) | ms | 15.3 [14.6-16.4] | 22.3 [21.0-33.1] | 1.43 [1.41-2.26] |
| 1000-event commit | ms | 22.8 [18.4-24.1] | 33.8 [30.4-92.3] | 1.48 [1.33-3.88] |
| as-of v1: open_at | ms | 4.874 [3.276-9.936] | 24.1 [8.342-77.1] | 4.73 [0.84-23.52] |
| as-of v1: open_at+register+queries | ms | 7.781 [5.844-37.8] | 26.1 [10.3-79.0] | 3.35 [0.27-13.51] |
| as-of v10: open_at | ms | 67.9 [46.4-84.3] | 153.1 [134.3-513.5] | 3.30 [1.59-7.17] |
| as-of v10: open_at+register+queries | ms | 112.5 [89.2-115.7] | 198.7 [167.5-646.9] | 2.23 [1.48-5.59] |
| as-of v5: open_at | ms | 22.6 [20.1-40.1] | 101.2 [94.8-262.0] | 4.73 [2.86-6.53] |
| as-of v5: open_at+register+queries | ms | 38.6 [36.2-61.0] | 116.5 [106.5-316.1] | 3.11 [1.91-5.71] |

Result-hash equality, all runs old and new: lookup/check: EQUAL; range/check: EQUAL; fullagg/check: EQUAL; range/native_rust_check: EQUAL; fullagg/native_rust_check: EQUAL
- asof v1: check EQUAL, events_in_snapshot [1000]
- asof v10: check EQUAL, events_in_snapshot [10000]
- asof v5: check EQUAL, events_in_snapshot [5000]
- tamper old: trials=500, detected by verify=500, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'events:verify_detected': 495, 'revisions:verify_detected': 5}
- tamper new: trials=500, detected by verify=500, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'MANIFEST:verify_detected': 3, 'events:verify_detected': 463, 'revision_causes:verify_detected': 12, 'revisions:verify_detected': 22}
- re-ingest old: new versions created=[0], event rows before/after=10000/10000, size delta=[0], verify_ok=True, seconds median=0.127; revisions replay new versions=[10]
- re-ingest new: new versions created=[0], event rows before/after=10000/10000, size delta=[0], verify_ok=True, seconds median=0.145; revisions replay new versions=[10]
- append verify_after: old=True new=True
- bytes per event (size_bytes / N, includes revisions + MANIFEST): old 227.6, new 123.9

### realistic text, N=100,000, 3 paired process runs

| metric | unit | old median [min-max] | new median [min-max] | new/old median of paired ratios [min-max] |
|---|---|---|---|---|
| on-disk size | bytes | 22,976,964 [22,976,964-22,976,964] | 12,632,285 [12,632,261-12,632,328] | 0.55 [0.55-0.55] |
| file count | files | 302.0 [302.0-302.0] | 302.0 [302.0-302.0] | 1.00 [1.00-1.00] |
| size: events dir | bytes | 22,207,519 [22,207,519-22,207,519] | 11,766,524 [11,766,510-11,766,547] | 0.53 [0.53-0.53] |
| size: revisions dir | bytes | 423,670 [423,670-423,670] | 510,876 [510,863-510,929] | 1.21 [1.21-1.21] |
| size: MANIFEST | bytes | 64,765 [64,765-64,765] | 64,765 [64,765-64,765] | 1.00 [1.00-1.00] |
| bulk load, batch 1000 | events/s | 16,401 [14,325-19,445] | 9,693 [9,405-13,224] | 0.66 [0.59-0.68] |
| open (verify all segments) | ms | 627.0 [600.1-1,101] | 1,582 [1,548-3,757] | 2.47 [1.44-6.26] |
| verify() | ms | 565.6 [416.1-800.3] | 1,801 [752.8-3,279] | 4.33 [0.94-5.80] |
| has_event per op | us | 0.049 [0.047-0.056] | 0.056 [0.045-0.057] | 1.00 [0.92-1.21] |
| id lookup, native scan per op | us | 1,613 [1,078-1,904] | 1,555 [1,123-3,215] | 0.82 [0.70-2.98] |
| id lookup, SQL registered per op | us | 327,117 [319,609-333,156] | 283,785 [232,065-345,728] | 0.89 [0.70-1.06] |
| register_into (snapshot->SQL) | ms | 197.9 [162.0-325.4] | 225.1 [148.4-397.5] | 1.14 [0.46-2.45] |
| range agg, SQL registered | ms | 234.0 [142.2-424.3] | 148.3 [101.6-260.6] | 0.71 [0.35-1.11] |
| range agg, native loop | ms | 7.990 [4.947-8.656] | 5.081 [4.541-6.025] | 0.70 [0.57-1.03] |
| full agg, SQL registered | ms | 139.8 [128.7-163.5] | 128.0 [122.8-187.4] | 0.92 [0.75-1.46] |
| single-event commit (b=1) | ms | 48.0 [25.7-57.2] | 29.2 [23.4-56.6] | 1.14 [0.41-1.18] |
| 1000-event commit | ms | 55.6 [33.4-205.3] | 42.3 [41.0-58.8] | 0.76 [0.29-1.23] |
| as-of v1: open_at | ms | 3.704 [2.993-4.512] | 22.5 [16.5-22.9] | 5.07 [4.46-7.52] |
| as-of v1: open_at+register+queries | ms | 7.199 [5.060-8.063] | 24.2 [18.5-25.1] | 3.49 [2.29-4.78] |
| as-of v100: open_at | ms | 502.9 [372.5-754.7] | 1,979 [1,091-2,490] | 2.62 [2.17-6.68] |
| as-of v100: open_at+register+queries | ms | 829.5 [668.7-1,206] | 2,428 [1,392-3,193] | 2.01 [1.68-4.78] |
| as-of v50: open_at | ms | 228.4 [208.5-530.2] | 903.4 [498.9-1,016] | 2.39 [1.92-3.96] |
| as-of v50: open_at+register+queries | ms | 406.4 [393.4-805.1] | 1,173 [643.6-1,223] | 1.58 [1.52-2.98] |

Result-hash equality, all runs old and new: lookup/check: EQUAL; range/check: EQUAL; fullagg/check: EQUAL; range/native_rust_check: EQUAL; fullagg/native_rust_check: EQUAL
- asof v1: check EQUAL, events_in_snapshot [1000]
- asof v100: check EQUAL, events_in_snapshot [100000]
- asof v50: check EQUAL, events_in_snapshot [50000]
- tamper old: trials=120, detected by verify=120, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'events:verify_detected': 117, 'revisions:verify_detected': 3}
- tamper new: trials=120, detected by verify=120, detected only by open=0, SILENT data change=0, harmless no change=0
  - by dir:outcome {'events:verify_detected': 109, 'revision_causes:verify_detected': 6, 'revisions:verify_detected': 5}
- re-ingest old: new versions created=[0], event rows before/after=100000/100000, size delta=[0], verify_ok=True, seconds median=4.475; revisions replay new versions=[100]
- re-ingest new: new versions created=[0], event rows before/after=100000/100000, size delta=[0], verify_ok=True, seconds median=3.427; revisions replay new versions=[100]
- append verify_after: old=True new=True
- bytes per event (size_bytes / N, includes revisions + MANIFEST): old 229.8, new 126.3

## 5. Summary of the paired data (read from the tables above; ratios are new/old medians of pairs)

| metric | uniform 10k | uniform 100k | realistic 10k | realistic 100k (3 pairs) | reading |
|---|---|---|---|---|---|
| on-disk size | 0.61 | 0.61 | 0.54 | 0.55 | NEW smaller, consistent, deterministic ranges are tight (not load-dependent) |
| bytes per event (total dir / N) | 161.9 -> 98.5 | 161.8 -> 98.9 | 227.6 -> 123.9 | 229.8 -> 126.3 | same as above |
| events dir size | 0.58 | 0.59 | 0.52 | 0.53 | all of the gain is here |
| revisions dir size | 1.26 | 1.21 | 1.25 | 1.21 | NEW LARGER (small segments; cause not investigated) |
| MANIFEST | 1.00 | 1.00 | 1.00 | 1.00 | tie |
| bulk load events/s | 0.70 [0.32-1.01] | 0.60 [0.48-0.95] | 0.35 [0.28-0.74] | 0.66 [0.59-0.68] | NEW SLOWER in the median of every cell (the 10k-uniform and 100k-uniform ranges touch or approach 1.0, so there the sign is less certain; realistic cells are clearly slower) |
| open | 1.38 | 1.99 | 2.71 | 2.47 | NEW SLOWER (ranges all above 1.0 except 10k-uniform lower end 1.08, 100k-uniform [1.05-6.30]) |
| verify() | 1.41 | 2.20 | 2.70 | 4.33 | NEW slower; some ranges include <1.0 (100k: 0.92-0.94), so noise is large |
| as-of open_at (first / middle / last v) | 1.17 / 1.16 / 1.30 | 3.57 / 2.41 / 2.15 | 4.73 / 4.73 / 3.30 | 5.07 / 2.39 / 2.62 | NEW slower or tie at 10k uniform; slower elsewhere |
| single-event commit (b=1) | 1.13 | 1.10 | 1.43 | 1.14 [0.41-1.18] | NEW slightly slower or tie; fsync-dominated; the 100k-realistic range is wide |
| 1000-event commit | 1.13 | 1.26 | 1.48 | 0.76 [0.29-1.23] | slower in 3 cells, unresolved in the 4th |
| has_event | 0.95 | 0.98 | 1.00 | 1.00 | tie |
| id lookup, native scan | 1.13 [0.85-3.94] | 0.86 [0.70-1.89] | 0.93 [0.45-1.67] | 0.82 [0.70-2.98] | tie within noise |
| id lookup, SQL | 0.92 [0.47-1.06] | 1.02 [0.77-3.37] | 1.12 [0.90-1.31] | 0.89 [0.70-1.06] | tie within noise |
| range aggregate, SQL | 0.88 | 0.99 | 1.19 | 0.71 | tie within noise (mixed sign) |
| range aggregate, native loop | 0.77 | 0.93 | 0.47 | 0.70 | NEW faster in every cell median, but small absolute times (0.1 to 8 ms) and wide ranges; cause not investigated |
| full aggregate, SQL | 0.87 | 0.98 | 1.11 | 0.92 | tie within noise |
| idempotent re-ingest | 0 new versions, size delta 0, both | same | same | same | tie (correctness). Time: 0.057 vs 0.042 s, 1.83 vs 3.27 s, 0.127 vs 0.145 s, 4.48 vs 3.43 s (old vs new; mixed, noisy) |
| tamper detection | 500/500 and 500/500 | 200/200 and 200/200 | 500/500 and 500/500 | 120/120 and 120/120 | all random single-bit flips detected by `verify` on both; 0 silent changes, 0 harmless. Total 1,320 flips per build |
| query result hashes old vs new | all EQUAL | all EQUAL | all EQUAL | all EQUAL | lookup, range, full aggregate (SQL and native), as-of events/beliefs at 3 versions, events-in-snapshot counts |

Notes on the correctness rows:
- Tamper detection here comes from the log's own SHA-256 per segment plus hash-chained MANIFEST (`verify_dir`), which is identical code on both sides, so equal detection is expected by construction. It does NOT measure the new store's CRC32. In the NEW runs the flips landed on `events`, `revisions`, `revision_causes` and `MANIFEST` files; flip positions differ between old and new because file sizes differ.
- `snapshot_hash` of a version (a manifest-level hash that includes segment bytes) differs between old and new, as expected because the segment bytes differ; the content hash of the rows is equal (see cross-compat check below, and the `check` fields above).
- Revisions replay (re-sending the same revisions) creates one new version per batch in BOTH builds (harness note: a revision without `supersedes` supersedes the current head). That is unchanged behaviour of the log, not a difference between stores.

Takeaway as measured: NEW is about 39 to 46 % smaller in total directory size in these datasets; it is slower for bulk load (about 0.35x to 0.70x throughput), open/verify (about 1.4x to 4x) and as-of (about 1.2x to 5x); commit latency is within about 1.1x to 1.5x (some noise) ; point lookups and range/full aggregates are ties within noise because they run on the in-memory snapshot after decode. The slowdowns were measured on a saturated machine with rayon in the NEW build, so the magnitude is uncertain; the direction held in the median of every bulk-load, open and as-of cell. Attributing the slowdown to specific causes (codec trial, zstd decode, CRC, thread contention) was NOT measured; the writer source shows it compresses each column with LZ4 and Zstd in parallel and keeps the smaller, which is a plausible contributor.

## 6. Cross-compatibility (exact observations; probe `kore-self/examples/xcompat.rs`, temp dirs)

Each tool wrote a 1,000-event log (10 versions of 100 events, fully deterministic content) with its own build; then each build was asked to open the other's log.

| step | result (verbatim) |
|---|---|
| OLD writes | `WRITE ok versions=10 verify=true hash=9d724510...ad99b67` (109,965 bytes on disk) |
| NEW writes | same content hash `9d724510...ad99b67`, `verify=true` (76,943 bytes on disk) |
| NEW opens OLD-written log | `OPEN ok versions=10`, `VERIFY Ok(())`, `EVENTS rows=1000 hash=9d724510...` (equal to the OLD hash), snapshot_hash(v1) equal to OLD's own |
| OLD opens NEW-written log | FAILS. `OPEN err: Verify(SegmentUnreadable { file: "events/0000000001.kore", detail: "invalid argument: unknown compression 6" })` (6 = Zstd, unknown to the old reader) |
| NEW appends 1 event to OLD-written log | works: `APPEND ok created=true versions=11 verify=true`; the new segment is written with the new encoding, older segments stay old encoding; NEW then reads all 1,001 events and verifies OK |
| OLD opens that mixed log | FAILS at the newly written segment: `Verify(SegmentUnreadable { file: "events/0000000011.kore", detail: "invalid argument: unknown compression 6" })`. So after NEW writes to an OLD log, OLD can no longer open it (the log is not downgraded; no data lost, but OLD cannot read it) |
| OLD appends to NEW-written log | not possible: `VersionedLog::open` fails with the same error as above (the probe panicked on the unwrap, nothing was written) |
| both files' header | both start `KORE` 0x02 0x00 (format version 2 on both sides); the same version number does not mean the same payload codecs |

So: forward compatibility (NEW reads OLD) is fine; backward compatibility (OLD reads anything NEW wrote, including a mixed log) is not, and fails loudly at `open` with a typed error rather than silently or with a panic. Not tested: partial-failure behaviour when OLD is pointed at a log where only some segments are new beyond the one case above; recovery (`recover`) on mixed logs; the `forget` (redaction) path on mixed logs.

## 7. What the owner's `fileformat` branch has that the Digital Life copy lacks (read from the diff, `git diff --cached` of `kore-store`; 13 files, +2,216/-105; `kore-core` unchanged) and whether it matters for the log

| addition | what it is | matters for the log? |
|---|---|---|
| Zstd, ZstdShuffle, StrLen codecs (`compress.rs`, `writer.rs`) | writer tries LZ4 and Zstd in parallel and keeps the smaller; byte-shuffle for fixed-width columns; string columns store lengths separately so they compress better | YES. This is where the 39 to 46 % total size reduction came from (events dir 0.52 to 0.59, i.e. 41 to 48 % smaller). Cost seen: slower bulk load/open. Breaks reading by old readers (section 6) |
| per-chunk CRC32 (`reader.rs`) and parallel (rayon) checksum/decode | integrity check inside a segment, parallel column decode | LOW. The log already verifies SHA-256 per segment and chains the MANIFEST; CRC is redundant for tamper detection (tamper results above are equal). Parallelism may help on an idle many-core machine; unmeasured here (machine saturated) |
| row groups `KRGP` (`rowgroups.rs`): container of independent `.kore` groups with per-column min/max and null counts, `KRGE` trailer, range-filter API to skip groups | opt-in; a reader skips groups that cannot match a numeric range filter and never needs the whole table in memory | NOT USED by the log (the log writes plain `.kore` segments, one per table per commit, and queries an in-memory snapshot). Potentially relevant later for the time-range query on a very large log (`occurred_at` is a string in the log schema while the stats are i64/f64 only, so it would need a numeric timestamp column). Not measured |
| column projection `from_bytes_columns`, `read_file_columns` | decode only requested columns, skip checksum/decompress of others | POTENTIALLY. The log decodes all columns of every segment on open; a projected read could speed queries that touch few columns. The log does not call it; not measured |
| `memmap2` file reads (`read_file`) | zero-copy read from file | LOW. The log reads segments with `std::fs::read` plus its own SHA-256 |
| `KVLG` version log (`versioned.rs`) | append-only file of complete `.kore` entries with timestamps, `read_at(ts)` time travel | NO. The log has its own versioning (one segment per commit, MANIFEST with hash chain and `open_at`), which also records content hashes. Different design; note the KVLG container rewrites the whole file per append |
| AES-256-GCM encryption (`KENC`, `to_bytes_encrypted`, pbkdf2) | whole-file or per-column encryption with a password | NOT USED. Would matter only if encryption at rest is wanted for the Digital Life log |
| new dtypes Array/Struct; footer metadata structs: schema evolution, MVCC `VersionSnapshot`, `PartitionSpec`, `DeleteVector`, `AppendMetadata`, bloom filter, column stats | metadata scaffolding in the format; several are marked placeholder in code comments (e.g. "placeholder for future delete tracking") | NO for the current log. Column stats/bloom could support pruning later; not used |
| tests (`conformance`, `nulls`, `projection`, `shuffle`, `stress`, `strlen`) | extra round-trip/fuzz coverage | Indirectly: more confidence in the codecs; `kore-self` tests were reported to pass with this store |

## 8. What is NOT measured / caveats

- N = 1,000,000 was not run. Only two text generators (uniform and realistic) with one seed each; the realistic text compresses better with Zstd than random-ish text would, so the size ratio should not be assumed for other data.
- Machine saturated by sibling jobs for most of the run; load samples are mis-scaled (section 3). Timings are upper-biased and noisy; an idle-machine re-run is needed before quoting any time externally. Sizes, the equality of result hashes, tamper outcomes and the cross-compat results do not depend on load.
- Realistic N=100k has 3 paired runs, not 5 (section 3). Medians of 3 pairs are weak.
- Warm OS cache only; no cold-cache reads. Not multi-process, not concurrent writers. No crash/power-loss durability test. fsync cost on Windows dominates the single-event commit and hides encoder differences there.
- Causes of slowdowns, the larger revision segments, and the small run-to-run size variation of NEW were not investigated.
- Tamper test is random single-bit flips (1,320 per build), not exhaustive; each is checked against the log's SHA-256/MANIFEST, not against the store's CRC.
- The `forget`/redaction path, `recover`, `diff`, and compaction were not benchmarked.
- The benchmark did not touch `kore-store`, `kore-core`, `kore-self/src/versioned/*`, the branches `fileformat` or `master-kore-engine`, or the real `~/.kore-self`; all logs lived under temp dirs.
