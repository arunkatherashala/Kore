# Brain sync 4: engine master-kore-engine 4a937ec5 (since 1f6b45e9), format fileformat df199024

Gap found before copying: format crates (kore-store, kore-core) already equal to fileformat df199024 (diff empty).
Engine gap 1f6b45e9..4a937ec5 = 3 commits, 14 files, all in kore-sql (src: aggs, distinctfast, executor, fusedagg,
general, lexer, parser, rollup, scalar, testing, window; tests: agg_speed, decimal_exact_r2, decimal_exact_r3).
No other engine crate changed. Copied as one patch; brain-only differences kept: zstd feature flags in
kore-sql/Cargo.toml and kore-coord/Cargo.toml, kore-sql/tests/brain_smoke_aru.rs, kore-tinylm, kore-ffi, fixtures.
AVX-512: fusedagg.rs only, guarded by `avx512_ok()` (OnceLock, `is_x86_feature_detected!` avx512f+dq+vl, plus an
Option layout check) and only on x86_64; every call site has the scalar fallback after the guarded branch.

## Exit tests (written before measuring; not changed afterwards)
- X1 all golden digests unchanged (a changed golden = STOP and explain, no edit).
- X2 `cargo test --offline` for kore-sql, kore-join, kore-parquet, kore-coord: 0 failures; kore-store with and without zstd: 0 failures.
- X3 kore-sql verify_race reproducer: 50 of 50 repeats pass.
- X4 `cargo test --offline -p kore-self`: 0 failures (a wall-clock flake is rerun alone and both runs reported);
  l32_exit_e1_e2_e3: 30 of 30 runs pass.
- X5 gate smoke on port 7996 against a COPY of pre-switch4-20261226-1636: all checks ok.
- X6 SQL smoke (FFT, ASOF, COUNT type, DATE parquet) passes.
- X7 before/after timing of 3 representative ask_data-path queries reported honestly (no pass/fail threshold; a
  slowdown is reported, not hidden).
