# L2 stream B: learned prioritisation (L2.3) and self-proof report (L2.5)

Pre-registered before any code. Spec: docs/INDEPENDENCE.md (frozen), docs/BRAIN_PROOF.md (frozen M1-M7).
Code lives in `kore-self/src/planrank.rs` and `kore-self/src/proof/`. Nothing here changes a frozen metric.

## L2.3 Learned prioritisation

### Rank
`self_plan_next` keeps its class order (failures, then claims, then open work). Inside a class the key was
`base = relevance + importance + 0.2 * recency` (recall_v2, unchanged). New key:
`learned = base * p_type`, where `p_type` is the posterior mean of a Beta(1,1)-prior posterior (the `bayes::Beta`
type) for the item's type. Ties break as before (newer first, then id). With no history `p_type = 0.5` for every
type, so `learned = base / 2` and the order is exactly the old order (tested).

Item type: the first tag `action:<kind>` if present, else the lower-cased event kind (`claim` for claims).

### Evidence for the posteriors (read from the log at plan time, nothing new stored)
- Closed items: an event tagged `done:<id>` closes item `<id>`; the type is the closed item's type. Success unless
  the closing event has a tag `fail`/`failed`/`abandoned`, or its text starts with `failed` / `abandoned` / `wontfix`.
- Action outcomes: each resolved round-ledger prediction whose round starts `action-` updates type
  `action:<target>` (won = success).
Each piece of evidence is one `Beta::update(success, 1.0)`.

### Simulation model (exit test)
Seeded (`learners::Rng`), 100 trials (seeds 1..=100). One trial:
- 4 item types with hidden success probabilities `[0.9, 0.7, 0.3, 0.1]`; 200 items, type uniform.
- Per item: importance, recency, relevance each U(0,1) independent of the type. Planner base score
  `b = 0.6 imp + 0.2 rec + 0.2 rel`; an item is high-value iff `b >= 0.6`.
- History: 150 earlier outcomes (type uniform, success ~ Bernoulli(type probability)) feed the posteriors.
- Budget: the first 40 items of an order are worked; each completes with its type's hidden probability.
- Metric: completed high-value items. Arms: (L) learned `b * p_type`; (I) importance-only (sort by imp);
  (B) base score `b` without posteriors (the current planner).
- Pass: mean(L) > mean(I) and mean(L) > mean(B), each with normal 95% CIs (mean +- 1.96 sd/sqrt(100)) that do not
  overlap (separated), and the paired difference CI excludes 0. Same seed gives identical numbers (tested).

## L2.5 self_proof_report

### Logging added
- `self_round_open {round, mode: "B"|"C", goal?, at?}`: statement event, tags `round_open`, `round:<r>`, `mode:<B|C>`,
  source `round_proof`, text JSON. One open per round.
- `self_round_close {round, followup_fix: bool, all_green_at?, abandoned?, failures?, plan_steps_offered?,
  plan_steps_accepted?, at?}`: statement event, tags `round_close`, `round:<r>`. Needs an open round; one close per round.
  `failures` are targets (same `effect:target` strings as world_predict) that actually failed or slowed.
  `plan_steps_accepted` = steps executed whose exit test passed (M5).
- `self_proof_report {}`: read-only.

### Metric formulas (n always reported; "insufficient data" instead of a number when the input is below the minimum)
- M1: resolved round-ledger predictions with model_version `v1` and a round not starting `action-`.
  Brier = mean (conf - won)^2. CI: mean +- 1.96 sd/sqrt(n) of the per-prediction squared errors; the constant-0.5
  predictor has squared error 0.25 each. pass = Brier < 0.20 and CI upper < 0.25. Minimum n = 2.
- M2 (clarified before any run: only effects `breaks` and `slows_down` count as failures; `speeds_up` items are ignored): per round, predicted = the 3 highest-probability items (model_version `kg_world_v1`, ties by target) of
  that round; actual = `failures` of the close event union the targets of that round's items resolved won.
  recall = sum |actual and top3| / sum |actual| over rounds with actual non-empty. Frequency baseline: top 3 most
  frequent actual targets over all rounds, same formula. pass = recall >= 0.6 and recall > baseline. Minimum: 1 actual failure.
- M3: per mode, rework rate = closed rounds with `followup_fix` or `abandoned` / closed rounds. pass = both modes
  present and B < C. Minimum: at least 1 closed round in each mode.
- M4: per mode, median of (all_green_at - round_open time) in seconds; a round with `abandoned` or no `all_green_at` is
  +infinity. pass = B median < C median (finite). Minimum as M3.
- M5: sum plan_steps_accepted / sum plan_steps_offered over closed B rounds. pass >= 0.6. Minimum: offered > 0.
- M6: lesson events tagged `relevant_to:<round>` (tag recorded as the rule, before the round opened). Hit = the lesson is in
  the top 3 of recall_v2 (default weights) for the query = round_open goal, over events older than the round open,
  excluding round_open/round_close events. M6 = hits / lessons. pass >= 0.8. Minimum: 1 lesson with an open round and a goal.
- M7: `ask_data` events whose JSON has proposer `reasoner` and `confirm.confirmed == false` without a `reason`
  (a wrong answer the owner marked wrong). Count; pass = 0. Insufficient when there is no confirmation at all.
- Verdict fields: `rounds_closed`, `interim` (true below 20 closed rounds, 10 per mode), pass flags per metric, and the
  special rule "M1, M2, M7 pass and two of M3-M6" evaluated only when no metric is insufficient.

### Test names (all in the crate)
- `planrank::tests::l23_untrained_equals_base_order`
- `planrank::tests::l23_posteriors_from_closed_items_and_actions`
- `planrank::tests::l23_sim_learned_beats_importance_only` (exit test)
- `planrank::tests::l23_sim_deterministic`
- `proof::tests::l25_report_equals_hand_computed` (exit test, synthetic log through the real tools in a temp home)
- `proof::tests::l25_insufficient_data_per_metric`
- `proof::tests::l25_open_close_validation`
- `docs_match_registry` (existing) for README/GUIDE tool tables.
