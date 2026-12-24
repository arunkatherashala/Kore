# Engine E1+E2 — pre-registered exit criteria (2026-12-24)

## E2 docs honesty (this PR)
- [x] Retracted 339x-class Spark numbers bannered in the 8 legacy docs
      (ADVANCED_GUIDE, DOCUMENTATION, EXECUTE_RELEASE_NOW, USER_GUIDE,
      SHIPPING_READINESS_REPORT, RELEASE_CHECKLIST,
      WEEK_1_FOUNDATION_SUMMARY, RELEASE_v1_0_0); history preserved.
- [x] SIMD claim corrected: zero intrinsics, scalar batching only.
- [x] Spark parity / GPU / enterprise marked experimental, simulated,
      or planning-stage; kore-benchmark disclosed as simulated in the
      fix plan.
- [x] Scrubbed fix plan added: docs/reviews/ENGINE-FIX-PLAN-2026-12-24.md
      (no private dataset/S3 specifics, personal data, secrets, local paths).
- [x] Docs only; no Rust code, format, version, or publish changes.

## E1 CI (separate PR)
- [ ] CI triggers on master-kore-engine pushes and PRs targeting it.
- [ ] Test step unmasked (no grep/||true swallowing failures);
      kore-store/kore-coord/kore-ffi added to test set.
- [ ] kore-tpch constant-grep step removed.
- [ ] Lint unmasked (fmt + clippy blocking).
- [ ] If unmasked CI is red from pre-existing failures: PR stays open
      with failure analysis; no re-masking to fake green.

## Not in scope
- E3 license (MIT vs Apache-2.0 decision pending), E4 stub deletions,
  E5 distributed fail-loud (need cargo on owner's machine).
