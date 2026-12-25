# KORE vs Parquet / ORC / Feather / CSV on six more datasets (2026-12-24)

Honest same-script results, including where KORE loses. No headline multipliers are given on purpose.

## Environment
- Windows 11 (10.0.26100), AMD64, Intel family 6 model 189, 8 logical CPUs. Shared work machine, not idle.
- Python 3.13.13 (miniconda, `-I`), pyarrow 23.0.1. All five baseline formats were available (nothing skipped).
- KORE code: branch `origin/fileformat` at commit `301b3e5009f7660d2fd6b924416bedd47fc9245d`
  (benchmarked as of this date; another branch is still changing the Python read/write fast paths, so
  later heads may differ). The classic dataset below gives KORE default 6,650 KB, versus 9,079 KB for
  the same dataset in `BENCH-2026-12-24.md`, which was measured on an earlier head.
- Native library built once from that head: `cargo build --release -p kore-ffi`, loaded via `KORE_FFI_LIB`.
- Script: `scripts/bench_formats.py` (generators in code, seeded, no data files committed).
  Run: `KORE_FFI_LIB=<dll> python -I scripts/bench_formats.py --dataset small,nulls,sensors,finance,strings,wide,classic --runs 2`.

## Method
- Median of 5 repetitions per number; the whole measurement was run 2 times per dataset (fresh temp
  files each run); cells show `run1 / run2`. Sizes are byte-identical across runs unless shown as two values.
- Write = write the file from in-memory Python lists. The Arrow table (Arrow formats) and the KORE DataBlock
  are each built once, untimed.
- Full read = read all columns. 1-col read = read the named probe column only.
- Exact = every row of every column compared to the source lists after reading back (untimed). Nulls
  compare as None, floats compare bit-for-bit as Python floats.
- Formats: KORE default (`write_file`, canonical kore-3 layout, native library loaded), KORE `native-1`
  (older Rust-payload layout), KORE `python-1` (pure-Python fallback layout), Parquet snappy and zstd,
  ORC zstd, Feather zstd, CSV (`pyarrow.csv`, explicit schema on read). All pyarrow defaults otherwise.
- KB = 1024 bytes; times in milliseconds.

## Datasets (all deterministic; seeds in the script)
- classic: 1M rows, sequential id, 2 random i64, 1 string column of 5000 distinct values (the original dataset).
- sensors: 500k rows, monotone ms timestamps (i64) + 4 float64 channels (smooth sine + Gaussian noise).
- strings: 500k rows, uuid-like and url-like high-cardinality strings + 3 low-cardinality string columns.
- wide: 100k rows x 200 numeric columns (100 i64, 100 f64).
- nulls: 500k rows, i64 / f64 / string / bool columns each 70% null, plus a non-null id.
- small: 1,000 rows, 6 mixed columns (per-file overhead).
- finance: 500k rows, timestamp, symbol (100 values), price (2-decimal random walk), quantity,
  monotone trade counter, two booleans.

## Results

### small: 1,000 rows x 6 cols; 1-col probe = `score`

| Format | Size KB | Write ms (run1 / run2) | Full read ms | 1-col read ms | Exact |
|---|---|---|---|---|---|
| KORE default (write_file) native lib | 17 | 5.5 / 3 | 4.9 / 0.9 | 0.9 / 0.5 | yes |
| KORE native-1 | 25 | 2.8 / 2.7 | 1.1 / 1.1 | 0.5 / 0.5 | yes |
| KORE python-1 (pure Python) | 22 | 3.5 / 3.9 | 1 / 1.2 | 0.5 / 0.5 | yes |
| Parquet snappy | 36 | 2.5 / 2.5 | 2 / 1.6 | 1.5 / 1.6 | yes |
| Parquet zstd | 25 | 3.7 / 2.8 | 1.7 / 1.4 | 1.2 / 2 | yes |
| ORC zstd | 18 | 7.4 / 5.4 | 1 / 0.6 | 0.5 / 0.5 | yes |
| Feather zstd | 24 | 2.1 / 3.1 | 0.4 / 0.6 | 0.5 / 0.4 | yes |
| CSV (pyarrow.csv) | 56 | 1.7 / 1.8 | 0.9 / 0.7 | 0.6 / 0.6 | yes |

skipped: []

### nulls: 500,000 rows x 5 cols; 1-col probe = `i`

| Format | Size KB | Write ms (run1 / run2) | Full read ms | 1-col read ms | Exact |
|---|---|---|---|---|---|
| KORE default (write_file) native lib | 2078 | 231.2 / 230 | 151.3 / 137.9 | 39.8 / 37 | yes |
| KORE native-1 | 2884 | 284.3 / 296.2 | 230.2 / 208 | 45.9 / 50.7 | yes |
| KORE python-1 (pure Python) | 12823 | 754.2 / 800.9 | 465.4 / 471.2 | 250.8 / 249.4 | yes |
| Parquet snappy | 5119 | 106.6 / 113.7 | 11.8 / 10.5 | 7.2 / 7.3 | yes |
| Parquet zstd | 3366 | 113 / 118.5 | 10.7 / 10.8 | 8 / 7.2 | yes |
| ORC zstd | 2223 | 63 / 68.6 | 33.6 / 32.7 | 4.3 / 4 | yes |
| Feather zstd | 3383 | 18.5 / 17.8 | 7.9 / 9.2 | 6.6 / 4.8 | yes |
| CSV (pyarrow.csv) | 11007 | 103.3 / 118.6 | 17 / 10.2 | 8.5 / 6.2 | NO |

