# BRAIN_VPR: verify, plan, research hygiene, reasoning seam (pre-registered)

Written before any code. Crate `kore-self`, new modules only (`src/vpr/`, `src/vpr_tools.rs`);
engine crates and `kore-store/` are not touched.

## Scope

- **A. Fact check** `self_fact_check {claim_id | text}`. A claim is `verified` only if
  (1) the log on disk passes `verify_dir` (the `self_verify` checksums + hash chain),
  (2) it cites at least one event and every cited event id exists in the latest snapshot,
  (3) if it carries a SQL check, re-running it read-only over the latest snapshot in a
  `KqlContext` with engine evidence on (`set_evidence(true)` / `last_evidence()`) gives the
  recorded result hash. Statuses: `verified`, `unsupported` (no/missing cites, or the log
  fails verification), `contradicted` (SQL result hash differs), `stale` (expired or the
  cited events changed since recording). Claims are recorded with `self_fact_record`
  and stored in `<owner>/vpr_claims.kore` (KORE, never JSON on disk).
- **B. Plan** `self_plan_next {goal}`: ordered steps built only from the log (failed tests,
  open items, recent decisions, claims that no longer verify). Each step has `why` (cited
  event ids), `exit_test` (measurable), `risk`. No log evidence -> `insufficient evidence`.
- **C. Research hygiene**: recorded claims carry `expires_at`; `self_research_due` lists
  claims whose expiry passed or whose cited events changed/vanished.
- **D. Reasoning seam**: `FactThinker` trait; a loopback-only external thinker
  (HTTP JSON-RPC to 127.0.0.1/::1, configured by `KORE_SELF_VPR_THINKER`, OFF when unset,
  never binds a socket); `propose_verify` stores a proposal only if it passes A.

## Exit tests (all on temp homes, `KORE_SELF_HOME`)

| id | test | pass condition |
|---|---|---|
| A1 | claim citing real events | `verified` |
| A2 | claim citing a missing event id | `unsupported` |
| A3 | log file tampered after recording | fact check not verified, reason names the verify failure |
| A4 | SQL check, then data changes | `contradicted` |
| B1 | seeded home | every step's `why` ids exist in the log; steps non-empty |
| B2 | empty home | `insufficient evidence`, no steps |
| C1 | claim with past `expires_at` | listed by `self_research_due` |
| D1 | scripted thinker: one proposal failing A, one passing | failing one rejected (not stored), passing one stored with its evidence |

Also: existing tests/goldens unchanged, README/GUIDE tool table matches the registry, banned-word
test green; full `cargo test -p kore-self` 0 failed (base 783/0/13).
