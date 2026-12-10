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

How b56ac8a7 came in: `git cherry-pick -n b56ac8a7` on 54cfda5d (one modify/delete conflict on
docs/TEXT_STORAGE.md, kept; executor.rs, general.rs, vecexpr.rs, hash_join.rs, kore-ffi auto-merged),
then the compiler errors from the query-speed work fixed by hand:

- `u8::MAX` -> `u32::MAX`: kore-sql/src/window.rs (3), kore-join hash_join.rs (1),
  kore-sql/tests/query_speed.rs and examples/query_speed.rs.
- kore-join `dict_gather` (dictionary gather of small join sides): u32 codes, same 254-value limit.
- vecexpr.rs numbers-IN against a dictionary column: its per-entry table now goes through the
  existing `dict_map` per-window memo (same answers; a full table per window would cost
  O(dictionary) per 65,536 rows with wide dictionaries).
- The `kore_sql::testing` off-switches are unchanged; `tests/query_speed.rs` (which A/B tests them)
  passes.

Dropped from b56ac8a7: dtype 6 `StrDictWide` (enum variant, `encode_strdict_wide`,
`decode_strdict_wide`, reader arm, roundtrip test). kore-store/src/lib.rs is byte-identical to
54cfda5d. A dictionary of more than 254 values (or with an entry of 64 KiB or more) is written by
`compress::encode_strdict_as_strs`: the existing plain text encoding (dtype Str), the same bytes as the
same column held as plain `Str`, built from the codes without a String per row. Kept: the mislabel
fix (a plain Str column of more than 1000 rows with at most 254 distinct values was written as a
StrDict block under dtype Str and read back as an EMPTY column; the writer now declares that same
block with the existing dtype 5), the reader recovery for files already written that way (dtype Str
whose block is not a valid text block but a valid StrDict block of n codes), and the Parquet writer
NULL-code fix. Both store fixes are within the existing encodings: the only byte that changes in
such a file is the column's dtype byte (4 -> 5).

Then merged origin/master-kore-engine c00d6217 (engine-prefix-fix: `register`/`register_raw`,
`unqualify_registered`, `check_ambiguous_refs`, tests/prefix_fix.rs): no textual conflicts; one
`u8::MAX` -> `u32::MAX` in the new tests/prefix_fix.rs (its cell printer). All results
below are on the merged tree unless marked.

- **TM1 PASS.** `cargo test --offline --release -p kore-core -p kore-io -p kore-sql -p kore-coord
  -p kore-parquet -p kore-ffi -p kore-object-store -p kore-store --no-fail-fast`:
  53 test binaries, 542 passed, 0 failed, 11 ignored (prefix_fix 10 passed). Before the merge (2b78aab2): 52 test binaries, 532 passed, 0 failed,
  11 ignored. Includes text_storage (3 X2 tests), query_speed (5), sql_p0, csv_p0, csv_p0_identity,
  kore-coord pushdown and prefix_fix. New kore-store tests: `wide_dictionary_written_as_plain_text`
  (255 / 300 / 5,000 / 70,000 values: binary part equal to the plain-Str file, dtype byte 4, reads
  back as `Str` with the same values), `unknown_dtype_6_still_rejected`; kept
  `small_dictionary_still_written_in_old_encoding`, `reads_old_u8_strdict_block`,
  `reads_old_str_column_holding_a_dictionary_block`. `cargo check --workspace --tests` (without
  kore-api, kore-pyo3, kore-sdks: axum-server / pyo3 build scripts do not build offline here): the
  only errors are in kore-ml, kore-rl, kore-streaming, kore-vectors test code, which this branch does
  not touch and which do not use StrDict.
