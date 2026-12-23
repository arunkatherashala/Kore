# ARU code writer (BRAIN_PROOF round B1, brain-led)

Pre-registered before coding. The brain's own plan picked this item; its exit test:
"a planted contradiction produces a compiling `*_aru` test that fails before and passes after the fix."

## What it does

`self_aru_write {out_dir?, file?, dry_run?}` reads the brain's versioned log and turns contradicted
numeric facts into regression cases. No LLM: template generation only.

- Fact syntax in event text: `fact: <key> = <number>` (one per event, key `[A-Za-z0-9_.-]+`).
- A key is **contradicted** when the log holds two or more different values for it and the latest
  observation (by occurred_at, then event id) carries an `evidence:<event_id>` tag that names an
  event present in the log. The corrected expectation = that latest evidenced value.
- One case per contradicted key: `case_id` (content hash of key + observations + expected), key,
  expected, old value, observations (`occurred_at|value|evidenced` per line), cited event ids.

## Design choice: data table + one fixed harness (safer than generated .rs)

The generator writes **data, never Rust code**: cases go to one KORE table file
`regress_cases_aru.kore` (default folder `kore-self/tests/generated/`). One human-written harness
(`kore-self/src/aru_regress_harness.rs`, `#[cfg(test)]`) loads every `*_aru.kore` file in that folder
during `cargo test -p kore-self` and checks each case against the brain's real fact resolver
(`aru_writer::resolve`). A malformed case, a non-`_aru` file or a hash mismatch fails the harness.
So every generated file is really used (compiled harness runs it), nothing is dead, and a bad
generator output can never inject code into the build.

## Safety gate

- Kill switch: controller key `aru_writer` (on/off). Fail closed as the repo convention for new
  capabilities: missing file / key / any value but `on` = refuse (dry runs too).
- Allow-list: `out_dir` (default: `<KORE_SELF_HOME>/<owner>/aru_out`) must be that owner folder or a
  folder whose path ends in `kore-self/tests/generated`; anything else is refused. `..` is refused.
- File name must end in `_aru.kore`; nothing else is ever written or overwritten.
- Idempotent: cases are merged by content hash; a run with no new case writes nothing.
- Every real write appends one log event (kind `action`, source `self_aru_write`) with the path,
  the sha256 of the file, the new case ids and `cites:<event_id>` tags of the source events.
- `dry_run: true` returns the same list (path, case ids, cited events) and writes nothing.

## Exit tests (`kore-self/src/aru_writer_exit_tests.rs`, temp home + temp dirs only)

- (i) planted `fact: A = 10`, then evidence event, then `fact: A = 12` tagged `evidence:<id>` gives
  exactly one `_aru` case (expected 12); the harness check FAILS against a fixture resolver with the
  old behaviour (first value wins) and PASSES against the fixed resolver.
- (ii) running the writer twice: second run writes nothing, file hash unchanged, one case.
- (iii) out_dir outside the allow-list, or a file name not ending `_aru.kore`, is refused.
- (iv) `dry_run` lists the case and writes no file and no event.
- (v) `aru_writer = off` (and missing key) refuses.
- (vi) every file name the writer produced ends with `_aru` (before the extension).

Not in this round: vpr SQL claims and failed round outcomes as sources (next round).

## L3.3 failure kinds (docs/L3_3.md)

The table has optional columns `kind` and `payload` (old 6-column tables load as `fact_contradicted`). `action_failed`
cases (from failed `self_action` runs) check that the recorded failure is classified failed by `autonomy::outcome::judge`
and that the params stay on the allow-list; `question_corrected` cases (from `alias_apply` evidence events of refused
questions) rerun the Reasoner on an in-memory CSV sample and expect the corrected rows only when the alias is applied.
Code: `src/aru_failures.rs`; exit tests `src/aru_l33_exit_tests.rs`.
