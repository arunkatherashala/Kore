# `verify` must not change other queries (race fix)

## Bug
`SET verify = 'all' | 'sample:<p>'` runs each checked query twice; for the second (reference) run it turned every
fast-path switch off with `testing::set_all_fast_paths_off(true)`. Those switches are process-wide statics, so every
other query running in the process at that moment changed path midway: two reads of one switch inside one query
could disagree (seen as a panic in `window.rs`), and the reset also cleared switches a caller had set.

## Exit tests (written before the fix was measured; not changed afterwards)
`kore-sql/tests/verify_race.rs` (own test binary), each run = a fresh process:
- **E1** One thread runs `verify = 'all'` queries in a loop; four threads run window / GROUP BY / join queries on a
  context with verify off. No query panics or errors, every answer equals the answer computed before the threads start.
  Base code: failure rate reported over >= 30 runs. Fixed code: 0 failures in 60 runs.
- **E2** While verified queries run on one thread, `testing::active_switches()` read from another thread is always "".
  Base: rate over the same runs. Fixed: 0 failures in 60 runs.
- **E3** Two threads run `verify = 'all'` at once, each with its own context: every query is checked, no mismatch, no
  reference error.
- **E4** Switches a caller set itself are still set after a verified query.
- **E5** The reference run really runs with every switch of `FAST_PATH_SWITCHES` off, on its own thread and on the
  worker threads of its parallel loops (unit test); a panic in it leaves no switch changed for later queries.
- **E6** All `kore-sql`, `kore-join`, `kore-mcp` and `kore-ffi` evidence tests pass; no golden file or digest changes.
