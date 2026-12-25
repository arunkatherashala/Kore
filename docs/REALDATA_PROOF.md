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
