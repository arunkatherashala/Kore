# Task models for the KORE Reasoner (Option B, pre-registered)

Written and committed before any model is trained. Splits, metrics, the win rule and the fixed knobs below
do not change after training; any deviation is listed under "Deviations" with the reason.

## Question

Can three small task-specific models (no new crates, reusing `kore-self/src/learners`) make the rule-only
Reasoner (docs/REASONER.md: 55/60 correct, 0 wrong, 5 refused) answer more questions correctly without
adding wrong answers?

## Models (code: `kore-self/src/taskm/`)

- B1 linking ranker. When the rule reasoner refuses with an unknown word or a tie, every candidate target
  for that word (column, table, text value, keyword, ignore; for a tie only the tied candidates) is scored
  by a binary logistic model (`learners::Logit`) over pair features: char 3-gram Jaccard, edit similarity,
  prefix ratio, learned alias count and ratio (word -> column-name part / keyword / ignore, counted from the
  training split gold links), type compatibility (numeric after an aggregate word, text after by/per), relative
  position, candidate kind, time-column flag, short word flag, and the B2 compatibility of the candidate.
  Scores are softmaxed over the candidates; the top one becomes an override for that word only when
  top1 - top2 >= 0.25 (fixed), else the question is refused. At most 4 repairs per question. The rule
  grammar still builds the SQL; the ranker only decides links.
- B2 intent classifier. Question -> one of 8 plan shapes (aggregate, aggregate_by, count, count_by,
  top_n, latest_per_key, count_distinct, list) from hashed bag-of-tokens + char 3-grams (512 dims),
  softmax `learners::Logit`. Used as a feature for B1 keyword candidates and for B3. As-of questions are
  not generated (needs a third table per schema); the 60-set keeps its two as-of questions.
- B3 refusal calibrator. Binary `learners::Logit` over: number of repairs, smallest repair margin,
  smallest top probability, B2 probability of the produced shape, shape one-hot, rule-only answered flag,
  number of content tokens, joined flag. Answers with p(correct) < theta are refused. theta is the smallest
  value of {0.50, 0.55, ..., 0.95} whose cross-fitted train-split wrong answers are <= 0.5% of the train
  questions (no dev or test data used).
- Training: online SGD, 30 epochs, lr 0.1 (B1, B3) / 0.2 (B2), fixed seed order. B3 labels come from
  leave-one-schema-out cross-fitting over the train schemas (B1/B2 and alias counts fitted on the other
  train schemas), so B3 never sees in-sample B1 scores. Final B1/B2 are then fitted on all train schemas.

## Data (generated in code, deterministic, temp homes only)

Six synthetic schemas, each a fact table plus a dimension table sharing one `*_id` key, deterministic rows
(row dates strictly increase so latest-per-key is unique): S1 shop, S2 clinic, S3 fleet, S4 school,
S5 energy, S6 library. 120 questions per schema (720 total) from paraphrase templates over the 8 shapes,
with gold SQL written in the Reasoner's projection conventions and gold results from `kore_sql`.
Surface variation: rule synonyms, model-only synonyms for aggregates / by / count / latest, filler words
(please, kindly, can you tell me, ...), column synonyms (some shared across schemas through generic column
names, some never seen in training), 1-2 character typos, text-value filters, year and comparison filters,
joins to the dimension table, top-N.

- train: S1, S2, S3 (360) - fitting and theta only
- dev: S4 (120) - reported only, never used to choose anything
- test: S5, S6 (240) - schemas unseen in training
- frozen extra test: the 60 questions of docs/REASONER.md (same data and expected SQL)

## Metrics

Per set, for rule-only and rule+models: answered-correct % (result rows equal gold, sorted, numbers within
1e-6), wrong-answer count (answered but not equal; answered where refusal is expected), refusal %.

## Win rule (decided now)

The models help only if all hold:
1. new test set: answered-correct(models) - answered-correct(rule-only) has a 95% paired bootstrap CI
   (2000 resamples over test questions, fixed seed) whose lower bound is > 0;
2. new test set: wrong answers with models <= 1% of the test questions (<= 2 of 240);
3. 60-set: 0 wrong answers with models.

If the rule passes, the Reasoner uses the models behind the controller key `reasoner_models = on`
(default off, fail closed) and stores the weights as typed `.kore` (`reasoner/models.kore`). If it fails,
the code stays as research code, off, and the result is reported as is.

## Results (after training)

(filled in after the run)
