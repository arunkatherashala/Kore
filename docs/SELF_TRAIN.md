# Self-train: the brain trains its own tiny model (pre-registered)

Written before the code. The exit tests below are fixed now; the code must meet them as written.

## Scope

A new stage, module `kore-self/src/selftrain/`. The brain exports verified examples from its own
versioned log, proposes a `train_model` action, and (only after a person approves it) runs the
kore-tinylm trainer inside the action sandbox with a time and thread budget. A candidate model is
promoted only if it beats the current one on a held-out set fixed before training.

## Action kind

`train_model` (policy name `action_train_model`, always L3: never auto-approved, even if a policy file
lists it under [L2]). Params: `corpus` (`sql` | `code`), `budget_minutes` (default 20, cap 180),
`threads` (default 2, cap 2; larger values are refused at validation).

## Data export (`self_train_export {corpus}`)

Only VERIFIED examples from the log:
- `sql`: `self_ask_data` events (tag `ask_data`) whose verify status is `ok` and whose evidence file
  exists under `ask_evidence/<evidence_hash>.kore`.
- `code`: cases of the `*_aru.kore` tables that pass the resolver, and `lesson` events that cite an
  existing event with an `evidence:<id>` tag.
Dropped (counted, never exported): unverified or failed items, redacted events, and text that the
redactor changes or that contains secret words (password, secret, api key, token=, bearer, private key).
Deduplicated by sha256 of the example text. The corpus is a typed `.kore` table
(`selftrain/corpus_<corpus>.kore`: hash, kind, source, occurred_at, split, text) plus counts. The split
(`train` / `val`) is a pure function of the source event id hash (first byte of sha256 mod 10 == 0 is
held out), so it never changes with corpus size or order.

## Proposal (`self_train_propose {corpus, min_new?}`)

Counts examples newer than the last promoted model's `data_until`. If at least N (default 500,
configurable by `min_new` or `selftrain_config` line `min_new=`) exist, a round prediction is recorded in
the ledger FIRST, then a `train_model` action is proposed (status `proposed`). Below N nothing is
proposed. An open train action of the same corpus blocks a second proposal.

## Runner, gate, registry

- The runner builds the trainer commands (`tinylm prep`, `tinylm train`), runs them with the time
  budget (killed at the budget) and `TINYLM_THREADS` = threads, writes an audit event at every stage.
- Held-out evaluation: candidate and current model are scored on the same held-out examples
  (byte-level perplexity; for `sql` also a pass rate). Promote only if
  `cand_ppl <= cur_ppl * (1 - margin)` (margin default 0.02) and, for `sql`, `cand_pass >= cur_pass`
  (a missing pass rate for `sql` rejects). The first model for a corpus needs a finite perplexity.
- The ledger prediction of the action resolves either way (won = promoted).
- Registry: typed `.kore` table `selftrain/model_registry.kore` with name, corpus, sha256, size, parent,
  train/val counts, metrics, status (`promoted` / `rejected` / `rolled_back`); `model_lock.kore` records the
  hash of the current model per corpus. Model files live in the home, never in git.
- Tools: `self_model_list`, `self_model_rollback {corpus}` (marks the current promoted row rolled_back,
  the previous promoted row becomes current after its file hash is re-checked).

## Exit tests (temp homes, fake trainer, no real training)

1. An unapproved (proposed) train action never runs: the trainer is not called, no registry row.
   Also an L2 policy line for `action_train_model` does not auto-approve.
2. The corpus excludes unverified items and secret-pattern text, and dedupes by content hash; the split
   is stable under added data.
3. A better candidate is promoted, a worse one is rejected (and a `sql` candidate with a worse pass
   rate is rejected); the ledger prediction is resolved both ways.
4. Rollback restores the previous model row (status rolled_back on the newer one, lock hash of the older).
5. Budget and thread caps are enforced: threads > 2 or budget > cap refused; a trainer that outlives
   the budget is killed and the action fails (and the prediction is resolved lost).
6. Full audit trail as log events (proposed, export, start, trained, eval, gate, rollback).

Part 0 (separate commit): `self_plan_next` shows each open item once (repeated `do: ` / `carry out
decision: ` prefixes are stripped for grouping), and `self_work_done` on any copy closes the group.
Test uses the pattern observed live.

Existing tests stay unchanged; README / GUIDE tool tables match the registry.
