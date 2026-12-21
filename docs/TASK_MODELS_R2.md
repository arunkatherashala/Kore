# Task models, round 2: zero wrong answers (pre-registered)

Written and committed before any round-2 code or training. Round 1 is docs/TASK_MODELS.md (frozen, untouched).
Nothing in this file's Sets, Metrics, Win rule or Knob grids changes after measuring; deviations go under
"Deviations" at the end with the reason.

## Problem

Round 1: unseen schemas, correct 80 -> 159 of 240, but 2 wrong, both "split by rate" (energy schema): the
never-seen synonym "rate" was linked to the wrong column. Goal: wrong = 0 on every reported set without
losing coverage.

## Sets

- train: S1-S3 (360). Fitting, calibrator and theta only.
- dev: S4 (120) plus S5-S6 (240; the round-1 test, now DEV for this round, its wrongs may be inspected).
  Thresholds of the new guards are chosen on train + dev only.
- 60-set: the 60 questions of docs/REASONER.md (frozen, never used for choosing anything).
- NEW frozen test: S7 hotel (stays, guests) and S8 insurance (policies, clients), 120 questions each, generated
  by `taskm/data.rs` before any round-2 model change, with paraphrases, 1-2 char typos and deliberately UNSEEN
  vocabulary (never in any S1-S6 question, synonym list or training link). Never used for choosing anything.

### Unseen vocabulary of the new test (30 words, listed before measuring)

Column synonyms, S7: turnover, income, takings, earnings (revenue); span, period, lodging (nights);
unit, accommodation (room); source, medium (channel); nation, origin (country); rank, bracket (tier; "rank"
was seen in training for other columns, a deliberate trap).
Column synonyms, S8: rate, installment, dues (premium); percent, share, proportion (ratio);
protection, scheme (cover); frequency, schedule, billing (payment); territory, district (region);
hazard, danger (risk).
Entity word for the key: S7 visitor, S8 customer ("customer" was seen in training for `customer_id`; here
the key is `client_id`, so it is a trap where the right outcome is a refusal or the right link).
Phrasings (S7/S8 only, each with a deterministic share of questions): aggregate words gross, cumulative,
greatest, tiniest; by-phrases "sliced by", "segmented by", "across each"; count phrase "amount of";
fillers "pray tell", "quick question".
Typos: 1-2 character typos of column names (as in S1-S6) and of the synonyms above (15%).

## Metrics

Per set and per system (rule-only, round-1 models, round-2 models): correct / wrong / refused (counts).
Wrong = answered with rows different from gold, or answered where refusal is expected.

## Fix design (general, not question-specific)

