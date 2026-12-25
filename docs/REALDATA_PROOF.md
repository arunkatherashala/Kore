# Real-data proof of the brain on the KORE project docs (pre-registered 2026-12-25)

Real data = the KORE docs (`docs/*.md` of `origin/master-kore-engine`) and their git history. No journal, no work or
production data. Everything runs in temp homes (`KORE_SELF_HOME`), never the live home. Scripts: `scripts/realdata/`
(Python stdlib, `-I`). Contract tests: `kore-self/tests/realdata_proof.rs`. Results are appended below under
"Results", never edited into this section. The exit tests in this section are frozen by the commit that adds them.

## Commits and honesty disclosures

- T_DEV = `27a19c0f` (2026-11-08), T0 = `bdb4dd35` (2026-12-09), T1 = `f12c4de2` (2026-12-24), all docs states of
  `origin/master-kore-engine`. At T0 22 doc files exist, at T1 42.
- DISCLOSURE: before writing this document the author looked at `git diff --stat` T0..T1 and at the SCOREBOARD.md diff,
  and picked T0 because it is the earliest commit with in-place edits (most later changes are new files). So the
  existence of changed facts was known; their values were not used to design any system. The question sets are generated
  by script from the file text (`rd_questions.py`, seeded) and committed as `scripts/realdata/data/q_*.json` before any
  run; no question was added, dropped or edited after the first measured run. Part B outcomes are mechanical from git.
- The brain is used exactly as shipped: `self_ingest_csv`, `self_recall_v3`, `predict_make/resolve/score`. The tiny-LLM
  embedding (E2) is absent in the temp home (no weights path set), so hybrid = E1 hashed n-gram embedding + BM25 parts as
  the tool reports; the tool says so in `notes`. No brain code is changed.

## Adapter (same units for the brain and both baselines)

