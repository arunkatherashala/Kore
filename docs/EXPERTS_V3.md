# EXPERTS_V3: a team of tiny specialist models, phase 1 = SQL (pre-registered)

Status: written and committed **before** any expert training run. The results section is filled in after the
run and does not change anything above it.

## Architecture

```
request text -> ROUTER -> one EXPERT -> VERIFY (execute on KORE) -> answer | retry | refuse
```

- **Router**: a small logistic classifier (kore-self `learners::Logit`, hashed word uni/bigram features).
  Two heads: expert `{sql, none}` and SQL dialect `{kore, duckdb, postgres, spark, snowflake, tsql}`.
- **Expert**: one kore-tinylm model per domain (llama-style, own BPE, own training, GGUF export).
  Prompt format: `<dialect> <schema summary> | <question> =>` and the model writes the SQL, then EOS.
- **Verify**: every candidate is executed on the user's tables with the KORE engine in-process. Candidates
  that fail to run are dropped. Answer only when the verify rule below accepts; otherwise retry (more samples
  are already part of k) and then refuse. The brain never answers with an unexecuted SQL from a model.
- **Experts list**: SQL (phase 1, now). Later phases, each with its own pre-registration: Rust, Python, Java,
  Killer (inference engine), dictionary/multi-language. A new expert is only added after it wins its own
  pre-registered test.

## SQL corpus (local, synthetic, verified)

- Source of (question, gold SQL): the task-model generator `kore-self/src/taskm/data.rs` (12 question shapes:
  aggregates, filters, year ranges, group-by incl. joins, counts, comparisons, top-N, latest per key,
  count distinct, distinct). Its 6 schemas keep their roles: **train = shop, clinic, fleet; dev = school;
  test = energy, library (unseen tables, columns and values)**. To teach copying of unseen names, 48 extra
  train schemas are generated from seeded word pools (domain words and pronounceable pseudo-words); their
  table names never equal a test table name. Each train schema gets 600 questions (generator with other seeds);
  dev/test use the original 120 questions per schema (the same 240 test questions as docs/TASK_MODELS.md).
- Schema summary: `fact(col, col[v1|v2|v3], ...) ; dim(...)` with the distinct values of text columns that
  have at most 6 values (the Reasoner reads the same information).
- Dialects by rule-based rewrite of the KORE gold SQL:
  - `kore`: gold as is (KORE default dialect);
  - `duckdb`: `DATE 'y-m-d'` literals, latest-per-key as `QUALIFY RANK() OVER (...) = 1`;
  - `postgres`: `'y-m-d'::date` casts;
  - `spark`: back-quoted identifiers, `to_date('y-m-d')`, latest-per-key as a ranked subquery (no QUALIFY);
  - `snowflake`: `'y-m-d'::DATE`, `QUALIFY RANK()`;
  - `tsql`: bracket-quoted identifiers, `CAST('y-m-d' AS DATE)`, `SELECT TOP n` instead of `LIMIT n`.
  (The generator has no conditional expressions, so IFF/CASE rewrites are not exercised in phase 1.)
- Verification (a pair is kept only if all checks pass):
  1. the KORE gold runs in KORE and returns rows;
  2. DuckDB 1.4.3 (Python, isolated mode) on the same tables (CSV) runs the kore, duckdb, postgres and
     snowflake variants directly, and the spark / tsql variants after a mechanical normalization (quotes to
     double quotes, `to_date('x')` to `DATE 'x'`, `TOP n` to `LIMIT n`); each result must equal the KORE
     result (sorted rows, numbers within 1e-6). Label per pair: `exec` (ran as written) or `norm` (ran after
     normalization).
- SF coverage probes (engine `docs/SF_COVERAGE.md`) have no natural-language questions, so they are not used
  for (question -> SQL) pairs in phase 1.

## SQL expert model (fixed)

- kore-tinylm, dim 288, 4 layers, 8 heads, ff 768, ctx 192, BPE vocab 2048 trained on the train corpus only
  (about 5.2M params). Dialect mix in training: kore 50%, each other dialect 10%.
- Training: 2 threads, wall budget 150 minutes (hard cap 3 h), batch 8, windows start at example boundaries,
  AdamW (0.9, 0.95, wd 0.1), lr 1e-3, 100 warmup steps, cosine to 1e-4, seed 1234.
- Export `C:/Users/skathera/kw/models/expert-sql.gguf` (+ SHA-256), never committed.

