# Synthetic-harness speed (kore-sql): q12, q6, q8 (and q3, TPC-H Q11 if time allows)

Branch `engine-synth-speed`, from `master-kore-engine` b598fa27. Target: the synthetic harness queries where KORE is
still slower than DuckDB 1.4.3 (docs/SCOREBOARD.md, quiet runs on a5d8b66f: q12 6.1x / 18.7x, q6 1.7x / 9.1x,
q8 1.28x).

## Harness

`kore-sql/examples/query_speed.rs` vs `scripts/query_speed/duck.py` on the scoreboard's `synth.csv` (550,000 x 25),
checked with `scripts/query_speed/compare.py`. 8 threads in both engines. The machine is shared with another agent's
builds, so every before/after is an interleaved A/B in one process: `QS_AB_SYNTH=1` runs each query once with this
work's switches on (old path) and once with them off (new path), alternating, 30 pairs per query.

## Pre-registered (written before any change was measured)

What is measured:
- **S1 (answers).** compare.py prints `ALL EQUAL` (3 dimension tables + 14 queries) for the final build against
  DuckDB 1.4.3, and also with all of this work's switches on (old path).
- **S2 (tests).** `cargo test --offline --release -p kore-sql -p kore-core -p kore-join -p kore-coord -p kore-ffi`
  (plus kore-io / kore-parquet) shows 0 failed; passed / failed / ignored counts reported. The new tests compare each
  new path with its old path (switch on) exactly (names, types, row order, float bits).
- **S3 (speed, numbers).** For q12, q6, q8 (and q3 if touched): min and median of the old path and the new path from
  the interleaved A/B (30 pairs), and DuckDB min / median in the same session. Reported as measured.

Pass rule:
- S1 and S2 must both pass, else the change is not kept.
- A query counts as "faster" only if the new median is below the old median by at least 10 % in each of two separate
  interleaved A/B runs. Otherwise it is reported as "no clear change".
- "Faster than DuckDB" is claimed only where the new median is below DuckDB's median in the same session.

## Baseline (b598fa27, this worktree's build, 2026-12-10 ~09:05, one sequential run, 30 runs per query)

compare.py: `ALL EQUAL`. ms, 8 threads.

| query | KORE p50 | KORE p95 | DuckDB p50 | DuckDB p95 |
|---|---:|---:|---:|---:|
| q3 | 20.1 | 29.9 | 13.8 | 16.6 |
| q6 | 181.3 | 217.7 | 107.1 | 120.8 |
| q8 | 39.7 | 140.1 | 35.2 | 44.3 |
| q12 | 25.5 | 31.4 | 16.4 | 23.2 |

(q12's 105 ms in the scoreboard run was not reproduced: 25-30 ms here in every run. CPU time per q12 run is ~190 ms
over 8 threads, so the query is CPU-bound and sensitive to load, which explains the scoreboard spread.)

## History

Work stopped once at 09:47 when free disk fell to 11 GB (rule: stop below 16 GB; the space was used by other work on
the machine). The code was committed then as WIP; that commit was later folded into the final one. After disk was freed (20 GB), the checks below were run
on that code; the only later edits are in the new test file (panic handling, see Findings) and `duck.py` printing
`min=`.

### Causes found (KORE_PROF, before any change)

- **q12** (Q1 shape): the fused filter + aggregate path is taken; the time is the filter. `ts_created` holds
  timestamps (`2021-03-21 15:55:08.000`, 23 bytes) and the literal `'2022-06-30'` is 10 bytes, so every row goes
  through `scalar::cmp_str`'s DATE-vs-TIMESTAMP branch, which runs the general `datetime::parse` (split, integer
  parses, a String for the fraction) on the row value **and on the literal, per row**. About 190 ms CPU per run over
  8 threads. TPC-H Q1 does not pay this because `l_shipdate` and its literal are both 10-byte dates (equal length:
  plain byte compare, or the date accelerator).
- **q6** (LAG window): general path. Of ~190 ms: copying the read columns incl. 544k `ts_created` Strings ~30 ms;
  sorting 57 partitions by `(ts_created, id)` with pointer-chasing string compares 52-73 ms; LAG through one `V` per
  row ~30 ms; projection re-evaluating the window column per row ~18 ms; output order + gather ~25 ms; frees ~50 ms.
  Under load the run is dominated by memory churn: ~44,000 page faults per run (~170 MB of fresh pages).
- **q8**: 18 ms for the `a.id = b.id` row-id join, 8 ms for the region join, ~7 ms lazy gathers, 2 ms group-by; no
  single dominant step. Not changed.

### Changes (each behind a switch in `kore_sql::testing`)

| change | switch (old path) |
|---|---|
| `datetime::parse_fixed`: fixed-width `dddd-dd-dd` / `dddd-dd-dd[ T]dd:dd:dd[.d+]` parsed without splitting or allocating, same validity checks and result as the general parser; `vecexpr::cmp_text_lit`: text column vs literal parses the literal once | `set_no_fast_ts` / `KORE_NO_FAST_TS` |
| `ordkey.rs`: a text column whose non-NULL values all have one byte length, used only as a window PARTITION BY / ORDER BY key or under IS [NOT] NULL, is read as an order-preserving integer (varying positions: <= 18 digits packed decimally, or <= 8 bytes) from a stand-in table; the statement runs unchanged | `set_no_order_key_shadow` / `KORE_NO_ORDER_KEY_SHADOW` |
| general path windows: LAG / LEAD(numeric column, k) without default moved as typed values (`window::lag_lead_typed`, no peer ranges); `__wK` window columns moved, not re-evaluated, in the projection; large window outputs gathered in parallel; integer sort keys compared in place; `order_from_parts` builds partition keys for the partitions' first rows only | `set_no_window_cols` / `KORE_NO_WINDOW_COLS` |

