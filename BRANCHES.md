# Kore branch index (2027-01-01)

Purpose: keep every line of code findable. Homes: fileformat (format+SDKs), master-kore-engine (engine), main-Digital-Life-AI (brain), stable (release).
Column 'unique' = commits on that branch that are in none of the four homes. 0 = fully contained, safe to retire. >0 = holds code found nowhere else.
Each branch is also pinned by a tag archive/<name> pointing at the same commit, so deleting a branch never loses code.

| branch | head | date | unique | last commit |
|---|---|---|---|---|
| brain-actions | 9e1e60c7 | 2026-12-17 | 0 | kore-self: actions gap - propose, approve, sandboxed run, evaluate, le |
| brain-aru-writer | 821490f4 | 2026-12-16 | 0 | kore-self: ARU code writer (B1) - self_aru_write turns contradicted fa |
| brain-ask | 604b6dd3 | 2026-12-16 | 0 | merge main-Digital-Life-AI (verify/plan/research/seam) into brain-ask |
| brain-bayes-rl | 09888a90 | 2026-12-16 | 0 | kore-self: Bayesian beliefs (Beta posteriors, intervals, Bayes factors |
| brain-calib-fix | 66368517 | 2026-12-23 | 0 | merge main-Digital-Life-AI (comparison report) into calibration fix |
| brain-ci-enc-gate | 24a44cba | 2026-12-24 | 0 | kore-self: one authorize() choke point (gate_mcp) for MCP tools with e |
| brain-coverage | 26362233 | 2026-12-25 | 8 | docs: map the commit names after the rebase |
| brain-daily-loop | e741d7d9 | 2026-12-16 | 0 | merge main-Digital-Life-AI (self_ask_data) into brain-daily-loop |
| brain-engine-sync | 9a977f66 | 2026-12-11 | 0 | docs: engine sync P3.4: merge of main-Digital-Life-AI (conflicts and r |
| brain-engine-sync-2 | fb32de74 | 2026-12-13 | 0 | sync engine master-kore-engine 84074278 into the brain (workload round |
| brain-experts-v3 | ec0ad7d5 | 2026-12-18 | 4 | experts v3: results (negative: 0 runnable candidates, win rule not met |
| brain-h2h | fef3ec28 | 2026-12-23 | 2 | h2h: export test and DuckDB scorer with self-test |
| brain-kg | 32ba3222 | 2026-12-16 | 0 | kore-self: knowledge graph (versioned typed .kore kg_nodes/kg_edges) a |
| brain-l2-rank-proof | f6f15cc6 | 2026-12-21 | 0 | merge main-Digital-Life-AI (task models r2) into L2 stream B |
| brain-l2-signals | d753959c | 2026-12-21 | 0 | merge main-Digital-Life-AI (L2 stream B, task models r2) into L2 strea |
| brain-l31-real-train | 4886d7e1 | 2026-12-21 | 0 | selftrain: reasoner corpus, in-process task-model trainer, held-out ga |
| brain-l32-alias-learning | bec0ff19 | 2026-12-23 | 0 | L3.2: wire alias learning into refusals and the LLM bridge; merge main |
| brain-l33-aru-failures | 4b244ca8 | 2026-12-23 | 0 | L3.3: aru generation for failed actions and refused-then-corrected que |
| brain-l35-l36 | 254319aa | 2026-12-25 | 0 | Merge main into brain-l35-l36 |
| brain-learners | 57d269fc | 2026-12-16 | 0 | kore-self: non-LLM learners bake-off (L0-L5, LIF+STDP spiking model) a |
| brain-linux-build | 27a998d3 | 2026-12-25 | 3 | samples: commit CSV tables (ignored by the *.csv rule), force-added; L |
| brain-llm-bridge | 5944dfdf | 2026-12-21 | 0 | merge main-Digital-Life-AI (L2 streams A and B) into LLM bridge |
| brain-meaning | f3bf113c | 2026-12-17 | 0 | merge main-Digital-Life-AI (actions) into brain-meaning |
| brain-memory-safety | 0902cc62 | 2026-12-17 | 0 | kore-self: memory safety - quarantine on load failure, rotating backup |
| brain-planner-fix | 09cdc7ca | 2026-12-16 | 0 | merge main-Digital-Life-AI (brain proof doc) into brain-planner-fix |
| brain-query-fix | adcb917c | 2026-12-09 | 0 | kore-self: QF json results with paging on self_query/self_sql, no per- |
| brain-realdata-proof | f7c92ff6 | 2026-12-25 | 3 | Real-data proof: results (A, B, C), post-hoc diagnostics, contract tes |
| brain-reasoner | f0737505 | 2026-12-16 | 0 | merge main-Digital-Life-AI (LLM plan doc) into brain-reasoner |
| brain-recall-fix | c0d06c64 | 2026-12-25 | 0 | Real-data scripts: paths relative to the script, no local user paths |
| brain-recall-v2 | 48046422 | 2026-12-15 | 0 | kore-self: self_recall_v2 (BM25 + recency + importance over the log) a |
| brain-self-train | 192ce71a | 2026-12-18 | 0 | merge main-Digital-Life-AI (tiny LLM v2) into brain-self-train |
| brain-supervisor | baad38e8 | 2026-12-16 | 0 | watchbee: the brain's own supervisor (kore-self --watchbee, alias --su |
| brain-sync-canonical | 96af4b29 | 2026-12-25 | 0 | Cargo.lock for the format sync |
| brain-sync-engine2 | 9b9bb59d | 2026-12-25 | 0 | Sync engine race fix from master-kore-engine e5be82e4: verify=all refe |
| brain-sync3 | ae2722db | 2026-12-26 | 0 | Brain sync 3: engine master-kore-engine 1f6b45e9 (COUNT Int64, SUM/CAS |
| brain-sync4 | 78ef6a94 | 2026-12-27 | 4 | Engine sync 4b: kore-sql from master-kore-engine 2b71569c (SUM/AVG/ari |
| brain-task-models | e9188905 | 2026-12-17 | 0 | kore-self: Reasoner task models (B1 linker, B2 intent, B3 calibrator)  |
| brain-task-models-r2 | b8bdf8d3 | 2026-12-21 | 0 | merge main-Digital-Life-AI (independence checklist) into task models r |
| brain-ties-quoting | 4d596f12 | 2026-12-25 | 0 | Round 7: test totals after the merge; cause of the l32 failure is an e |
| brain-tinylm | b4b4a376 | 2026-12-17 | 0 | merge main-Digital-Life-AI into brain-tinylm |
| brain-tinylm-v2 | b502f100 | 2026-12-18 | 0 | kore-tinylm: v2 results (under-trained, 3.57M tokens): ppl vs baseline |
| brain-verify-plan | deb9b035 | 2026-12-16 | 0 | merge main-Digital-Life-AI (recall v2, round ledger) into brain-verify |
| brain-vsr | 790d2037 | 2026-12-23 | 3 | VSR: record results (no win) |
| brain-watchbee-detach | 3752a05a | 2026-12-17 | 0 | watchbee: self-detach by default, daemon mutual watch, adopt a running |
| brain-wrongfix | bfb442fd | 2026-12-25 | 0 | Blind set F5: repaired build 14 wrong of 171 answered (12 are ties); z |
| chore/repo-hygiene | 7ca892c7 | 2026-12-24 | 2 | chore: untrack venv, node_modules, .NET build output, generated output |
| ci/engine-e1-unmask | b314cb94 | 2026-12-24 | 0 | docs(engine): E1 proposed ci.yml (workflows permission blocked) |
| ci/sdk-jobs | 88beb922 | 2026-12-24 | 0 | kore-node: STR/BOOL are stored now; drop obsolete must-reject cases (t |
| day6-w3 | 542ba418 | 2026-12-09 | 0 | docs: Day6 result (all pre-registered criteria pass; numbers and limit |
| dependabot/cargo/arrow-array-59.2.0 | 0599c9b9 | 2026-08-17 | 1 | chore(deps): bump arrow-array from 59.0.0 to 59.2.0 |
| dependabot/cargo/arrow-schema-59.2.0 | 664307a9 | 2026-08-17 | 1 | chore(deps): bump arrow-schema from 59.0.0 to 59.2.0 |
| dependabot/cargo/libc-0.2.189 | 99e99f57 | 2026-08-17 | 1 | chore(deps): bump libc from 0.2.186 to 0.2.189 |
| dependabot/cargo/serde_json-1.0.151 | 988ac93c | 2026-08-17 | 1 | chore(deps): bump serde_json from 1.0.150 to 1.0.151 |
| dependabot/cargo/thiserror-2.0.19 | 1e1fd5ba | 2026-08-17 | 1 | chore(deps): bump thiserror from 2.0.18 to 2.0.20 |
| dependabot/github_actions/actions/setup-go-7 | 104834ef | 2026-08-08 | 1 | ci: bump actions/setup-go from 4 to 7 |
| dependabot/github_actions/actions/setup-java-5 | 4bf488fa | 2026-08-08 | 1 | ci: bump actions/setup-java from 4 to 5 |
| dependabot/github_actions/actions/setup-python-7 | b54ed989 | 2026-08-19 | 1 | ci: bump actions/setup-python from 5 to 7 |
| dependabot/github_actions/actions/upload-artifact-7 | 16f696d9 | 2026-08-08 | 1 | ci: bump actions/upload-artifact from 4 to 7 |
| dependabot/github_actions/docker/build-push-action-7 | 4f31e648 | 2026-08-08 | 1 | ci: bump docker/build-push-action from 5 to 7 |
| docs/deprecate-standalone-crate | 1b3328b8 | 2026-12-24 | 0 | Merge branch 'fileformat' into docs/deprecate-standalone-crate |
| docs/engine-e13-e5e6-spec | d11fad7d | 2026-12-24 | 0 | docs(engine): E13 gitignore + untrack list, E5/E6 failing-test spec, p |
| docs/engine-e2-honest-docs | 0040d3b1 | 2026-12-24 | 0 | docs(engine): E2 honest-docs banners + fix plan 2026-12-24 |
| docs/review-2026-12-24 | 31f12ed5 | 2026-12-24 | 0 | docs: KORE file format review 2026-12-24 |
| engine-agg-speed | 3ab49e8a | 2026-12-10 | 0 | docs+harness: AGG_SPEED results (A1, A2 PASS; numbers include the merg |
| engine-agg-v3 | b0ee272d | 2026-12-10 | 1 | perf(window): flat partitions, typed ROW_NUMBER, key-ordered partition |
| engine-asof-t1 | cbb50212 | 2026-12-16 | 0 | feat(sql): T1 ASOF JOIN (backward/forward, partition keys, LEFT) as a  |
| engine-bench-tpch | 3894759b | 2026-12-09 | 0 | bench: one-command KORE vs DuckDB scoreboard (TPC-H 22 + synthetic 9)  |
| engine-brain-needs | d77afae1 | 2026-12-10 | 0 | Merge commit 'f2ca6cd2' into engine-brain-needs |
| engine-codec-research | d8322485 | 2026-12-23 | 3 | codec research: results |
| engine-csv-p0 | 082153b3 | 2026-12-09 | 0 | Merge commit 'ed98ccc6' into engine-csv-p0 |
| engine-direction | 007e9e9b | 2026-12-12 | 0 | docs: pre-register KORE direction (self-checking, proof-carrying resul |
| engine-dquote-ident | 41b449be | 2026-12-11 | 0 | kore-sql: "x" is a quoted identifier (standard SQL / DuckDB); Spark re |
| engine-empty-parquet | 7c5048da | 2026-12-16 | 0 | fix(parquet): a 0-row Parquet file keeps its full schema (C1) |
| engine-evidence-p1 | 4554a4cb | 2026-12-15 | 0 | feat(sql): P1 proof-carrying results (SET evidence, EXPLAIN EVIDENCE,  |
| engine-ffi-session | a0a2675d | 2026-12-09 | 0 | feat(kore-ffi): typed Python KoreSession with every row; columnar quer |
| engine-fft-sql | ed670f41 | 2026-12-23 | 0 | kore-sql: FFT_MAG, DOMINANT_FREQ, SPECTRAL_ENERGY aggregates with in-t |
| engine-having-v5 | b2a4e5b9 | 2026-12-11 | 0 | perf(agg): push HAVING thresholds into typed aggregation; no-regressio |
| engine-iceberg-v1 | e0ababc4 | 2026-12-11 | 0 | feat(iceberg): read Apache Iceberg tables (format v1/v2) with position |
| engine-join-speed | a0d9d3d8 | 2026-12-09 | 0 | docs+harness: JOIN_SPEED results (J1, J2 PASS; numbers include the mer |
| engine-key-index | c7e2b272 | 2026-12-10 | 0 | feat: adaptive key index, KqlContext::lookup/lookup_text, optional S3  |
| engine-laws | 6ce4aee4 | 2026-12-10 | 0 | Merge remote-tracking branch 'origin/master-kore-engine' into engine-l |
| engine-mcp-check | 2177a13e | 2026-12-21 | 0 | kore-mcp: --root confinement, --http loopback+token, output cap, error |
| engine-page-index | 3431260b | 2026-12-12 | 0 | merge master 007e9e9b into engine-page-index |
| engine-prefix-fix | c00d6217 | 2026-12-09 | 0 | fix(kore-sql): a registered result's qualified columns bind to the new |
| engine-prefix-scan | b598fa27 | 2026-12-10 | 0 | docs(scoreboard): mark the busy-machine caveat as history of the 2026- |
| engine-pushdown | ece92def | 2026-12-09 | 0 | Merge commit 'abb66ff1' into engine-pushdown |
| engine-query-speed | 54cfda5d | 2026-12-09 | 0 | Merge remote-tracking branch 'origin/master-kore-engine' into engine-q |
| engine-recon-use | 151e88c7 | 2026-12-10 | 3 | docs: describe the test data generically |
| engine-recon-v2 | f1e3347f | 2026-12-10 | 0 | feat(fileindex): key-to-file index for many-object prefixes (build, .k |
| engine-regress-fix | 37a9045b | 2026-12-25 | 0 | fix(engine): grouped COUNT with no groups stays Int64; regression matr |
| engine-round3 | 84074278 | 2026-12-13 | 0 | bench(workload): round 3 BEFORE/AFTER results, guard and test totals |
| engine-round4 | f3d85b8e | 2026-12-13 | 0 | bench(workload): round 4 guard and full-suite results |
| engine-round5 | e13419d3 | 2026-12-13 | 0 | bench(workload): round 5 results, guard and full-suite totals |
| engine-round6 | 7f746411 | 2026-12-14 | 0 | bench(workload): round 6 results, guard and full-suite totals |
| engine-s3-read | 32ad2bdc | 2026-12-09 | 0 | feat(engine): read Parquet, CSV and .kore directly from object store / |
| engine-sf-coverage | 0830b3a5 | 2026-12-11 | 0 | feat(sql): warehouse dialect coverage (SF_COVERAGE): LATERAL subquerie |
| engine-sql-p0 | ed98ccc6 | 2026-12-09 | 0 | docs(sql): SQL_P0 results, references, suite counts, latency check |
| engine-sqlcov-v1 | 05ad33ab | 2026-12-12 | 1 | kore-sql: catalog.schema.table names, trailing comma before FROM, expr |
| engine-store-u32 | 981f6f0e | 2026-12-10 | 0 | Cargo.lock: entries for the format home's kore-store dependencies (zst |
| engine-sum-text-numeric | 2b71569c | 2026-12-27 | 0 | test(kore-sql): commit the SUM/AVG text oracle answers (.tsv; .txt is  |
| engine-synth-speed | 5bcf7897 | 2026-12-10 | 0 | Merge commit 'c7e2b272' into engine-synth-speed |
| engine-text-mem | 7b1a95ee | 2026-12-09 | 0 | docs+test: TEXT_MEM results (TM1-TM3 PASS, numbers); prefix_fix cell p |
| engine-text-storage | b56ac8a7 | 2026-12-09 | 2 | feat(text-storage): u32 dictionary codes, 50% dictionary rule for CSV  |
| engine-types | abb66ff1 | 2026-12-09 | 0 | fix(engine): keep CSV leading-zero codes and late text; decode Parquet |
| engine-verify-race | e5be82e4 | 2026-12-25 | 0 | verify: fast-path switches are per query, never process-wide, in the r |
| engine-verify-s1 | 0fc240b3 | 2026-12-14 | 0 | feat(sql): S1 self-checking mode (SET verify), reference-path compare |
| engine-window-v1 | 95a5f7be | 2026-12-12 | 0 | merge master 3431260b (page-index) into engine-window-v1 |
| engine-workload-bench | 5e4915c1 | 2026-12-12 | 0 | bench(workload): Q9 supplementary result, guard and test totals |
| engine-zone-maps | deb939c5 | 2026-12-09 | 0 | Merge remote-tracking branch 'origin/master-kore-engine' into engine-z |
| feat/canonical-kore3 | ed6fee7e | 2026-12-24 | 0 | conformance runner: build kore-store with zstd so canonical fixtures d |
| feat/hkore-zstd-viewer | b9326a61 | 2026-12-24 | 3 | feat(viewer): offline header-only viewer for any KORE envelope file, p |
| feat/python-native-wheels | f439b67a | 2026-12-24 | 0 | ci: document that publish-pypi builds the pure-Python wheel only |
| feat/sdk-canonical | 7c3a3660 | 2026-12-26 | 0 | tests: viewer golden entry for the new Python-written SDK fixture (CI  |
| feature-0808 | 60a52317 | 2026-08-10 | 0 | feat: string columns + null support in write_file/read_file |
| feature-arun-081726 | bf8df6ca | 2026-08-18 | 0 | test: 1 BILLION rows stress test PASSED + 10M x 30 col benchmark + rea |
| fileformat | 1c8bca64 | 2027-01-01 | 0 | chore: auto-bump 1.9.0 → 1.9.1 [skip ci] |
| fix/ffi-hardening | c77090b3 | 2026-12-24 | 0 | kore-ffi: catch_unwind on every export, regenerate kore.h from exports |
| fix/honesty-versions-ci | f30ab28c | 2026-12-24 | 0 | Honest descriptions, version drift fixes and loud publish pipelines |
| fix/macos-wheels-and-upgrade-hint | 9af9169a | 2026-12-26 | 3 | docs: old-reader behaviour on kore-3 files, README section 'Reading fi |
| fix/preview-default-off | 30982027 | 2026-12-24 | 0 | kore-python: preview rows off by default, loud layout rejection, heade |
| fix/pypi-native-fallback | 0a2067e9 | 2026-12-24 | 0 | fix(python): pure-Python fallback when native kore-ffi library is miss |
| fix/sdk-loud-failure | 9206e347 | 2026-12-24 | 7 | csharp sdk: write List<T> columns, throw on unsupported columns, typed |
| format-sync-w3 | afc5b7cc | 2026-12-07 | 0 | format: project rule (one home for the format, layers, old files) and  |
| format-u32-codes | abb2697d | 2026-12-10 | 0 | kore-store: u32 dictionary codes in memory (kore-core from master), sa |
| format-u32-v2 | db900e5e | 2026-12-11 | 0 | docs/U32_CODES.md: other crates (minimal u32 edits, C ABI unchanged) a |
| gate-all | bf013c4e | 2026-10-13 | 9 | gate: wire all switches |
| gate-p1-agg | 883caf26 | 2026-10-13 | 6 | gate: wire branch switches |
| gate-p1-join | 657eab10 | 2026-10-13 | 6 | gate: wire branch switches |
| gate-p1-plan | b18670ee | 2026-10-13 | 6 | gate: wire branch switches |
| gh-pages | e89640d0 | 2026-06-30 | 0 | perf: Massive performance + format improvements across all layers |
| idea-w3 | e9c11f01 | 2026-12-07 | 0 | docs: Day5 fast run result (F1-F5 pass; 12 files in 12 min; observatio |
| l1-family-feedback-w3 | 76f0bae7 | 2026-12-08 | 0 | kore-self: L1 opt-in family feedback (key live_family_feedback, defaul |
| live-batch-w3 | e4e455c9 | 2026-12-09 | 0 | kore-self: LB batched commits in the live loop (key live_batch_commit, |
| live-w1 | f9f6a12c | 2026-11-13 | 0 | docs: live Week 2: conditional sign rule neg-unless (refund rows q9, q |
| live-w2 | d5dac2fc | 2026-11-14 | 0 | live Week 2: rule form sum-if behind live_sum_if (default off): a sum  |
| log-quick-w3 | fb26cf54 | 2026-12-08 | 0 | LQt: in-process open and commit timing example and result (numbers onl |
| m3b-prereg | df4b90dc | 2026-11-12 | 3 | M3b prereg: note reused 20%-label tuning for S8/S9 and the ORDER BY fi |
| main-Digital-Life-AI | b52197c9 | 2026-12-31 | 0 | fix(brain): recall r5 supersession for free notes, word values, explic |
| master-kore-engine | ab0964f4 | 2026-12-31 | 0 | fix(engine): >15-digit SUM/AVG ordering by value; two text-numeric col |
| old/ci-workflow-merge | e89640d0 | 2026-06-30 | 0 | perf: Massive performance + format improvements across all layers |
| old/clippy | e89640d0 | 2026-06-30 | 0 | perf: Massive performance + format improvements across all layers |
| old/digital-life | 3316528a | 2026-08-08 | 0 | feat: LoadShard — workers read own data from S3/disk (100K-node scal |
| old/kore-infinity | dd6cab89 | 2026-05-26 | 428 | fix: add required toolchain input to dtolnay/rust-toolchain@stable |
| old/phase2-acid-implementation | 155a579a | 2026-08-08 | 0 | docs: add DEPLOYMENT_GUIDE.md — step-by-step release process for all |
| old/v0.1.0 | 155a579a | 2026-08-08 | 0 | docs: add DEPLOYMENT_GUIDE.md — step-by-step release process for all |
| old/v1.1.0 | e89640d0 | 2026-06-30 | 0 | perf: Massive performance + format improvements across all layers |
| old/v1.1.6 | e89640d0 | 2026-06-30 | 0 | perf: Massive performance + format improvements across all layers |
| origin |  |  |  |  |
| p3-compact | 7a9888f0 | 2026-10-15 | 1 | kore-sql: lazy compact column side cache (prototype) for scan kernels, |
| perf/arrow-mmap-write | b5e0703b | 2026-12-24 | 4 | fix(python): from_arrow keeps null strings as nulls (was written as th |
| perf/borrowed-strings | 055b2ac5 | 2026-12-26 | 3 | docs(speed): round 4 results |
| perf/kore3-rust-speed | dc975e35 | 2026-12-24 | 0 | test: raw packed kore-3 conformance fixtures, correct reader expectati |
| perf/python-fallback | 0776e098 | 2026-12-24 | 0 | perf(python): python-1 column pruning, in-memory payload, threaded zli |
| perf/python-native-path | 301b3e50 | 2026-12-24 | 0 | tests: commit native_edge fixture (ignored by *.kore rule) |
| perf/round5 | 48a6e2c8 | 2026-12-26 | 0 | docs(speed): round 5 results |
| pulse-design | 7bf01a58 | 2026-11-11 | 2 | Health pulse design: KORE-only storage (pulse and scheduler health tab |
| release/1.8.x-upgrade-hint | 57069320 | 2026-12-26 | 1 | fix(python): clear upgrade error for files written by KORE >= 1.9.0 (l |
| s1-diag | ce494ac9 | 2026-11-12 | 1 | S1 diagnosis on tuning seeds 101..120: exploration cost of forced bloc |
| scratch-dl-latest-store | 5ec75ebe | 2026-11-04 | 1 | bench: OLD vs LATEST kore-store on the versioned log (formats 1 and 3) |
| scratch-dl-on-fileformat | 5c23aca4 | 2026-10-31 | 2 | docs: fileformat vs old store comparison, results |
| self-kore-fmt2 | 3268cc32 | 2026-11-01 | 2 | versioned: round-2 step 2: cheaper no-op ingest and decode, final benc |
| senses-design | 5336dbd0 | 2026-11-13 | 1 | docs: senses design (talk, listen, see), design only: local, off by de |
| senses-t1 | 93856ebc | 2026-11-13 | 4 | senses T1: no double period between a question text and its row values |
| speed-check-w3 | 33167a0f | 2026-12-09 | 0 | kore-self: S3 faster file check behind live_parallel_check (default of |
| speed-commit-w3 | 1473cdac | 2026-12-09 | 0 | S1: commit phase timers (feature commit-phase-timing, default off), ba |
| spill-ops | ccccb1a9 | 2026-10-03 | 1 | kore-sql: memory budget with spilling ORDER BY, grace-hash GROUP BY an |
| stable | 1c8bca64 | 2027-01-01 | 0 | chore: auto-bump 1.9.0 → 1.9.1 [skip ci] |
| stable-pre-fe38e0e | 8776a319 | 2026-12-25 | 0 | chore: auto-bump 1.8.21 → 1.9.0 [skip ci] |
| test/conformance-v2 | 2ece893b | 2026-12-24 | 3 | tests: commit fixtures (ignored by *.kore rule); force-added |
| wip/old-dl-latest-store | 5e1d4043 | 2026-12-17 | 2 | wip: save old uncommitted work from worktree dl-latest-store |
| wip/old-ff-b0 | 6b1535c3 | 2026-12-17 | 1 | wip: save old uncommitted work from worktree ff-b0 |
| wip/old-ff2-dl | ca76b717 | 2026-12-17 | 1 | wip: save old uncommitted work from worktree ff2-dl |
| wip/old-ffi-a98 | cddf04a8 | 2026-12-17 | 1 | wip: save old uncommitted work from worktree ffi-a98 |
| wip/old-ffi-dla98 | 39fe58a8 | 2026-12-17 | 1 | wip: save old uncommitted work from worktree ffi-dla98 |
| wip/old-ffi-dlnew | 972880c2 | 2026-12-17 | 1 | wip: save old uncommitted work from worktree ffi-dlnew |
| wip/old-gate-p1-agg | 4e5d41ec | 2026-12-17 | 7 | wip: save old uncommitted work from worktree gate-p1-agg |
| wip/old-gate-p1-join | 760def8e | 2026-12-17 | 7 | wip: save old uncommitted work from worktree gate-p1-join |
| wip/old-gate-p1-plan | 4091470d | 2026-12-17 | 7 | wip: save old uncommitted work from worktree gate-p1-plan |
| wip/old-kore_release | 29f0102a | 2026-08-08 | 429 | fix: PyPI workflow — PYPI_AUG token + pure-Python setuptools (no mat |
| wip/old-scratch-dlff | 08782270 | 2026-12-17 | 3 | wip: save old uncommitted work from worktree scratch-dlff |
| wip/old-self-llm | 744efba1 | 2026-12-17 | 1 | wip: save old uncommitted work from worktree self-llm |
