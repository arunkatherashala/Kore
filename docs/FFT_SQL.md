# Signal-analysis aggregates in KORE SQL (FFT_MAG, DOMINANT_FREQ, SPECTRAL_ENERGY)

Status: PRE-REGISTERED. This section (semantics + exit tests) is committed before any code and is not changed afterwards.
A "Results" section is appended at the end after measuring.

## Design (least invasive)

Three ordinary aggregates handled by the existing row-based aggregate machinery (`aggs.rs`, `Expr::AggX`), so GROUP BY,
FILTER and whole-table aggregation work like STRING_AGG / CORR. The only parser change: for these three names a
`ORDER BY t` clause directly after the first argument is accepted and becomes the second internal argument.

    FFT_MAG(x ORDER BY t [, k])                 -> DOUBLE
    DOMINANT_FREQ(x ORDER BY t [, sample_rate]) -> DOUBLE
    SPECTRAL_ENERGY(x ORDER BY t)               -> DOUBLE

No new crates; the FFT is written in-tree (kore-sql/src/fft.rs): mixed-radix decimation in time (radix 2 specialised,
other small primes generic), Bluestein (chirp-z) when the length has a prime factor above 31; even-length real input
uses the half-length packing trick. No table-valued form (it would need a new plan node).

## Semantics

* Input: the series is the values of `x` ordered ascending by `t` (stable: ties keep input order). `t` is used only to
  order; samples are assumed uniformly spaced (no resampling). `ORDER BY` is required (error otherwise); `DESC` is an error.
* NULL rule: rows where `x` or `t` is NULL are skipped (like every other aggregate). NaN/inf in `x` are not skipped:
  the result is then NaN (not tested). Non-numeric `x` is an error.
* Transform: unnormalised forward DFT of the n kept samples, exactly the numpy.fft.rfft convention
  (X[k] = sum x[j] e^{-2 pi i j k / n}), bins k = 0 .. floor(n/2). No detrending, no windowing (DETREND-free by default; subtract
  the mean in SQL, e.g. `x - AVG(x) OVER ()`, if wanted).
* FFT_MAG(x ORDER BY t [, k]): |X[k]|. k defaults to 0 (the DC bin). k must be a constant non-negative integer (else error);
  k > floor(n/2) gives NULL.
* DOMINANT_FREQ(x ORDER BY t [, sample_rate]): k* * sample_rate / n where k* = argmax over k = 1..floor(n/2) of |X[k]|
  (ties: lowest k). sample_rate defaults to 1.0, must be finite and > 0 (else error). NULL when n < 2, or when the series
  has no oscillation: peak magnitude <= 1e-12 * sum|x| (constant series).
* SPECTRAL_ENERGY(x ORDER BY t): (1/n) * sum over the full spectrum of |X[k]|^2, computed from the half spectrum;
  by Parseval equals sum x^2.
* Empty input (n = 0, including all-NULL group): NULL for all three. n = 1: FFT_MAG k=0 is |x|, k>=1 NULL;
  DOMINANT_FREQ NULL; SPECTRAL_ENERGY x^2.
* Return type: always DOUBLE (Float).
* The three names are new; no existing function with these names exists, so no existing code path changes and no
  off-switch is added.

## Exit tests (all must hold)

Harness: `scripts/fft_sql_check.py` (Python -I, numpy as oracle, engine through the kore_ffi python binding built from
this worktree). Data: seeded `numpy.random.RandomState(2026)`.

E1 Correctness vs numpy.fft.rfft. Series = every combination of length in {1,2,3,4,5,7,8,16,31,64,100,127,128,1000,1024,4096,
10007} and kind in {constant, impulse (position n//3), sinusoid mix (3 tones + phase), gaussian noise}: 68 series, >= 40 required.
Rows are written in shuffled order with t a permutation key, so ORDER BY is exercised. For n <= 100 every bin
k = 0..n/2 is compared; for larger n bins {0, 1, 2, n/4, n/2, argmax} plus 16 random ones. Pass: for every compared bin
|engine - numpy| <= 1e-9 * max_k |X_np[k]| (relative to the spectrum peak; per-bin relative error is meaningless for bins
that are exactly zero in theory). Out-of-range k returns NULL.
E2 DOMINANT_FREQ equals numpy (argmax over rfft bins 1.., times rate/n) for every series whose top two bins differ by more
than 1e-6 relative (else skipped and counted), with sample_rate 1.0 (default) and 250.0; constant series return NULL.
E3 Parseval: SPECTRAL_ENERGY equals sum(x^2) and equals the numpy-spectrum value, relative 1e-9, on all 68 series.
E4 GROUP BY: one table holding all 68 series as groups: `SELECT g, FFT_MAG(x ORDER BY t, 3), DOMINANT_FREQ(...),
SPECTRAL_ENERGY(...) FROM s GROUP BY g` returns exactly 68 rows and each matches the single-series results (E1-E3 tolerance).
Plus NULL rule check (NULL x or NULL t rows dropped), empty group via FILTER (NULL), length-1 rules, error cases
(no ORDER BY, k = -1, sample_rate = 0).
E5 Speed: 1e6-point noise series, `SELECT FFT_MAG(x ORDER BY t, 5) FROM big`, median of 5 runs after one warm-up, data
already loaded: must be < 2.0 s. Also report numpy.fft.rfft(1e6) median of 5 and the ratio; target <= 5x numpy
(reported honestly whether met or not; the hard gate is the 2 s one). Also reported: the same query with t shuffled.
E6 Existing engine tests: cargo test --offline --release --no-fail-fast -p kore-sql -p kore-core -p kore-join -p kore-coord
-p kore-ffi -p kore-io -p kore-parquet -p kore-store -p kore-object-store -p kore-iceberg: 0 failed (a wall-clock flake is
rerun alone and both outcomes are reported). New unit tests for fft.rs (in-crate) must pass.
E7 guard.py (base = origin/master-kore-engine build) reports PASS.

## Results (measured after the pre-registration; tests above unchanged)

Harness: scripts/fft_sql_check.py against the release kore_ffi built from this branch.

* E1 PASS: 68 series, 1008 bins compared, max error 1.24e-15 relative to the spectrum peak (limit 1e-9); out-of-range k NULL.
* E2 PASS: 14 series skipped as ties (impulse bins equal) and constants returned NULL; all others equal numpy, rate 1.0 and 250.0.
* E3 PASS: SPECTRAL_ENERGY equals sum(x^2) and the numpy-spectrum value on all 68 series.
* E4 PASS: GROUP BY returns 68 rows matching; NULL rule, all-NULL group, n=1, empty FILTER, error cases OK.
* E5: 1e6 points, FFT_MAG sorted t 247.9 ms (gate < 2 s MET); t shuffled 792.8 ms (sort cost); plain SUM(x) scan 3.5 ms;
  numpy rfft 26.7 ms; ratio 9.3x numpy, so the <= 5x target is NOT MET (reported honestly; the length is 2^6 * 5^6, handled by
  generic radix-5 butterflies and per-row value extraction; a hard-coded radix-4/5 kernel is the obvious next step).
* E6: engine suite, 799 passed, 0 failed (incl. fft::tests::matches_naive_dft and fft::tests::parseval); no flakes.
* E7: guard.py GUARD: PASS (36 queries, geomean base 19.7 ms, new 19.8 ms).
