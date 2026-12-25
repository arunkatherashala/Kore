# Brain sync: canonical kore-3 (branch brain-sync-canonical)

Base: origin/main-Digital-Life-AI 514fb249. Source of the format: origin/fileformat f439b67a (home of kore-store /
kore-core format code; the brain copies it, never forks it).

## Pre-registered exit tests (written before any edit; not changed afterwards)

* X1 Gap report: `git diff` of kore-store, kore-core, kore-ffi between the two branches is recorded in the final report.
  Every brain-only difference in kore-store is listed; each is kept only if fileformat lacks it.
* X2 kore-store in the brain tree equals fileformat f439b67a byte for byte (`git diff origin/fileformat -- kore-store`
  is empty), except documented brain-only items. kore-core is already identical. Engine-only crates (kore-sql, ...)
  are not taken from fileformat. kore-ffi: not a dependency of kore-self; it is left unchanged and reported as a decision.
* X3 kore-self builds offline with kore-store feature `zstd` on (fileformat made zstd optional).
* X4 New kore-self test: a canonical kore-3 fixture (copied from fileformat tests/fixtures/canonical, incl. packed
  ids 7-9) and an old-format memory file are both read exactly through the brain's shared read path; digests equal
  the expected.txt digests of fileformat and the old file's committed digest.
* X5 Existing golden digests / fixtures tests (dev_fixtures, engine_sync fixtures) pass unchanged.
* X6 `cargo test --offline -p kore-self` has 0 failures (wall-clock flakes are rerun alone and both runs reported);
  `cargo test --offline -p kore-store --features zstd` has 0 failures.
* X7 The brain's writer is NOT changed: bytes written by the brain writers are identical before and after (the
  existing writer-byte tests, X5, stay green). Switching the writer to canonical is a decision for the owner.

## Results (measured after the edits; tests above unchanged)

* X1 gap: kore-core identical; kore-store: fileformat f439b67a is a strict superset (108 files, no brain-only item);
  kore-ffi not a kore-self dependency (left unchanged).
* X2 `git diff origin/fileformat -- kore-store` empty. Pin in `format_pin_tests.rs` moved to f439b67a.
* X3 builds offline with feature zstd on in every kore-store dependent.
* X4 `sync_canonical_tests` (4 tests) pass: canonical table_auto/table_zstd/raw_kore3, packed ids 7-9, 4 old files.
* X5/X6 kore-self: bin 787 tests ok on rerun alone of the 2 timing tests (first full run: 786 + 2 wall-clock
  flakes, both ok alone); integration tests ok (examples must be built for e2e_advisor/chat/watchbee);
  kore-store: 40 pass without zstd, 144 pass with zstd.
* X7 writer untouched. Decision for the owner: switching the brain writer to canonical.
