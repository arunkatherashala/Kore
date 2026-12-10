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
