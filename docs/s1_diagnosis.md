# Track S1 diagnosis: why the self-tuned beta lost

Written 2026-11-12, after the S1 report runs (`docs/measured.md`, Track S1: PRIMARY S1 minus B1 (beta 2) -1.263
[-1.441, -1.085], 3/0/57; result negative). This is a diagnosis. It is not a new candidate:

* no S1 constant or default was changed;
* `docs/s1_self_tune_prereg.md` and the golden files were not changed;
* only the tuning seeds 101..120 were run. The report seeds 321..380 were not rerun, and S1's recorded result stays
  as recorded.

All numbers below are from 20 tuning-seed worlds, so they are a diagnosis and not a measurement claim.

Code: `kore-self/examples/diag_s1.rs`. It refuses seeds outside 101..120.

Setup: World T, budget 6000, two points:

* "harsh": penalty 10 x reward, energy weight 1;
* "main": penalty 0, weight 1.

Data:

* `docs/data/s1_diag_blocks_seeds101-120.tsv`: one row per S1 block. Each row has the beta, how it was picked,
  reward, energy, wrong answers and skips, and the reward per energy of B1 with every grid beta and of B1p over the
  same steps.
* `docs/data/s1_diag_summary_seeds101-120.txt`: the full summary.
* `docs/data/s1_diag_equivalence_penalty10_seeds101-120.tsv`: `measure_s1 equiv --penalty 10000`.

The run is deterministic: a second run gave identical numbers.

Below, "rpe" means reward per energy. Intervals are paired 95% t over the 20 worlds, written as (wins/ties/losses
of the first-named policy).

## Verdict

* **The cause is exploration cost, specifically the forced blocks 1 to 3 (beta 4, 8, 16).** At both points they
  explain more than the whole loss. Every block after them is at or above the fixed-beta reference.
* **No bug.** Five independent checks found 0 mismatches over 741 blocks and 143,640 steps.
* **The time confound is real but cheap.** It makes S1 pick the wrong incumbent in most worlds. That costs almost
  nothing in reward, because the post-exploration blocks perform like the best fixed beta anyway.
* **A smaller second-order cost: the skip bar.** The skip bar uses the lifetime realized rate. After the forced
  blocks that rate is negative for most of the life at harsh. This costs about 0.16 rpe over the rest of the life.

## 1. The headline on tuning seeds

| | harsh | main |
|---|---|---|
| S1 | 0.266 | 4.031 |
| B1 beta 0.5 / 1 / 2 / 4 / 8 / 16 | 1.713 / 2.632 / 1.312 / -1.248 / -6.783 / -11.782 | 4.069 / 4.093 / 4.129 / 3.940 / 3.505 / 3.075 |
| B1p (W2b table) | 2.632 (= B1 beta 1) | 4.129 (= B1 beta 2) |
| S1 minus B1 (beta 2) | -1.047 [-1.405, -0.688] (1/0/19) | -0.099 [-0.148, -0.050] (3/0/17) |
| S1 minus best fixed beta | -2.366 [-2.747, -1.985] (0/0/20) | -0.134 [-0.190, -0.078] (2/0/18) |
| best fixed beta (worlds) | 1 in 20 | 0.5: 5, 1: 7, 2: 8 |

The tuning seeds reproduce the report's pattern: harsh -1.05 here against -1.26 in the report, and main -0.10
against -0.11.

At harsh, B1 with beta 8 or 16 loses badly over a whole life (rpe -6.8 and -11.8).

## 2. Where the loss comes from (step 2)

The decomposition is exact. S1's life rpe minus a reference R equals the sum over block groups g of:

    (energy share of g) x (pooled rpe of g - R)

### Harsh, reference B1 (beta 2) = 1.312: total -1.047

| group | energy share | S1 pooled rpe | contribution | B1 same beta, same steps | B1 beta 2, same steps | B1 best beta, same steps |
|---|---|---|---|---|---|---|
| block 0 (beta 2, identical to B1) | 0.056 | -3.732 | -0.281 | -3.732 | -3.732 | 0.081 |
| **blocks 1-3 (beta 4, 8, 16)** | **0.148** | **-12.835** | **-2.087** | -9.007 | 0.559 | 2.341 |
| blocks 4-5 (beta 0.5, 1) | 0.139 | 2.637 | +0.186 | 2.214 | 1.196 | 2.615 |
| UCB blocks | 0.245 | 3.038 | +0.426 | 1.817 | 1.614 | 2.725 |
| incumbent blocks | 0.412 | 3.025 | +0.710 | 1.796 | 1.781 | 3.060 |

Against the best fixed beta (2.632, total -2.366), the forced blocks 1 to 3 contribute -2.282 and block 0
contributes -0.355. All later blocks together contribute +0.272.

### Main, reference B1 (beta 2) = 4.129: total -0.099

