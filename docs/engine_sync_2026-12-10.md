# Engine sync 2026-12-10: master-kore-engine (f1e3347f) into the brain - inventory and stop

Branch `brain-engine-sync`, started from `origin/day6-w3` (542ba418) with `origin/brain-query-fix` (adcb917c)
merged (9d1bec07). Engine home: `origin/master-kore-engine` = f1e3347f. Format home: `origin/fileformat` =
5c17c157 (both read only). Same method as docs/format_sync.md and the November engine sync
(`git show 53ae6c7e:docs/engine_sync.md`): inventory first, old-engine baseline, then a mechanical copy
`git checkout origin/master-kore-engine -- <crate>`, glue only in brain code.

**Result: the sync stopped before the replacement.** Master's kore-core changed the in-memory dictionary
codes from `u8` to `u32` (master 2b78aab2, 2026-12-09), and fileformat's kore-store, which the brain must keep,
does not compile against it (14 errors, section 3). The fix belongs on `fileformat` first. No engine crate was
replaced; nothing on this branch except this file and the merge differs from the two brain tips.

## 0. Merge step

`origin/brain-query-fix` merged into `origin/day6-w3`: one conflict, `docs/live_design.md`, where both branches
appended a new section at the same place (Day6 run; QF paging). Both kept in full, Day6 first. Code merged without
conflicts. Checked: the merge removes no line of either side's `docs/live_design.md`. kore-self tests on the
merge: section 4.

## 1. Inventory (brain HEAD 9d1bec07 vs master f1e3347f)

Common ancestor of the two lines: e89640d0 (2026-06-30). The November engine sync (branch `engine-sync`,
53ae6c7e, on `origin/main-Digital-Life-AI`) never reached the brain branches: the brain still has the engine of
the dev line from before that sync. Master changed **every** engine crate of the brain workspace since e89640d0
(at least the version bump 0.1.0 -> 1.0.0 in each Cargo.toml).

### Crates named in the task (files changed, lines +/-, added/deleted/modified)

| crate | files | + / - | A / D / M | brain-only changes in the brain's copy (since e89640d0) |
|---|---|---|---|---|
| kore-sql | 98 | +36,960 / -3,740 | 88 / 3 / 7 | yes, 9 files +3,607 / -111: LIKE iterative matcher, NULL semantics port, stable multi-key ORDER BY, DuckDB ORDER BY oracle (the 3 files master lacks: `tests/order_by_multikey.rs`, `examples/order_by_oracle_gen.rs`, `tests/oracle_duckdb/compare_order_by.py`) |
| kore-core | 5 | +778 / -54 | 1 / 0 / 4 | none |
| kore-join | 4 | +1,049 / -45 | 1 / 0 / 3 | none |
| kore-coord | 15 | +6,299 / -32 | 12 / 0 / 3 | none |
| kore-ffi | 5 | +1,440 / -84 | 1 / 0 / 4 | none |
| kore-io | 6 | +1,011 / -55 | 4 / 0 / 2 | none |
| kore-parquet | 2 | +1,125 / -92 | 0 / 0 / 2 | yes, +60: `meta`, `read_batches` (World M3, live tables) |
| kore-object-store | 2 | +443 / -26 | 0 / 0 / 2 | none |
| kore-window | 2 | +484 / -92 | 0 / 0 / 2 | yes, +82 / -140 (stable sorts, NULL semantics) |
| kore-delta | 2 | +1,494 / -272 | 0 / 0 / 2 | none |
| kore-spill / kore-catalog / kore-vectorized | 2 / 2 / 2 | +438 / +639 / +981 | M only | none |
| kore-distributed | 4 | +370 / -8 | 2 / 0 / 2 | yes (TCP cluster); master now has the same entry points |
| kore-worker / kore-net | 5 / 5 | +1,026 / -122, +819 / -11 | | none |

Other crates master changed (all of the remaining workspace members, 1-1,400 lines each; kore-tpch +898 / -77,
kore-catalyst +1,398, kore-codegen +933, kore-shuffle +929, kore-gpu +892, kore-api +763, kore-python +679, ...).
Brain-only edits also exist in kore-codegen, kore-optimize, kore-prune, kore-sql-v2, kore-subquery, kore-mcp
(StrDict match arms, 1-14 lines each) and kore-tpch (+439); master has its own StrDict arms in the same places.

### Public API changes that matter

* **kore-core `ColumnData::StrDict { codes: Vec<u8> }` -> `Vec<u32>`**, NULL code `u8::MAX` -> `DICT_NULL =
  u32::MAX`; `Column::str_dict(name, Vec<u32>, ..)`. Source-incompatible for every crate that builds or reads
  dictionary codes. kore-self's own uses (`main.rs` 5551, `kore_query.rs` 103, type-name matches) compile with
  either width (they index the dictionary with `c as usize`; an out-of-range code gives NULL). **kore-store breaks**
  (section 3). New in kore-core: `dict` module (`dict_encode`, `dict_max_distinct`, 50% rule), `StrHasher`,
  `take_rows_compact`, `dict_to_str_vec`.
