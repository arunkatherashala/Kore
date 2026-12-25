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
(`self_action_propose_next/approve/reject/run`, `self_aru_write`, `self_train_propose`, `self_model_rollback`) did not.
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