| group | energy share | contribution | S1 pooled rpe | B1 beta 2, same steps |
|---|---|---|---|---|
| block 0 | 0.051 | -0.032 | 3.454 | 3.454 |
| **blocks 1-3** | **0.141** | **-0.155** | 2.988 | 3.945 |
| blocks 4-5 | 0.105 | +0.013 | 4.208 | 4.130 |
| UCB blocks | 0.322 | +0.013 | 4.223 | 4.198 |
| incumbent blocks | 0.382 | +0.062 | 4.273 | 4.232 |

### Reading

* The puzzle "S1 lands on a good beta, so why is it so much worse?" has a simple answer: once S1 has landed, it
  *does* help. At harsh, S1's incumbent blocks reach rpe 3.025. B1 with the world's best beta reaches 3.060 over the
  same steps, and B1 (beta 2) reaches 1.781.
* The whole deficit, and more, comes from 3 of about 15 blocks. At harsh those three blocks use 15% of the life's
  energy at rpe -12.8. They are early in life, at high optimism, with a penalty of 10 times the reward.
* The incumbent blocks were compared with B1 at the same fixed beta over the same steps (step 2 of the task). At
  harsh, S1 scored 3.025 there and that B1 scored 1.796. At main, S1 scored 4.273 and that B1 scored 4.166.
* So the knowledge S1 gathers during the high-beta blocks makes the low betas *better* later than they are from
  genesis.
* The "stitched" comparison shows the same thing. It replaces every S1 block by the fixed-beta B1 life at the same
  steps; at harsh only 6 of 20 worlds are fully covered, because the fixed lives are shorter.
  * Harsh: stitched minus B1 (beta 2) is -2.80, and S1 minus stitched is +1.51 (6/0/0).
  * Main: -0.129 and +0.021 (not significant).
  * In words: the beta choices cost reward, and the carried state partly pays it back.

## 3. Bug checks (step 3): no bug

These checks were made for every block at both points: 320 blocks at harsh and 421 at main, with 0 mismatches
everywhere.

* **Per-step beta equals the block's beta.** 61,659 harsh steps and 81,981 main steps; the beta is read with
  `learner_now` right before each step.
* **Every block equals B1 with that block's beta.** B1 was started from the same state, in a fresh engine, and gave
  the same plans, reward and energy step by step. This is the prereg equivalence, here also re-verified at penalty
  10.
* **Block totals.** Each block's reward, energy, step count and number of cited outcomes equal the sum of that
  block's own steps. So there is no off-by-one-block attribution: `add_outcome` uses the outcome's own step, and
  `apply` sets `step = o.step + 1` only for the next step.
* **The state carries across block boundaries.** At every block start, all of these equal the totals of all earlier
  steps (there is no reset):
  * step;
  * total reward and total energy;
  * right + wrong + skips + no answer;
  * the cell attempt counts;
  * the file-key attempt counts;
  * the number of folded blocks.
* **Every pick and every promotion re-derived independently.** `replan` in `diag_s1.rs` was written from the
  pre-registration text, not from `self_tune::plan`. It covers:
  * UCB value = summed reward over summed energy, plus 0.1 x sqrt(2 ln N / n);
  * promotion = mean of the per-block rpe values, more than one pooled standard error above the incumbent, with at
    least 3 blocks;
  * the highest mean wins, ties go to the lower beta;
  * the 3-of-4 schedule.

  The rule is the same as the code at every block.
* **The full equivalence test at penalty 10** (`measure_s1 equiv --seeds 101..120 --penalty 10000`): 20 of 20 seeds
  identical in every check. It covers:
  * the blocks against B1 from the same state;
  * the harness function;
  * the logged being in one run, with a fold restart and with a checkpoint restart in the middle of block 7;
  * `replay_t` and `self_tune::replay` with 0 mismatches.

Units: the UCB value (reward sum over energy sum) and the promotion test (mean of per-block rpe) are the documented
implementation choices 1 and 2 of `docs/measured.md`. They are not a units bug. With c = 0.1 the bonus is about 0.2
rpe, so UCB is close to greedy.

## 4. The time confound (step 4)

Fixed-beta B1 lives improve over a life, and the forced blocks give each beta its first value at a different age.
The full table is in the summary file.

**The learning curve.**

* Harsh, B1 (beta 1): block 0 0.08, block 2 2.57, block 10 3.02, block 15 3.54.
* Harsh, B1 (beta 2): -3.73, 0.73, 1.85, 2.83 at the same blocks.
* Main, B1 (beta 2): block 0 3.45, block 1 3.97, then a slow rise to about 4.2 to 4.3.
* After block 6 the slope is small next to the block-to-block noise.

**The forced position biases the arm values.** Each figure below is B1's rpe at the block where S1 forces that
beta, minus the same B1's whole-life rpe:

* beta 2 (block 0): **-5.34** at harsh and **-0.52** at main (0/0/20 and 3/0/17);
* beta 4, 8, 16 (blocks 1 to 3): -2.7 to -3.2 at harsh and -0.18 to -0.28 at main;
* beta 0.5 and 1 (blocks 4 and 5): +0.06 to +0.14, not significant.

At a common block (block 5), no beta's bias is significant.

