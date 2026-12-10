# Text in memory: wide dictionaries without a .kore format change

Branch `engine-text-mem`, from master-kore-engine 54cfda5d.

## What

Bring the in-memory part of `engine-text-storage` (b56ac8a7, see its
docs/TEXT_STORAGE.md) onto master: `ColumnData::StrDict` codes widen from u8 to
u32 (NULL = `u32::MAX`, `kore_core::DICT_NULL`), the shared dictionary rule
(`kore_core::dict`: at least 65,536 rows, at most 50% distinct, early give-up
above 90% distinct in the first 65,536 rows), CSV and Parquet readers building
dictionaries, hash-merge in `DataBlock::concat`, per-window LIKE / compare memo,
`take_rows_compact`.

Owner decision (2026-12-09): the .kore file format does not change in this
engine branch. b56ac8a7's new on-disk dtype 6 (`StrDictWide`) is NOT taken; its
one home is the `fileformat` branch, later, with the owner's approval.

- A StrDict column with at most 254 distinct values is written exactly as
  before (dtype 5 block, byte-identical; test kept).
- A StrDict column with more than 254 distinct values is written in the
  existing plain-text encoding (dtype Str). It reads back as plain `Str`, same
  values.
- Kept from b56ac8a7 because they do not change the format: the writer
  mislabel that made a plain `Str` column of more than 1,000 rows with at most
  254 distinct values read back empty (writer now declares that existing
  dictionary block with the existing StrDict dtype), the reader recovery for
  files already written that way, and the Parquet writer panic on a NULL code.
- Executor conflicts with the query-speed work on master (after 082153b3):
  `u8::MAX` -> `u32::MAX` and whatever the compiler reports; the query-speed
  off-switches in `kore_sql::testing` keep working.

## Pass criteria (registered before any engine change)

- **TM1 no regressions.** `cargo test --offline --release -p kore-core -p kore-io
  -p kore-sql -p kore-coord -p kore-parquet -p kore-ffi -p kore-object-store
  -p kore-store --no-fail-fast` shows 0 failed. This includes the text_storage
  X2 tests (`kore-sql/tests/text_storage.rs`), query_speed, sql_p0, csv_p0 and
  pushdown tests.
- **TM2 no .kore format change.**
  - `git diff 54cfda5d -- kore-store` adds no new dtype (no dtype 6, no new
    on-disk tag, file VERSION unchanged).
  - Files written by 54cfda5d read identically on this branch.
  - Files written by this branch (including a column with more than 254
    distinct values) are read by 54cfda5d with the same values.
  - Checked by building both revisions (separate target dirs) and exchanging
    files, or via fixtures written by one and read by the other.
- **TM3 same answers as DuckDB.** The 4 synth queries of TEXT_STORAGE X3
  (`scripts/text_storage/duck_x3.py`, DuckDB 1.4.3, synth.csv from
  `scripts/csv_p0/gen.py`) are equal; and the query_speed harness compare
  (`scripts/query_speed/compare.py`) prints `ALL EQUAL`.
- **Numbers only (no pass mark):** synth.csv load ms, process peak MB, and
  q1-q7 p50 of the query_speed harness, on 54cfda5d and on this branch.

## Results

(to be filled after the change)
