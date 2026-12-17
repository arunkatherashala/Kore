# Proving the brain is useful (pre-registered 2026-12-16)

Claim to test, nothing more: **working with the brain produces better engineering outcomes than working
without it** on this project. No claim of consciousness, life or general intelligence. The criteria below
are frozen before the first measured round; results go in new sections only.

## Design

Rounds of real work on KORE engine / brain (one round = one change shipped or abandoned).

- **Brain-led rounds (B):** before the round the brain gives the plan step (self_plan_next), the risk list
  (self_world_predict), and a prediction with confidence (self_round_predict); after the round the outcome,
  belief updates and graph edges are recorded.
- **Control rounds (C):** same kind of work chosen and run without consulting the brain (the brain still
  records outcomes silently, so we can score what it *would* have said).
- Assignment alternates B, C, B, C… by round number (no cherry-picking). Minimum 20 rounds before any
  claim (10 B + 10 C); report earlier numbers only as "interim".

## Metrics (all computed from the brain's own .kore log, with evidence links)

| # | Metric | Brain is useful if |
|---|---|---|
| M1 | Prediction calibration: Brier score of round predictions | Brier < 0.20 and better than a constant-0.5 predictor (0.25) with CI separation |
| M2 | Regression catch: share of test failures/benchmark slowdowns that world_predict listed in its top-3 risks *before* the change | ≥ 0.6 and better than the frequency baseline |
| M3 | Rework: rounds that needed a follow-up fix commit within 2 rounds | B rate lower than C rate |
| M4 | Time to green: wall time from round start to all tests + guard passing | B median lower than C median |
| M5 | Plan acceptance: share of brain plan steps the owner/Claude actually executed and that passed their exit test | ≥ 0.6 |
| M6 | Memory hit: when a past lesson was relevant (judged by a recorded rule, not afterwards), recall_v2 returned it in top-3 | ≥ 0.8 |
| M7 | Wrong confident answers from self_ask_data / reasoner | 0 |

The brain "is special" for this project only if M1, M2, M7 pass and at least two of M3–M6 pass. If they do
not, we write that down and fix the weak part; no rewording of the criteria.

## Honesty rules

- Every number cites the events it came from (round ids, prediction ids, test logs).
- Failed rounds count. Abandoned rounds count as failures for M3/M4.
- Interim results are labelled interim; final claim only after 20 rounds.
