# Brain hardening: CI, encryption at rest, approval gate

Pre-registered before any measurement. These exit tests are fixed; they are not edited after this commit.
Reference: the old kore-self plan M4 (one authorize() choke point, default deny, audit, optional AEAD).

## (a) CI

- A1: `.github/workflows/kore-self-ci.yml` exists, runs on ubuntu-latest and windows-latest, builds kore-self and runs `cargo test -p kore-self`.
- A2: no `continue-on-error` on any test step. Clippy is non-blocking only if the repo fails clippy today; the count is recorded here.
- A3: tests known to depend on wall-clock timing run in a separate serial step (`--test-threads=1`) with one retry; a retry prints a `RETRY` line (never silent) and the second failure fails the job.
- A4: the workflow file parses as YAML (checked locally).

## (b) Encryption at rest (scope: the `.kore` payload files written through `aru_store`: memories.kore, becoming.kore, aru artifacts)

AEAD: chacha20poly1305 (vendored offline). OFF by default; on with controller key `encrypt_at_rest = on`.
Key: env `KORE_SELF_ENC_KEY` (64 hex chars) or key file `enc.key` in the owner dir (0600 on unix).
- E1 round trip: encrypted write then read returns the same payload; the bytes on disk do not contain the plaintext.
- E2 wrong key: open fails with a loud `ENCRYPTION` error; the file bytes are unchanged, no `.corrupt-*` copy, no read-only marker is created, and a later write is refused (no empty store, no overwrite).
- E3 tamper: one flipped byte in the stored ciphertext is detected (error, file untouched).
- E4 off: with encryption off a plaintext store opens and saves as plaintext, unchanged by this feature.
- E5 migration: plaintext to encrypted and back, with a backup made first; backup equals the original; failure restores.
- E6 missing key while setting is on: write refused loudly, nothing created.
Not in scope (reported as a gap): the versioned event log segments (random-access, hash-chained); they need per-segment AEAD and an owner decision.

## (c) Approval gate

Audit finding before the change: the chat/thinker path already goes through `authorize()`; the MCP entry points
(`self_action_propose_next/approve/reject/run`, `self_aru_write`, `self_train_propose`, `self_model_rollback`, `self_patch_propose`, `self_patch_approve`) did not.
The fix: one `authorize::gate_mcp()` at both MCP entry points, actor `mcp`.
- G1 unknown tool / thinker actor using an MCP-gated tool: denied.
- G2 no policy file: every gated tool denied (default deny), one audit row each.
- G3 policy lists the tool under L2: allowed, audit row `allow`.
- G4 listed under L3: denied over MCP (no way to authenticate a human on MCP), audit row.
- G5 KILL file: all gated tools denied.
- G6 per-hour cap (controller `mcp_action_per_hour`, default 20): the call after the cap is denied and audited.
- G7 run of an action whose worktree is outside `action_roots`: refused; run of an action whose kind is not in the policy: denied.
- G8 self-approval: `by` of being/thinker/policy/Policy:L2 refused; train_model never auto-approves; auto-approval stops at the hourly cap.
- G9 the policy file, action_roots and the new controller key cannot be written by any tool path (`safe_path`).
- G10 every allow and every deny writes exactly one audit row.

## Results (measured 2026-12-24, Windows, debug build, temp homes)

Baseline before any change (`cargo test -p kore-self --bin kore-self`): 782 passed, 1 failed, 12 ignored; the failure was
`daily::tests::vii_hundred_idle_ticks_no_events_under_budget` (10 s wall-clock budget, machine under load).
After the change, full run: 798 passed, 2 failed (both wall-clock tests: that one and `autonomy::l2a_tests::l21_idle_ticks_write_nothing`,
which has a 30 s budget), 12 ignored; both pass alone in under 1 s (`ci/run_tests.sh serial`: 4 of 4 ok, no retry needed).
New tests: 8 in `crypt` (E1-E6 plus key parsing), 9 in `gate_tests` (G1-G10); all pass.

(a) A1 yes (ubuntu-latest and windows-latest), A2 yes: tests are never `continue-on-error`. Clippy: the repo does NOT pass clippy today
(`cargo clippy -p kore-self --all-targets`: 1 deny-level error in `being_tools.rs:152` plus about 440 warnings in the bin, 435+ more in tests),
so clippy is the only non-blocking step; fix the error and the step can be made blocking.
A3 yes: `ci/serial_tests.txt` (4 timing tests) run by `ci/run_tests.sh serial`; a retry prints `RETRY:` and a workflow warning; a second failure fails the job.
Checked with a stubbed cargo: first fail then pass prints RETRY and exits 0; two fails exit 1. A4: the YAML is simple and was read by eye; no YAML parser was available offline, so GitHub itself is the first real parse.

(b) E1-E6 pass. Covered files: everything written by `aru_store::write_payload` (memories.kore, becoming.kore, aru artifacts).
Not covered: the versioned event log segments. Migration: `kore-self --enc-migrate encrypt|decrypt <owner>`; the plaintext backup
(`*.pre-enc-<stamp>.bak`) stays until the owner deletes it. Not enabled on any real home.

(c) Audit finding (a real gap): the chat thinker already went through `authorize()`, but the MCP entry points did not. `self_action_run` (starts a process),
`self_action_approve`/`reject`/`propose_next`, `self_aru_write`, `self_train_propose`, `self_model_rollback`, `self_patch_propose` and `self_patch_approve` were callable by any MCP client with no
policy check, no audit row, no cap and no kill switch. Fixed with `authorize::gate_mcp` at both MCP dispatch points. Limit that remains: MCP has no caller
authentication, so "who approves" cannot be proven there; `by` stays a label, L3 means never over MCP, and the human approval path is chat_approve or editing the policy by hand.
