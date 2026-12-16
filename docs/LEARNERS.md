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

### Run 2026-12-16 (seeds 1..10, knobs tuned on 101..105)

Reproduce: `LEARNERS_OUT=<file> cargo test --offline --release -p kore-self --bin kore-self learners::tests::bakeoff -- --ignored` (about 10 s, 10 threads; ms/10k is wall time per thread, so a rough CPU figure).

| Task | Learner | Primary (mean ± 95% CI) | Other | ms/10k | state bytes | Helps |
|---|---|---|---|---|---|---|
| T1 | L0a majority `Majority` | 0.448 ± 0.002 | Brier 0.699 ± 0.001; log-loss 1.296 ± 0.002 | 1.6 | 32 | baseline |
| T1 | L0b last-value `Last` | 0.090 ± 0.002 | Brier 1.388 ± 0.003; log-loss 2.485 ± 0.004 | 1.0 | 16 | baseline |
| T1 | L0c freq-recency `FreqRec { lambda: 0.97 }` | 0.447 ± 0.002 | Brier 0.714 ± 0.001; log-loss 1.327 ± 0.002 | 1.0 | 32 | baseline |
| T1 | L1 logistic `Logit { lr: 0.05 }` | 0.775 ± 0.004 | Brier 0.385 ± 0.005; log-loss 0.783 ± 0.009 | 10.7 | 416 | yes |
| T1 | L2 MLP `Mlp { hidden: 16, relu: true, lr: 0.02 }` | 0.767 ± 0.004 | Brier 0.392 ± 0.005; log-loss 0.797 ± 0.008 | 30.9 | 2208 | yes |
| T1 | L3 kNN `Knn { k: 15 }` | 0.780 ± 0.004 | Brier 0.399 ± 0.005; log-loss 0.811 ± 0.008 | 139.4 | 104000 | yes |
| T1 | L4 LIF+STDP `Lif { hidden: 48, a_plus: 0.01, linear: true }` | 0.559 ± 0.007 | Brier 0.563 ± 0.005; log-loss 1.069 ± 0.008 | 633.6 | 12320 | yes |
| T1 | L5 Oja `Oja { eta: 0.05, beta: 1.0 }` | 0.762 ± 0.004 | Brier 0.413 ± 0.005; log-loss 0.830 ± 0.009 | 1.8 | 384 | yes |
| T2 | L0a majority `Majority` | 0.557 ± 0.004 | Brier 0.494 ± 0.001; log-loss 0.687 ± 0.001 | 0.7 | 16 | baseline |
| T2 | L0b last-value `Last` | 0.509 ± 0.005 | Brier 0.669 ± 0.006; log-loss 0.904 ± 0.007 | 0.7 | 16 | baseline |
| T2 | L0c freq-recency `FreqRec { lambda: 0.99 }` | 0.551 ± 0.006 | Brier 0.496 ± 0.001; log-loss 0.689 ± 0.001 | 0.8 | 16 | baseline |
| T2 | L1 logistic `Logit { lr: 0.05 }` | 0.667 ± 0.006 | Brier 0.429 ± 0.006; log-loss 0.621 ± 0.006 | 3.6 | 112 | yes |
| T2 | L2 MLP `Mlp { hidden: 16, relu: true, lr: 0.02 }` | 0.671 ± 0.006 | Brier 0.426 ± 0.006; log-loss 0.617 ± 0.006 | 11.7 | 1168 | yes |
| T2 | L3 kNN `Knn { k: 31 }` | 0.719 ± 0.005 | Brier 0.400 ± 0.005; log-loss 0.589 ± 0.006 | 98.2 | 56000 | yes |
| T2 | L4 LIF+STDP `Lif { hidden: 48, a_plus: 0.01, linear: true }` | 0.572 ± 0.004 | Brier 0.487 ± 0.002; log-loss 0.680 ± 0.002 | 354.4 | 6160 | yes |
| T2 | L5 Oja `Oja { eta: 0.01, beta: 1.0 }` | 0.672 ± 0.007 | Brier 0.476 ± 0.002; log-loss 0.669 ± 0.002 | 1.8 | 96 | yes |
| T4 | L0a majority `Majority` | 0.571 ± 0.016 | recovery 99.000 ± 0.000 steps; whole-run acc 0.557 ± 0.005 | 0.8 | 16 | baseline |
| T4 | L0b last-value `Last` | 0.516 ± 0.016 | recovery 105.100 ± 10.119 steps; whole-run acc 0.510 ± 0.005 | 1.0 | 16 | baseline |
| T4 | L0c freq-recency `FreqRec { lambda: 0.99 }` | 0.568 ± 0.016 | recovery 99.000 ± 0.000 steps; whole-run acc 0.551 ± 0.007 | 0.7 | 16 | baseline |
| T4 | L1 logistic `Logit { lr: 0.2 }` | 0.611 ± 0.013 | recovery 148.800 ± 48.533 steps; whole-run acc 0.634 ± 0.005 | 4.9 | 112 | yes |
| T4 | L2 MLP `Mlp { hidden: 16, relu: true, lr: 0.02 }` | 0.569 ± 0.022 | recovery 328.800 ± 138.593 steps; whole-run acc 0.647 ± 0.007 | 13.8 | 1168 | no |
| T4 | L3 kNN `Knn { k: 31 }` | 0.567 ± 0.015 | recovery 467.400 ± 146.021 steps; whole-run acc 0.697 ± 0.005 | 82.9 | 56000 | no |
| T4 | L4 LIF+STDP `Lif { hidden: 16, a_plus: 0.05, linear: false }` | 0.553 ± 0.018 | recovery 102.000 ± 6.539 steps; whole-run acc 0.543 ± 0.005 | 186.1 | 2064 | no |
| T4 | L5 Oja `Oja { eta: 0.05, beta: 1.0 }` | 0.635 ± 0.021 | recovery 99.100 ± 0.226 steps; whole-run acc 0.647 ± 0.007 | 1.7 | 96 | yes |
| T3 | L0a majority `Majority, tau 2.2` | 427.660 ± 37.070 | false alarms/1000 0.556 ± 0.180 | 1.2 | 64 | baseline |
| T3 | L0b last-value `Last, tau 3.6` | 500.000 ± 0.000 | false alarms/1000 0.000 ± 0.000 | 1.4 | 16 | baseline |
| T3 | L0c freq-recency `FreqRec { lambda: 0.97 }, tau 2.3` | 479.770 ± 20.100 | false alarms/1000 0.851 ± 0.160 | 1.6 | 64 | baseline |
| T3 | L1 logistic `Logit { lr: 0.05 }, tau 2.3` | 497.370 ± 4.097 | false alarms/1000 0.123 ± 0.109 | 8.6 | 1600 | no |
| T3 | L2 MLP `Mlp { hidden: 16, relu: true, lr: 0.02 }, tau 2.3` | 487.320 ± 14.704 | false alarms/1000 0.126 ± 0.059 | 28.8 | 4288 | no |
| T3 | L3 kNN `Knn { k: 15 }, tau 2.5` | 500.000 ± 0.000 | false alarms/1000 0.176 ± 0.107 | 159.6 | 200000 | no |
| T3 | L4 LIF+STDP `Lif { hidden: 48, a_plus: 0.01, linear: true }, tau 2.3` | 466.120 ± 22.108 | false alarms/1000 0.268 ± 0.117 | 1088.7 | 24640 | no |
| T3 | L5 Oja `Oja { eta: 0.05, beta: 1.0 }, tau 2.2` | 368.970 ± 30.360 | false alarms/1000 0.242 ± 0.099 | 3.7 | 1536 | no |