**What the bias does to choices.**

* At main, picking the best of the six forced-block values finds the world's best fixed beta in 6 of 20 worlds with
  the forced order. With all six read at block 5 it finds it in 11 of 20.
* S1's own forced blocks find it in 5 of 20 at main and 2 of 20 at harsh.
* At harsh, S1 ends on incumbent 0.5 in 18 worlds although 1 is best in 20 of 20.
* At main, beta 2 starts with its cold-start value from block 0. The final incumbent is 2 in only 3 worlds, although
  2 is best in 8.

**Why it costs little.**

* Noise: the within-life sd of per-block rpe at main is about 0.28 for every beta. The gap between the best fixed
  beta and beta 2 is only 0.036. No 200-step block rule can tell 0.5, 1 and 2 apart at main.
* Promotions: 9 of 17 promotions at main went to a beta whose fixed life is worse (a coin flip). At harsh it was 5 of
  20. This is the tuning-seed counterpart of the report's 516 of 1,622.
* In S1's state, the "wrong" incumbent performs like the right one. At harsh, beta-0.5 incumbent blocks reach 3.0,
  about the best fixed beta over the same steps. So the "worse promotion" count says more about the fixed-beta lives
  than about the loss.

## 5. The skip bar

The skip bar is `rate x (energy - 1) / energy`, where `rate` is the lifetime realized reward per energy. After the
forced blocks, S1's lifetime rate is below 0:

* in **83.5%** of S1's harsh steps;
* in 33.4% of B1 (beta 2)'s harsh steps, 7.1% of B1 (beta 1)'s, and 1.3% of B1 (beta 0.5)'s;
* at main, never.

A negative bar means the being attempts tasks whose optimistic value per energy is negative.

A counterfactual separates the two channels. It runs B1 with the world's best fixed beta from S1's state at block 6
to the end of the life:

* from genesis, over the same steps: 3.001;
* from S1's state: 3.014 (+0.013 [-0.110, +0.136]);
* from S1's state with the two rate counters replaced by B1's at step 1200: 3.170.

The rate channel therefore costs **-0.156 [-0.218, -0.094] (2/0/18)** over the rest of the life. The knowledge the
forced blocks bring is worth about the same amount the other way. At main both effects are nil.

Within the forced blocks themselves, S1 is worse than B1 with the same beta over the same steps (-12.8 against
-9.0). The forced blocks run back to back on a state that never skips.

## 6. Hypotheses

| hypothesis | supported? | evidence |
|---|---|---|
| (a) exploration cost | **yes, the main cause** | blocks 1-3 contribute -2.09 of -1.05 (harsh) and -0.155 of -0.099 (main); everything after is >= the reference |
| (b) a bug | **no** | 0 mismatches in 5 independent checks (741 blocks), and the equivalence at penalty 10 holds for 20 of 20 |
| (c) time confound | **yes, it biases choices; small cost** | beta 2 under-valued by 5.3 (harsh) / 0.5 (main) from cold block 0; the best beta is found in 2-5 of 20 worlds; but incumbent blocks are at about the best fixed beta |
| (d) skip-bar coupling (found here) | yes, second order | -0.156 rpe over the rest of the life at harsh; 0 at main |

## 7. Ideas for a FUTURE pre-registration (not changes; nothing here is implemented)

1. **No forced high-beta blocks at harsh penalties.** Explore only one grid step from the incumbent (for example
   1 <-> 2 <-> 0.5), never 8 or 16. Or cap exploration so the summed loss stays below a fraction of the incumbent's
   realized reward (a conservative or safe bandit). At harsh, blocks 1 to 3 alone cost more than the whole gain.
2. **Time-detrended arm values.** Compare an arm only with incumbent blocks that are adjacent in time (a paired
   difference), or alternate short sub-blocks. Then cold-start blocks (block 0 for beta 2) do not decide.
3. **Exploration bounded by the incumbent.** Stop exploring an arm whose lower confidence bound is below the
   incumbent's value minus a margin.
4. **A skip bar that does not inherit exploration losses.** For example, the rate of the incumbent's blocks only, or
   a bar floored at 0. This is a change to B1's skip rule, so it needs its own test that the key-absent being is
   unchanged.
5. **Honest expectation at the main point.** The betas 0.5 to 2 differ by about 0.04 rpe against a 0.28 per-block
   sd. In-life tuning cannot be expected to beat beta 2 there; at best it can avoid losing. The harsh points are where
   tuning can matter (B1p minus B1 (beta 2) +1.32 here).

## Limits

* 20 tuning-seed worlds, two sweep points, one budget, the author's World T generator.
* The diagnosis was done after seeing the report result.
* The stitched comparison covers only 6 of 20 worlds at harsh, because the fixed lives are shorter in steps. The
  comparisons are aligned by step, and the task at a step also depends on the kinds open, which depends on the
  energy spent.
* The block-6 counterfactual swaps the two rate counters only; it does not swap the remaining budget.
* Nothing here is a claim of thinking or understanding.
