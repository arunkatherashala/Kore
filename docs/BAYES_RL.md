# Bayesian beliefs and bandit learning (pre-registered)

Pre-registered before any code. Results are appended at the end after the exit tests ran.

## A. Bayesian beliefs

A claim is any non-empty string key; conventions: `fact:<id>`, `rule:<id>`, `kg:<src>|<rel>|<dst>`, so every
fact, rule and KG edge can carry a probability. Each claim is a Beta-Bernoulli posterior over "the claim is true".

- Prior `Beta(a0, b0)`, default `Beta(1, 1)`; may be set on the first update of a claim only (later updates
  that name a different prior are refused).
- Evidence event: `support` adds `w` to `a`, `contradict` adds `w` to `b`; weight `w` in `(0, 10]`, default 1.
- Every update must cite `evidence_event`, an existing event id of the owner's versioned log. Missing or unknown
  ids are refused and nothing is written.
- Posterior mean `a / (a + b)`; 90% equal-tailed credible interval = Beta quantiles 0.05 and 0.95 (regularized
  incomplete beta by continued fraction, inverted by bisection to 1e-12).
- Evidence strength: Bayes factor of the Beta-prior model against the point null `p = 0.5`,
  `BF = B(a, b) / B(a0, b0) / 0.5^(s + f)` (s, f = weighted support / contradict), reported as `log10_bf` with
  the Jeffreys label (negative / barely worth mentioning / substantial / strong / very strong / decisive).

Storage (KORE only): `<owner>/bayes/belief_updates.kore`, typed append-only rows
`(version, claim, outcome, weight, evidence_event, prior_a, prior_b, recorded_at)`. The posterior of a claim AS OF
version N is the fold of its rows with version <= N. Engine log format unchanged; rows cite its events.

World model: for each predicted item and component X, the KG point estimate `c * (k + 0.5) / (n + 1)` is the mean of
`c * Beta(k + 0.5, n - k + 0.5)` (Jeffreys posterior). Items now carry `interval_90`: exact Beta quantiles for one
component; for several components, noisy-OR over 4000 seeded posterior draws (5th / 95th percentile). The point
probability (and so ranking and recall) is unchanged.

Tools: `self_belief_prob {claim, as_of_version?}` -> posterior mean, 90% interval, evidence count, alpha, beta,
log10_bf. `self_belief_update {claim, outcome: support|contradict, weight?, evidence_event, prior_alpha?, prior_beta?}`.

## B. Bandits

Arms keep Beta posteriors (reusing A). Reward `r` in `[0, 1]` adds `r` to `a` and `1 - r` to `b`.

- `thompson` (default): sample each arm's Beta, pick the max.
- `discounted_thompson`: before each update every arm decays toward the prior, `a <- 1 + g (a - 1)`,
  `b <- 1 + g (b - 1)`, `g` = discount (default 0.98).
- `ucb1`: untried arms first, then max of `mean + sqrt(2 ln t / n)`.
- `epsilon_greedy`: epsilon (default 0.1) uniform, else max mean (untried arms first).
- `random`: uniform (baseline only).

Storage: `<owner>/bayes/bandit_arms.kore` rows `(problem, arm, method, discount, epsilon, alpha, beta, pulls,
reward_sum, updated_at)`; method and parameters are fixed on the first choose of a problem.

Tools: `self_bandit_choose {problem, arms, method?, discount?, epsilon?, seed?}` and
`self_bandit_reward {problem, arm, reward}`.

## Exit tests (temp homes, seeded synthetic)

- (i) Closed form: on known counts, posterior mean equals `a/(a+b)` and interval ends equal closed-form Beta
  quantiles (`Beta(a,1)`: `q^(1/a)`; `Beta(1,b)`: `1-(1-q)^(1/b)`; `Beta(2,2)`: root of `3x^2-2x^3=q`) within 1e-9.
- (ii) Calibration: 10,000 claims with true `p ~ U(0,1)`, 1..50 Bernoulli observations each (seed 7), prior
  `Beta(1,1)`: 90% intervals cover the true `p` in 85%..95% of claims.
- (iii) Regret: 5-arm Bernoulli `[0.1, 0.3, 0.5, 0.7, 0.9]`, 5,000 steps, seeds 1..10. Mean cumulative regret with
  95% CI: Thompson's upper bound < lower bound of UCB1 and of epsilon-greedy(0.1); all three < random's lower bound.
- (iv) Non-stationary: arms `[0.9, 0.7, 0.5, 0.3, 0.1]` reversed at step 2500, seeds 1..10. Recovery = steps after
  2500 until the share of new-best-arm pulls in the last 50 steps first reaches 0.8. Discounted Thompson (g 0.98):
  mean recovery <= 400 steps and every seed <= 800; plain Thompson reported for comparison.
- (v) `self_belief_update` without `evidence_event`, or with an id not in the log, is refused and writes nothing;
  a valid one succeeds and `self_belief_prob` reflects it (also after reopening). Bandit tools persist across calls.
- (vi) `self_world_predict` items carry `interval_90` with lo <= probability <= hi; the KG exit test (iv)
  recall@3 stays >= 0.6.

## Results (after the exit tests ran)

- (i) max abs error vs closed form 2.7e-14 (bound 1e-9): pass.
- (ii) 90% interval coverage on 10,000 claims = 0.9012: pass.
- (iii) regret over 5,000 steps, seeds 1..10 (mean +- 95% CI): Thompson 16.1 +- 1.8, UCB1 121.1 +- 6.4,
  epsilon-greedy 209.8 +- 3.5, random 2003.8 +- 16.6: pass.
- (iv) recovery after the switch: discounted Thompson mean 87.1, max 138 steps; plain Thompson mean 1036.4: pass.
- (v) refused without / with unknown evidence event, nothing written; tools persist: pass.
- (vi) world_predict items carry interval_90 (lo <= p <= hi); KG exit (iv) recall@3 = 0.890 +- 0.136: pass.
