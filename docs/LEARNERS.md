# Non-LLM learners bake-off (pre-registered)

Status: PRE-REGISTERED. Everything above the "Results" heading is frozen once
committed and is not edited afterwards. Results are appended below it.

## Question

Which small non-LLM learners actually help the brain, measured against cheap
baselines on synthetic tasks with known ground truth?

## Learners (all written from scratch in Rust, `kore-self/src/learners/`)

| Id | Learner | Notes |
|---|---|---|
| L0a | majority class | Laplace-smoothed running class counts |
| L0b | last-value | predicts the previous label; probability 0.8 on it, rest spread evenly |
| L0c | frequency-with-recency | exponentially decayed class counts, decay lambda |
| L1 | online logistic regression | softmax (K classes), plain SGD, one pass |
| L2 | MLP | 1 hidden layer, ReLU or sigmoid, softmax output, online backprop |
| L3 | kNN | sliding window of the last 1000 labelled vectors, Euclidean, Laplace-smoothed vote |
| L4 | spiking model | LIF neurons + STDP, described below |
| L5 | Hebbian / Oja memory | one weight vector per class, post-activity clamped to the target |

L4 spiking model, fixed design choices:
- Neuron: Leaky Integrate-and-Fire, `tau_m dV/dt = -(V - V_rest) + R I`, Euler
  step dt = 1 ms, tau_m = 10 ms, V_rest = 0, R = 1, threshold 1.0, reset to
  V_rest, refractory 2 steps.
- Input encoding: rate coding. Each feature x in [0,1] feeds two input lines
  (x and 1 - x); each line spikes as a Bernoulli process with p = 0.5 * value
  per step, for T = 20 steps per event.
- Hidden layer: N LIF neurons, all-to-all from inputs, soft winner-take-all
  (a hidden spike inhibits the other hidden neurons by setting their V to
  V_rest for that step).
- Learning: unsupervised pair-based STDP with exponential traces (tau 10 ms),
  LTP `+A_plus * pre_trace` on a post spike, LTD `-A_minus * post_trace` on a
  pre spike, A_minus = 1.05 * A_plus, weights clipped to [0, 1], each hidden
  neuron's incoming weights renormalised to a fixed sum after every event.
- Readout (tuned choice): either (a) winner neuron: each hidden neuron keeps
  decayed label counts of the events where it spiked most, prediction is the
  label distribution of the most active neuron, or (b) a linear softmax
  readout trained by SGD on the hidden spike counts.
- Seeded PRNG for spikes; deterministic per seed.

L5 detail: with post activity clamped (1 for the true class, 0 otherwise),
Oja's rule `dW_c = eta * y_c * (x - y_c * W_c)` reduces to an exponential
moving prototype per class; prediction is softmax(-beta * |x - W_c|^2).
This is stated up front so the result is not over-read.

## Tasks (synthetic, seeded generators, known ground truth)

- T1 next-event prediction. K = 4 event types. Hidden periodic pattern
  `0,1,0,2,0,3` (period 6); each emitted event is replaced by a uniformly
  random type with probability 0.2 (the hidden phase still advances).
  5000 events. Features: one-hot of the last 3 events (12 dims). Target: next
  event type.
- T2 which-fix-wins. 6 features uniform in [0,1]; ground truth
  `win = (x0 > 0.5 and x1 < 0.4) or x2 > 0.75`; x3..x5 are distractors;
  each label flipped with probability 0.2. 5000 events, streamed online
  (predict, then learn).
- T3 anomaly onset. AR(1) stream `x_t = mu + 0.5 (x_{t-1} - mu) + e_t`,
  e_t ~ N(0,1); at a change point drawn uniformly from [600, 1400] mu jumps by
  1.5 marginal standard deviations. Length 2000; 10 streams per seed.
  Values are binned into 8 bins by quantiles of the first 200 points; every
  learner predicts the next bin from a one-hot of the last 3 bins (24 dims).
  Anomaly score = mean surprise (-ln p of the actual bin) over the last 20
  steps; alarm when the score exceeds tau; after an alarm 50 steps of silence.
  CUSUM on the raw values is reported as a non-learner reference only.
- T4 concept drift. T2, but at step 2500 the rule changes to
  `win = (x3 > 0.5 and x4 < 0.4) or x5 > 0.75`.
- T5 real-shape task from the brain's own logs: NOT run in this round; no
  temp copy of the logs was provided and the real home is never read.

## Metrics

- T1, T2: prequential (predict-then-learn) accuracy, Brier score, log-loss
  (probabilities clipped to [1e-6, 1]).
- T3: detection delay (first alarm at or after the change minus the change;
  no alarm within 500 steps counts as 500) and false-alarm rate (alarms
  before the change, after a 200-step warm-up, per 1000 steps).
- T4: accuracy over the 500 steps after the change; recovery steps = first
  step after the change at which the rolling-100 accuracy reaches 0.9x the
  learner's own mean accuracy over steps 2000..2500 (cap 2500).
- All tasks: CPU time and model memory (bytes of learner state) per 10k
  events.

Primary metric (used by the win rule): T1 accuracy, T2 accuracy, T3
detection delay, T4 post-change accuracy. Others are reported, not judged.

## Seeds and tuning

- Tuning seeds 101..105 only. Reporting seeds 1..10, never used for tuning.
- Each learner gets a small fixed grid, best by mean primary metric on the
  tuning seeds, chosen per task:
  L0c lambda {0.9, 0.97, 0.99}; L1 lr {0.01, 0.05, 0.2};
  L2 {relu, sigmoid} x lr {0.02, 0.1}, 16 hidden; L3 k {5, 15, 31};
  L4 hidden {16, 48} x A_plus {0.01, 0.05} x readout {winner, linear};
  L5 eta {0.01, 0.05, 0.2} x beta {1, 5}. L0a, L0b have no knobs.
- T3: learner knobs fixed to the T1-chosen values; only tau is tuned, as the
  smallest tau on the grid 0.1..8.0 (step 0.1) whose false-alarm rate on the
  tuning seeds is at most 1.0 per 1000 steps.
- Reporting: mean +/- 95% CI over seeds 1..10, CI = t(0.975, 9) * sd / sqrt(10),
  t = 2.262.

## Win rule

A learner helps on a task if it beats the best L0 baseline on that task's
primary metric by a CI-separated margin: its 95% CI and the best L0's 95% CI
do not overlap, in the better direction. Only learners that help on a task
may be exposed as the brain tool for that task; the rest stay research code.

## Results

(appended after the runs; nothing above this line changes)
