# Actions: propose, approve, run in a sandbox, evaluate, learn (gap "actions")

Pre-registered before coding. The brain may PROPOSE concrete actions; nothing runs until it is
approved (by a person, or by the owner's autonomy policy for listed kinds); runs are bounded by a
time budget; every outcome is evaluated and fed back into the prediction ledger, the Bayesian
beliefs and the knowledge graph. The brain never acts beyond policy.

Code: `kore-self/src/actions/` (module `actions`). Tools: `self_action_propose_next`,
`self_action_list`, `self_action_approve`, `self_action_reject`, `self_action_run`.

## Action queue (event-sourced in the versioned log)

Every state change is one typed event in the versioned log (KORE segments), source `self_action`
(reserved: `self_event_add` refuses it, so approvals cannot be forged), kind `action`, tags
`action:<id>`, `action_status:<status>`, `action_kind:<kind>`, and `evidence:<event_id>` naming the
previous state event (and the cited planner events on the proposal). The queue is the replay of
these events; there is no second store.

An action: `id` (content hash of source event + kind + params), `kind`, `params`, `rationale`
(planner step title + cited event ids), `expected` outcome + `confidence` (recorded as a round
prediction: `self_round_predict` round `action-<id>`, target `<kind>`), `risk` (from the KG
`world_predict` when a graph exists, else `unknown`), `status`, `result`, `evidence`.

Status machine: `proposed -> approved | rejected`, `approved -> running -> done | failed`.
Any other transition is refused.

## Kinds (allow-list only)

| kind | params | effect |
|---|---|---|
| `run_tests` | `worktree`, `crate`, `filter?` | `cargo test --offline --release -p <crate> [filter]` in the worktree (its own target dir) |
| `run_benchmark` | `worktree`, `script` | runs `<worktree>/<script>` (`.py` or `.sh`, relative, no `..`) |
| `write_aru_cases` | none | `self_aru_write` into the owner aru_out folder (needs `aru_writer = on`) |
| `ingest_source` | `path` | one note event with the file text; path must be in the owner dir or an `ingest_roots` folder |
| `open_work_item` | `title` | one `open` note event in the log (a planner item) |

`worktree` must be an existing folder inside a folder listed, one per line, in the hand-edited file
`<owner dir>/action_roots` (reserved name). Param values: `crate`/`filter` `[A-Za-z0-9_:.-]` only;
unknown params are refused. Never: git push, deletes, network, process kills (no kind exists for
them, and the proposal parser refuses any other kind name).

## Proposals

`self_action_propose_next {goal?}` runs `self_plan_next` and maps each step to a kind: when the
cited source event text contains `action: <kind> key=value ...`, that spec is used (and validated:
an invalid kind or param is refused at proposal time and listed under `refused`, with one audit
event); otherwise the step becomes `open_work_item {title}`. Steps whose source is `self_action`
itself, or that already have an action, are skipped. The proposal pattern `<kind>:<step class>` has
a Beta prior (bayes module, claim `action_pattern:<pattern>`); approvals support it, rejections
contradict it; a pattern whose posterior mean is below 0.25 is not proposed again (listed under
`suppressed`). Confidence = posterior mean of claim `action_success:<kind>`.

## Approval

`self_action_approve {id, by}` / `self_action_reject {id, by, reason?}`: `by` is required and may
not be `being`, `thinker`, `self` or `policy`. Autonomy: at proposal time, an action auto-approves
(`by = policy:L2`) only when the internal tool `action_<kind>` is listed under `[L2]` in
`autonomy_policy.txt` and the KILL file is absent. Default: none. `run_tests`, `write_aru_cases`,
`ingest_source`, `open_work_item` have built-in tier L2; `run_benchmark` is L3 (never automatic).

## Execution

`self_action_run {id, budget_s?}` (default 600 s, 1..3600): refused unless status `approved` and no
KILL file. Writes `running`, runs (child process with stdout/stderr captured, killed when the budget
ends), then writes `done` (exit 0) or `failed` with exit code, duration and an output summary. Then:
the round prediction is resolved (`self_round_outcome`, won = done), the belief
`action_success:<kind>` is updated (evidence = the result event), and KG edges are added:
`decision:action-<id> -measured_by-> test:action-<id>-result` (evidence = the result event).

## Exit tests (`kore-self/src/actions/exit_tests.rs`, temp home, fake worktree, test-only runner shim)

The shim replaces the process command in tests only: filter `pass` exits 0, `fail` exits 1,
`slow` sleeps longer than the budget.

- (i) an unapproved (proposed or rejected) action never runs: `self_action_run` refuses and the
  shim records no invocation.
- (ii) an approved `run_tests` action runs, captures exit code + summary into the result, resolves
  its round prediction, updates the belief `action_success:run_tests`, and adds the KG edge; a
  failing one ends `failed` with won = false.
- (iii) disallowed kinds (`git_push`, `delete`) and params (worktree outside `action_roots`,
  ingest path outside the roots, bad filter characters, unknown param) are refused at proposal
  time and never enter the queue.
- (iv) the time budget is enforced: a `slow` run with `budget_s: 1` ends `failed`, `timed out`,
  within a few seconds.
- (v) policy auto-approve only for listed kinds: with `action_open_work_item` under `[L2]`, an
  `open_work_item` proposal is approved by `policy:L2` while a `run_tests` proposal stays
  `proposed`; with no policy nothing auto-approves; `action_run_benchmark` under `[L2]` is a policy
  error.
- (vi) full audit trail: every status of an action is one `self_action` event tagged with its
  status and `evidence:` of the previous state event; a rejection lowers the pattern prior.
