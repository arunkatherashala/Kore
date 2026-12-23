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
