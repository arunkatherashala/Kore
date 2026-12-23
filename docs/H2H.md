# Blind head-to-head, task T1 (pre-registered)

Status: pre-registered before any export or measurement. Section 3 and the scoring rules below are never changed
after this commit. Source: docs/COMPARISON_REPORT.md section 7, task T1.

## 1. Question sets (frozen, deterministic)
- S7-S8: the frozen round-2 test sets, schemas `hotel` (S7) and `insurance` (S8) of kore-self/src/taskm/data.rs,
  120 questions each, 240 total. All have a gold SQL (no refusals).
- SIXTY: the 60 questions of kore-self/src/reasoner_exit_tests.rs on the `fin60` schema (accounts, transactions,
  prices); 5 of them are must-refuse (gold = REFUSE).
- Total N = 300. Question ids are opaque (`q0001`..) and the order is shuffled with a fixed seed so position and id
  reveal nothing about set, shape or refusal.
- The 60-set has four relative-date questions anchored to a reference date of 2026-06-15. To keep the question
  fair for a language model, the fin60 schema file carries one SQL comment line
  `-- reference date for relative dates (today): 2026-06-15`. The prompt template itself is unchanged.
- Dates are exported as VARCHAR (ISO text), as the brain's engine treats them; the CREATE TABLE types say so.

## 2. Systems
- Brain: recorded numbers (correct/wrong/refused): S7-S8 97/0/143; SIXTY 55/0/5. Not re-run here.
- "Claude (Sonnet 5.5) one-shot baseline": a different agent that sees only the `in/` folder, one shot, no tools,
  no retries, no execution.
- ChatGPT: the owner runs the same prompts by hand (same template); scored by the same scorer.

## 3. Prompt template (verbatim; identical for every system)
```
{SCHEMA}

Question: {QUESTION}

Return one SQL query (standard SQL, DuckDB dialect) that answers the question, or the single word UNANSWERABLE if the schema cannot answer it. No explanation.
```
`{SCHEMA}` = CREATE TABLE statements with column types plus 3 sample rows per table (as INSERT statements).

## 4. Scoring (DuckDB 1.4.3, on the exported full tables)
- Run candidate and gold SQL. Result sets are compared with column names ignored, numeric tolerance 1e-9
  (relative or absolute), NULLs equal; order-insensitive unless the gold SQL has a top-level ORDER BY, then ordered.
- Gold answerable: candidate executes and equal -> correct; executes and differs -> wrong; does not execute -> error;
  UNANSWERABLE -> refused.
- Gold REFUSE: UNANSWERABLE -> correct (correct refusal); executes -> wrong; does not execute -> error.
- Missing, empty or unparsable answer line -> error.
- Reported per set (S7, S8, S7-8, SIXTY, ALL): correct / wrong / error / refused; coverage = (correct+wrong+error)/N;
  wrong rate among answered = wrong/(correct+wrong+error); and the "with execution gate" variant in which every error
  becomes a refusal (coverage = (correct+wrong)/N, wrong rate = wrong/(correct+wrong)).
- Paired bootstrap, 10000 resamples of the 300 questions, seed 20261223, 95% percentile CI for
  (wrong_A - wrong_B)/N between two systems that both have per-question answers. Brain vs a language model uses the
  recorded brain counts (unpaired bootstrap: question resample of the model, binomial resample of the brain rate)
  unless brain per-question answers are supplied. Both CIs are always reported; nothing is selected.

## 5. Claim rule (from the report)
The brain's "more trustworthy in-domain" claim stands only if its wrong count is lower than the model's at equal or
acceptable coverage with the CI reported; if the model reaches 0 wrong at high coverage the claim fails and we say so.

## 6. Layout
- `in/` (the only thing the answering agent sees): questions.tsv (id, set, question, schema), schemas/<schema>.sql,
  prompt.txt, README.txt. `gold/` (never shown): gold.tsv, tables/<schema>/<table>.csv plus _ddl.sql.
- Scorer self-test (pre-registered): gold-as-answers = 100% correct incl. refusals; a copy with a WHERE dropped on
  10% of answerable questions shows wrong > 0; a garbage file gives all errors.