Harness: `QS_AB_SYNTH=1` alternates old (all three switches on) and new per run; `min=` added to the output lines;
page faults per run printed.

## Results

The machine was shared throughout: another agent was building in parallel, and load swung widely (DuckDB's own q6
median moved from 107 ms in the quiet baseline to 544-674 ms here).

**S2 (tests): PASS.** `cargo test --offline --release -p kore-sql -p kore-core -p kore-join -p kore-coord -p kore-ffi
-p kore-io -p kore-parquet`: 55 test binaries, **565 passed, 0 failed, 12 ignored**. This includes the new
`kore-sql/tests/synth_speed.rs` (3 tests: fixed-width parser vs general parser on 26 shapes plus hand-checked
values; text-vs-literal filters over 4 columns x 8 literals x 6 operators x 3 shapes x 3 sizes; 16 window
expressions x 6 statement shapes x 3 sizes; every case compared new vs old exactly, names, types, order, float bits;
both hit counters checked), and the existing golden / differential / TPC-shaped tests, which were not changed.

**S1 (answers): PASS.** compare.py against DuckDB 1.4.3: `ALL EQUAL` (3 dimension tables + 14 queries) for the new
build, and `ALL EQUAL` again with `KORE_NO_FAST_TS=1 KORE_NO_ORDER_KEY_SHADOW=1 KORE_NO_WINDOW_COLS=1` (old path).
The DuckDB dump is the one from the baseline session (same SQL text, same data).

**S3 (speed).** Two interleaved A/B runs (`QS_AB_SYNTH=1`, 30 pairs each, 8 threads, same binary); DuckDB 8 threads
run right after each KORE run (sequential, not interleaved, so its load differs). ms.

| query | run | old min | old p50 | new min | new p50 | change p50 | DuckDB min | DuckDB p50 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| q12 | 1 | 68.9 | 159.2 | 13.4 | 36.8 | -77 % | 52.2 | 98.9 |
| q12 | 2 | 246.0 | 385.8 | 15.6 | 25.3 | -93 % | 49.5 | 98.6 |
| q6 | 1 | 244.7 | 405.3 | 120.2 | 247.1 | -39 % | 456.4 | 674.4 |
| q6 | 2 | 237.9 | 379.0 | 120.8 | 222.4 | -41 % | 335.7 | 544.0 |
| q8 | 1 | 52.3 | 84.3 | 54.7 | 86.5 | +3 % | 77.3 | 108.2 |
| q8 | 2 | 47.4 | 93.9 | 49.2 | 100.2 | +7 % | 81.0 | 148.4 |
| q3 | 1 | 22.9 | 28.1 | 21.7 | 28.0 | 0 % | 38.1 | 66.7 |
| q3 | 2 | 20.2 | 25.8 | 21.7 | 25.6 | -1 % | 28.9 | 36.7 |

Pass rule applied as registered:
- q12: **faster** (median down >= 10 % in both runs).
- q6: **faster** (both runs).
- q8, q3: **no clear change** (paths not touched; differences are within noise).
- "Faster than DuckDB" in the same session: by the rule's letter, q12, q6, q8 and q3 all have new medians below
  DuckDB's in both runs. That comparison is weak here: DuckDB ran sequentially under heavier and different load
  (its medians were 3-6x its quiet baseline). On the quiet baseline DuckDB did q12 in 16.4 ms and q6 in 107 ms.
  The new q12 minimum (13-16 ms) is below 16.4, so q12 is plausibly at or below DuckDB on a quiet machine. q6
  (min 120 ms) probably still is not. Confirm both with a quiet scoreboard run.

## Findings

- **cmp_str is not a total order on mixed date shapes.** For a text column mixing `2021-3-5`, `2021-03-21`,
  `2021-03-21 00:00:00`, ... , `scalar::cmp_str` compares some pairs as instants and others as bytes. That is not
  transitive, and Rust's standard sort may panic (`user-provided comparison function does not correctly implement
  a total order`). The new test hit this with `ORDER BY mix` inside a window. Old and new paths panic alike: the new
  code does not touch such columns, because `ordkey` needs one byte length. This bug predates this work and is not
  fixed here; the test records it by comparing "panic" against "panic".
- **q12's scoreboard spread** (105-348 ms) is load: the query used ~190 ms CPU per run before the fix and ~30-80 ms
  after.
- **q6 is now dominated by memory churn**: roughly 44k page faults per run (about 170 MB of freshly allocated pages).
  The general path copies the read columns, builds the stand-in table, partitions, the LAG column, the projection
  and the gathered output, each a new large allocation. Windows returns large blocks to the OS on free.

## Still slow, and why

- q6: about 120 ms minimum vs DuckDB 107 ms (quiet). What is left is allocation and copying in the general path:
  the stand-in table plus load_table copy, projection copies, output gather and frees. Removing it needs a window
  path that reads the registered table directly and writes only the output columns, which is a larger change than
  this work.
- q8 (self-join on BIGINT id + region join): not changed. 18 ms join, 8 ms region join, ~7 ms gathers; no single
  dominant step.
- q3 (SUBSTR key), TPC-H Q11: not reached.
