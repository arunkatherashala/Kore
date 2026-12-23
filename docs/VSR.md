# Verified Search Reasoner (VSR), pre-registered

Written and committed before any VSR code. Nothing in Sets, Metrics, Win rule or Knob grids changes after
measuring; deviations go under "Deviations" at the end with the reason.

## Problem

A tiny LLM failed at question -> SQL because it could not copy table and column names. VSR does no text
generation: it SEARCHES over query plans the typed rule grammar can build, executes the top candidates with KORE,
and accepts only a verified, dominant candidate. No LLM, no network, no retraining (the round-2 task models B1 linker
ranker, B2 intent classifier and B3 are reused as they are).

## Design

1. Link. Question tokens are linked by the existing Reasoner linker (tables, columns, values, learned aliases,
   keywords). Where the rules refuse (unknown word, tie), the search branches over candidate links ranked by B1
   (top K per word; softmax probability p).
2. Enumerate. Depth-first over link overrides (at most D branched words); each leaf is a plan the grammar builds
   (aggregate, aggregate by group, count, count by, filter, order, top-N, latest-per-key, as-of, count-distinct,
   list). Leaf score = product of the branch probabilities x B2 probability of the plan's shape class (floored).
3. Execute and verify. Every candidate is run with KORE (S1 verify path through the same executor). It must run,
   return at least one row, have no all-NULL/empty column and no all-NULL row (sanity: non-degenerate result). The
   round-2 guards are kept: weak-fuzzy refusal, out-of-vocabulary evidence (an unseen word needs lexical evidence
   >= E_MIN on its pick, else its branch probability must be >= P_OOV).
4. Agree and accept. Verified candidates are grouped by result (sorted rows). Group mass = sum of leaf scores, so
   candidates that agree raise confidence. Accept the top group only if (a) mass_top / mass_all >= M (margin over the
   runner-up group), (b) best leaf score >= S_MIN. Otherwise refuse.
5. Plug-in. Extra proposer behind controller key `vsr = on|off` (default off, fail closed like `reasoner_models`).
   It runs only when the Reasoner (with task models, when on) refuses; the baseline answer is never replaced.
   Off: behaviour unchanged. Code lives in `kore-self/src/vsr/`; hooks in reasoner.rs and controller.rs only.

## Sets

- Train S1-S3 (360, taskm generator): tuning only. B1/B2 for the VSR ranks on S1-S3 are the cross-fitted fold
  models (each set ranked by a model trained on the other two), so train numbers are honest.
- Dev S4 (120): tuning (with S1-S3). Dev S5-S6 (240): reported, not used to pick knobs.
- 60-set: the 60 questions of docs/REASONER.md (reported; not used to choose anything).
- Frozen test S7-S8 (240): run ONCE at the end, never tuned on.

All tuning is VSR standalone (it must be right on every question it accepts, including ones the baseline already
answers), which is stricter than deployment. Reported numbers are the deployed combination: baseline answer, else
the VSR answer.

## Metrics

correct / wrong / refused per set (wrong = rows differ from gold, or answered where refusal expected).

## Baseline (fixed, measured in docs/TASK_MODELS_R2.md)

Reasoner + task models round 2 (guard e_min 0.5, m_oov 0.8, rel 0.7): S7-S8 97/0/143, 60-set 55/0/5,
S5-S6 158/0/82.

## Win rule

1. wrong = 0 on the 60-set, and wrong = 0 on S7-S8 (deployed combination).
2. correct on S7-S8 above 97, with a paired bootstrap (2000 resamples, seed 20261223) 95% CI lower bound of the
   difference (combination minus baseline, percentage points) > 0.
Coverage is reported either way; if the rule fails, that is the result.

## Knob grids (chosen on train S1-S3 + dev S4 only)

K (top candidates per branched word) = 3, D (max branched words) = 3 (fixed, not tuned).
M in {0.6, 0.75, 0.9}; S_MIN in {0.05, 0.2, 0.4, 0.6}; E_MIN in {0.0, 0.3, 0.5}; P_OOV in {0.7, 0.9}.
Choice rule: fewest wrong over train + S4 (VSR standalone), tie -> most correct, tie -> larger values.

## Results (single run of vsr_final_experiment; knobs chosen on train S1-S3 + S4: m 0.9, s_min 0.2, e_min 0.5, p_oov 0.9; 0 wrong, 259 correct of 480 standalone)

Deployed combination (baseline answer, else VSR) vs baseline, correct/wrong/refused:

| set | n | baseline | baseline + VSR | VSR alone |
|---|---|---|---|---|
| S4 | 120 | 66/0/54 | 66/0/54 | 65/0/55 |
| S5-S6 | 240 | 158/0/82 | 158/0/82 | 155/0/85 |
| S7 | 120 | 50/0/70 | 50/0/70 | 50/0/70 |
| S8 | 120 | 47/0/73 | 47/0/73 | 45/0/75 |
| S7-S8 (frozen) | 240 | 97/0/143 | 97/0/143 | 95/0/145 |
| 60-set | 60 | 55/0/5 | 55/1/4 | 55/1/4 |

- S7-S8 difference 0.0 points, paired bootstrap 95% CI [0.0, 0.0]. 60-set wrong = 1 ("how many symbols":
  COUNT(DISTINCT symbol), the baseline refuses it, gold expects a refusal).
- WIN = false (correct not above 97; 60-set wrong 1). VSR does not win. Not tuned afterwards.
- Why: the search only branches over words the rules refuse, and the baseline models already answer every question
  where one link dominates; the questions still refused have unseen vocabulary where no candidate dominates, so
  the margin rule (correctly) refuses them. Verification by execution cannot tell a plausible wrong column from
  the right one when both give non-degenerate results. Default stays off.