CUSUM reference (not a learner, h 12.0): delay 12.930 ± 2.303, false alarms/1000 1.333 ± 0.278

Verdict per task (win rule: CI-separated beat of the best L0):

- T1 next event: L1, L2, L3, L4, L5 all help. Best mean: L3 kNN 0.780, but its CI overlaps L1 logistic (0.775) and L2/L5; kNN costs 250x the memory of L1. L4 spiking model helps too (0.559 vs 0.448) but is far behind every other learner and is the slowest.
- T2 which fix wins: all non-baselines help. L3 kNN is clearly best (0.719, CI-separated from L1/L2/L5 at about 0.67). L4 barely clears the baseline (0.572 vs 0.557).
- T3 anomaly onset: no learner helps. The surprise-on-quantile-bins design was a poor detector: a mean shift moves mass into bins already predicted at about 1/8, so surprise barely rises and most streams hit the 500-step miss cap. L5 Oja has the lowest delay (369) but its CI does not separate from the best baseline (majority, 428 +/- 37 vs 369 +/- 30 overlaps only narrowly; rule says no). The non-learner CUSUM reference detects in about 13 steps, so for this shape the brain should use CUSUM, not a learner. On the reporting seeds CUSUM's false-alarm rate (1.33/1000) exceeded the 1.0 limit it was tuned to on the tuning seeds.
- T4 concept drift: L1 logistic (0.611) and L5 Oja (0.635) help on post-change accuracy. L2 MLP, L3 kNN and L4 do not: kNN's 1000-sample window keeps voting with the old rule for hundreds of steps (recovery 467 steps) even though it has the best whole-run accuracy. Recovery steps for the baselines sit at the 99-step floor because they never learned the rule, so that secondary metric does not separate anything; it was read as "rolling-100 window fully after the change".
- L4 spiking model (LIF + STDP): it helps on T1 and, barely, on T2, and loses on T3 and T4. It is never the best learner and costs 30-600x the time of L1. It stays research code.

Exposed as tools (`self_learner_predict` / `self_learner_feed`, state as typed .kore under `<owner>/learners/<task>.kore`): `next_event` = L3 kNN k=15 (T1), `fix_wins` = L3 kNN k=31 (T2), `fix_wins_drift` = L5 Oja eta=0.05 beta=1 (T4). No tool for T3. T5 (real logs) was not run.