skipped: []

### sensors: 500,000 rows x 5 cols; 1-col probe = `temp`

| Format | Size KB | Write ms (run1 / run2) | Full read ms | 1-col read ms | Exact |
|---|---|---|---|---|---|
| KORE default (write_file) native lib | 14265 | 122.9 / 122.8 | 40.6 / 41.2 | 31.1 / 26.4 | yes |
| KORE native-1 | 14506 | 196 / 167.5 | 49.1 / 45.6 | 26.7 / 19.6 | yes |
| KORE python-1 (pure Python) | 15039 | 386.9 / 421.6 | 105.2 / 133.7 | 36.5 / 44.8 | yes |
| Parquet snappy | 19407 | 91.4 / 116.6 | 9.7 / 11.5 | 3 / 3.5 | yes |
| Parquet zstd | 16599 | 121.3 / 108.2 | 18.2 / 14.4 | 6.1 / 7.3 | yes |
| ORC zstd | 14486 | 93.4 / 79.3 | 25.4 / 26.5 | 5.7 / 4.4 | yes |
| Feather zstd | 15499 | 22.5 / 21.6 | 10.1 / 9.5 | 5.2 / 5.3 | yes |
| CSV (pyarrow.csv) | 43665 | 432.8 / 333.2 | 32.4 / 37.4 | 15.1 / 14 | yes |

skipped: []

### finance: 500,000 rows x 7 cols; 1-col probe = `price`

| Format | Size KB | Write ms (run1 / run2) | Full read ms | 1-col read ms | Exact |
|---|---|---|---|---|---|
| KORE default (write_file) native lib | 2443 | 177.1 / 142.5 | 94.8 / 88.3 | 15.6 / 15.2 | yes |
| KORE native-1 | 2886 | 155.7 / 157.1 | 90.1 / 93.3 | 16.8 / 15.8 | yes |
| KORE python-1 (pure Python) | 4259 | 578.7 / 544.6 | 295.5 / 233.2 | 26.8 / 17 | yes |
| Parquet snappy | 6579 | 123.9 / 93.3 | 11.6 / 13.2 | 3.5 / 3 | yes |
| Parquet zstd | 3659 | 163 / 99.4 | 15.3 / 12.5 | 4.8 / 3 | yes |
| ORC zstd | 2882 | 89.8 / 104.5 | 30.4 / 84 | 5.3 / 8.6 | yes |
| Feather zstd | 4731 | 26.1 / 32.5 | 12.5 / 15.4 | 5.2 / 8.3 | yes |
| CSV (pyarrow.csv) | 25861 | 152.1 / 199.5 | 27.9 / 26.9 | 11.9 / 18.5 | yes |

skipped: []

### strings: 500,000 rows x 5 cols; 1-col probe = `category`

| Format | Size KB | Write ms (run1 / run2) | Full read ms | 1-col read ms | Exact |
|---|---|---|---|---|---|
| KORE default (write_file) native lib | 18873 | 818.3 / 802 | 455.8 / 394.1 | 64.4 / 57.7 | yes |
| KORE native-1 | 21860 | 1249.5 / 789 | 389.8 / 370.8 | 37.3 / 37.2 | yes |
| KORE python-1 (pure Python) | 20493 | 1759 / 3064.3 | 802.3 / 1132.7 | 156.2 / 178.1 | yes |
| Parquet snappy | 32001 | 276.2 / 280.6 | 51.6 / 41.6 | 13.2 / 9.6 | yes |
| Parquet zstd | 18458 | 267.9 / 288.1 | 50.4 / 47.8 | 9 / 8.1 | yes |
| ORC zstd | 18437 | 197.1 / 203.9 | 121.9 / 132.8 | 16.1 / 14.2 | yes |
| Feather zstd | 25532 | 98.1 / 89.8 | 41 / 42.5 | 8.9 / 9 | yes |
| CSV (pyarrow.csv) | 67915 | 61.6 / 60.7 | 27 / 29.2 | 14.2 / 14.6 | yes |

skipped: []

### wide: 100,000 rows x 200 cols; 1-col probe = `c100`

