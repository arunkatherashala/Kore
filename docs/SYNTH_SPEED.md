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
