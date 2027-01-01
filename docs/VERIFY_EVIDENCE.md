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

## What a record proves (added after the implementation; the exit tests above are unchanged)

- `record_hash` detects accidental change. It is not keyed: anyone can edit a record and recompute it.
- `hmac-sha256` signature: the record fields were sealed by a holder of the key. The key is symmetric, so it does
  not say which holder. It does not prove the answer is correct, when it was made, that the engine binary is the
  one named, or that the record is the latest one (an old signed record can be presented again).
- `verify` checks the record only; `verify_result` checks a result against it; replay checks the inputs.
- `verification` is what the engine says it did. Only `verified` means row values were compared.

## Behaviour and compatibility

- A picked statement whose reference path fails or panics returns an error; no answer is returned.
- `not_verified_off`, `not_verified_not_sampled`, `not_verified_ineligible` and `shape_only` still return answers.
- Replay through kore-ffi: `"signed": true` means a MAC is present. It is checked only when `KORE_EVIDENCE_KEY`
  is set. A v1 record is replayed even when the key is set, so a caller that requires signatures must also require
  `"record_version": 2`.
- v1 records stay readable. Their hashes must be recomputed with `result_hash_for` / `content_hash_for`; a caller
  that compares them with `result_hash` / `content_hash` (v2) sees a difference.
