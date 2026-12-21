# L2 stream A: signals, outcomes, source refresh, safe envelope (pre-registered 2026-12-21)

Implements L2.1, L2.2, L2.4, L2.6, L2.7 of docs/INDEPENDENCE.md. The exit tests there are the contract; this page
only maps each item to its test names (all in `kore-self/src/autonomy/tests.rs`, temp homes, synthetic data).
Code lives in `kore-self/src/autonomy/` (plus tiny hooks in the loop tick, actions, controller and safety).
Not changed here: ranking (vpr/plan.rs), task models (taskm/).

Controller keys (hand-edited `controller.txt`): `autonomy = on|off` (detectors, sweep, source refresh run only when
`on`; explicit `off` also blocks auto-approval at once), `auto_approve_per_hour = N` (1..=1000; absent = no cap).
Reserved hand-edited file: `source_checkouts` (one local git checkout path per line).

| Item | Exit test (from INDEPENDENCE.md) | Test names |
|---|---|---|
| L2.1 | planted signal gives one item citing evidence within 2 ticks; no duplicates; resolved signal closes the item | `l21_failed_action_item_dedupe_and_close`, `l21_contradicted_and_stale_fact_items`, `l21_ledger_miss_item`, `l21_benchmark_regression_threshold_15pct`, `l21_low_disk_item`, `l21_changed_source_item` (with L2.6), `l21_idle_ticks_write_nothing` |
| L2.2 | both cases tested | `l22_pass_closes_item_with_evidence`, `l22_fail_leaves_open_and_records_failure` |
| L2.4 | 20 simulated actions: 0 predictions open after 1 tick | `l24_twenty_actions_no_open_predictions` |
| L2.6 | planted change picked up on the next tick | `l26_planted_head_change_reingested_next_tick` |
| L2.7 | flood: cap holds; kill switch stops within 1 tick | `l27_flood_cap_holds`, `l27_kill_switch_stops_within_one_tick` |

Fixed numbers: regression = worse than the previous value of the same metric by more than 15 percent (metric
direction known from its name; unknown direction gives a contradiction item instead); low disk = free < 20 GB;
at most 20 new items per tick.
