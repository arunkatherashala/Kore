# Conformance suite v2

Accept fixtures (must decode to a pinned digest) and refusal fixtures (every reader must refuse
loudly: error or exception, never partial data), run against each reader from one manifest.
Design and exit tests: `docs/reviews/PR_CONFORMANCE_V2.md`.

- `manifest.tsv`: fixture, kind, digest id, param (password), ideal expectation per reader
  (`ok`, `refuse`, `either` = refuse or decode exactly, `na`), `known_fail` readers, note. A fixture
  path may end in `#read_hybrid` or `#read_kore` to select another Python entry point.
- `sdk` column: ideal outcome for the native-library SDK readers (Node, Go, PHP, C#, Ruby: they decode with
  `kore_read_table`). Checked by each SDK's own test (`kore-ruby/test_canonical.rb`,
  `kore-node/kore_canonical.test.ts`, `kore-go/kore_canonical_test.go`, `kore-php/KoreCanonicalTest.php`,
  `csharp/Kore.FileFormat/KoreCanonicalTests.cs`); design in `docs/reviews/PR_SDK_CANONICAL.md`.
- `digests.tsv`: digest id to digest text (same FNV-1a 64 scheme as `conformance/README.md`).
- `runners/python` (pytest, each read in its own subprocess), `runners/rust` (cargo test over
  kore-store), `runners/java` (plain javac over `maven/src/main/java`).
- `run_all.py`: runs all three, prints the matrix, exit 0 only if no FAIL and no XPASS.
- `gen/`: fixture generators (`generate.py`, `standalone-writer`, `JavaWriter.java`); the committed
  files are the fixtures, regenerate only on purpose.
- `fixtures/PLACEHOLDER_KORE3.md`: canonical kore-3 fixtures are not here yet.

KNOWN-FAIL means a reader violates the ideal today. It is not fixed here; it is a work item. When a
fix lands the runner reports XPASS and fails, and the `known_fail` entry must be removed.

Local run: `KORE_FFI_LIB=<built kore_ffi lib> python -I tests/conformance-v2/run_all.py`.