* **kore-parquet: no `meta` / `read_batches` on master.** kore-self calls them in `being/world_m3/source.rs`,
  `live/table.rs` (the live check's Parquet reader) and `live/demo.rs`. A mechanical copy of master's kore-parquet
  therefore breaks the kore-self build. The November sync kept them by a 3-way merge inside kore-parquet; under the
  one-home rule that is a fork. Either master takes the two functions (they are additive, 60 lines, use the
  crate-private `build_kore_column`) or the brain moves them into kore-self (needs `parquet` / `arrow-*` as direct
  kore-self dependencies and a copy of the column conversion). Owner's choice; not done here.
* kore-sql: `executor::execute_query` removed (only kore-catalyst / kore-codegen use the parser/ast, kore-self does
  not). Everything kore-self calls exists with the same signature: `KqlContext::new`, `register`, `register_mut`,
  `query`, `execute_dml`, `table_names`, `kore_sql::query`. Master's NULL-aware ORDER BY still compares doubles with
  `total_cmp` (-0.0 < 0.0): the November sync's deviation 1 (12 of 2,366 DuckDB ORDER BY cases) was not taken into
  master.
* kore-distributed: `distributed_query`, `cluster_query` unchanged on master.
* kore-io: `CsvReader` (the only kore-self use) still there.
* `kore_core::Value` (Array/Map) and `KoreError` variants: kore-self already handles Array; whether a match is
  exhaustive on the new engine was not compiled (stop before replacement).

### New dependencies

* kore-sql: kore-catalog, kore-vectorized, `regex = "1"`.
* kore-coord: kore-sql, kore-worker, kore-fault, kore-shuffle, kore-catalog, kore-catalyst, kore-aqe,
  kore-metrics, kore-security, kore-sortmerge, kore-parquet, kore-object-store, kore-store, kore-io, `parquet`,
  `arrow-schema`, `tokio`; feature `s3`.
* kore-ffi: kore-coord, kore-object-store; feature `s3`.
* kore-object-store: optional `aws-sdk-s3`, `aws-config` (feature `s3`, off by default), `tokio`.
* kore-net: `rmp-serde`, `kore-arrow`, optional `tokio-rustls` / `rustls-pemfile` (feature `tls`), dev `rcgen`.
* kore-worker: kore-shuffle, kore-parquet, kore-store, kore-io, kore-object-store.
* kore-delta: kore-parquet (`workspace = true`: the brain's workspace `[workspace.dependencies]` would need a
  `kore-parquet` line - glue). kore-io: `rayon`. kore-parquet: `bytes`. kore-vectorized drops kore-sql.
* Whether `regex`, `rmp-serde`, `rcgen` etc. are in the offline cargo cache was not checked (no build was made).

### Which brain code calls the changed APIs

kore-self depends on kore-core, kore-sql, kore-store, kore-delta (no call), kore-distributed, kore-io,
kore-parquet. Calls: kore-sql through `kore_query.rs`, `versioned/sql.rs`, `log_tools.rs`,
`being/world_t/tools.rs::guarded_sql`, `main.rs`; kore-parquet `meta` / `read_batches` / `ParquetWriter` /
`ParquetReader` (above); kore-io `CsvReader` (`main.rs`); kore-distributed (`main.rs` `self_distributed_query`);
`ColumnData::StrDict` (`main.rs`, `kore_query.rs`, tests in `being/`, `live/tests.rs`).

## 2. kore-store

* Master's kore-store is **not** taken: `git diff --stat origin/fileformat origin/master-kore-engine -- kore-store`
  = 86 files, +305 / -13,659 (src: 17 files, +303 / -7,763); master's copy is older than the format home.
* Brain vs fileformat (`git diff --stat origin/fileformat HEAD -- kore-store`): 205 files, +1,553 / -0. **All 205
  are added files, none modified**: `kore-store/src/**` and `kore-store/Cargo.toml` are identical to fileformat
  5c17c157 (the pin test `format_pin_tests.rs` checks exactly these). The added files are the brain's
  compatibility fixtures of the November format sync (commit 4c177777): `tests/fixtures_dev/**` (202 files:
  `store/`, `kore-self/` logs v4/v5, `brain/`, `kore-self.expect`, `SHA256SUMS`), `tests/dev_fixtures.rs`,
  `tests/common/dev_data.rs`, `examples/gen_dev_fixtures.rs`. docs/format_sync.md section 7 records this
  ("the brain keeps extra compatibility fixtures there"; copying them to fileformat needs the owner's ok).
  So the format code is not forked, but brain-only files live inside the format crate's directory. Reported,
  not changed: the clean options are to copy them to fileformat (owner's ok) or move them under kore-self.
* **Master's engine crates do not compile against the brain's kore-store**, but not because of the reader /
  writer API (master's callers use only `KoreReader::{read_file, from_bytes}`, `KoreWriter::{to_bytes,
  write_file}`, which fileformat has): master's kore-core breaks kore-store itself. See section 3.

## 3. The blocker: fileformat's kore-store against master's kore-core

Trial (working tree only, restored afterwards; nothing committed): `git checkout origin/master-kore-engine --
kore-core`, then `cargo check -p kore-store --offline`: **14 errors** (`mismatched types` / `can't compare u32
with u8`), at `codec.rs` 281, 442, 640; `reader.rs` 506, 515; `rowgroups.rs` 80 (2), 324 (2);
`rules/stream.rs` 221 (2); `writer.rs` 466 (2), 540. All are the dictionary code width.

Master solved it in its own (older) kore-store in 2b78aab2 ("u32 dictionary codes in memory ... no .kore format
change"): `encode_strdict` maps `u32` codes to the on-disk `u8` (NULL `u8::MAX`), a dictionary of more than 254
values is written in the plain text encoding (dtype Str) and reads back as plain Str, and the reader gained a
recovery path for a plain Str column written as a dictionary block. That commit is **not on fileformat**
(`git merge-base --is-ancestor 2b78aab2 origin/fileformat`: no). It is a change to the format crate made on the
engine home, not on the format home.

What has to happen first, on `fileformat` (not done here, it is the format's home): adapt kore-store to
`ColumnData::StrDict { codes: Vec<u32> }` with the same bytes on disk (the 14 sites above, plus the >254-value
rule and the reader recovery of 2b78aab2, deciding there whether those two belong to the format), with
fileformat's old-file tests and the brain fixtures (`tests/fixtures_dev`) as the check. After that the brain can
take kore-store from fileformat and the engine from master in one sync. The kore-parquet `meta` / `read_batches`
question (section 1) has to be settled on master (or moved into kore-self) for the same sync to build.

## 4. Old-engine baseline (recorded before any replacement)

`cargo test -p kore-self --offline --no-fail-fast` (debug, CARGO_TARGET_DIR=kw/target-brain-sync) on the merge
9d1bec07: **775 passed, 2 failed, 12 ignored** (unit 661 / 2 / 9; cli_bind 4, e2e_advisor 5, e2e_being 4,
e2e_chat 3, e2e_ingest 1, e2e_learn 96 (3 ignored), e2e_versioned 1). The 2 failures were Windows file locks
("os error 32 ... being used by another process"): `versioned::tests_d1c::tampered_runs_are_never_used` and
`world_t_sched::tests::kill_stops_the_running_chunk_and_no_further_chunk_starts`; each passes when run alone
(1 passed, 0 failed, twice). Golden and compatibility tests pass on the old engine:
`world_t::tests_golden::world_t_default_being_is_byte_identical`,
`existing_worlds_are_byte_identical_with_world_t_off`, `tests_format_sync::rewriting_the_fixture_set_gives_the_bytes_dev_wrote`,
`dev_written_logs_and_brain_files_read_the_same_with_the_synced_format`, `tests_b13` golden.

Expected when the sync is done (from the November sync on the same engine line, not re-measured):
`world_t_default_being_is_byte_identical` and `world_t/tests_engine.rs::engine_behaviour_the_world_t_tools_work_around`
changed there, traced to old-engine wrong answers (DuckDB-checked). With the newer master the same two are likely
to change again; that is a golden change and needs the owner's decision, as then.

Not done because the replacement did not happen: new compatibility fixtures written with the old build (the
committed ones in `kore-store/tests/fixtures_dev` and `kore-self.expect` cover the format side), engine crate
tests, and the Day6 replay on a copy of the Day6 home. No Day6 criteria were pre-registered or run in this sync.

## 5. Disk

Free space on C: fell from 25 GB to 13 GB after the one debug build of kore-self (target dir 12 GB), below the
16 GB limit of this task, so no further build was started either way.

# Part 2 (continuation, 2026-12-10): the sync after the fixes at the homes

The coordinator reported the blockers fixed and pushed: `origin/master-kore-engine` = 981f6f0e (has
`kore_parquet::meta` / `read_batches` with the brain's signatures, the ORDER BY -0.0 / NaN fix, and kore-store +
`conformance/` as an exact copy of `origin/format-u32-codes` abb2697d; master docs/BRAIN_NEEDS.md, docs/U32_CODES.md).
Owner decisions: (1) the brain's kore-store comes from `origin/format-u32-codes` abb2697d (fileformat 5c17c157 plus
u32 dictionary codes, same bytes on disk); `fileformat` stays at 5c17c157 for now. (2) The brain's compatibility
fixtures move out of kore-store into kore-self, so that kore-store is an exact copy of abb2697d.
Checked: `git diff abb2697d origin/master-kore-engine -- kore-store conformance` is empty.

## P2.1 Fixture move (done with the old engine, before any replacement)

`git mv` (content unchanged): `kore-store/tests/fixtures_dev/**` -> `kore-self/tests/fixtures_dev/**`,
`kore-store/tests/dev_fixtures.rs` -> `kore-self/tests/dev_fixtures.rs`, `kore-store/tests/common/dev_data.rs` ->
`kore-self/tests/common/dev_data.rs`, `kore-store/examples/gen_dev_fixtures.rs` -> `kore-self/examples/gen_dev_fixtures.rs`.
Path edits only: `kore-self/src/versioned/tests_format_sync.rs` (`#[path]` of dev_data and `fixture_root`), doc
comments of the moved files, `.gitattributes` (`-text` rule now on `kore-self/tests/fixtures_dev/**`).
`dev_fixtures.rs` and `gen_dev_fixtures.rs` needed no path change (relative to their crate).

## P2.2 New compatibility fixtures written with the old engine

`kore-self/src/tests_engine_sync.rs` (test-only module): the ignored generator `gen_engine_sync_fixtures` wrote,
with the old engine (this branch before the engine copy), `kore-self/tests/fixtures_engine_sync/`: one 2,000-row
table (ids; low- and high-cardinality text with NULLs; doubles with NULL, -0.0, 0.0, negatives, decimals; nullable
ints; bools) as `t_default.kore` (`KoreWriter::to_bytes`), `t_v4.kore` (`to_bytes_compact`, default options) and
`t_rg256.kore` (row groups of 256), and `engine_sync.expect`: per file its SHA-256 and value digest as read back,
the rendered answer (column types + `versioned::sql::block_strings`, the World T digest form) of 17 brain-shape
SQL queries on the table read from the old file, and of 7 `self_sql`-path queries (`run_readonly_sql`) on the
old-written logs `tests/fixtures_dev/kore-self/vlog_v5` and `vlog_v4` at the latest version and at version 10.
Tests on the new engine: `old_engine_files_and_query_results_are_unchanged` (the whole description must equal the
pinned file) and `current_writer_gives_the_old_bytes`. A difference is explained here, never re-pinned.

## P2.3 Day6 replay check: pre-registered before any Day6 command was run (not changed after)

Inputs: a copy of the Day6 home after its run (`kw/live-demo-home/day6`, the home of the Day6 result) and of its
folder (`kw/live-day6/folder`), in `<scratchpad>/brainsync/`, one copy per build. Builds: OLD = this branch before
the engine copy (release), NEW = after (release). Both run with `KORE_SELF_HOME` = the copy. The live run itself
(22 min with a feeder) is not repeated; these are the checks of the Day6 section re-run on its result.
- **D6-F1**: NEW `demo live-replay` on its copy: 0 mismatches, with the Day6 after-run numbers (126 decisions,
  2,386 findings, 60 files against the log, 12 re-checked from bytes, 146 back-checks); and the NEW output equals
  the OLD output on the other copy.
- **D6-F2**: NEW `demo live-report --day 2026-12-09` shows the 12 Day6 files, each once, 36,000 rows in total, and
  equals the OLD output byte for byte; the 12 re-checked-from-bytes files of the replay (the new engine re-derives
  their findings from the bytes) have 0 mismatches (part of D6-F1).
- **D6-F4**: the accepted rule codes (folded from the `accept / replace / retire` lines of NEW `live-report --day D`
  over every day with live decisions, in date order; the fold's count must equal the report's "rules accepted
  now") are 81 and the same list as OLD's; `scripts/rules_eval.py` (`python -I`, read-only) on
  `kw/frozen/heldout-2024-01-off120000/csv`: no evaluated rule breaks on more than 1% of its rows.
- **D6-F5**: every NEW command above exits 0 with empty stderr.
- **D6-A**: `rules_eval.py` with the NEW accepted codes on a CSV of exactly the 5 "wrong" rows of the Day6
  section (0-based data rows, from the Day5 slices in `kw/live-day5/folder`; the two Parquet rows converted to CSV
  with pyarrow): no accepted rule breaks on any of them, unless its feedback precision is >= 0.9.
- Originals: SHA-256 list of every file under `kw/live-demo-home/day6` and `kw/live-day6` equal before and after.
- Amendment of the D6-F4 extraction method (made after the OLD build was run, before any NEW command; the pass
  conditions are unchanged): the fold of the `live-report --day D` decision lines failed its own pre-registered
  self-check on OLD (the journal of this home has decision rows only for 2026-12-07..09; the fold gives 20 codes,
  the report says "rules accepted now 81"). The accepted codes are therefore read from the log for both builds:
  `self_sql` (stdio MCP, on a separate copy of the home) `SELECT key, stance FROM beliefs_current WHERE
  entity_type = 'rule' ORDER BY key`, keeping the stances `accepted step N: <code>` (the rule the live fold keeps;
  `retired ...` dropped). Self-check: the count must equal "rules accepted now" (OLD: 84 rows, 81 accepted, 3 retired).

## P2.4 Replacement (commit 5f48dd49)

* 57 crates (every workspace member except kore-self and kore-store) were removed and checked out again from
  981f6f0e (`git rm -r --cached <c>; rm -rf <c>; git checkout 981f6f0e -- <c>`), so that files master does not
  have are gone too. `git diff --cached 981f6f0e -- <c>` is empty for all 57. Totals: 255 files, +65,357 / -4,557
  (kore-sql 99 files +37,430 / -3,341; kore-coord +6,352; kore-parquet +1,681 / -92; kore-delta +1,494 / -272;
  kore-ffi +1,440 / -84; kore-join +1,049; kore-io +1,011; kore-core +778 / -54; kore-window +484 / -92;
  kore-object-store +453; kore-distributed +370; kore-tpch +898 / -77).
* kore-store: `git checkout abb2697d -- kore-store` (17 files, +462 / -27 against fileformat 5c17c157);
  `git diff abb2697d -- kore-store conformance` is empty (conformance/ was already identical).
* Brain-only edits in engine crates, against master 981f6f0e:
  - kore-parquet `meta` / `read_batches`: in master (BRAIN_NEEDS.md section 1, text always plain Str). kore-self
    compiles against them unchanged; the live Parquet path is exercised by the kore-self live tests and the
    Day6 replay (12 files re-checked from bytes, 0 mismatches).
  - ORDER BY -0.0 fix: in master (BRAIN_NEEDS.md section 2, `order_by_zeros.rs`). The DuckDB oracle
    (`examples/order_by_oracle_gen.rs`, `tests/oracle_duckdb/compare_order_by.py`) is in master.
  - **Not in master, dropped by the copy:** `kore-sql/tests/order_by_multikey.rs` (dev's stable multi-key ORDER BY
    test, 267 lines) and the dev content of `kore-sql/tests/null_semantics.rs` (336 lines; the brain's file of
    that name is now master's, as in the November sync where the dev file was kept as `null_semantics_dev.rs`).
    They are engine tests, not code kore-self calls; they belong in master if wanted (both are on
    origin/day6-w3).
  - kore-window (dev's stable sorts / NULL semantics): master's copy taken. Master's kore-sql does not call
    kore-window (its windows are `kore-sql/src/window.rs`); only kore-tpch does. Not needed by kore-self.
  - kore-distributed: master has `distributed_query` and `cluster_query` with the same signatures (kore-self's
    only calls) plus more; taken.
  - kore-tpch (+439 brain lines): a benchmark, not used by kore-self; master's taken.
  - StrDict arms in kore-codegen / optimize / prune / sql-v2 / subquery / mcp: master has its own (u32) arms.
* Glue in brain code (each one):
  1. root `Cargo.toml`: `uuid = { version = "1", features = ["v4"] }` in `[workspace.dependencies]` (master's
     kore-api says `uuid = { workspace = true }`; without it the workspace does not load). `Cargo.lock` re-resolved
     offline (all new crates were in the local cache).
  2. `kore-self/src/kore_query.rs` (4 matches) and `kore-self/src/versioned/sql.rs` (1): arms for
     `kore_core::Value::Array` / `Map` (as the November sync's 1ee55dea; they never come out of a DataBlock column).
  3. `kore-self/src/format_pin_tests.rs`: pin moved to abb2697d, tree hash 0e0be43c... (method checked: the same
     code on 5c17c157 gives the old pin c809b59f...).
  4. `kore-self/tests/common/dev_data.rs`: the StrDict test column built with u32 codes and `DICT_NULL`.
  No copied engine crate needed a change.

## P2.5 Results

### kore-self tests (release, `--offline --no-fail-fast`)

| build | passed | failed | ignored |
|---|---|---|---|
| OLD (after the fixture move, before the copy) | 783 | 0 | 13 |
| NEW (5f48dd49) | 780 | **3** | 13 |

(Debug run on the merge before the move: 775 / 2 / 12; the 2 were Windows file locks and passed alone. The move
added `dev_fixtures` (4) and 2 engine-sync tests to kore-self.) The 3 NEW failures, files not edited:

1. **`world_t::tests_golden::world_t_default_being_is_byte_identical`** (golden). Got
   `["a0170c83ccaade2f", "44d774c20f505838:23548:6000"]`, pinned `["091ce2aa622226d4", "beb34713af0726b8:22847:6000"]`.
   The new value is **exactly the value the November sync got on master 236ae86c** (`git show
   53ae6c7e:docs/engine_sync.md`, section 4), where every SQL answer of both golden lives was traced (1,582 / 1,608
   queries): the 296 differing (input, SQL) pairs were all old-engine wrong answers on tables the naive loader read
   wrongly (an unknown column read as NULL -> 0; text compared with / summed as a number -> 0 / NULL; MAX over text
   -> NULL), and in all 296 the synced engine agreed with DuckDB 1.5.6. Not re-traced on 981f6f0e; the identical
   digest says the World T being takes the same path as on 236ae86c. The measurement life earns more
   (23,548 vs 22,847 over 6,000 steps).
2. **`world_t::tests_engine::engine_behaviour_the_world_t_tools_work_around`** (pins the old engine's behaviour
   on purpose). New engine, probed item by item (temporary uncommitted test, removed), with DuckDB 1.4.3 on the
   same 4-row table: items 1 (COUNT), 2 except REGEXP_LIKE (unknown function errors), 4b (MEDIAN 3) and 5 (LAG
   NULLs) unchanged. Changed: `REGEXP_LIKE(g,'a')` is a function: true, false, true, NULL (DuckDB's
   `regexp_matches`: the same); `SELECT "d" FROM t` returns the text `d` on every row (Spark: a double-quoted string
   literal; **DuckDB returns the column `d`**, 1..4 - the one item where the new engine differs from DuckDB);
   `PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY x)` = 3 (DuckDB 3.0); `ORDER BY s DESC` puts the NULL sum last
   (`a`, NULL-group, `b`; DuckDB: same order, its default is NULLS LAST); the self CROSS JOIN works, 16 rows
   (DuckDB 16). Identical to what the November sync found on 236ae86c.
3. **`tests_engine_sync::old_engine_files_and_query_results_are_unchanged`** (the new compatibility check).
   The file part passes: all three old `.kore` files have the same SHA-256 and read to the same value digests,
   and `current_writer_gives_the_old_bytes` passes (the new writer writes the old bytes). The query part differs
   (99 diff lines). Evidence: the same table loaded into DuckDB 1.4.3 (`python -I`, NULL placement written out as
   KORE's default, NULLS FIRST on ASC and LAST on DESC): the NEW answers equal DuckDB on **17 of 17** queries; the
   OLD answers equal DuckDB on 11 of 17. The 6 OLD/NEW value differences are old-engine bugs or the old NULL
   placement: `COUNT(DISTINCT g)` 0 (right: 5); `GROUP BY b` merged `false` into NULL (NULL 1,356 vs NULL 69 and
   false 1,287); `MAX(h)` over text NULL (right: the text maximum); `WHERE b = true` matched nothing (SUM NULL vs
   17,075); `ORDER BY x DESC` / `ORDER BY x` put NULL first on DESC and last on ASC (the old per-type placement;
   the new is Spark's default). The other differences are only column types: COUNT and SUM of ints are `int` now
   (`float` before, same printed values). On the old-written logs (`vlog_v5`, `vlog_v4`, latest and version 10)
   every value is the same; only `c:float` -> `c:int` for COUNT columns.

Golden digests changed, so per the task the golden files and `engine_sync.expect` were **not** re-pinned and the
three tests were **not** edited; this is for the owner to decide (as in November). All other kore-self tests pass,
including the format sync tests (`tests_format_sync` 2, `dev_fixtures` 4, `format_pin_tests` with the abb2697d
pin) and `tests_b13` golden, `existing_worlds_are_byte_identical_with_world_t_off`, World M3, live, QF.

### Day6 replay check (pre-registered in P2.3)

OLD = `kore-self-old.exe` (release, ad7e6fb7 tree), NEW = `kore-self-new.exe` (release, 5f48dd49), each on its own
copy of `kw/live-demo-home/day6`; binaries and copies in the scratchpad, never in kw/live-bin.
- **D6-F1 pass**: NEW `live-replay`: exit 0, 0 mismatches, 126 decisions, 2,386 findings, 60 files against the
  log, 12 re-checked from bytes, 146 back-checks (= the Day6 after-run numbers); NEW output byte-identical to OLD.
- **D6-F2**: NEW `live-report --day 2026-12-09`: files checked 12, refused 0, rows checked 36,000 (12 x 3,000);
  0 mismatches on the 12 re-checked files (D6-F1). Byte comparison with OLD: **fails as written on one line**,
  `health: ... free disk ... MB now` (25,939 MB when OLD ran, 22,500 MB when NEW ran: the machine's current free
  disk, read at report time). The other 183 lines are identical.
- **D6-F4 pass** (extraction as amended in P2.3, before NEW ran): NEW accepted codes 81 (84 rule rows, 3
  retired), the same list as OLD (byte-identical file). `rules_eval.py` on the held-out (SHA256SUMS 26 OK):
  rules 81, evaluated 54, fake 0; highest `idea|ne:VendorID:1|sum~total_amount~...` 73 of 27,331 (0.27%), then
  `idea|out:RatecodeID:3;4;5|thr~tolls_amount~1000` 40 of 35,454 (0.11%); 121 flags in total; output identical to
  OLD's. Same numbers as the Day6 result.
- **D6-F5 pass**: NEW `live-replay` and `live-report` exit 0, stderr empty. (The `self_sql` extraction helper of
  the amendment also exits 0; its stderr holds the 5 usual stdio start/stop lines, the same with OLD.)
- **D6-A pass**: `rules_eval.py` with the NEW codes on the 5 "wrong" rows (Q2 row 2264 checked: 42.80 / 250.00 /
  329.70, as in the Day6 text): 0 rules break on any of them (rules 81, evaluated 54).
- Originals: the SHA-256 list of all 458 files under `kw/live-demo-home/day6` and `kw/live-day6` is identical
  before and after (the replay read the 12 re-check files from `kw/live-day6/folder`, the controller's folder).

### Engine crate tests in this workspace (release, `--offline --no-fail-fast`)

`cargo test -p kore-sql -p kore-core -p kore-join -p kore-coord -p kore-ffi -p kore-io -p kore-parquet -p kore-store
-p kore-object-store`: 717 passed, 2 failed, 14 ignored on the first run. The 2 failures were
`kore-sql/tests/p4_bind.rs` (`tpcds_corpus_binds`, `check_costs_microseconds`): the input file
`benchmarks/tpcds_honest/queries.json` lives outside the crate and the brain did not have it. Copied from 981f6f0e
(commit 3618a826, as in the November sync); `p4_bind` then 7 passed. Total: **719 passed, 0 failed, 14 ignored.**

### Workspace

`cargo check --workspace --release --offline --keep-going`: every member compiles except **kore-api**
(dependency `axum-server` 0.6.0 does not compile against the resolved hyper/axum versions; kore-api is known not
to compile on master and is not used by kore-self). Not fixed (engine code). All 58 workspace members exist on
master; master's extra crates were not added to the brain workspace.

### Real brain home

`C:/Users/skathera/.kore-self`: the same 18 files with the same sizes and mtimes, and the same directory listing,
before this work and after it.

## P2.6 What needs a decision or a fix at a home

* Owner: World T golden (`world_t_default_being_is_byte_identical`), `tests_engine.rs` and
  `tests_engine_sync.rs`'s pinned query answers changed with the new engine (P2.5). Evidence says the old engine
  was wrong in each value difference (DuckDB agrees with the new engine 17 / 17 here; November traced the World T
  golden with the same new digest). One behaviour differs from DuckDB: `SELECT "d" FROM t` is a string literal in
  KORE (Spark style) and a column in DuckDB. Re-pin or not is the owner's decision; nothing was re-pinned.
* master-kore-engine (optional): `kore-sql/tests/order_by_multikey.rs` and the dev NULL-semantics tests were
  brain-only engine tests and are now gone from the brain (still on origin/day6-w3); port them to master if wanted.
* master-kore-engine: kore-api does not compile (known).

# Part 3 (2026-12-11): master 41b449be, owner-approved re-pin, merge of main-Digital-Life-AI

## P3.1 Re-copy from 41b449be (commit after 45766e7b)

New on master since 981f6f0e: a double-quoted name is an identifier by default (standard SQL / DuckDB), an
unknown column is an error with hints; Spark reading per session (`KqlContext::set_dquote_strings(true)`,
`SET dquote = 'string'`), master docs/DQUOTE_IDENT.md. All 57 crates removed and checked out again from 41b449be;
`git diff --cached 41b449be -- <crate>` empty for all 57 (14 files changed: kore-sql, kore-ffi, kore-coord).
kore-store unchanged: `git diff abb2697d HEAD -- kore-store conformance` empty, and `origin/fileformat` is now
db900e5e, whose kore-store equals abb2697d (`git diff abb2697d origin/fileformat -- kore-store` empty; its
`conformance/` too). kore-self built without new glue.

## P3.2 Re-pin evidence (owner approved re-pinning to the new engine if DuckDB agrees; checked on 41b449be)

**World T golden.** On 41b449be the logged life's digest changed once more (981f6f0e: a0170c83ccaade2f; 41b449be:
`ec3d2552a3291680`); the measurement life is unchanged (`44d774c20f505838:23548:6000`). What was checked: a
temporary, uncommitted trace in `world_t::tools::guarded_sql` (removed afterwards) recorded, during the golden
test on 41b449be, every query's input table (written once per table as text), SQL and result: 1,608 queries,
1,488 distinct (table, SQL) pairs, 112 tables. **All 1,488 pairs** (not a sample) were run in DuckDB 1.4.3
(`python -I`, NULL order set to KORE's default `nulls_first_on_asc_last_on_desc`), rows compared cell by cell
(numbers within 1e-9 relative; row order compared when the query has ORDER BY):

| class | pairs |
|---|---|
| same answer as written | 1,021 |
| same answer when the text column is read as a number, spelled out for DuckDB as `TRY_CAST(col AS DOUBLE)` inside SUM / AVG and numeric comparisons (KORE reads text as a number there, Spark style; DuckDB demands the cast) | 111 |
| same answer up to ties at the LIMIT cut (`ORDER BY c DESC LIMIT 2` with two groups at the same count; KORE's sort is stable, DuckDB's is not and picks a different tied group from run to run: 1 to 3 pairs per run) | 2 |
| both refuse: every one is DuckDB "Referenced column ... not found" (the naive loader made one tab-joined header column), KORE errors too | 354 |
| **different answer** | **0** |

The old engine was not traced again; in November it gave 296 different answers on the same lives, none agreeing
with DuckDB. Re-pinned: `GOLDEN_WT = ["ec3d2552a3291680", "44d774c20f505838:23548:6000"]`.

**`tests_engine.rs`.** Every item probed on 41b449be (temporary uncommitted test) and in DuckDB 1.4.3 on the same
4-row table: COUNT / AVG 3, 4, 2.6667 (DuckDB 3, 4); unknown functions error; `REGEXP_LIKE` true, false, true, NULL
(DuckDB `regexp_matches` the same); **`SELECT "d"` = the column, 1, 2, 3, 4 (DuckDB the same; on 981f6f0e it was
the text `d`)**; `SELECT "nosuch"` = error "column not found: nosuch ..." (DuckDB: Binder Error, column not
found); PERCENTILE_CONT 3 (DuckDB 3.0); MEDIAN 3; LAG NULL, 1, NULL, 3; `ORDER BY s DESC` puts the NULL sum last
(DuckDB the same); self CROSS JOIN 16 rows (DuckDB 16). No disagreement. Re-pinned: the file is main-Digital-Life-AI's
November version (d9edbcfc) with item 3 changed from the Spark literal to the column, plus the "nosuch" error.

**`engine_sync.expect`.** Regenerated on 41b449be (identical to the 981f6f0e output; the three `.kore` files are
byte-identical to the old ones and read to the same digests). DuckDB 1.4.3 on the same table: 17 of 17 table
queries agree. The log queries give the same values as the old engine; only COUNT columns are typed `int` (DuckDB:
BIGINT). Re-pinned to the new file.

## P3.3 Re-run on 41b449be with the re-pins (commit e31d1deb)

* kore-self (release): **783 passed, 0 failed, 13 ignored** (no flake this run).
* Engine crate tests (the same 9 crates, release, no-fail-fast): **730 passed, 0 failed, 14 ignored** (981f6f0e:
  719; +11 from master's new `dquote_ident.rs` and changed `sql_coverage.rs`).
* Compatibility check: `old_engine_files_and_query_results_are_unchanged` and `current_writer_gives_the_old_bytes`
  pass with the re-pinned file; `tests_format_sync`, `dev_fixtures`, `format_pin_tests` pass.
* Day6 replay (binary of 65f34319 = same non-test code as e31d1deb, fresh copies): D6-F1 pass (0 mismatches, 126 /
  2,386 / 60 / 12 / 146, output identical to OLD); D6-F2: 12 files, 36,000 rows; byte comparison with OLD differs only
  on the `free disk ... MB now` line (25,939 vs 50,209 MB), as before, so as written it fails on that line; D6-F4
  pass (81 codes, same list as OLD, held-out 54 evaluated, fake 0, output identical to OLD); D6-F5 pass (exit 0,
  empty stderr); D6-A pass (0 breaks on the 5 rows). Originals (`kw/live-demo-home/day6`, `kw/live-day6`): same
  SHA-256 list before and after.
* Real brain home: unchanged (18 files, sizes and mtimes).

## P3.4 Merge of origin/main-Digital-Life-AI (4d82d572; merge commit 867ebed3)

main-Digital-Life-AI had 11 commits the brain line lacked (the November engine sync 45dd41a5..d9edbcfc on
master 236ae86c, and the format sync 9419eecd..4d82d572 on fileformat 5bcb2d41). Conflicts (57 reported) and how
each was resolved:
* Engine crates (content / add-add in kore-sql src and tests, kore-core, kore-join, kore-io, kore-parquet,
  kore-ffi, kore-vectorized; modify/delete of `kore-sql/tests/order_by_multikey.rs`): every one of the 57 crates
  reset to the exact 41b449be copy (so November's deviations, e.g. its `sql_cmp_f64` and the dev ORDER BY tests,
  are not kept: master now has the -0.0 fix, BRAIN_NEEDS.md section 2).
* kore-store (add-add `rules/{cross,mod,stream}.rs`, `tests/old_files.rs`, `tests/v4_rows.rs`, content `v4.rs`, and
  main's `kore-store/tests/fixtures_dev/**` etc.): reset to the exact abb2697d copy. main's fixture tree is
  byte-identical to `kore-self/tests/fixtures_dev` (git tree df7b227d), which stays the only copy.
* `.gitattributes`: ours (the `-text` rules for the fixtures in kore-self).
* `Cargo.lock`: ours (the build changed nothing).
* `docs/format_sync.md` (add-add): main's sections 1-6, then this line's section 7, plus a note on the move.
* `kore-self/src/being/world_t/tests_golden.rs`, `tests_engine.rs`: ours (main's November pins, re-pinned in P3.2).
* `kore-self/src/kore_query.rs`, `kore-self/src/versioned/sql.rs`: comment wording only; main's wording taken.
* `kore-self/src/versioned/tests_format_sync.rs` (add-add): ours (fixture paths under kore-self, current
  `OpenOptions` fields); otherwise the files were identical.
Brought in unchanged from main: `docs/engine_sync.md`, `docs/engine_sync_probe_cases.md`, `docs/measured.md` rows.

Checks after the merge: `git merge-base --is-ancestor origin/main-Digital-Life-AI HEAD` true (a fast-forward for
main-Digital-Life-AI); `git diff 41b449be HEAD -- <57 crates>` and `git diff abb2697d HEAD -- kore-store conformance`
empty. kore-self (release): **783 passed, 0 failed, 13 ignored**. Day6 replay with the merge build on fresh
copies: identical to P3.3 (D6-F1, F4, F5, A pass; D6-F2 12 files / 36,000 rows, byte comparison differs only on
the free-disk line, 25,939 vs 41,434 MB). Originals unchanged.

Real brain home: between my check at 08:41 and the next at 14:31 (local, 2026-12-11) five files changed:
`watchdog.log` (08:49) and `arun/{memories,becoming,learning_history,life_state}.kore` (09:34). The watchdog log
records the owner's own kore-self watchdog (started 08:45, restarted the daemon on port 7981 at 08:49; the log
holds 79 such starts since 2026-07-25). No command of this work touched that home: every binary run set
`KORE_SELF_HOME` to a scratch copy, the tests use temp homes, and nothing in this repo writes `watchdog.log`.
No change between 14:31 and the end of this work.

## Part 4 (2026-12-11): engine 41b449be -> 24ecafea

- master-kore-engine 24ecafea adds HAVING threshold pushdown and window v4 (b2a4e5b9), the Iceberg reader (e0ababc4) and `scripts/scoreboard/guard.py`.
- Copied from 24ecafea: kore-sql, kore-coord, kore-ffi, kore-iceberg (git trees equal to 24ecafea), plus the changed docs and the script. kore-store is unchanged (abb2697d). Cargo.lock: 7 added lines (kore-iceberg dependencies).
- Tests (release, CARGO_TARGET_DIR kw/target-brain-sync): kore-self 783 passed, 0 failed, 13 ignored; engine crates (10 incl. kore-iceberg) 759 passed, 0 failed, 14 ignored. The goldens (World T, tests_engine, engine_sync.expect) pass unchanged: no re-pin needed.
- The real brain home had no file changes during the run.

## Part 5 (2026-12-12): engine 24ecafea -> 5e4915c1

- master-kore-engine 5e4915c1 adds the workload round 1 changes (Hive partition pruning, local prefix recursion, band join, join-chain prefilter, DATE literal folding, parallel projection, LN/EXP in vecexpr) and the workload benchmark scripts/doc.
- Copied from 5e4915c1: kore-sql, kore-coord (git trees equal), plus the changed docs and scripts. kore-store unchanged (abb2697d).
- Tests (release): kore-self 783 passed, 0 failed, 13 ignored; engine crates 761 passed, 0 failed, 14 ignored. Goldens pass unchanged.

## Part 6 (2026-12-12): engine 5e4915c1 -> eb3bec43

- master-kore-engine eb3bec43 merges the warehouse SQL coverage work (docs/SF_COVERAGE.md: 181/182 probes with the Snowflake dialect, 142 default; MERGE v2, LATERAL, GENERATOR/SEQ4, TRY_TO_NUMBER, CHARINDEX start fix).
- Copied from eb3bec43: kore-sql (git tree equal), plus the changed docs and scripts. kore-store unchanged (abb2697d).
- Tests (release): kore-self 783 passed, 0 failed, 13 ignored. Engine crates are byte-identical to eb3bec43, which passed 765/0/14 on master; not re-run here. Goldens pass unchanged.

## Part 7 (2026-12-12): engine eb3bec43 -> 3431260b

- Adds docs/DIRECTION.md and page-index Parquet reads (docs/PAGE_INDEX.md: ~8x fewer bytes on point/range reads of page-indexed files; S3 cache footer bug fixed). Changed crates copied (git trees equal to 3431260b); kore-store unchanged.
- kore-self 783 passed, 0 failed; engine crates equal to 3431260b (774/0 there). Goldens unchanged.

## Part 8 (2026-12-12): engine 3431260b -> 95a5f7be

- Window round 2 (typed one-pass windows, column-wise UNION ALL, fused GROUP BY expressions). Changed crates copied (git trees equal); kore-store unchanged.
- kore-self 783/0; engine crates equal to 95a5f7be (775/0 there). Goldens unchanged.

## Part 9 (2026-12-13): engine 95a5f7be -> 84074278

- Workload round 3 (workload geomean KORE 792 vs DuckDB 853 ms). Changed crates copied (git trees equal); kore-store unchanged.
- kore-self 783/0; engine crates equal to 84074278 (776/0 there). Goldens unchanged.

## Part 10 (2026-12-13): engine 84074278 -> f3d85b8e

- Workload round 4 (band group-join, fast QUALIFY, column-wise text projections, sorted multi-key GROUP BY). Changed crates copied (git trees equal); kore-store unchanged.
- kore-self 783 passed, 0 failed; engine crates equal to f3d85b8e (777/0 there). Goldens unchanged.

## Part 11 (2026-12-13): engine f3d85b8e -> e13419d3

- Workload round 5 (packed keys, parallel group order, conditional accumulators, fast LN, typed NULL casts, dictionary-rank sort). Changed crates copied (git trees equal); kore-store unchanged.
- kore-self 783 passed, 0 failed; engine crates equal to e13419d3 (779/0 there). Goldens unchanged.

## Part 12 (2026-12-14): engine e13419d3 -> 7f746411

- Workload round 6 (KORE wins 11/12, Q6 tie). Changed crates copied (git trees equal); kore-store unchanged.
- kore-self 783 passed, 0 failed; engine crates equal to 7f746411 (780/0 there). Goldens unchanged.

## Part 13 (2026-12-14): engine 7f746411 -> 0fc240b3

- S1 self-checking verify mode (docs/DIRECTION.md S1 results: 0 mismatches on 4 sets, planted break caught 6/6, guard PASS). Changed crates copied (git trees equal); kore-store unchanged.
- kore-self 783 passed, 0 failed; engine crates equal to 0fc240b3 (784/0 there). Goldens unchanged.

## Part 14 (2026-12-15): engine 0fc240b3 -> 4554a4cb

- P1 proof-carrying results (docs/DIRECTION.md P1 results: 34/34 replays give the same result hash; Iceberg evidence lists exactly the files read; guard PASS). Changed crates copied (git trees equal); kore-store unchanged.
- kore-self 783 passed, 0 failed; engine crates equal to 4554a4cb (787/0 there). Goldens unchanged.

## Part 15 (2026-12-16): engine 4554a4cb -> cbb50212

- T1 native ASOF JOIN (180/180 cases equal DuckDB). Changed crates copied (git trees equal); kore-store unchanged.
- kore-self 808 passed, 0 failed; engine crates equal to cbb50212 (790/0 there). Goldens unchanged.

## Part 16 (2026-12-22): engine 7c5048da -> 2177a13e

- kore-mcp tested and hardened on master (path allow-list, loopback-only HTTP, output cap, error handling; 11 tests). Copied as an exact tree; no other engine crate changed; kore-store unchanged.
