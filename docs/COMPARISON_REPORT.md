# KORE Brain vs Claude vs OpenAI: an evidence-labelled comparison

Date: 2026-12-23. Written for: the owner, as an internal comparison; shareable after review.

**How to read this.** Every claim carries a label:

- **[M]** measured by us (test, commit or log named in the appendix)
- **[P]** public vendor statement (source linked), not verified by us
- **[K]** general knowledge about LLM products, not measured by us
- **[N]** not measured / unknown

**Conflict note.** This report was written by Claude. Statements about Claude and OpenAI are [P], [K] or [N]; read them as
qualitative. The T1 head-to-head has been run (section 3b); the remaining comparisons in section 7 are still proposed.

## 1. What is being compared

| System | What it is |
|---|---|
| **KORE Brain** | A local, deterministic system built on the KORE engine and .kore files: append-only versioned memory with provenance, verification, a rule/grammar Reasoner with small learned scorers, a prediction ledger, a planner, gated self-training, actions behind approvals, and a 24x7 supervisor. Not a language model. 113 tools. |
| **Claude** (Anthropic) | A family of large language models (Opus, Sonnet, Haiku, Fable tiers) and agent products such as Claude Code, used in this project as the builder and as a "source" the brain can ask. [K] |
| **OpenAI** | The GPT model family and ChatGPT products. Most recent item seen: Skydive, announced 2026-12-14, a desktop agent that sees the screen as live video and operates the computer; macOS first, for Pro and Business Premium plans; vendor claims it is more than 10x faster than the earlier computer-use feature. [P: openai.com/index/meet-skydive, cnbc.com/2026/12/14/openai-rolls-out-skydive-lets-users-control-computer-by-talking-to-it.html] |

The brain is a narrow specialist; the two LLM families are general models. The fair question is not "who is smarter" but
"for which tasks is each the better tool".

## 2. Summary matrix

| Dimension | KORE Brain | Claude | OpenAI |
|---|---|---|---|
| General knowledge, open conversation, creativity | none [M] | very strong [K] | very strong [K] |
| Free-form coding | data-level only: regression cases, bounded patches, aliases [M]; own tiny LLM weak [M] | strong [K] | strong [K] |
| Natural-language to SQL on schemas never seen (frozen S7-S8, 240) | answers 40% (97 of 240), 0 wrong [M] | answers 100%: 210 correct, 30 wrong [M, one-shot Sonnet 5.5] | not measured [N] (batch files ready for a manual run) |
| Confident wrong answers (300 questions, frozen sets; fresh blind sets: section 3c) | 0 [M] | 38 = 12.7% of answers, CI 9.4-16.9% [M] | possible [K], not measured [N] |
| Provenance of each answer | evidence record and result hash, replayable [M] | not by default [K] | not by default [K] |
| Self-check of its own results | verify mode, 0 mismatches in 338+ checks [M] | depends on tools [K] | depends on tools [K] |
| Memory | append-only, time travel, tamper detection, survives restarts [M] | memory/project features in products [K] | memory features in products [K] |
| Cost per answer | no API tokens, CPU only [M] | per token or subscription [K] | per token or subscription [K] |
| Runs offline and private | yes, all local [M] | no, cloud [K] | no, cloud [K] |
| Works by itself around the clock | yes, 32 h soak, 0 restarts [M] | when invoked or scheduled [K] | agents on the user's device [P] |
| Learns from our own data | yes: kNN, aliases, gated self-training [M] | model weights do not change from our use [K] | same [K] |
| Operates a computer / GUI | no | tool and computer use [K] | Skydive (macOS) [P] |
| Reasoning on novel problems | none beyond rules and search [M] | strong [K] | strong [K] |
| Speed on analytic SQL (engine, not the brain) | KORE: 11 of 12 workload queries faster than DuckDB, geomean 340 vs 634 ms, vs Spark 1364 ms [M] | n/a | n/a |

## 3. What we measured on the brain

