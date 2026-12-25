# Recall r5: fact ranking, fact dates, supersession, abstention (pre-registered 2026-12-25)

Fixes the failures listed in `docs/REALDATA_PROOF.md` (brain default recall 1.6% correct on doc facts, stale value on top
for 50 of 68 changed facts in bm25 mode, no fact date, no abstention). Data = KORE project docs only. Temp homes only.
Everything above "Results" is frozen by the commit that adds this file; no code was written before it.

## Pairs
- DEV (tuning allowed, already seen): T0 `bdb4dd35` -> T1 `f12c4de2`, questions `scripts/realdata/data/q_test.json`.
- HELD-OUT (run once, after the system is frozen by a commit): H0 `bed68106` (2026-10-04) -> H1 `b529eaca` (2026-10-12).

### How the held-out pair was picked, and what was seen
Only COUNTS of changed table facts per commit and file were printed, never questions, headings or values. Finding: on the
engine docs' main line, 216 of the 223 changed numeric facts under `docs/` come from ONE commit (`eed6807f`, the SCOREBOARD
rewrite), which the dev pair spans. Any other `docs/`-only pair with enough changes spans the same rewrite and would be
held out in name only. The one independent large set is `benchmarks/tpch_honest/README.md` (84 numeric facts changed in
`b529eaca`). So the held-out corpus is ALL tracked `*.md` files of the engine repo at H0 / H1, not only `docs/`. This is a
scope change against the task text ("docs commits"); both commits also touch `docs/`. Another file, table layout and
period than dev, but the same project, the same authoring style and the same mechanical question template.
Consequence: nearly all held-out changed facts come from one file and one rewrite, so they are not independent samples and
the Wilson intervals are too narrow for claims about documents in general.

### Held-out questions (mechanical, same extractor `rd_gold.table_facts`, same template)
Doc label = path without a leading `docs/` (basenames collide outside `docs/`). All numeric facts changed H0 -> H1, plus a
seeded sample (seed 5) of up to 120 numeric facts unchanged, plus 40 absent-key distractors, plus the 10 `ABSENT_DEV` topics that
pass the mechanical absence check (the dev pair uses `ABSENT_TEST`; `q_dev.json` is not used for tuning here). The file is
generated only after the freeze commit. No question is added, dropped or edited afterwards.

## Systems
new = `self_recall_v3` default; old = the same binary with `ranking: "v3"` (must reproduce the old default); old_bm25 = the
same with mode bm25; grep and BM25 as in the proof, reading only the current snapshot. The new system refuses by ITS OWN
`abstention` output, no harness threshold. Old systems keep the frozen proof thresholds. BM25 is reported with the frozen
proof threshold and with one refitted on the dev pair by the proof's rule; the targets use, per metric, the BM25 variant
with the higher balanced score (mean of correct rate and correct-refusal rate) at H0.
Units, dating (git blame), judge and ingest path (`self_ingest_csv`) as in the proof; events also carry `date_basis:git_blame`.

## Method
1. Ranking weights over BM25, query-term coverage and embeddings, fitted on DEV top-1, subject to test 6.
2. Recall returns `fact_date`, `fact_date_basis`, `ingested_at`. In-brain doc ingest dates a line by its own date, else its
   section heading, else the document date, else a caller-given commit date, and records which.
3. Supersession is computed at read time; nothing in the log is changed or deleted. Same source, section and row key (or
   same line with only its numbers changed) = same fact; later fact date wins, then later ingest. Keys that occur more than
   once inside one ingest are ambiguous and never superseded.
4. Abstention: logistic confidence and one threshold, fitted on DEV, frozen.

## Exit tests (held-out pair; dev reported beside them, never as a pass)
1. Correct at H0 >= BM25 AND correct refusals >= BM25.
2. Wrong answers on answerable questions at H0 <= BM25 (rate).
3. Changed facts at H1: stale value as top-1 <= 10%.
4. Changed facts at H1: new value top-1 >= BM25 (which sees only the new snapshot).
5. Changed facts at H1: the old value is returned and marked superseded, with its date, for >= 80%.
6. No loss on meaning recall: recall@3 of the new default on the test split of the recall v3 benchmark (typo, word form,
   Telugu, synonym) >= old default - 0.02, same E2 state.
7. `fact_date` equals the git-blame date of the returned line, and `ingested_at` is present, for >= 99% of answers.
8. `ranking: "v3"` returns the same ids and scores as the binary built from `96af4b29` on all DEV T0 questions.
9. `cargo test --offline -p kore-self`: no new failure (wall-clock flakes rerun alone, both reported).
Grep is reported on every line; beating grep is NOT a target (it won the proof at 95.7%) and is reported as won or lost.

---

# Results (appended; everything above is unchanged since `8b3f0c3c`)

## Frozen system (committed before the held-out questions were generated)
Fitted on DEV only (`rd5_fit_weights.py`, `rd5_fit_abstain.py`, run on dev outputs of earlier builds of this branch):
content-word BM25 0.5, coverage 2.0, row key 0.5, E1 2.0, E2 0.5 (E2 not fitted: v3's E1:E2 ratio kept). 146 of the grid's
settings are within 2 answers of the best, so the exact values carry little information. An adjacent-pair feature was tried
and dropped (no gain). Abstention: logistic over coverage, rarest missing term and row key; threshold 0.6 was chosen by
looking at dev, so the dev refusal numbers are in-sample (5-fold at 0.5: 183 of 188 correct, 46 of 51 refused).
