# PR: macOS wheel workflow fix and old-reader upgrade hint (pre-registered exit tests)

Written and committed BEFORE the changes. Not edited afterwards.

## Item A: macOS wheels
- A1 build-wheels.yml, publish-pypi.yml, ci.yml parse as YAML.
- A2 The wheel-count check no longer depends on `wc -l` output formatting (macOS pads it with spaces);
  tested locally by running the check snippet with a simulated padded count.
- A3 Every macOS job has an explicit timeout-minutes; labels are pinned (no macos-latest in build-wheels).
- A4 Any concurrency group cancels in progress only for pull_request refs, never for branches or tags.
- A5 Smoke test step, loud failures, and publish-only-if-built-and-smoke-tested design are unchanged
  (diff review: only the count check, timeouts and concurrency change).
- Not verifiable locally: the real macOS run (GitHub Actions only).

## Item B: old reader behaviour
- B1 docs/reviews/OLD_READER_BEHAVIOUR.md has a table per fixture in tests/fixtures/canonical and per entry point
  (read_file, read_kore, read_hybrid, kore inspect) measured on tag v1.8.21, with the verdict loud / silent / cryptic.
- B2 If any case is silent or cryptic: branch release/1.8.x-upgrade-hint from v1.8.21 with a minimal patch;
  tests there pass: every kore-3 fixture raises the clear upgrade error from every entry point, and all
  pre-existing kore-2 fixtures still read identically (existing 1.8 tests unchanged and green).
- B3 No version bump, no tag. Only reader detection, tests.
- B4 README/docs on this branch gain a section "Reading files with older versions".
- B5 Report which old version ranges (1.8.x, 1.7.x) get the hint.
