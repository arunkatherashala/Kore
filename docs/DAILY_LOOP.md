# Self loop tick (pre-registration)

Status: pre-registered 2026-12-16, before any code. Frozen lines below are not rewritten;
changes go into an amendment section at the end.

## Goal

A deterministic self-improvement loop of the brain (`kore-self`) with no LLM, no network and
no code writing. Tool `self_loop_tick {sources?: [paths], goal?, now?, budget_ms?}`; alias
`self_daily_run` (same handler). The watchdog daemon (`live` mode) may call it on an interval;
off by default.

## Configuration (hand-edited files only)

- `controller.txt`: `loop_tick = on` (default off) lets the daemon scheduler call the tick;
  `loop_interval_s = 60` (default 60, minimum 10, maximum 86400) is the pause between ticks.
- `autonomy_policy.txt`: `self_loop_tick` must be listed under `[L2]` (it reads files and records
  into the brain's own log). Not listed, policy missing, or `KILL` present: the tick does nothing.
  The tool is an internal tool (actor `being`) in `authorize.rs`.
- Allowed source root: the owner directory plus folders listed in the hand-edited
  `ingest_roots` file (same rule as `self_ingest_folder`). Anything else is refused. Reserved
  files (policy, controller, KILL, ingest_roots, redact patterns, tag rules) and the log
  directory are refused.
- Explicit prediction mapping: hand-edited `loop_map.txt`, one line per mapping:
  `round=<r> target=<t> fact=<fact key> op=<lt|le|gt|ge|eq> value=<number>`.
  A round prediction is resolved only through such a line (won = fact value op value).

## One tick

0. Gate: KILL -> refuse; policy must list `self_loop_tick` (checked without writing).
1. Probe (read only): stat each source (mtime + size); hash the content only when they differ
   from the stored state. Due facts: current facts whose `expires_at <= now`.
   Nothing changed, nothing due, no pending heavy step: the tick is idle and writes only the
   heartbeat counter in `loop_state.kore`. No event.
2. Otherwise `authorize_locked(owner, "being", "self_loop_tick", ..)` (audit row). Denied -> stop.
3. Ingest: per changed file one `observation` event (source `self_loop`, text names the file
   and its content hash). Parser (no LLM), per line:
   - `key=N` pairs for keys passed, failed, ignored (and `N passed; M failed; K ignored`),
   - `KORE x ms vs DuckDB y ms` -> `kore_ms`, `duckdb_ms`,
   - markdown table rows: first cell is the label, every numeric cell is a fact
     `<label>.<column header>`.
   Date: ISO date on the line, else the last heading/line date above, else the file date.
   Each fact is stored as a vpr claim (`loop:<file>:<label>:<metric>@<hash12>`, cites the ingest
   event, expires 7 days after recording) and as a row of `loop_facts.kore`.
   A key whose value changed: old row `contradicted` (superseded_by the new claim); a key no longer
   in the file: `stale`. Unchanged content: nothing added (content-hash idempotent).
4. Re-check: `vpr::check` on due and changed facts; status `stale`/`contradicted`/`unsupported`
   is stored on the fact row. Research due = stale rows.
5. Score: for each `loop_map.txt` line whose prediction exists, is open, and whose fact is current,
   record the outcome through `self_round_outcome`; others stay open. Report `self_round_score`.
6. Heavy steps (rule evolution as in `self_evolve_rules`, then `self_plan_next` for the goal,
   default "keep engine facts current and tests passing"; plan stored as one `plan` event):
   only when new facts arrived (or a heavy step is pending) and at most once per hour.
7. Summary: one `summary` event (tags `self_loop`, `loop_summary`) with counts only:
   facts_added, facts_verified, facts_stale, facts_contradicted, predictions_resolved,
   rules_promoted, rules_rejected, plan_steps. No prose.
Runtime cap per tick (`budget_ms`, default 5000): files left over keep their old state and are
picked up next tick; heavy steps left over are marked pending.

All files written live in the owner directory and are KORE (`loop_state.kore`,
`loop_sources.kore`, `loop_facts.kore`, `vpr_claims.kore`, the log).

## Exit tests (temp homes, fixture source files)

- (i) first tick adds the expected N facts; a second tick on the same files adds 0.
- (ii) changing a source number marks the old fact contradicted and adds the new one.
- (iii) a planted prediction with an explicit mapping is resolved correctly; another stays open.
- (iv) summary event counts match the tick report and the fact table.
- (v) with `loop_tick` off (or no policy) the scheduler does not run and writes nothing.
- (vi) a source outside the allowed root is refused.
- (vii) 100 consecutive idle ticks on unchanged sources add 0 events, total under 10 s (release).
- (viii) a source change is picked up on the next tick.