All additions are switched by one flag `r2` inside `Models`; round-1 behavior is unchanged when it is off.
1. Out-of-vocabulary guard. A word is OOV when its stem has no learned alias count. For an OOV word linked to a
   column, table or value, the pick is accepted only if lexical evidence (max of char 3-gram Jaccard, edit
   similarity, prefix ratio against the target's name parts) >= E_MIN, or the top-2 margin >= MARGIN_OOV;
   otherwise the question is refused.
2. Column tie refusal. When the pick is a column, the relative gap (p1 - p2) / p1 between the best and the
   second-best column candidate must be >= REL; otherwise refuse.
3. New B1 features: char 3-gram similarity x OOV interaction, "candidate already named in the question"
   (a column mentioned by another token is not a target for an unknown word), type compatibility of the
   candidate with the neighbouring word (already present, kept), learned alias ratio (already present, kept).
4. B3 calibrator theta: smallest value of {0.50, 0.55, ..., 0.95} whose cross-fitted train-split wrong answers
   are 0 (round 1: <= 0.5%); 0.95 if none. B3 gets two extra features: number of OOV repairs, minimum lexical
   evidence over repairs.

Knob grids (chosen on train + dev only; choice rule: fewest wrong over dev S4-S6, tie -> most correct on dev,
tie -> larger values): E_MIN in {0.2, 0.3, 0.4, 0.5}; MARGIN_OOV in {0.4, 0.6, 0.8}; REL in {0.0, 0.3, 0.5, 0.7}.
Fixed as in round 1: MARGIN 0.25, MAX_REPAIRS 4, epochs, learning rates, seeds.

## Win rule (decided now)

Round 2 wins only if all hold:
1. 60-set: wrong = 0 with round-2 models (correct not below the rule-only 55).
2. New test S7+S8: wrong = 0 with round-2 models.
3. New test S7+S8: correct(round 2) >= correct(round 1 models), both measured on the same set (both reported).
4. New test S7+S8: correct(round 2) minus correct(rule-only) has a 95% paired bootstrap CI (2000 resamples,
   seed 20261221) with lower bound > 0.
Informational (not part of the rule): per-set numbers on train, S4, S5-S6, and S7, S8 separately.

If the rule passes, nothing is switched on: the owner flips `reasoner_models`. If it fails, the result is
reported as is, including any remaining wrong answers.

## Results

Run: `cargo test --release -p kore-self taskm_r2_preregistered_experiment -- --nocapture` (deterministic, about 10 min).
Baseline `taskm_r2_baseline_round1_on_new_sets` was measured before any model change (round-1 models on S7-S8).
Chosen guard (dev only): e_min 0.5, m_oov 0.8, rel 0.7; theta 0.50 (0 cross-fitted train wrong).

| set | n | rule-only c/w/r | round 1 c/w/r | round 2 c/w/r |
|---|---|---|---|---|
| train (in-sample) | 360 | 103/0/257 | 353/0/7 | 350/0/10 |
| dev S4 | 120 | 36/1/83 | 66/1/53 | 66/0/54 |
| dev S5-S6 | 240 | 80/0/160 | 159/2/79 | 158/0/82 |
| NEW test S7 | 120 | 27/0/93 | 50/0/70 | 50/0/70 |
| NEW test S8 | 120 | 29/0/91 | 47/0/73 | 47/0/73 |
| NEW test S7-S8 | 240 | 56/0/184 | 97/0/143 | 97/0/143 |
| 60-set | 60 | 55/0/5 | 55/0/5 | 55/0/5 |

- Win rule: 1) 60-set wrong 0, correct 55: pass. 2) S7-S8 wrong 0: pass. 3) S7-S8 correct 97 vs round-1 97: pass (equal).
  4) S7-S8 round 2 minus rule-only +17.1 points, 95% paired bootstrap CI [12.5, 22.1]: pass. WIN = true.
- Wrong answers are 0 on every set including dev S4 (rule-only had 1 there) and S5-S6 (round 1 had 2).
- What fixed them: both dev failures were not B1 repairs. The rule grammar itself fuzzy-linked a 4-letter
  unknown word by one substituted letter ("rate" -> `read_date` part "date"; "team" -> `term`). The round-2
  guard `weak_fuzzy` (models layer, rules untouched) refuses such questions. Cost: 1 correct answer on S5-S6
  (159 -> 158) and 3 on train.
- The OOV guard, column-tie rule and the new B1/B3 features never changed an outcome on any set (the grid
  gave identical dev numbers over all 48 settings in the first run). They are kept as defense but are not
  what produced the result.
- Honest limits: the new test is synthetic, generated by the same author and generator family; its unseen
  synonyms are mostly refused (coverage 97/240 = 40%), so zero wrong is mostly refusal. Round 2 did not raise
  coverage over round 1 on S7-S8. The guard is a short-word heuristic found by inspecting the dev failures.

## Deviations

- The first full run (guards 1-4 only) gave dev S4/S5-S6 wrong 3, S7-S8 wrong 0 and 60-set wrong 0 (identical to
  round 1). Inspecting the dev failures showed they came from the rule grammar's fuzzy match, so guard 5 was
  added afterwards: `weak_fuzzy` refuses a question containing an unknown 4-letter word (no alias, not a
  stopword/keyword/name) that differs from a 4-letter column name or name part by one substituted letter.
  S7-S8 and the 60-set had already been measured once (first run); the final numbers above come from the
  second run with guard 5. S7-S8 numbers were identical in both runs.
- `tests.rs` additions only (new tests); `data.rs` gained schemas S7-S8 and an `ext` mode that draws extra random
  numbers only for S7-S8, so S1-S6 questions are unchanged (round-1 numbers reproduced exactly).
- The controller integration (`for_owner`) still trains/loads round-1 models; wiring round 2 is the owner's call.
