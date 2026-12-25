# Engine -> brain sync (2026-12-25)

Policy: engine code has one home (master-kore-engine, head ed670f41); the brain copies it.

## Gap (brain 96af4b29 vs master-kore-engine tip, kore-store/kore-standalone excluded)
- kore-sql: fft.rs (FFT_MAG, DOMINANT_FREQ, SPECTRAL_ENERGY), aggs.rs, parser.rs, lib.rs, tests/empty_parquet.rs. Missing in brain.
- kore-parquet: 0-row files keep typed schema (lib.rs) + tests/empty_files*. Missing.
- kore-coord: scan.rs empty-prefix fix, iceberg_tests.rs, tests/empty_prefix.rs. Missing.
- Already in brain: ASOF JOIN (asof.rs, tests), page-index reads, S1/P1, kore-mcp hardening (2177a13e), kore-delta, kore-core.
- Engine-only, not taken: ~40 new phase crates (kore-llm, kore-rag, kore-grpc, kore-server ...) and workspace manifest edits;
  nothing in the brain depends on them.

## Brain-only differences, kept
- Cargo.toml / crate Cargo.toml: kore-store `features = ["zstd"]` (format sync), kore-self members, kore-tinylm crate, uuid note.
- kore-self, kore-store, kore-standalone: untouched.

## Exit tests (pre-registered, not changed after measuring)
1. `cargo build --offline --workspace` succeeds.
2. `cargo test --offline -p kore-sql`: all pass; golden digests unchanged (a changed golden = STOP, explain).
3. `cargo test --offline -p kore-mcp`: all pass.
4. `cargo test --offline -p kore-parquet -p kore-coord`: all pass.
5. `cargo test --offline -p kore-self`: all pass; wall-clock flakes rerun alone and both results reported.
6. Smoke (kore-sql/tests/brain_smoke_aru.rs): kore-self is a bin crate with no lib and its SQL path is
   `kore_sql::KqlContext` + `kore_sql::execute` (as in kore-self/src/kore_query.rs); the smoke calls exactly that with
   FFT_MAG, DOMINANT_FREQ and ASOF JOIN and checks known values (sine of period 8 over 64 samples -> dominant bin 8).

## Results (appended after measuring; the tests above are unchanged)
1. Workspace build: `-p` builds of kore-sql/kore-mcp/kore-parquet/kore-coord/kore-self all compile. `--workspace` fails in the
   third-party crate axum-server 0.6.0 (kore-api, `Buf` bound); no manifest or lock file was touched by this sync, so it is not caused by it.
2. kore-sql + kore-mcp + kore-parquet + kore-coord: 580 pass, 0 fail after the smoke-test query fix (the first smoke run used the
   wrong aggregate syntax, `FFT_MAG(x ORDER BY t, k)`; the expected values were not changed). Goldens unchanged (no golden test changed).
3. kore-self: 913 pass, 3 wall-clock flakes in the full run (l21_idle_ticks, vii_hundred_idle_ticks, wb_i_crash_restarts_with_backoff);
   rerun alone: all 3 pass.
4. Smoke: fft_and_asof_through_brain_path passes (dominant bin 8, ASOF values).