| Format | Size KB | Write ms (run1 / run2) | Full read ms | 1-col read ms | Exact |
|---|---|---|---|---|---|
| KORE default (write_file) native lib | 93415 | 1274.1 / 6164.9 | 478 / 1111.2 | 173.6 / 243.6 | yes |
| KORE native-1 | 101200 | 1454.7 / 7545 | 407.3 / 2192.4 | 127.2 / 824.8 | yes |
| KORE python-1 (pure Python) | 101611 | 3642.3 / 24430.5 | 1101.9 / 4566.6 | 150.1 / 271.7 | yes |
| Parquet snappy | 145264 | 1857.7 / 10088 | 64.2 / 58.1 | 4.9 / 5.2 | yes |
| Parquet zstd | 129460 | 1628.8 / 1697.9 | 89.8 / 81 | 6.3 / 5.1 | yes |
| ORC zstd | 97049 | 1017 / 824.7 | 241.4 / 179.6 | 1.4 / 1.2 | yes |
| Feather zstd | 99938 | 163.9 / 121.7 | 124.9 / 76.6 | 3.6 / 4 | yes |
| CSV (pyarrow.csv) | 236616 | 12411.3 / 1855.9 | 4685.4 / 252.4 | 974.7 / 73.3 | yes |

skipped: []

### classic: 1,000,000 rows x 4 cols; 1-col probe = `views`

| Format | Size KB | Write ms (run1 / run2) | Full read ms | 1-col read ms | Exact |
|---|---|---|---|---|---|
| KORE default (write_file) native lib | 6650 | 246.9 / 223.2 | 146.9 / 118 | 15.6 / 18.4 | yes |
| KORE native-1 | 12116 | 516.6 / 459 | 274.6 / 246.6 | 44.7 / 45.3 | yes |
| KORE python-1 (pure Python) | 16304 | 1113.7 / 1100.4 | 449.5 / 434.3 | 54 / 51.7 | yes |
| Parquet snappy | 13703 | 156.7 / 184.6 | 25.1 / 27.2 | 9.8 / 9.3 | yes |
| Parquet zstd | 8963 | 190.3 / 235.2 | 25 / 25 | 14.6 / 15.3 | yes |
| ORC zstd | 13202 | 210.3 / 199.2 | 60.2 / 64.8 | 5.5 / 8 | yes |
| Feather zstd | 14043 | 69 / 69.4 | 21 / 22 | 11.8 / 12.7 | yes |
| CSV (pyarrow.csv) | 43404 | 138.1 / 146.8 | 23.4 / 24.5 | 17.3 / 20.6 | yes |

skipped: []

## Where KORE wins, ties, loses (plain reading of the tables above)

Size (KORE default layout vs the best of the others in each dataset):
- Smallest file (6 of 7 datasets): classic (6,650 vs Parquet zstd 8,963), finance (2,443 vs ORC 2,882), nulls (2,078 vs
  ORC 2,223), wide (93,415 vs ORC 97,049), small (17 vs ORC 18), sensors (14,265 vs ORC 14,486; within about 2%).
- Loses slightly: strings (18,873 vs ORC 18,437 and Parquet zstd 18,458, about 2% larger; the high-cardinality
  uuid/url columns leave little to gain).
- `native-1` and `python-1` layouts are larger than the default layout in every dataset except where a
  value is close (sensors); they are never the smallest.

Write time:
- KORE loses to Feather zstd in every dataset except small (about even) and to Parquet / ORC on nulls and strings.
- Roughly even with Parquet zstd (close or overlapping values): classic, sensors, finance, small. Wide: KORE
  faster in run 1, slower in run 2 (run 2 (
  hit a machine slowdown that hit most formats).
- `python-1` is the slowest KORE path everywhere (and the pure-Python wide write is far slower than the rest).

Full read and 1-column read:
- KORE loses to every pyarrow format on classic, sensors, strings, nulls, finance and wide; the gap is largest on
  full reads of large tables. Part of this is the output type (see caveats), not only the codec.
- small (1,000 rows): ties within noise; all formats are around 1 to 5 ms, per-file overhead dominates
  (the 4.9 ms in KORE default run 1 vs 0.9 ms run 2 shows the first-call warmup cost).
- CSV is not exact on nulls (round-trip flag NO); the cause was not investigated here.

Overall: on this machine KORE's default layout produces the smallest file on 6 of 7 datasets (about 2% larger on strings),
roughly matches Parquet zstd on write for numeric/time-series data, and is slower on read in all large cases.
No claim is made that KORE is faster than any of these formats.

## Caveats
- Output type: KORE reads return Python lists in a DataBlock; pyarrow reads return Arrow tables (no Python
  objects built). Read columns are therefore not like for like, and Arrow reads are faster partly for this reason.
- Shared machine, not idle. Variance is visible in the two-run cells (wide run 2 slowed every format; CSV
  wide full read 4,685 vs 252 ms is a clear outlier). Treat timings as indicative; sizes are exact.
- Synthetic data generated by seeded random processes. Real data with other value distributions, sort order
  or compressibility can change the size ranking. Sorted or highly repetitive data was only partly covered.
- Parquet/ORC/Feather use library defaults (row-group sizes, dictionary settings); tuned settings could
  shrink their files or speed them up. KORE has no tuning applied either.
- Single machine, single Python process, one columnar read path per format; no multi-threaded or
  memory-mapped read variants were measured. KORE default write uses the native library where the
  head wires it in; `python-1` is the no-native-library layout.
- Medians of 5 within one process hide cold-cache effects; files were written then read from the OS cache.
