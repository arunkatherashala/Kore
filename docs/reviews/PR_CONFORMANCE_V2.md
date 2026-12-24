# PR: conformance suite v2 (review item 7, Phase 1c)

Branch `test/conformance-v2`. Adds tests, fixtures and runners only. No reader, SDK, FFI or writer
source is changed; where a reader accepts a file it should refuse, the case is recorded as
KNOWN-FAIL in the manifest (not fixed here).

## Layout

`tests/conformance-v2/`: `fixtures/` (small, committed), `manifest.tsv` (plain TSV, test metadata only),
`digests.tsv`, `runners/` (Python pytest, Rust crate, Java), `run_all.py` (runs all, prints the matrix),
`gen/` (fixture generators). Canonical kore-3 fixtures are a documented placeholder
(`fixtures/PLACEHOLDER_KORE3.md`) until the canonical writer lands.

## Manifest semantics

Row = fixture. Per reader (rust, python, java) the IDEAL expectation: `ok` (decodes to the digest),
`refuse` (loud error or exception; never partial data), `na`. Column `known_fail` lists readers that
violate the ideal today; for those the runner reports KNOWN-FAIL (counted as pass), and if such a reader
starts to behave correctly the runner reports XPASS and FAILS the run, so the manifest must be updated.
Outcomes: `ok:<digest match>`, `wrongdata` (decoded but digest differs), `refuse`, `crash` (panic,
native abort); `crash` and `wrongdata` never satisfy `refuse`.

## Exit tests (pre-registered; not changed after measuring)

- E1  Fixtures: at least 7 accept fixtures with digests (the 7 existing plus py envelope native-1, legacy,
  python-1 and a K2RW .hkore) and refusal fixtures for each class: standalone-crate file (swapped dtype
  codes), write_kore variant, future `# Layout:`, truncated (raw and envelope), bad CRC, bad magic,
  K2RW wrong magic, empty file, trailing garbage. Total committed fixture size under 1 MB.
- E2  Python runner (pytest) and Rust runner (`cargo test`) each read the manifest and pass: every row,
  every reader, either meets the ideal or is KNOWN-FAIL; zero XPASS; zero unexplained mismatches.
- E3  Java runner builds with plain `javac` against `maven/src/main/java` and does the same, if java is
  available here; otherwise it is reported as not run.
- E4  `run_all.py` prints a reader x fixture matrix and exits 0 only if E2/E3 hold.
- E5  A CI job `conformance-v2` is added to `.github/workflows/ci.yml`: additive, no continue-on-error,
  no edits to existing jobs.
- E6  No source file under kore-store/, kore-core/, kore-ffi/, SDK dirs or the canonical writer changes
  (`git diff --stat origin/fileformat` shows only docs/, tests/, .github/workflows/ci.yml).
- E7  The list of KNOWN-FAIL cells is reported to the owner.