## Metrics on the unseen-schema test set (240 questions, KORE dialect)

- **pass@1**: the greedy candidate's result equals the gold result.
- **pass@10**: any of k = 10 candidates (1 greedy + 9 sampled at temperature 0.8, max 96 new tokens) equals gold.
- **Verify rule (no gold)**: run all 10, group equal results; answer with the largest group if it has at least
  V votes and no tie for first place, else refuse. **V is chosen on the dev schema only**: the smallest V in
  1..10 with dev wrong answers <= 1% of dev questions (V = 11, i.e. always refuse, if none).
- **Wrong-answer rate after verify**: answered with a result not equal to gold, over all test questions.
- **Baselines on the same 240 questions**: Reasoner rule only; Reasoner + task models (`taskm::train`).
- **Fallback system**: Reasoner + task models first; the expert (with verify) only when it refuses.
- **Router**: accuracy of both heads on held-out data (SQL requests from the dev/test schemas with dialect
  phrases; non-SQL requests from held-out repo doc lines and templated code/chat requests).

## Win rule (fixed)

The SQL expert helps if (a) the fallback system answers more test questions correctly than Reasoner + task
models alone, with the 95% paired bootstrap CI of the difference (2000 resamples, seed 20261216) above 0,
and (b) the wrong answers added by the expert path are <= 1% of test questions. Reported honestly either way.

## Honest expectations

A 5M model trained for 2.5 h on 2 shared CPU threads sees only a few million tokens. Exact-name copying of
unseen columns is the hard part; pass@1 may be low. The verify gate is what keeps wrong answers out.

## Amendment 1 (before any test-set number was seen)

The first training run (48 extra schemas x 600 questions) was stopped after 35 minutes: on **dev** prompts the
model ignored the schema in the prompt and wrote SQL for a memorized train schema (dev greedy samples used train
table names). No test-set metric was computed. Changes, everything else above stays fixed:
- extra train schemas: **1200 schemas x 25 questions** (same pools and seeds scheme), so a schema can no longer be
  memorized and names have to be copied from the prompt; shop/clinic/fleet keep 600 questions each;
- training wall budget: **120 minutes** (the 3 h cap includes the stopped run).

## Results (filled after the run; nothing above was changed)

Training (amendment 1 settings): 4014 steps, 6.17M tokens, 7215 s wall on 2 threads, train loss ema about 0.29.
Export: `models/expert-sql.gguf`, 20717440 bytes, SHA-256 600bf19ae3ff1e6fd31db6e47d22548c5b5543e5fe7a940acecb353cc81132ef (not committed).
The doc's logged `final_val_loss=7.48` (dev prompts) is far above the train loss and already hinted at the failure below.

Evaluation (`experts_eval`, 240 unseen-schema test questions, 120 dev):

| metric | value |
|---|---|
| expert pass@1 (dev / test) | 0 / 0 |
| expert pass@10 (dev / test) | 0 / 0 |
| runnable candidates (dev / test, of 1200 / 2400) | 0 / 0 |
| V chosen on dev | 1 (no wrong answers on dev, trivially) |
| expert + verify, test | correct 0, wrong 0, refused 240 |
| Reasoner rule only | correct 80, wrong 0, refused 160 |
| Reasoner + task models | correct 159, wrong 2, refused 79 |
| Reasoner + task models + expert fallback | correct 159, wrong 2, refused 79 |
| fallback minus Reasoner+taskm | 0.0 pp, 95% bootstrap CI [0.0, 0.0] |
| expert-added wrong answers | 0 |
| router (869 test requests) | expert-head acc 0.9448, dialect-head acc 1.0000 (360 SQL) |

Win rule: **not met** (CI is not above 0). The expert is negative-useful only in that it never answers wrongly:
the verify gate refused all 240 questions, so the expert path adds nothing.

Honest reading: not one of 3600 candidates ran. The greedy samples show the model ignores the prompt: it writes
SQL with invented table and column names in a mix of dialects (back-quotes and `to_date` even though the prompt
says `<kore>`), i.e. it learned SQL shape but not copying names from the schema summary, as feared in "Honest
expectations". The 1200-schema amendment did not fix this at 6M tokens. Router is fine; the expert is not. Next
phase would need a different design (for example constrained decoding over schema names, or a copy mechanism)
under a new pre-registration; this one is closed as a negative result.
