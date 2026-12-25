# Answer coverage, round 4: answer more, still 0 wrong (pre-registered)

Written and committed before any reasoner change. Everything above "Results" is frozen; deviations go at the end.

## Rule

Judged on FRESH held-out question sets (new seeds, never seen while developing). Wrong answers must stay 0 on
the fresh sets AND on the frozen sets. The coverage target is the answered share of the fresh sets. The frozen
sets (S7-S8, the 60-set) are run ONCE, at the end.

## Why the 143 refused (current system: round-2 models, guard 0.5 / 0.8 / 0.7)

Diagnostic `coverage_refusal_analysis` on the unchanged system. Gold links are used only to label categories;
for S7-S8 only the aggregate counts below were printed. Question texts were inspected on dev S4-S6 only.
Reason codes: S7-S8 model margin 139, grammar 2, unknown word 2; dev model margin 125, weak fuzzy 4, grammar 4, tie 2,
OOV guard 1. A refusal is counted once, under all the kinds of word in it that the rules could not link.

| kinds of unlinked word | S7-S8 (143) | dev S4-S6 (136) | can the reading be checked? |
|---|---|---|---|
| polite filler and / or SQL-operation word only | 41 | 13 | yes: closed word class, no schema meaning |
| a typo of a schema name, with or without the above | 31 | 36 | yes, when exactly one schema name is near |
| any synonym of a column (or a typo of one) | 70 | 84 | NO: "x means column c" is not in the schema or the data |
| none of these | 1 | 3 | grammar gaps |

Execution does not verify a synonym: both readings run. These stay refused (owner teaching / L3.2 aliases is the
route). They bound this round at 73 of 143.

## Design (general; switch `cov`, default off)

1. Closed-class lexicon: ordinary English words and phrases for sum, avg, max, min, count, latest, distinct, list, per,
   comparisons, and polite openers. A schema name spelled exactly like the word wins. Words with a competing
   business meaning (gross, net, typical, median, running, current...) are left out and refuse.
2. Typo link: only a unique nearest schema name or value, bounded by word length; a second near name refuses.
3. Tightening: two different aggregates in one question refuse; with `cov` on, the models may not read a word never seen in training as "ignore" or as an
   operation. No threshold (MARGIN, theta, guards) is lowered.

## Fresh sets

- F1: schemas S7-S8, new seeds 0xC0F4_0006 / 0xC0F4_0007, 240 questions each (480). Same vocabulary as the frozen set, whose
  word list is public in TASK_MODELS_R2.md and known to the developer, so F1 is fresh in questions, NOT in words.
- F2 (primary): 4 new schemas with their own synonyms, key words and phrasings, written by an independent author who saw no code,
  in `kore-self/src/coverage_blind.rs` (sha256 4e03824e245f989a340ab2eb170ca40f12bf1f903f690e08544d6aa205ea775b). The developer has not
  read it and will not before measuring. 120 questions each (480), seeds 0xC0F4_0100 + i, from the same 12 question shapes with
  the author's phrasings (used for every operation word), 30% synonyms, 20% typos, 30% openers.
- F2-R: the author's 60 must-refuse questions. Any answer counts as wrong, including a zero or empty result.

Gold = the generator's SQL; candidate and gold are both executed by DuckDB, compared as in docs/H2H.md section 4.
Before = `cov` off, after = `cov` on, same binary, same round-2 models (trained on S1-S3 only).

## Exit tests

- (C1) wrong = 0 after, on F1, F2 and F2-R.
- (C2) wrong = 0 after, on frozen S7-S8 and the 60-set, run once; 60-set still 55 answered + 5 refused; S7-S8 correct >= 97.
- (C3) coverage target. Derivation: the checkable 72 of 240 are 30 points; assume 85% of the 41 lexicon cases and half of the 31 typo
  cases are recovered: about 50 of 240 = 21 points. Allowing for loss, F1 >= +15 points. On F2 the wording is unknown, assume half
  of that recovery: F2 >= +10 points. Both 95% paired bootstrap CIs (10000 resamples, seed 20261225) have a lower bound > 0.
- (C4) `cov` off reproduces today's outcomes on every existing test; `cargo test --offline -p kore-self` passes.

The round succeeds only if C1-C4 all hold. A fix made after seeing F1, F2 or a frozen result is reported as a deviation, and the
sets it was seen on no longer count as held out.

## Results (code fd69b31b, each held-out set run once; DuckDB scoring, `scripts/coverage_score.py`)

correct / wrong / refused; "answered diff" in points with the 95% paired bootstrap CI.

