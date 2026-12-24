# E13 — tracked heavy/generated files to untrack

Date: 2026-12-24. Branch `master-kore-engine` @ `3c3a07d`.
Companion to `ENGINE-FIX-PLAN-2026-12-24.md` (E13).

The `.gitignore` half of E13 is done (parquet data, logs, build outputs,
venv/cache dirs, root results files; test fixtures protected by
negations — verified with `git check-ignore --no-index` over all 672
tracked files: the only tracked files matching ignore rules are the 11
listed in group A below).

Ignore rules do not untrack files that are already tracked. The files
below are still in the tree and need `git rm --cached` on a machine with
a real checkout. That step is deliberately not done from here: it is a
deletion, and it should land as its own reviewed commit.

## Group A — untrack (generated output / data, 29,385,530 bytes)

| Path | Bytes | Test-reference risk |
|---|---:|---|
| `tpch_1m.parquet` | 29,338,266 | None found: no code references it (only this plan and an unrelated `tpch_1m.kore` example string in `kore_inspect.py`). 78% of the tracked tree. Regenerate or keep outside git. |
| `build_all_phases.log` | 12,304 | None: no code references it. |
| `test_all_phases.log` | 12,308 | None: no code references it. |
| `benchmark_results/tpch_results.json` | 5,493 | None as input: `kore-benchmark` writes this path, nothing reads it. |
| `kore_bench.json` | 5,546 | None as input: `kore-bench` writes it, nothing reads it. |
| `kore_bench.csv` | 1,857 | Low: `kore-io/tests/csv_p0_identity.rs` reads it only if present (`if let Ok(...)`), so untracking makes that one check skip instead of fail. Confirm that skip is acceptable, or move a small copy into `kore-io/tests/` as a fixture first. |
| `kore_tpch_results.json` | 3,434 | None as input: `kore-tpch` writes it, nothing reads it. |
| `benchmarks/tpch_honest/results/tpch_sf0.1_20261002_072042.txt` | 2,429 | Evidence artifact, not a test input. Untrack only if the honest-benchmark history is preserved elsewhere (see note below). |
| `benchmarks/tpch_honest/results/tpch_sf0.1_20261002_083617.txt` | 1,297 | Same as above. |
| `benchmarks/tpch_honest/results/tpch_sf1.0_20261002_095845.txt` | 1,298 | Same as above. |
| `benchmarks/tpch_honest/results/tpch_sf1.0_20261002_232836.txt` | 1,298 | Same as above. |

Note on the four `tpch_honest/results/*.txt` files: they are currently
the only committed honest-benchmark artifacts. If they are untracked,
the headline benchmark tables lose their in-repo evidence. Either keep
them (they are small; `*.txt` already ignores new ones, so they would
need `git add -f` to refresh) or replace them with a fresh run's output
committed deliberately. Decision needed; the commands below list them
separately so they can be skipped.

## Group B — optional untrack (stale duplicate, 3,427 bytes)

| Path | Bytes | Test-reference risk |
|---|---:|---|
| `kore-tpch/src/kore_tpch_results.json` | 3,427 | None found: no `include_str!`/read references it; it is a stale second copy of the root results file with different numbers. Not covered by the new ignore rules (they are root-scoped), so untracking it is a plain deletion decision. |

## Commands (run on a real checkout of `master-kore-engine`)

```sh
git checkout master-kore-engine
git pull

# Group A, excluding the honest-benchmark evidence files:
git rm --cached \
  tpch_1m.parquet \
  build_all_phases.log \
  test_all_phases.log \
  benchmark_results/tpch_results.json \
  kore_bench.json \
  kore_bench.csv \
  kore_tpch_results.json

# Group A, honest-benchmark evidence (only if preserved elsewhere):
git rm --cached \
  benchmarks/tpch_honest/results/tpch_sf0.1_20261002_072042.txt \
  benchmarks/tpch_honest/results/tpch_sf0.1_20261002_083617.txt \
  benchmarks/tpch_honest/results/tpch_sf1.0_20261002_095845.txt \
  benchmarks/tpch_honest/results/tpch_sf1.0_20261002_232836.txt

# Group B (optional):
git rm --cached kore-tpch/src/kore_tpch_results.json

git commit -m "chore(engine): E13 untrack generated data/logs/results"
git push origin master-kore-engine
```

`--cached` keeps the local copies on disk; only the index entries go.
After this commit, fresh clones drop from ~37.7 MB of tracked content
to ~8.3 MB.

## Explicitly NOT untracked (fixtures tests read)

- `kore-parquet/tests/empty_files/*.parquet` (754–1,985 bytes each) —
  read by `kore-parquet`, `kore-coord`, and `kore-sql` tests. Protected
  by a `.gitignore` negation.
- `conformance/*.kore` (7 files) and `kore-store/tests/fixtures/**/*.kore`
  (25 files, 441,055 bytes total) — format/store fixtures. Protected by
  `.gitignore` negations (previously force-added against `*.kore` with
  no negations, so a fresh `git add` of a new fixture silently did
  nothing).
- `conformance/expected.txt`, `kore-store/tests/*_writer_bytes.txt` —
  expected-output fixtures. Protected by negations against `*.txt`.

## Out of scope here

- History rewrite (the 29 MB parquet stays in past commits; removing it
  from history is a separate decision with force-push consequences).
- Scrubbing private-dataset specifics from docs/code (separate review
  before any external sharing; nothing in this file quotes them).