- **TM2 PASS.**
  - `git diff 54cfda5d -- kore-store`: no new dtype, `DType` enum and `VERSION` unchanged
    (lib.rs not in the diff); only compress.rs / reader.rs / writer.rs.
  - Cross-build check: a small tool (scratchpad `tm2/src/main.rs`) built twice, against the
    kore-core + kore-store sources of 54cfda5d and of this branch (separate target dirs). Each
    build writes fixtures; each build reads every fixture and prints a canonical dump (column name,
    in-memory variant, every value).
    - Files written by 54cfda5d (`mixed`: i64 / sorted i64 / f64 / bool / text with many values /
      text with 40 values over 5,000 rows / dictionary of 200 values; `short`: text of 600 rows;
      `dict254`): this branch reads `short` and `dict254` identically (full dump equal). In `mixed`
      every column reads identically except `s_few`, the mislabel shape: 54cfda5d reads it back as
      an EMPTY column (len 0), this branch recovers all 5,000 values, equal to the values written.
    - Files written by this branch (the same three, plus dictionaries of 255, 5,000 and 70,000
      values): 54cfda5d reads every one with a full dump equal to this branch's reading (wide
      dictionaries come back as plain `Str` in both).
    - Bytes: `short` and `dict254` written by both builds are byte-identical; `mixed` differs in
      exactly one byte (offset 57, `s_few` dtype 4 -> 5).
- **TM3 PASS.** `scripts/text_storage/duck_x3.py` against DuckDB 1.4.3 on synth.csv: q1-q4 PASS
  (1, 5, 1,001, 1 rows); KORE output of 54cfda5d and of this branch byte-identical.
  query_speed harness: `compare.py` of this branch's dumps vs DuckDB: ALL EQUAL (3 dimension tables,
  9 queries); 54cfda5d dumps vs DuckDB: ALL EQUAL.

synth.csv dictionary columns: 54cfda5d 5 (code_state, name, category, status, region); this branch
10 (adds code_zip, code_x, note, city, descr).

**Numbers** (8 threads, 30 runs per query, two processes per build alternated base / new; machine
shared with other agents, noisy; base run 1 was clearly disturbed in q4, q4b, q5). Peak = Windows
process peak commit at the end of the process (includes the 138 MB CSV bytes read during load,
the three dimension tables and all query results).

| metric | 54cfda5d run 1 | run 2 | this branch run 1 | run 2 |
|---|---:|---:|---:|---:|
| load ms | 988 | 813 | 808 | 788 |
| peak MB | 531 | 550 | 489 | 483 |
| q1 p50 ms | 1.0 | 0.8 | 0.9 | 0.7 |
| q2 | 13.5 | 12.1 | 14.6 | 12.7 |
| q2n | 9.8 | 8.5 | 6.6 | 5.6 |
| q3 | 132.6 | 103.2 | 113.7 | 102.3 |
| q4 | 33.7 | 0.4 | 0.5 | 1.2 |
| q4b | 169.4 | 6.8 | 3.4 | 7.0 |
| q5 | 851.6 | 106.0 | 112.6 | 104.3 |
| q6 | 450.3 | 354.9 | 360.9 | 352.9 |
| q7 | 227.2 | 197.4 | 125.5 | 135.7 |

TEXT_STORAGE bench (`text_storage_bench`, 7 runs, two processes per build): load ms 1,033 / 1,035
vs 1,062 / 1,095; peak MB 426 / 430 vs 350 / 349; X3 q3 (GROUP BY SUBSTR(code_zip)) p50 101 / 137
vs 61 / 48 ms; q4 (LIKE descr) 12.2 / 22.0 vs 11.5 / 4.0 ms; q1, q2 about equal.

Limits:
- A .kore file does not keep a wide dictionary: it is written as plain text and reads back as plain
  `Str` (load from .kore loses the memory saving for those columns until the format gets a wide
  dictionary block on the `fileformat` branch).
- The readable trailer of a .kore file still names the in-memory type (`str_dict`) for a wide
  dictionary written as dtype Str (the reader ignores the trailer; same behaviour as before for
  every column).
- u32 codes take 4 bytes per row also for small dictionaries (before: 1 byte).
- Old limits from TEXT_STORAGE stay: `append_value` past 255 values turns a column into Str;
  `small_dict` / `substr_dict_at` / `dict_gather` keep their 250/254-value limits.
- Timings are on a shared machine; differences below about 20% are within the noise.