| set | n | before | after | answered diff |
|---|---|---|---|---|
| F1 | 480 | 202/0/278 | 297/0/183 | +19.8 [16.2, 23.5] |
| F2 (blind author) | 480 | 143/0/337 | 278/0/202 | +28.1 [24.2, 32.3] |
| F2-R must-refuse | 60 | 0/0/60 | 0/0/60 | 0 |
| frozen S7-S8 | 240 | 97/0/143 | 154/0/86 | +23.8 [18.3, 29.6] |
| frozen 60-set (our engine) | 60 | 55/0/5 | 53/1/6 | -1.7 |

**C1 pass, C3 pass, C2 FAIL: the round does not succeed as pre-registered.** The 60-set got one wrong answer, "total amount of mobile
transactions" -> COUNT(*), and one new refusal, "total ammount by chanel". The two as-of questions are scored wrong
by DuckDB both before and after; see Deviations.

## Deviations

1. Cause of the wrong answer: the "amount of <table>" = count rule did not check for a column named `amount`, although Design 1 says
   a schema name wins. Fixed after seeing the frozen result by applying that check, with a test on a schema whose
   columns are lexicon words. The 60-set is therefore no longer held out for this round, and its rerun below is a regression check only.
2. "total ammount by chanel" stays refused: a second schema name is within one more edit of a misspelled word (Design 2). The rule is
   not loosened to win back a frozen question.
3. Confirmation set F3, fixed before running the repaired code: new seeds on the F1 schemas (F3a, 480), on the blind schemas (F3b, 960), the 60
   must-refuse questions again (F3R, already seen as counts), and the lexicon-clash schema with built-in (F3c, 240) and blind (F3d, 240) wordings. Rule: 0 wrong
   on all. It repeats known schemas, so it is weaker evidence than F2.
4. The confirmation set of deviation 3 was written by the developer after the failure. It is dropped, never run, and replaced by the one below.

## Post-hoc repair (separate from the round; written before the repaired build is measured on anything below)

The round stays FAILED. The repair (deviation 1) was made knowing the frozen failure, so neither the frozen sets nor any set edited by
the developer can confirm it. It is judged only on a new blind set F3 in `kore-self/src/coverage_blind3.rs` (sha256 c9dd75f55e2ab5f0a74b5f847e2b69f3ebcae815bfa25fa07888e56ee58191dc),
written by a second independent author who saw no code or earlier set, and not read by the developer:

- F3gen: 4 new schemas, most with a column named like an operation or quantity word; new wordings; 240 generated questions each, seeds 0xC0F4_0600 + i (960).
- F3hand: 160 hand-written questions with gold SQL, centred on sum / count / "amount of" style wordings.
- F3refuse: 100 must-refuse questions; any answer is wrong.

Rule: F3 is run once. Wrong must be 0 on all F3 parts and on the F1, F2 and F2-R reruns (regression checks, not held out). "Zero wrong" is
claimed for the repaired build only if F3 has 0 wrong, and then with the exact 95% upper bound on the wrong share among answers.
A wrong answer is counted even if the gold looks debatable.

### Results of the repaired build (code 1aad4e65 + harness a7b98d73, F3 run once)

| set | n | before (`cov` off) | after (`cov` on) | answered diff |
|---|---|---|---|---|
| F3gen | 960 | 263/0/697 | 480/2/478 | +22.8 [20.1, 25.4] |
| F3hand | 160 | 87/3/70 | 93/1/66 | +2.5 [-1.9, 6.9] |
| F3refuse | 100 | 0/0/100 | 0/0/100 | 0 |
| F1 rerun | 480 | 202/0/278 | 297/0/183 | +19.8 [16.2, 23.5] |
| F2 rerun | 480 | 143/0/337 | 278/0/202 | +28.1 [24.2, 32.3] |
| F2-R rerun | 60 | 0/0/60 | 0/0/60 | 0 |

**F3 FAIL: 3 wrong of 576 answered (0.5%). Zero wrong is NOT claimed for the repaired build.** `reasoner_coverage` stays off.

Causes, read after the run and not fixed here (F3 is now used up; any fix needs a new blind set):
1. Two: "latest value for each fund" where "value" is an author's synonym of the measure. "value" is a stopword, so it is dropped
   silently and the whole row is returned instead of the measure.
2. One: "total bags across pickups with ..." - "across <table>" means one total, the lexicon reads "across" as "per".

The unchanged system (`cov` off) also has 3 wrong on F3hand (of 90 answered): "fewer than 10 bags" becomes `pickup_id < 10`, the same with
"less than 15 crates", and "across pickups" groups by date. Its earlier "0 wrong" holds for the earlier sets, not in general.

SHA note: the branch was rebased before its first push, so the commits named above are now: fd69b31b -> 14042fc4 (measured in the round),
1aad4e65 -> e18fea4f (post-hoc repair), a7b98d73 -> 3fae8d58 (F3 pre-registration). The patches are the same.