| Area | Result | Evidence |
|---|---|---|
| Reasoner, original 60 questions | 55 correct, 0 wrong, 5 refused (the 5 were pre-declared must-refuse) | commit 7aaf5912 |
| Task models round 2, frozen unseen schemas S7-S8 (240 questions) | rule-only 56/0/184, with models 97/0/143 (correct/wrong/refused); gain +17.1 points, 95% CI [12.5, 22.1] | docs/TASK_MODELS_R2.md |
| Alias learning from refusals (183 held-out refused questions) | correct 0 / 13 / 25 / 29 after 0 / 20 / 50 / 100 learning examples; wrong 0 at every step | docs/L3_2.md |
| Meaning-based recall (paraphrase benchmark, 80 test queries) | recall@3 0.60 hybrid vs 0.00 for keyword search; synonyms still only 0.05 | docs/RECALL_V3.md |
| Event prediction and "which fix wins" learners | 78% vs 45% baseline; 72% vs 56% | docs/LEARNERS.md |
| Verification mode (engine) | 0 mismatches over TPC-H 22, synthetic 14, workload 12 and 182 SQL probes; planted broken fast path caught 6 of 6 | docs/DIRECTION.md S1 |
| Proof-carrying results | 34 of 34 replays reproduce the same result hash | docs/DIRECTION.md P1 |
| Prediction ledger (brain's own bets) | hit rate 1.0 on 13 resolved; Brier 0.215. Note: 10 of the 13 were auto-made at constant confidence 0.5, which is why Brier is close to the uninformative 0.25. Fix in progress (round R1) | self_round_score |
| Independence checklist | L2 self-directing 8 of 8; L3 self-improving 3 of 6 so far | docs/INDEPENDENCE.md |
| 24 h live soak | about 32 h, 0 crashes or restarts, 0 duplicate plan items | docs/INDEPENDENCE.md results |

Negative results we kept (they matter as much):

- A tiny language model trained from scratch as a SQL writer produced 0 runnable queries out of 3,600 candidates; not adopted.
- A "verified search" SQL reasoner gave no gain on the frozen test and added one wrong answer elsewhere; not adopted.
- Our own 23M-parameter code model beats simple baselines on perplexity but gets 0 of 200 next lines right in three of four
  languages; it is a pipeline proof, not a coding assistant.
- A lossless Fourier-residual codec lost on random-walk prices and counters and won by only 5.5% on one sensor dataset.

## 3b. Head-to-head T1 (measured 2026-12-23): Claude Sonnet 5.5 one-shot vs the brain

Protocol pre-registered in docs/H2H.md before any export; blind: the answering agent saw only schemas (with 3 sample rows),
the question and the fixed prompt; it made 8 tool calls (reads of those files plus one write), no execution, no gold access
(an instruction, not a technical lock). Scoring: both SQLs executed with DuckDB 1.4.3, result sets compared (order-insensitive,
1e-9 numeric tolerance). 300 questions: S7-S8 (240, frozen, never tuned on) and the 60-set (5 must-refuse; the brain was
developed against it, so it is not blind for the brain).

| Set | System | Correct | Wrong | Missed (refused/error) |
|---|---|---|---|---|
| S7-S8 (240) | Brain | 97 | **0** | 143 |
| S7-S8 (240) | Claude one-shot | **210** | 30 | 0 |
| 60-set | Brain | **60** (55 answers + 5 correct refusals) | **0** | 0 |
| 60-set | Claude one-shot | 52 (incl. 2 correct refusals) | 8 | 0 |
| All 300 | Brain | 157 correct outcomes (52%; 152 answers + 5 correct refusals) | **0** (CI 0-1.3%) | 143 |
| All 300 | Claude one-shot | **262 (87%)** | 38 (12.7%, CI 9.4-16.9%) | 0 |

Reading:

- **Coverage and correct answers: Claude is far ahead on unseen schemas** (210 vs 97 of 240, about 2.2x). The brain refuses 60% of them.
- **Wrong answers: the brain is ahead on these frozen sets.** 0 of 300 against 38 of 300; the intervals do not overlap. On fresh blind sets the brain does answer wrongly (section 3c).
- On the three must-refuse questions Claude answered anyway (it refused 2 of 5); the brain refused all 5.
- The execution check does not help here: Claude's wrong answers all ran (0 errors); they were wrong, not broken. A useful gate
  has to be semantic (agreement with an independent source), not "does it run".
- Nothing here says which is "better": it is a trade between 87% answered with 12.7% of answers wrong, and 52% answered with
  none wrong. Which is right depends on the cost of a wrong answer (finance and audit favour the brain's profile).
- The brain's own pre-registered bet (80% confidence: fewer wrong answers than Claude, lower coverage) came true; recorded
  in its ledger as round R3.

Next measurement (T5): where the brain refuses, ask the LLM source and mark the answer "unverified"; count how many of the 143
misses become correct and how many wrong (needs the brain's per-question outcomes exported).

## 3c. Wrong answers on fresh blind sets: "never wrong" is NOT claimed

The frozen sets (S7-S8 and the 60 questions) still give 0 wrong. Every fresh blind set, written by a separate agent and run once, found wrong answers:

| Blind set | Build | Wrong / answered | 95% upper bound |
|---|---|---|---|
| F3 | coverage variant, never switched on (docs/COVERAGE_R4.md, branch brain-coverage) | 3 / 576 | 1.5% |
| F4 | round 6, grounding verifier (docs/WRONGFIX_R6.md) | 2 / 110 | 6.4% |
| F5 | round 6 repaired, before the tie checks | 14 / 171 | 13.4% |
| F6 | round 7, tie checks and quoting (docs/TIES_R7.md) | 1 / 52 | 10.3% |

- The sets differ in difficulty and the builds differ, so the rows are not a trend. F3 also had 3 wrong of 90 answered on its hand-written part with the system that was in use then.
- Each cause found was repaired afterwards. The repairs give 0 wrong on the sets that are already known, which is a regression check, not proof. The last one (a dropped minus sign, F6) is unit-tested, not blind-validated.
- On F6 the brain answered only 51 of 369 answerable questions correctly (14%); it refused the rest.
- Claude was not measured on F3 to F6, so there is no comparison on the blind sets.

## 4. Where each is ahead

**LLMs (Claude, OpenAI) are ahead on:** everything open-ended: knowledge, conversation, writing, free-form code,
reasoning about novel problems, coverage of questions (they will attempt nearly every question; the brain answers 40% of
unseen-schema questions and refuses the rest), and computer operation.

**The brain is ahead on:**

1. Fewer confident wrong answers on the frozen sets (0 of 300 against 38 of 300), by refusing what it cannot prove [M]. "Never wrong" is not claimed (section 3c).
2. A replayable evidence record and hash for each answer [M].
3. Zero API tokens and full privacy: everything runs on the owner's machine [M].
4. Durable, tamper-evident memory with time travel [M].
5. Running by itself continuously and improving only through gated, rollback-able steps [M].
6. Being built on an engine that is itself measured faster than DuckDB and Spark on the tested workload [M].

**Still unknown:** the OpenAI numbers on these questions, and whether "LLM plus the brain's verify gate" beats either alone
(the design intent of the LLM bridge, which already tracks per-source trust) [N].

## 5. Cost view

- Brain per answer: no tokens; the cost is CPU and the one-off build effort.
- Build effort so far was done with Claude agents; token cost was high (subagents were 38-58% of usage at times), which is why
  agent models were moved to Sonnet and Haiku where quality allows.
- LLMs per answer: per-token or subscription [K]. For high-volume, repetitive, verifiable questions the brain is cheaper; for
  occasional, open-ended ones an LLM is cheaper than building anything.

## 6. Limits of this report

- All brain evaluations are on synthetic schemas and questions written by the same builder family; the real-data checks so
  far were read-only one-account comparisons of the engine, not of the brain's question answering.
- Single operator, single machine; the soak was idle (no failures occurred to react to).
- No vendor benchmark numbers are quoted for Claude or OpenAI because we did not measure them.

## 7. Proposed head-to-head (to pre-register before running)

| Task | Metric | Who runs |
|---|---|---|
| T1 NL to SQL on frozen S7-S8 (240) and the 60 questions | correct / wrong / refused per system; with and without execution check | Brain: done. Claude: done (section 3b). OpenAI: the owner runs the batch files in kw/h2h/chatgpt by hand (HOW_TO.txt), since no sanctioned API access exists on this machine |
| T2 Refusal discipline | share of unanswerable questions correctly refused | same |
| T3 Provenance | can a third party replay and obtain the same result? | brain vs LLM answer with and without tools |
| T4 Cost and latency | tokens, seconds, per 240 questions | all |
| T5 Combination | LLM proposes, brain verifies: correct and wrong counts vs each alone | via the LLM bridge |

Win rule for the brain's claim "more trustworthy in-domain": wrong-answer count lower than both LLMs at equal or
acceptable coverage, with the confidence interval reported. If an LLM matches 0 wrong at high coverage, the claim fails and
we say so.

## 8. Bottom line

The brain is not a competitor to ChatGPT or Claude as a general assistant and should not be sold as one. It is a local,
self-maintaining, evidence-producing specialist for questions about our own data and engine, with measured zero confident
errors on frozen tests but some on every fresh blind set (section 3c), zero token cost, and a memory that can be audited. Its weak points are coverage (40% on unseen
schemas), no open-ended reasoning, and evaluation that is still synthetic. The first head-to-head (section 3b) shows the trade clearly: the LLM answers far more, the brain answers less and was not wrong on those frozen sets.
The strongest next steps are the OpenAI run on the same files and the LLM-plus-gate combination (T5), which is where an
LLM's breadth and the brain's verification should add up.

## Appendix: sources of the numbers

Engine and brain repository branches: master-kore-engine (engine rounds, S1 verify, P1 evidence, FFT SQL), main-Digital-Life-AI
(brain: Reasoner 7aaf5912, task models r2 b8bdf8d3, L2 streams d753959c, LLM bridge 5944dfdf, L3.1 4886d7e1, L3.2 bec0ff19,
L3.3 4b244ca8). Negative results: branches brain-experts-v3, brain-vsr, engine-codec-research. Vendor sources: see section 1.
