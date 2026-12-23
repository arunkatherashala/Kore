# Independence: what "100%" means for L2 and L3 (pre-registered 2026-12-21)

Scope: the brain working with no LLM, no internet and no company system. Owner approvals stay for push,
train runs, fileformat and real-data access. A level is "100%" only when every item below passes its exit
test (temp home + synthetic data) and the live soak item passes. Progress is reported as "k of n", never
rounded up. This text is frozen; results go in new sections.

## L2 Self-directing (plan, propose, approve-run, learn from results)

| # | Item | Exit test |
|---|---|---|
| L2.1 | Self-generated work: detectors create open work items from signals (failing test result, contradicted or stale fact, ledger miss, benchmark regression against a recorded baseline, free disk < 20 GB, changed source) | A planted signal produces one item citing its evidence within 2 ticks; no duplicates; a resolved signal closes the item |
| L2.2 | Auto-close: a finished action whose exit test passes closes its item with evidence; a failing one leaves it open and records the failure | Both cases tested |
| L2.3 | Learned prioritisation: planner ranking uses posterior success rates (bandit/Bayes) together with importance and recency | Seeded simulation of 200 items: learned order completes more high-value items than importance-only order, 95% CI separated |
| L2.4 | Outcome capture: every approved action resolves its round prediction automatically (exit code, test counts, or a metric parsed from output) | 20 simulated actions: 0 predictions still open after 1 tick |
| L2.5 | Self-scoring: `self_proof_report` computes the BRAIN_PROOF metrics M1–M7 from the log | Equals hand-computed values on a synthetic log |
| L2.6 | Source refresh: the loop notices a changed local source checkout (HEAD change, local refs only, no network) and re-ingests | Planted change picked up on the next tick |
| L2.7 | Safe envelope: only policy-listed kinds auto-approve; rate limit (max N actions per hour); kill switch `autonomy = off` | Flood test: cap holds; kill switch stops within 1 tick |
| L2.8 | Live soak: loop on for 24 h with real sources | No crash, no duplicate items, log growth below a stated events/hour bound, disk writes bounded |

## L3 Self-improving (code and training, within the no-LLM scope)

| # | Item | Exit test |
|---|---|---|
| L3.1 | Real self-train run, end to end, on the Reasoner task models (corpus `reasoner`): export verified examples, owner approves, real trainer, held-out gate, registry row | One REAL run (not the test shim) recorded as promoted or correctly rejected; rollback restores the previous model |
| L3.2 | Self-improving Reasoner: refusals and confirmed corrections feed new aliases/rules (confirmed by a KORE run or by the owner) | Held-out set: correct count rises after N auto-learned items; wrong stays 0 |
| L3.3 | `*_aru` generation from every failure kind: contradicted facts (done), failed actions, refused-then-corrected questions | Each kind: planted failure yields a case that fails before and passes after the fix |
| L3.4 | Configuration evolution: evolutionary search over engine switch/config combinations, validated by guard.py and the workload harness | A found configuration is not slower than default on guard (all answers equal), or the run honestly reports "none found" |
| L3.5 | Bounded patches: template edits in a sandbox for a closed catalogue of 5 patch types (add test file, tune a constant within bounds, add doc section, add probe case, rename-free refactors excluded); each patch compiles, passes tests, and waits for owner review | 5 of 5 types demonstrated |
| L3.6 | Rollback everywhere: promoted model, rule, alias or config can be rolled back | Tested for each of the four |

## Outside this checklist (not claimed)

Free-form feature code and new algorithms need a real language model. They are "L3+" and only start after the
owner's own LLM is installed and its gates in docs/LLM_PLAN.md pass. Nothing here is claimed for them.

## Reporting

Each fix lands with its test, its commit and a line in the results section below (k of n per level).

## Results (appended 2026-12-23; text above unchanged)

### L2.8 live soak: PASS

Live brain, binary kore-self-9ba4b7b1, `autonomy = on`, `auto_approve_per_hour = 3`, loop tick 60 s, real sources
(engine docs checkout). Window: 2026-12-21 16:12 to 2026-12-23 00:46 local (about 32 h by the wall clock; the machine may
have slept for part of it, ticks were still running at the end: loop_state updated at the check time).

| Check | Observed |
|---|---|
| Crash / restart | 0. watchbee.log has no entry after the pre-soak switch-over (20:42 log time) |
| Duplicate plan items | 0 (10 steps, 0 duplicates after normalising "do:" prefixes) |
| Log growth | 117 -> 119 events (+2 in 32 h, about 0.06 per hour). Stated bound: 2 events per hour |
| Disk growth | brain home 1634 KB -> 1640 KB (+6 KB) |
| Actions | 10 done, all `by policy:L2`, no cap hit, no failures |

Limit: the soak was idle (no failing test, regression or low-disk signal occurred), so it shows stability and
bounded writes, not how the detectors behave under real signals; that is covered by the L2.1/L2.2/L2.4 tests only.

### Scorecard

- L2: 8 of 8 pass.
- L3: 1 of 6 pass (L3.1 real self-train run, commit 4886d7e1). L3.2 learner and gate pass their tests
  (held-out correct 0 / 13 / 25 / 29 at N = 0 / 20 / 50 / 100, wrong 0), automatic hooks not merged yet, so L3.2 is not
  counted. L3.3 pass (exit tests in docs/L3_3.md); L3.4 to L3.6 not started.