One unit per non-empty doc line (code fences, headings, blank lines dropped; headings kept as context). Table rows become
`DOC :: Heading :: Header1: cell1 | Header2: cell2 ...`; other lines `DOC :: Heading :: line`. Each unit is dated with the
git-blame author time of the line (real time; unchanged lines keep their old date, so re-ingesting a later snapshot only
adds changed lines), source `doc:<path>`. The brain gets them as events through `self_ingest_csv`. Baselines read the same
units of the snapshot (current state only, no history). Returned text is cut to 400 characters for all systems (the
brain's tool cuts there).

## Part A: time-split factual recall (n = 239 test questions, `data/q_test.json`)

Kinds: 182 table-cell facts (62 SCOREBOARD cells that changed T0 to T1, 120 sampled cells from other docs, unchanged),
6 prose facts of SCOREBOARD (all changed), 40 absent-key distractors (a real table and column, a key borrowed from another
document, verified absent from that document at T0 and T1), 11 absent-topic distractors (hand-written, mechanically
verified that no unit of docs@T1 contains all probe words). Gold is extracted from raw file text by `rd_gold.py` (own table
parser, independent of the adapter). Dev set (`data/q_dev.json`, n = 49: 10 table facts, 30 absent-key, 9 absent-topic,
docs@T_DEV) is used only to fix refusal thresholds, once, below; thresholds are then frozen and not re-fit on test.

Systems (each returns the top unit, or refuses):
1. `brain_hybrid`: `self_recall_v3` mode hybrid, top-1. 2. `brain_bm25`: same tool mode bm25.
3. `grep`: first unit (file order) containing all content words of the question; refuses if none.
4. `bm25`: own Okapi BM25 (k1 1.5, b 0.75) over the unit text, top-1.
Refusal rule for 1, 2, 4: answer only if the top-1 score (brain: the tool's `score`; baseline 4: top BM25 score divided by
the sum of query-word idf) is at least tau; tau per system = the dev value maximising the mean of dev correct-rate and dev
correct-refusal-rate. This wrapper is the harness's, not a brain feature: the brain has no abstention of its own.

Correct = the returned unit is the right doc, heading, row key and header and carries the gold cell (prose: gold string in
the right line type). Wrong = answered but not correct. Refused-answerable = refused an answerable question. Correct
refusal = refused a distractor. Provenance present (brain only) = the result carries an event id and a recorded date.

Stages: (T0) ingest docs@T0 into a fresh temp home, ask all 239 (gold@T0). (T1) ingest docs@T1 into the SAME home (versioned
memory), ask the questions whose status is same or changed with gold@T1 (baselines re-read the T1 snapshot).
Stale-as-current = top-1 matches the T0 gold of a changed fact. Supersession marker = the tool output contains any of
"supersed", "stale", "outdated", "replaced by", "newer version" (the brain has no such field today; expected 0).
History exposure = for changed facts, both the old and the new value are within the brain's top-5, with dates.
Intervals: Wilson 95% for rates; paired bootstrap (4000, seed 7) 95% for differences.

### Exit tests, Part A (frozen)
- A1: brain_hybrid correct rate at T0 over the answerable questions (n = 188) >= 0.70.
- A2: brain_hybrid wrong rate over answerable <= 0.15 AND correct-refusal rate over distractors (n = 51) >= 0.70.
- A3: provenance present for >= 99% of brain answers.
- A4 (versioned memory): at T1 on changed facts (n = 68) brain_hybrid correct (new value) >= 0.70 AND stale-as-current <= 0.10
  AND supersession marker present on >= 50% of its answers.
- A5: the better brain mode's correct rate at T0 exceeds the better baseline's, paired bootstrap CI of the difference
  excluding 0.
Each fails if its condition is not met; the report states pass/fail per test, with n.

## Part B: forward prediction on real time

Capability available: `predict_make/resolve/score` forecast the NEXT CHOICE in a `ctx:` context from `act:`-tagged events
with five baseline predictors (uniform, frequency, last-choice, recency, context-count), ledger with timestamps, Brier,
calibration, bootstrap. `self_round_predict` stores a probability supplied by the caller (not a brain forecast).
Not available (stated before running): a tool that forms a probability for a free-form claim about doc content (for example
"metric X is better in the next round") or extracts metric series from prose docs. Those predictions would be the
author's, not the brain's, so they are NOT made. Only what the brain can forecast is tested:

Question: for each of the 22 doc files existing at T0, "is file F touched by the next docs commit?" (choices touched or
untouched). History = one event per (docs commit, file) from the file's creation to now, dated by commit time, tagged
`ctx:touch:<file>`, `act:<touched|untouched>`. Rolling origin: starting after T0, for each of the next S = 40 docs commits
in order: `predict_make` for all files with made_at = time of the previous commit (before the outcome event is ingested);
then ingest that commit's events; then `predict_resolve` from git. n = 22 x (commits available, up to 40) forecasts per
predictor. Baselines: always-0.5, always-base-rate (running positive rate of all observations so far), and the brain's own
global `frequency`. Score: Brier with paired bootstrap CI vs always-base-rate, 5-bin calibration. Binary probability =
p(touched) / (p(touched) + p(untouched)) of the probabilities the brain wrote.

### Exit tests, Part B (frozen)
- B1: brain `context-count` Brier < always-base-rate Brier with the paired-bootstrap 95% CI of the difference entirely below 0.
- B2: brain `context-count` Brier < always-0.5 Brier (0.25).
- B3: ledger integrity: every forecast has made_at <= resolved_at and was written before its outcome event was ingested
  (checked by construction in the runner and by `predict_score` excluding 0 forecasts for broken time order).
- B4: the missing capability above is reported as missing, not faked (always true here; listed so it is not dropped).

## Part C: staleness and contradiction

Uses the 68 changed facts from Part A at stage T1. The docs at T1 contradict the docs at T0 for these values (the run
recorded in SCOREBOARD was replaced by a later run). The append-only brain holds both. Measures: stale-as-current rate and
newest-value-top-1 rate per system, supersession marker rate, history exposure rate (both values within top-5 with dates).
### Exit tests, Part C (frozen)
- C1: brain_hybrid stale-as-current <= 0.10 on the changed facts. - C2: brain_hybrid correct (new value top-1) >= 0.70.
- C3: supersession marker present on >= 50% of answers on changed facts. - C4: history exposure >= 0.50.
A baseline sees only the current snapshot, so a low stale rate for it is expected and reported, not counted for the brain.

## Contract tests (cargo test --test realdata_proof)
Pin what the proof relies on: dated recall keeps old and new value with dates and carries no supersession marker (the gap),
the ledger refuses a backdated outcome and a backdated forecast, `predict_score` answers.

---

# Results (appended 2026-12-25; the sections above are unchanged since the pre-registration commit `266231d5`)

Runs: dev `scripts/realdata/results/dev_run.json`, test A/C `partA_C_summary.json` (+ per question), B `partB_summary.json`,
post-hoc `posthoc.json`. Binary built from `origin/main-Digital-Life-AI` @ `96af4b29`, temp homes only.
Deviations from the text above, all in runner code, none in questions, systems or exit tests: Part B first runs crashed
(T0 is a merge commit so the start index is now "last non-merge docs commit not later than T0"; ingest kind must be
`action`, it was `obs`). Thresholds (`data/tau_dev.json`) were committed one minute after the test process had started;
they were produced by the dev run alone. The dev set is small (10 answerable), which matters below.

## Part A: factual recall at T0 (n = 188 answerable, 51 distractors; Wilson 95%)

| system | correct | wrong | refused (answerable) | correct refusals (of 51) |
|---|---|---|---|---|
| brain_hybrid (tau 1.65) | 3 = 1.6% [0.5, 4.6] | 1 | 184 | 49 = 96% [87, 99] |
| brain_bm25 (tau 0) | 145 = 77.1% [70.6, 82.6] | 43 | 0 | 0 (cannot refuse) |
| grep first match | 180 = 95.7% [91.8, 97.8] | 3 | 5 | 51 = 100% [93, 100] |
| BM25 top line (own) | 133 = 70.7% [63.9, 76.8] | 39 | 16 | 33 = 65% [51, 76] |

By kind (correct): table-cell facts n = 182: hybrid 3, brain_bm25 143, grep 179, bm25 131; prose facts n = 6: 0, 2, 1, 2.
Provenance (event id and a recorded date) present: hybrid 4 of 4 answers, brain_bm25 188 of 188. BUT the date the brain
returns is the INGEST time, not the date of the doc line (recall ranks and reports `recorded_at`; the line dates I
supplied are not returned; pinned in the contract test). So real-time provenance is not available from recall.
Post-hoc (`posthoc.json`, not registered): hybrid with no refusal rule answers 50 of 188 correctly (26.6% [20.8, 33.3]),
so the hybrid's own ranking is the problem, not only the threshold. The default hybrid weights are bm25 0, E1 2.0, E2
0.5, and E2 was inactive here; exact numeric lookups rely on lexical match, which bm25 mode has. A threshold fitted on the
test set itself (optimistic) cannot rescue hybrid (balanced score 0.49).

Exit tests, Part A: A1 FAIL (hybrid 1.6% vs 70%). A2 PASS (wrong 0.5%, correct refusals 96%) but only because it refuses
184 of 188 answerable questions. A3 PASS as defined (4/4, and 188/188 for bm25 mode) with the caveat above. A4 FAIL (see C).
A5 FAIL: best brain mode (bm25) minus best baseline (grep) = -0.186 correct rate, paired bootstrap 95% CI [-0.250, -0.128];
brain_bm25 minus own BM25 = +0.064 [+0.011, +0.117] (better than BM25, worse than grep). The thresholded brain is better
at refusing than BM25 (96% vs 65%) only because of the dev threshold.

## Part C and A4: changed facts at T1 (n = 68: 62 SCOREBOARD cells, 6 prose facts; same home, T1 docs ingested on top)

Ingest of docs@T1: 2522 events added, 2334 duplicates (unchanged lines kept their date and deduped), 0 errors.

| system | new value top-1 | stale as current (old value top-1) | refused | supersession marker |
|---|---|---|---|---|
| brain_hybrid | 0 of 68 | 0 | 68 | 0 of 0 |
| brain_bm25 | 12 = 17.6% [10.4, 28.4] | 50 = 73.5% | 0 | 0 of 68 |
| grep (current snapshot only) | 63 = 92.6% [83.9, 96.8] | 0 | 5 | n/a |
| BM25 (current snapshot only) | 52 = 76.5% [65.1, 85.0] | 0 | 2 | n/a |

History exposure (old and new value both within top-5): brain_bm25 65 of 68 (95.6%), brain_hybrid 12 of 68 (17.6%). On the
120 unchanged facts at T1: hybrid 2, brain_bm25 77, grep 117, bm25 93 correct. Post-hoc harness rule (not a brain feature)
"among the top-5 rows equal to the top-1 row take the newest recorded_at": brain_bm25 62 of 68 correct, 0 stale; hybrid 14
of 68. The brain holds the versioned memory (both values, in ingest order) but nothing picks or flags the newest value, and
the ranking prefers the older line (more textual weight, earlier ingest).
Exit tests: A4 FAIL, C1 PASS vacuously (hybrid refuses everything; brain_bm25 would fail it at 73.5%), C2 FAIL (0 of 68;
brain_bm25 17.6%), C3 FAIL (marker 0), C4 FAIL for hybrid (17.6%), PASS for bm25 mode (95.6%).

## Part B: forward prediction (22 files x 40 consecutive docs commits after T0 = 880 forecasts; positives 8 = 0.9%)

| predictor | Brier | difference vs always-base-rate [95% CI] |
|---|---|---|
| always 0.5 | 0.2500 | |
| always base rate (running) | 0.01140 | |
| brain uniform | 0.2500 | +0.2386 |
| brain frequency | 0.01147 | +0.00007 [0.00006, 0.00008] |
| brain last-choice | 0.1477 | +0.1363 |
| brain recency | 0.00909 | -0.00231 [-0.00287, -0.00162] |
| brain context-count (registered) | 0.01351 (n 879, 1 refused) | +0.00210 [+0.00110, +0.00304] |

B1 FAIL (context-count is worse than always-base-rate, CI above 0). B2 PASS (0.0135 < 0.25). B3 PASS (all 880 forecasts
made before their outcome event was ingested, made_at <= resolved_at, `predict_score` excluded 0). B4: the missing capability
is exactly: no tool turns a free-form claim about doc content (for example "metric X is better next round", "a result file
for topic Y appears", "the number of rounds increases") into a brain-made probability, and nothing extracts metric series from
prose docs; `self_round_predict` takes the probability from the caller. Those predictions were not made and are not faked.
Caveats: only 8 positives, so every Brier is dominated by the base rate; brain recency beat base rate by a tiny margin
(a non-registered predictor, a post-hoc observation, not a pass); the task (a file is touched by the next docs commit) is
easy to predict at about 99% by saying "no".

## What failed, in one list
1. Default hybrid recall is unusable for exact facts (1.6% correct with registered threshold, 26.6% without).
2. No abstention of its own: the refusal rule is a harness wrapper, and a dev-fitted threshold transfers badly (hybrid
   refuses 98%); bm25 mode cannot separate answerable from absent (0 of 51 refused).
3. Versioned memory is stored but not used: stale value on top for 73.5% of changed facts, no supersession marker.
4. Recall reports ingest time, not the event's own date, so the real time of a doc fact is not shown in the answer.
5. Forward prediction: nothing beats always-base-rate meaningfully; claim-level predictions are impossible with current tools.
6. Plain grep beats every brain configuration on this data (95.7% vs 77.1% best brain at T0).

## Owner decisions needed
- Change the default recall weights (give bm25 weight in hybrid) or choose bm25 mode for fact questions?
- Make recall use and return `occurred_at` (event time) for recency and provenance, and add a supersession rule/marker
  (same source and key, newer date wins, old value shown as superseded)?
- Add an abstention score to recall (calibrated on a held-out set), and a claim-forecast tool, or accept these as out of scope?
- Rerun with the E2 tiny-LLM weights present, to see whether hybrid recovers?
