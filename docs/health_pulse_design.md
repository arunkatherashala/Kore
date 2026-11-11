# Health pulse: design (replaces the legacy narration heartbeat)

Written 2026-11-11, before any code. The owner approves this text before code is written. The design rule set by the
owner: **the pulse may only add value; it must not make anything worse.** Every point below is checked against that
rule, and the measurement section turns it into numbers that must hold.

## What exists now

* `kore-self/src/main.rs:632`, the default build: `heartbeat_tick` saves the state every `heartbeat_interval_secs`
  (30 s) in the live daemon (`main.rs:5634`) and returns "heartbeat: N memories saved".
* `kore-self/src/main.rs:641` and onward, built only with the feature `legacy-narration`: "needs", "consciousness",
  "autonomous thought", "internal questions", "lifecycle" every 20 ticks, `becoming::DeltaHeartbeat`
  (`becoming.rs:992`) and evolution snapshots.
  * The text is produced by templates. It is not a measurement, and the comments call it "alive", which this
    project does not claim.
  * The default build does not compile it.

## Plan (owner's choice: approach 2 now, the rest of approach 1 later)

1. **Delete** the prose generators that only exist under `legacy-narration`:
   * autonomous thought;
   * consciousness tick;
   * story entries;
   * internal questions;
   * the tick-counted lifecycle.

   The feature flag and its code are removed. The default build does not change.
2. **Health pulse.** A new module `kore-self/src/pulse.rs`. At every tick it writes one health line, and only reads
   everything else (see "What it reads").
3. **Reuse.** Two legacy structures are kept, filled with measured values only:
   * The before/now/change shape of `DeltaHeartbeat` becomes `PulseDelta`. It holds, since the last pulse: steps,
     reward, energy, reward per energy, wrong per 100 tasks, accepted rules, file keys, and the S1 beta incumbent when
     S1 is on. A field is "changed" only if its value differs.
   * The "most urgent need" shape becomes `Alerts`. These are real thresholds, each with its measured value:
     * disk free below `pulse_disk_warn_mb` (default 8192);
     * energy left below 10% of the budget;
     * log open time above `pulse_open_warn_ms` (default 5000);
     * no step for longer than `pulse_stall_secs` while a scheduler run is active (default 300);
     * a verify or replay failure, which is always an alert.
4. **Later, as a separate pre-registration after S1 reports:**
   * the "investigate" list, meaning the (template, file, plan) cells with the highest posterior sd;
   * measured milestones.

   Both could change learning, so they are not part of this design.

## What it reads at every tick

| Check | How | Cost bound |
|---|---|---|
| Log integrity, new part | Remember the last verified (version, head hash). Re-read the manifest and check the hash chain. Require the entry at the remembered version to have the remembered hash, which detects a rewritten prefix. Hash only the segment files of versions added since then. | At most the new segments, plus one manifest parse (measured in D1 at 0.17 to 0.33 s at 1M steps). |
| Log integrity, old part | Hash `pulse_sample` (default 16) old segments per tick, in rotation by version. The whole log is covered over many ticks, and the tick that covers each part is logged. | 16 file reads per tick. |
| Replay | Replay the decisions added since the last tick from the log alone (`replay_t` on the new rows). | Proportional to the new steps. |
| KILL file | Exists or not. | 1 stat. |
| Disk free | The scheduler's free-disk function. | 1 call. |
| Progress | Last step number and its time, from the log tail. | Part of the verify above. |

The pulse never writes to the being's log. It writes one row to its own KORE table `<owner>/pulse/pulse.kore`
(typed `.kore` rows through the existing `aru_store` writer, temp + fsync + rename; **no JSON anywhere**), and nothing
else. So it
cannot change a decision, a fold, a replay, a digest or a checkpoint.

## Why this is advantage only (each risk and its guard)

| Possible disadvantage | Guard |
|---|---|
| Slows the being: a full verify at 1M steps took 50 to 73 s. | Incremental verify plus a sample of 16 old segments, never a full verify per tick. Target P1 below; if a tick takes longer than `pulse_budget_ms` (default 2000), the tick is cut short, the line says so, and the rest waits for the next tick. |
| Changes behaviour | It is read-only on the log, and the pulse file lives outside the log. With `health_pulse` absent or off, nothing runs. Both golden tests pass with their files unchanged. |
| A new failure mode: the pulse crashes the daemon. | It runs in its own thread. A panic is caught and becomes an alert line, and the being keeps running. |
| False alarms | Every alert carries its measured value and threshold. The thresholds are controller keys with fail-closed ranges. |
| Disk use | the pulse KORE table starts a new segment file at `pulse_max_mb` (default 64) and keeps the last 4. |
| Lost features | Only template prose is removed. No measured number depended on it (it is not in `docs/measured.md`). |
| Hides tampering by sampling | A tamper in the new part is caught at the next tick. A tamper in the old part is caught when the rotation reaches it, and always by `verify`. The line states which versions have been covered since the last full verify. |

## Storage: KORE only (owner rule)

Every file the pulse writes is a KORE file. The same rule applies to the scheduler: its health file
`sched_health.jsonl` (commit 48cddcf2) is converted to a KORE table `<owner>/sched/health.kore` in this track
(additive: a new file; the JSONL writer is removed; a test checks that no `.json`/`.jsonl` file is created in the owner
directory by the scheduler or the pulse).

## Switch

* Controller key `health_pulse = on | off`, default **off**, fail-closed parse.
* Further keys:
  * `pulse_interval_secs`: 5..3600, default 30;
  * `pulse_sample`: 0..256;
  * `pulse_budget_ms`: 100..60000;
  * the alert thresholds above, each with a range.

  An invalid value closes the controller, as for every other key.
* The legacy `heartbeat_interval_secs` save keeps working as it does today. The pulse is separate.

## Tests (temp home only)

* Off by default: no pulse file, logs byte-identical, golden tests unchanged.
* Tamper:
  * a new segment flipped: alert at the next tick;
  * an old segment flipped: alert when the rotation reaches it, and the coverage is reported;
  * the manifest prefix rewritten: alert;
  * the manifest truncated: alert.
* Disk low, using an injected free-disk function: alert.
* KILL present: reported.
* Stall, using an injected clock: alert after `pulse_stall_secs`.
* Replay mismatch, using a forged decision row: alert.
* Budget: a slow fake verify triggers the cut-short line.
* A panic inside the pulse: the daemon keeps running and an alert line is written.
* Delta: the fields equal those computed from the log directly over the same versions.

## Measurement (D1 style; on a quiet machine, two runs each, disk guard 4 GB)

On the D1 cut copies at about 300k and 1M steps, and on a 50k-step scheduler life:

* **P1.** Pulse tick time at 1M steps is at most 2.0 s with 1 to 5,000 new steps. Steady-state CPU share at a 30 s
  interval is at most 5%.
* **P2.** Scheduler throughput with the pulse on is at least 0.95 of throughput with the pulse off. Both runs use the
  same seed and the same chunks.
* **P3.** Every tamper case above is detected, at the tick the design states.
* **P4.** Bit identity: the being's log with the pulse on equals the log with it off. The digest is the same,
  excluding audit rows, which carry the wall clock.

If P1 or P2 fails, the defaults are raised (interval, sample) until they hold, or the pulse stays off. In both cases
the numbers are reported.

## Limits

* The pulse reports health. It does not fix anything and it does not stop the being; KILL stays the owner's file.
* Sampling means an old-segment tamper may take many ticks to be seen. The coverage is printed.
* Nothing here is a claim that the being is alive or aware.
