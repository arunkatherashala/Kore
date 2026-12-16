# Knowledge graph and world model (pre-registered)

Pre-registered before any code. Results are appended at the end after the exit tests ran.

## Storage (KORE only)

Two typed tables, append-only and versioned, under `<owner>/kg/`:

- `kg_nodes(node_id, kind, name, attrs, first_seen, last_seen, source_event)`
- `kg_edges(src, rel, dst, weight, confidence, evidence_event, valid_from, valid_to)`

Each KG version `N` is one pair of KORE files `vNNNNNN_nodes.kore` / `vNNNNNN_edges.kore` holding only the rows
that version added, plus one row in `kg/versions.kore` (version, recorded_at, log_version, nodes_added,
edges_added). The manifest row is written last, so a version exists only once its rows are on disk. The graph
`AS OF` version `N` is the union of versions `1..=N`. A build that adds nothing creates no version.
The engine's versioned log format is not changed: the KG lives next to it and cites its events.

`node_id` is `<kind>:<name>`. Kinds: crate, file, query_shape, fix, switch, test, benchmark_result, rule, fact,
decision, round, prediction. Relations: changes, speeds_up (weight = speed-up ratio), slows_down, breaks,
fixes, depends_on, measured_by, predicted, contradicts, supersedes, cites. An edge is unique per
`(src, rel, dst, evidence_event)`. Every edge's `evidence_event` must exist in the owner's versioned log when
the edge is written (checked, like `revision_causes`); `valid_from` is the event's `occurred_at`.

## Builders (deterministic)

`self_kg_build` reads, in a fixed order: the commit summary file (optional `git_log`, a path inside the owner
dir), loop facts (`loop_facts.kore`), the round ledger (predictions in the log), vpr claims (`vpr_claims.kore`)
and decision events of the log (the recall corpus). Commit lines become `note` events (source `kg_git`,
content-addressed, so re-adding is a no-op). Commit file format, one record per line:

```
commit <id> <YYYY-MM-DD> <subject>
file <path> <crate>
switch <name>
test <name> fail|fixed
bench <name> <ratio new/old time>
```

A commit is a `fix` node: `fix changes file`, `fix changes crate`, `fix changes switch`, `file depends_on
crate`, `fix breaks test` (fail), `fix fixes test` (fixed), `fix speeds_up benchmark_result` (ratio < 0.95,
weight 1/ratio), `fix slows_down benchmark_result` (ratio > 1.05).

## Tools

`self_kg_build`, `self_kg_query {sql, as_of_version?}` (read-only guard of the versioned SQL),
`self_kg_neighbors {node, rel?, depth <= 3}`, `self_kg_path {from, to}` (shortest undirected path with the
evidence of each edge), `self_world_predict {change: {crate|file|switch}, round?, top_k?}`.

## World model

For a change to component X: let F = fixes with `changes X` (n = |F|). For each target Y (test or benchmark)
and each effect rel r in {breaks, speeds_up, slows_down}: k = fixes in F with `r Y`;
`p_X(Y) = c * (k + 0.5) / (n + 1)` where c is the mean confidence of the cited edges (Jeffreys-style
smoothing). Only targets with k >= 1 are listed (no invention). For several changed components the
probabilities are combined by noisy-OR, assuming independent causes: `P(Y) = 1 - prod_X (1 - p_X(Y))`.
A file with no history of its own falls back to its crate. Every listed item cites its evidence events and is
recorded in the round ledger (model `round_ledger`, question `round:<round>:<target>`, probs [p, 1-p]), so
`self_round_outcome` / `self_round_score` can score it. No support at all: status `insufficient evidence`,
nothing recorded.

## Exit tests (temp homes, synthetic seeded history)

Generator: 8 crates, 12 tests (each depends on 1-2 crates; skewed popularity), 4 benchmarks; 40 commits each
changing 1-2 crates (skewed); a change to a dependency breaks the test with p = 0.7, plus 3% noise breaks.
Commits 1-30 train, 31-40 held out. Seeds 1..5.

- (i) a second `self_kg_build` adds 0 nodes and 0 edges.
- (ii) every edge's `evidence_event` exists in the log.
- (iii) neighbors / path return the expected answers on a hand-built 3-commit graph.
- (iv) held-out commits with >= 1 broken test: recall@3 = |top3 ∩ broken| / min(|broken|, 3), averaged;
  the world model must reach mean >= 0.6 over 5 seeds and beat the frequency baseline (top-3 tests by
  training break count, ignoring the change). Both numbers reported with a 95% CI (t, 4 df).
- (v) a component never seen returns `insufficient evidence` and records nothing.
- (vi) `self_kg_query` with `as_of_version` = 1 after a second build returns the version-1 counts.

## Results (2026-12-16, `cargo test --release -p kore-self kg_exit -- --nocapture`)

- (i) second build: 0 nodes, 0 edges added, no new version (hand graph and all 5 seeds).
- (ii) every edge's `evidence_event` exists in the log (hand graph and all 5 seeds).
- (iii) hand cases pass: neighbors of `fix:a1` (depth 1, and `rel = breaks`), of `crate:kore-sql` (depth 2);
  path `test:t_scan -> benchmark_result:q1` = 2 hops via `fix:a2` (speeds_up, weight 2); no path to `crate:kore-sql`.
- (iv) held-out recall@3 over seeds 1..5: world model 0.890 ± 0.136 (per seed 1.00, 0.92, 0.85, 0.96, 0.72);
  frequency baseline 0.287 ± 0.164. Pass (>= 0.6 and better than the baseline).
- (v) `crate:kore-gpu` returns `insufficient evidence`; the log version is unchanged (nothing recorded).
- (vi) after a second build, `as_of_version = 1` returns 6 nodes / 9 edges (version 1 counts); latest 11 nodes.
