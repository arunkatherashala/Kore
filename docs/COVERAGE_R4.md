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
