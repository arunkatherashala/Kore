# Codec research: smooth-model + exact residuals (pre-registration)

Status: research only. No engine crate, kore-store or kore-core is touched. Code lives in
scripts/research/codec/. This section is frozen once committed; results are appended below.

## Question
Can "fit a smooth model (Fourier / polynomial / linear predictor) and store exact residuals"
give a LOSSLESS codec for numeric columns that beats simple delta / XOR coding on some data,
and by how much? Lossless is the bar (KORE stays exact for decimals / finance).
A lossy mode with a user max error is optional and NOT part of this run.

## Datasets (synthetic, numpy default_rng(seed=20261223), all columns carried as scaled int64)
1. sensor_sines: N=1e6, x = 20 + 5 sin(2 pi 0.0013 i + p1) + 2 sin(2 pi 0.0037 i + p2)
   + 1 sin(2 pi 0.011 i + p3) + Normal(0, 0.05); phases uniform; 3 decimals (scale 1000).
2. sensor_drift_daily: N=1e6, 1440 samples/day; x = 15 + 2e-5 i + slow walk (cumsum Normal(0,1e-3))
   + 8 sin(2 pi i/1440 + p1) + 2 sin(2 pi i/720 + p2) + Normal(0, 0.05); 3 decimals.
3. price_walk: N=1e6, start 100.00, step = round(Normal(0, 2)) ticks of 0.01; 2 decimals.
4. counters: N=1e6, start 1e9, increment = 1 + Poisson(4) (monotone with jitter); int64.
5. audio: N=8000 (1 s at 8 kHz) int16: 6000 sin(2 pi 440 t) + 3000 sin(2 pi 880 t + p)
   + 1500 sin(2 pi 1320 t + p) + Normal(0, 20), clipped to int16.
6. demo_sensors.kore columns: SKIPPED, decided before measuring. The only existing reader
   (kore-python/kore.py) is a ctypes wrapper over a native library with a query API, not a raw
   column reader; using it would need a build or copying a DLL. Not attempted.

## Codecs
Native raw = float64 for datasets 1-3, int64 for 4, int16 for 5 (this is the "bytes per value"
baseline reference). For decimals, round(x*scale) must equal the scaled int (asserted).
- raw_zlib6, raw_lzma: compress the native raw bytes.
- gorilla_xor: bit-exact Gorilla XOR on the float64 bit pattern of the value (int datasets are
  converted to float64, exact below 2^53). Own bit-exact Python implementation, full decode.
- poly_k (k=1..4): scaled ints, fixed finite-difference predictor of order k (k=1 is plain delta,
  k=2 delta-of-delta), first k values stored raw (8 bytes each), residuals coded as below.
- fourier(B,K): per block of B samples (last block shorter) rfft of the scaled ints, keep top-K
  bins by magnitude (bin 0 always eligible), coefficients c=X/len stored as int16 re/im with a
  float32 per-block scale (bytes per block: 4 + 6K: uint16 bin, int16 re, int16 im). Decoder
  rebuilds model with numpy irfft from the dequantised stored values; residual = int - rint(model).
  Grid, fixed now: B in {512,1024,2048,4096,1440}, K in {2,4,8,16,32}. The best grid point per
  dataset is reported (selection on the same data: mildly optimistic, stated as such).
- Residual coders (applied identically to poly_k and fourier; best of the two reported, 1 flag
  byte): (a) zigzag varint + zlib(6); (b) adaptive Golomb-Rice, Rice parameter chosen per
  block of 256 residuals (5 bits), unary+remainder bit packing.
All codecs are fully decoded and compared bit-exact to the input (assert).

## Metrics
Total encoded bytes / N (bytes per value), including all metadata counted by the codec;
exact round-trip (assert); encode and decode MB/s over native raw bytes (indicative only, pure
Python/numpy on a busy machine, single run).

