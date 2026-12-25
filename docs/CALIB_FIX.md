# CALIB_FIX: prediction calibration and plan noise (pre-registered)

Observed on the live brain (round R1 of docs/BRAIN_PROOF.md): proof metric M1 (Brier over resolved
round predictions) moved from 0.097 (3 resolved) to 0.215 (13 resolved), because the brain's own
action proposals record a constant confidence 0.5, and `self_plan_next` is buried under
auto-generated "re-check claim ... (stale)" items.

## P1 calibration
Confidence of an auto action prediction = posterior mean of a Beta(1,1)-prior posterior of the
resolved round predictions of that kind (`round:action-*` ledger rows with an outcome, won/lost),
computed from the log BEFORE the new prediction is written, clamped to [0.05, 0.95]. No history: 0.5
(the documented Beta(1,1) prior mean). The ledger record format is unchanged. (planrank.rs gets
`calibrated_confidence(owner, kind)`; actions propose paths use it.)

## P2 plan noise
(a) A loop tick re-verifies a stale fact whose source file is still readable and still gives the
same key and value: the claim expiry is renewed, the fact is current again, the claim evidence names
the re-verification event. (b) In `self_plan_next`, re-check claim items rank below goal/decision/open
work and failures by a fixed rule (class 3 in planrank), and all of them collapse into ONE step
"N stale claims awaiting re-check".

## Exit tests (temp homes, fixed before measuring)
1. 30 simulated actions, true success 0.9, seeded: Brier of the auto-predictions with posterior
   confidence is below 0.15 after the first 10, and its 95% CI upper bound over 100 seeds is below
   0.25 (the constant-0.5 Brier); a kind with success rate 0.5 gets confidences in [0.3, 0.7] after
   the first 10.
2. First prediction of a kind with no history uses exactly 0.5.
3. 20 stale-claim items and 3 goal/open items: top 3 steps are the goal items; stale claims appear as
   exactly one step, titled "20 stale claims awaiting re-check", after them.
4. A stale fact whose source file is available and unchanged is re-verified and closed by a loop tick
   (fact current, claim verified, no claim item in the plan).
5. Existing L2 tests (autonomy, planrank, proof report, daily loop) unchanged and green.
