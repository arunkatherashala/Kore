# Verify and evidence hardening (H3 / E10)

Base: 0a934425. Findings confirmed in code before the change:

- `selfcheck.rs`: when the reference path failed, the fast answer was returned with only a log entry.
- `evidence.rs`: FNV-1a / splitmix hashes, floats at 13 significant digits, integers and integral floats
  conflated, column names and types not hashed, records unsigned; `from_block` ignored unknown rows.

## Exit tests (written and committed before the implementation; not changed afterwards)

`kore-sql/tests/verify_loud.rs`
- **V1** verify mode, reference path returns an error: the query returns an error that says "not verified";
  nothing is answered; the log has one `reference_error` entry.
- **V2** the same for a panic on the reference path.
- **V3** verify off, or the statement not picked: a failing reference path has no effect.
- **V4** the evidence record states what was checked (`verification`), and a failed statement leaves no
  "last evidence".

`kore-sql/tests/evidence_e10.rs`
- **H1** encoding: NULL / empty, int / float / text / bool, column names, string boundaries, adjacent float
  bits all give different hashes; -0.0 equals 0.0; every NaN equals every NaN; unordered ignores row order
  but not multiplicity.
- **T1** changing any one result cell fails `verify_result`.
- **T2** changing any one cell of the record table, removing or adding a row, fails (signed record with the key;
  unsigned record without a key).
- **S1** no key: `unsigned`; with a key: signed, wrong key fails, no key reports "not checked", unsigned record
  with a key fails; the key is nowhere in the saved file. `KORE_EVIDENCE_KEY` works; a caller key wins.
- **O1** an old (v1) record is readable, reported as version 1 without integrity, its hashes still check, and it
  fails verification when a key is required.
- **F1** saved `.kore` file: load, verify.
- **R1** (measurement, not pass/fail) number of distinct exact hashes over 20 runs of one parallel float
  aggregation.

Existing suites: `cargo test --release -p kore-sql` (includes `verify_race`, oracle) and the `kore-ffi`
evidence tests pass; one run of `kore-sql` with `KORE_VERIFY=all` to find legitimate reference errors.