## Win rule (frozen)
The Fourier-residual codec wins iff on at least one dataset its bytes/value is at least 5%
smaller than the best of ALL other codecs (raw_zlib6, raw_lzma, gorilla_xor, poly_1..4) with exact
round-trip. All datasets are reported, including losses (expected losses: price_walk, counters).
Caveat to report either way: decoder determinism of floating-point irfft across platforms/library
versions (a real KORE codec would need a fixed integer or pinned-FP transform).

---
# Results (appended after the run; text above is frozen)

Run: `scripts/research/codec/codec_lab.py` (seed 20261223), raw output in results_log.txt and
results_all.json (same folder, includes the full Fourier grid per dataset). All codecs decoded
and compared bit-exact (asserts passed). Deviation from the frozen text: the Rice parameter field
is 6 bits, not 5 (found by the self-test, a 40-bit outlier overflowed 5 bits; fixed before measuring).
Dataset 6 skipped as pre-declared. MB/s figures are single-run, pure Python/numpy, indicative only
(see log; Python-loop coders run about 1-10 MB/s, zlib/lzma on raw bytes much faster to decode).

Bytes per value (lower is better). Fourier column shows the best grid point.

| dataset | native B | raw_zlib6 | raw_lzma | gorilla | poly1 (delta) | poly2 | poly3 | poly4 | fourier (B,K) | fourier vs best other |
|---|---|---|---|---|---|---|---|---|---|---|
| sensor_sines | 8 | 2.817 | 1.643 | 6.848 | **1.097** | 1.136 | 1.245 | 1.359 | 1.146 (4096,32) | +4.5% worse |
| sensor_drift_daily | 8 | 2.737 | 1.633 | 7.006 | 1.055 | 1.136 | 1.244 | 1.359 | **0.998** (1440,4) | 5.5% smaller |
| price_walk | 8 | 1.044 | 0.635 | 5.445 | **0.400** | 0.465 | 0.565 | 0.668 | 0.551 (4096,32) | 37.5% worse |
| counters | 8 | 1.540 | 0.625 | 2.728 | **0.440** | 0.463 | 0.561 | 0.665 | 1.159 (512,2) | 163% worse |
| audio (8000 x int16) | 2 | 1.808 | **1.247** | 2.763 | 1.680 | 1.599 | 1.573 | 1.560 | 1.328 (4096,32) | 6.5% worse |

Win rule: met, narrowly. Fourier-residual beats the best other codec (delta, 1.0552) by 5.46% on
sensor_drift_daily with exact round-trip. It loses on the other four datasets, including the
smooth sensor_sines (best at the edge of the grid, K=32, B=4096; more components or non-aligned
frequency handling might change this but the grid was frozen) and the audio set where plain
raw+lzma wins.

Honest caveats:
- Margin is thin (5.46% vs 5% threshold), one synthetic dataset, one seed, grid chosen on the same
  data (optimistic). The gain comes from removing the daily/half-day cycles that are aligned with
  block size 1440; the noise floor (sigma 0.05, about 0.96 B/value entropy) bounds any model:
  the best possible lossless result here is near 0.96 B, so the ceiling over delta is about 9%.
- Gains are bounded because delta of a noisy smooth signal costs only about half a bit more than
  the noise entropy; Fourier removes the signal slope but adds coefficient and leakage costs.
- Float irfft is not guaranteed bit-identical across platforms/library versions: a production
  codec would need a pinned or integer transform (e.g. fixed-point DCT or integer polynomial fit).
- Encode/decode are slow in this prototype and the fit/search is expensive; not representative of
  a native implementation.
- Lossy mode (optional second table) was not run.

Summary (3 lines):
1. Helps: strongly periodic, low-noise-relative-to-amplitude sensor columns with a known block-aligned period (daily cycle, 5.5% smaller than delta); ceiling is the noise entropy.
2. Does not help: random walk (-37%), counters (-163%), non-aligned sinusoids/audio (-4.5%/-6.5%); delta+zlib or raw+lzma is simpler and as good or better.
3. Recommendation: no default codec; at most an opt-in "periodic sensor" codec later, only with a deterministic integer transform and a measured >=5% gain on the user's own column; delta (+ entropy coder) stays the baseline.
