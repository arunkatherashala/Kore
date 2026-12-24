# KORE Engine — deep audit + prioritized fix plan

Date: 2026-12-24. Branch `master-kore-engine` @ `ed670f4` (2026-12-23),
669 files, 129,873 LOC Rust, 91 workspace crates (+2 non-member dirs).
Private, read-only, text-only audit. No code run/built/tested (no Rust
toolchain on this machine); wrong-answer findings are code-path deductions,
each phrased to become a failing test first. Private dataset details and
personal-data fixtures were not opened/quoted — existence only.

## Status (updated 2026-12-24)

- **E2 honest docs: done** — PR #24 merged (`0dfb34b`): retracted-number
  banners on the 8 un-bannered docs, this plan committed.
- **E1 CI: proposed, blocked** — PR #25 merged (`3c3a07d`) with
  `docs/reviews/E1-CI-PROPOSED.md`; the `ci.yml` change itself could
  not be pushed (the GitHub App lacks Workflows permission, 403).
  Until that permission is granted, this branch still has no CI and
  merges land with 0 checks.
- **E13 hygiene: .gitignore done, untrack pending** — ignore rules for
  parquet data/logs/build outputs/results landed with fixture
  negations; tracked heavy files are inventoried with exact
  `git rm --cached` commands in `docs/reviews/E13-UNTRACK-LIST.md`,
  to run on a machine with a real checkout.
- **E5/E6 silent-wrong-answer fixes: spec done, code pending** —
  pre-registered failing-test cases D1–D8 / J1–J6 in
  `docs/reviews/PR_ENGINE_E5_E6.md`, ready to implement test-first
  where a Rust toolchain is available.
- Everything else (E3–E4, E7–E12, E14–E18): not started.

## Verdict in one line

The single-node SQL core is serious and its honesty correction is real; the
Engine's risks are (1) silent wrong answers at the edges (distributed merge,
overflow, double-as-decimal, coercion), (2) claims the code can't defend
(SIMD/GPU/Spark-parity/enterprise, retracted numbers still in 8+ docs and a
CI-run benchmark), and (3) no CI on this branch at all — tests/lint/benchmark
steps are masked with `|| true` even where CI does run.

## What is genuinely strong (protect this)

- kore-sql 51,687 LOC: hand-written parser/binder/executor, hash/sort-merge/
  broadcast/semi/anti/ASOF/band joins, fused parallel aggregation, window
  functions (peers/GROUPS/interval RANGE done properly), recursive CTEs,
  decorrelated subqueries, DML, PIVOT. NULL three-valued logic, IN/NOT IN
  with NULL, join NULL keys, agg NULL-skipping are deliberate and mostly
  right. Static bind check rejects unknown columns.
- Differential/oracle testing culture: 1,405 test attributes, SQLite-oracle
  fuzzing, switch-differential testing, ~15+ silent wrong-answer bugs found
  and fixed historically.
- `SET verify` self-checking + proof-carrying evidence records with replay
  and pre-registered exit criteria — a real differentiator, with limits
  below (H3).
- Honest benchmark harness (`benchmarks/tpch_honest`, `tpcds_honest`): live
  Spark local + DuckDB, same SQL/data, answer comparison, caveats stated.
  Fair claim, quote exactly: level with DuckDB TPC-H SF1/SF3, ~2.2x slower
  TPC-DS SF1, much faster than Spark local, nothing beyond SF3/in-memory/
  single-node.
- Parquet/Iceberg/S3 scan stack with pushdown/pruning (real Avro manifests).
- Panic/unsafe surface is small: kore-sql 93 unwrap/~7 expect/0 panic in
  library paths, unsafe ~0 in sql/coord, 1 mmap in store, 7 justified in
  join. Better than typical.

## Correctness risks (severity order)

### H1. Distributed layer silently returns partial/wrong results — kore-distributed/src/lib.rs
Worker errors swallowed (`.ok()` :185,:222; `filter_map(|r| r.ok())` :251) —
a failed partition yields a plausible partial answer. AVG merge is
unweighted (`AVG(a)` over per-worker averages, :402-415); COUNT DISTINCT /
SUM(DISTINCT) re-aggregated over partials; `SUM(x)+1`-style projections
mis-merged; LIMIT/HAVING applied per-partition then merged (top-k wrong);
classification by substring matching; empty input returns schema-less block.
kore-coord's exec.rs propagates errors properly by contrast (but also
returns schema-less empty blocks, exec.rs:145,244).
Fix: propagate worker errors; whitelist provably mergeable shapes
(SUM/COUNT/MIN/MAX, SUM+COUNT pairs for AVG), reject the rest loudly;
LIMIT/HAVING post-merge only.

### H2. Sort-merge join matches NULLs, all floats, cross-type keys
`JoinKey::from(Float)` -> `JoinKey::Null` (kore-core/src/types.rs:222),
`compare_join_keys(Null,Null)=Equal`, cross-type pairs fall through to Equal
(:240). So NULL joins NULL, every float key joins every other, Int 1 joins
Str 'x' via kore-join SortMergeJoin (public API; kore-sql itself doesn't
call it — its hash join has a correct key fn). Hash-join key collisions:
non-integral floats key as `Str("float#1.5")` colliding with a genuine
string key; integral floats >=9e15 won't match equal BIGINT; NaN never
matches in join but `NaN=NaN` is true in predicates — join vs WHERE
disagree. Array/Map keys stringify via `{:?}` and can collide with text.
Fix: total typed JoinKey (float bits, NaN canonicalised) or error on
unsupported key types; never Equal across types; fix or delete
SortMergeJoin; one canonical equality shared by predicate/group/distinct/join.

### H3. Verify/evidence prove less than the name suggests
Verify proves fast paths agree with the same engine with 93 switches off
(selfcheck.rs, testing.rs:1184). Shared-semantics bugs pass: same parser,
binder, desugar, scalar lib, coercion, general executor, storage decoding,
all of kore-coord scan/pushdown. Reference-path failure returns the fast
answer unchecked (selfcheck.rs:220-226), default off, sampling opt-in.
Comparison lenient: column names/types not compared, 1e-9 tolerance,
LIMIT-without-ORDER-BY compares shape only. Switches are 104 process-wide
AtomicBools — concurrent unverified queries run under reference switches;
evidence records whatever global state it reads.
Evidence is a reproducibility record, not a proof: FNV-1a/splitmix hash
(non-cryptographic, forgeable, no signature), floats at 13 significant
digits, Int/Float conflated, column names/types excluded, ORDER BY ties
nondeterministic. Input detection is lexical word-matching (table name in a
string literal counts; CTE shadowing records wrong table). Content-hash
cache keyed by (name, Arc address, row count) — address reuse can resurrect
a stale hash. Replay rejects semantic switches, doesn't restore session
settings, records verify mode label not outcome.
Fix: market as "fast-path differential checking"; add external-oracle
(DuckDB/SQLite) differential tests for shared semantics; reference-error =
query error in `all` mode; signed evidence (HMAC/Ed25519) + crypto hash +
exact float encoding + names/types; plan-based input resolution; Weak-keyed
hash cache like laws module.

### H4. Overflow wraps silently; DECIMAL is double — money-grade risk
Integer + - * use wrapping_* (executor.rs:6663-6665); int SUM wraps in >=4
places (aggs.rs:183, typedagg.rs:199, window.rs, rollup.rs:133).
`9223372036854775807 + 1` -> negative, silently. DECIMAL(p,s) is rounded
f64 (scalar.rs:140-152); literal-only folding makes `0.1+0.2=0.3` but
column arithmetic is binary float. AVG naive sum/n (overflow to inf,
cancellation); no Kahan/pairwise; float SUM order depends on chunking —
not bit-reproducible. Int64 >2^53 equality vs Float/String goes through f64
(`9007199254740993 = 9007199254740992.0` true) while GROUP BY/DISTINCT/JOIN
treat them distinct.
Fix: checked arithmetic with error (or i128 SUM), real decimal (i128
unscaled + scale) at minimum for CAST/SUM, compensated summation, exact
int-vs-float comparison.

### H5. Silent coercion/dropping in core evaluator
`eval_expr` is infallible (executor.rs:6190); unhandled -> NULL/false.
String<->number comparisons parse as f64, non-numeric -> NULL not error;
equality non-transitive (`'01'=1`, `'1.0'=1`, `'01'<>'1.0'`); `true=1`;
parse_f64 accepts 'inf'/'nan'/'1e999'. SUM/AVG silently drop non-numeric
strings (`SUM(1,'a')=1.0`, AVG denominator excludes dropped rows,
aggs.rs:176-188). CAST failures -> NULL always; `CAST(300 AS TINYINT)`=44;
`CAST(NaN AS INT)`=0. Div/mod by zero -> NULL (defensible, undocumented).
EXISTS out of context = false; unknown UDF = NULL. Result column type is
data-dependent (general.rs:178-201): CASE/UNION schema changes with data.
Fix: pick a dialect contract (Spark-ANSI-like: error on bad cast/coercion),
enforce in one place; fallible eval or audit every NULL fallback;
schema-typed CASE/UNION.

### H6. Parallel filter loses scalar errors — executor.rs:4813-4819
At >=100k rows WHERE runs on rayon; scalar errors are thread-local and
`take_error()` runs on main thread — worker errors vanish, rows filter as
false/NULL. Projection path fixed this (par_eval_rows collects per-chunk
errors); filter path didn't. Audit 153 parallel sites.
Fix: per-chunk error collection + >=100k-row error test.

### Medium batch
NaN semantics path-dependent (predicate true, IN UNKNOWN, join never,
agg greatest/ignored/arbitrary; non-total-order comparator
executor.rs:7950). Dates as strings: length+byte[4]=='-' heuristic, '2024'
-> Jan 1, Z stripped without conversion, offsets -> NULL, no timezone type.
Window RANGE frames convert keys to f64 (precision loss >2^53). Legacy
MERGE behind switch: Bool/StrDict keys never match, cross-type SET silent
no-op, inserted StrDict code 0 — delete legacy path. kore-parallel public
but wrong (missing column agg = 0/±inf, NULL merged with '', float keys
rounded). kore-store decoders infallible: truncated data decodes shorter
silently; uniform truncation can pass. Data laws DOUBLE thresholds read as
hundredths (100x rewrites) — needs explicit opt-in. Verify eligibility
lexical (CURDATE etc. not in NONDET list -> false mismatches).

### Low batch
44 `lock().unwrap()` vs 22 poison-tolerant (panic cascades).
apply_decimal_display unclamped scale = OOM vector (executor.rs:10224).
~152 `unwrap_or_default` in executor.rs — targeted planner/join review.

## Claims vs code

- Retracted numbers ("339x/365x/500x Spark", "400x TPC-DS", YCSB, Kafka)
  still un-bannered in 8 docs: ADVANCED_GUIDE.md, DOCUMENTATION.md,
  EXECUTE_RELEASE_NOW.md (incl. "2,288x"), USER_GUIDE.md,
  SHIPPING_READINESS_REPORT.md, RELEASE_CHECKLIST.md,
  WEEK_1_FOUNDATION_SUMMARY.md, RELEASE_v1_0_0.md. Bannered but present in
  5 more. README correction itself is honest.
- SIMD: zero intrinsics tree-wide (core::arch/_mm256/wide/target_feature =
  0 files), no target-cpu config so AVX2/512 cannot even be emitted by
  default builds. kore-simd (338 LOC) is scalar chunks_exact(8) after a
  collect() copy; kore-vectorized is scalar batch + Rayon. Batching is
  real; "SIMD kernels/AVX" is not.
- Spark parity: contradicted. Coordinator holds whole tables
  (HashMap<String,DataBlock>), 3 dispatch shapes, DAG executor zero callers
  with AQE no-ops and a shuffle-join that would miss cross-partition
  matches if called, 5 cluster implementations, all tests localhost
  127.0.0.1. README itself says distributed "not part of this verification"
  and "does not replace Spark" — contradicting its own parity line.
- GPU: cuda feature is empty (`# reserved`), default CPU fallback, one
  optional wgpu filter+sum kernel; gpu_group_by falls back to CPU on both
  backends; kernels.rs is CPU loops with GPU names; not wired into SQL.
  "50-500x" claims contradicted.
- Enterprise: planning doc (Q1 2027) + mock auth presented as complete.
  kore-security is token map + TLS config struct; LDAP stub with mock
  credentials (kore-api/src/auth.rs:115-145); login route issues JWT on
  username alone (password not checked on that route); coordinator auth
  opt-in, off by default; worker/api bind 0.0.0.0. Security fix needed
  before any networked deployment claim.
- README stale: "75 crates" (actual 91), kore-self/kore-orc advertised but
  absent on this branch (quick-start cannot work), 37 vs 84+ MCP tools in
  same file.
- Benchmark artifacts stale: honest results dir = 4 files all 2026-10-02
  (SF1 shows KORE slower on 7/22 then); headline tables exist only as
  markdown; nothing newer than Oct while HEAD is Dec — current-code
  performance unmeasured in-repo. Best-of-N, Spark cache reuse possible.
- Two dishonest harnesses remain: kore-tpch (1,604 LOC, SPARK_NUMBERS
  constants, simplified queries, no answer check, prints "Avg speedup";
  stderr warning discarded by CI grep) and kore-benchmark (863 LOC, all
  three engines simulated with hard-coded times + sleep(), TPC-DS Spark =
  kore*400, committed results JSON contains the constants as measurements,
  a test asserts speedup>400 against itself).

## Structure

91 workspace members, 93 kore-* dirs (kore-grpc, kore-sdks not members —
dead weight). Top 3 crates = 58% of LOC (kore-sql 51,687 / kore-store
14,448 / kore-coord 9,013). 53/91 crates have zero dependents (23,018 LOC,
18%): 12 legit entrypoints (binaries/cdylibs, 10,902 LOC) + 41 true library
orphans (12,116 LOC): automl, autonomy, causality, codegen, compress,
connect, continual-learning, deploy, distml, dml, explainability, finetune,
flight, gnn, graph, hdfs, knowledge-graph, llm, logic, meta-learning, ml,
mlops, multimodal, mv, neurosymbolic, node, optimize, privacy, prune, qa,
quantum, rag, rl, rm, sdk, shuffle-store, sql-v2, streaming, subquery,
timeseries, vectors. Several "features" (DML, subqueries, optimizer,
codegen, pruning, MV) exist only as orphans while kore-sql reimplements
them internally.
Duplicates: cluster x5 (+rm, grpc), optimizer x4+, window x2 (kore-window
914 + kore-sql/src/window.rs 1,911), spill x2, join x5, ML x4 (RandomForest
+LogReg twice), streaming x3, cache/catalog, Arrow/Flight lookalikes
(kore-flight hand-rolled, not Arrow Flight protocol), Python bindings x2 +
SDK codegen x2, benchmarks x4, exec kernels x6.
Simulations/stubs: kore-kafka (fabricates batches, discards producer JSON),
kore-streaming (TODO read_batch, exactly-once claim, test asserts hand-set
counters), kore-llm (zero weights, random logits), kore-quantum (ignores
circuit, constant 0.95), 13 tiny Phase 5-8 stubs 14-36 LOC each (SHAP =
vec![0.1;10], privacy noise = identity, logic query always true...).
kore-sql monolith: executor.rs 10,455 LOC (32% of src). Split candidates:
frontend (lexer/parser/ast 3,287), executor internal (dispatch/DDL vs join
vs agg vs decorrelation), window merge, functions crate (~2,300), spill
fold-in, verification tooling feature-gate, testing.rs cfg(test).
Cut estimate: tier1 simulations/fake benchmarks ~3,800 LOC + tier2 orphan
duplicates ~10,600 = ~14,400 LOC / 43 crates zero functional loss; ~16-18k
with tier3 rewiring. Workspace 91 -> ~45 crates.

## CI / license / version / hygiene / divergence

- CI never runs on master-kore-engine (ci.yml branches [master, main], no
  workflow_dispatch). Even where it runs: test step masked
  (`cargo test 13 crates | grep ... || true`), TPC-H step masked and greps
  "Avg speedup" from the retracted harness, lint can never fail (fmt/clippy
  non-blocking, no -D warnings). Only hard gates: workspace release build +
  Python smoke. Tests cover 13/91 crates; kore-store/kore-ffi/parquet/
  delta/iceberg/coord absent. SDK coverage Python-only partial; no
  Java/Go/Node/Ruby/PHP/.NET setup. No audit/deny/MSRV/docs/conformance.
- Publish workflows broken: publish-crates.yml cd's into nonexistent
  `kore/`, continue-on-error masks all 35 matrix publishes, parallel
  interdependent crates with sleep 5, token as CLI arg, 35/91 crates.
  publish-pypi builds root pyproject (kore-engine 1.0.0) no native bundling.
  release-v1.8.0 hard-coded incl. retracted speedup claim.
- License: four answers, no LICENSE file anywhere (docs link to it).
  README MIT; workspace Cargo Apache-2.0 inherited by 0/93 crates; root
  pyproject Apache-2.0; kore-python classifier MIT; RELEASE_v1_8_0 dual
  Apache-2.0/BUSL-1.1. Adoption/legal blocker.
- Version: VERSION 1.8.0, workspace 3.0.0 (inherited by 21), 69 crates
  1.0.0, kore-api/sdks 2.0.0, kore-store 1.6.0, Python 1.0.0/1.8.0/0.1.0.
  publish verify expects 1.8.0 which no crate declares.
- Hygiene: tpch_1m.parquet 29 MB at root = 78% of tree (.gitignore misses
  *.parquet, *.log, binaries). 32 force-added .kore fixtures contradicting
  ignore rules with no negations. Committed logs/results (53 files),
  duplicate results JSON in src/. 38 root files, 22 markdown, overlapping
  contradictory release docs. Private-dataset specifics in ~22 files —
  scrub review before any external sharing. Personal-data-shaped fixtures
  present — confirm synthetic before showing branch.
- Divergence from fileformat @36ae3ff (tree diff): kore-store IDENTICAL,
  kore-core IDENTICAL — shared storage core has not drifted. kore-sql:
  engine ahead by ~51.5k lines (fileformat has almost none of it).
  kore-ffi differs (12 files), kore-python differs (19 files; engine copy
  still 1.8.0-era, PR20 fallback marker KORE_FFI_LIB absent here). So the
  divergence risk is concentrated in ffi/python packaging, not the format
  core — good news, and the fix is one shared versioned core + regular
  merges before it drifts.

## Prioritized fix table

| # | Fix | Risk | Who |
|---|-----|------|-----|
| E1 | CI on this branch + unmask tests/lint, drop kore-tpch from CI, add kore-store/coord/ffi to test set | Low (YAML), high value | Rumi here (text) + CI verifies |
| E2 | Honest docs sweep: banner/delete retracted numbers in 8 docs, SIMD->vectorized batching, drop Spark-parity/GPU/enterprise-complete claims, fix README crate count/kore-self | Low | Rumi here |
| E3 | License decision + LICENSE file + per-crate license.workspace; version unification (one number, inherited) | Low, needs his decision (MIT vs Apache vs dual) | Rumi here after decision |
| E4 | Delete kore-benchmark + simulated/stub crates (tier1 ~3,800 LOC), kore-grpc/kore-sdks non-members | Low (zero dependents) | His machine (cargo check) or CI |
| E5 | Distributed fail-loud (H1): propagate errors, whitelist mergeable, reject rest | High (users' data) | His machine + tests |
| E6 | JoinKey total/typed + fix/delete SortMergeJoin, unify equality (H2) | High | His machine + tests |
| E7 | Checked arithmetic + real decimal + compensated sum (H4) | High, format-adjacent | His machine, design first |
| E8 | Coercion/cast contract + fallible eval + typed CASE/UNION (H5) | High, dialect decision needed | His machine, design first |
| E9 | Parallel-filter error propagation (H6) + rayon audit | Medium | His machine + test |
| E10 | Verify/evidence hardening (H3): external oracle, signed exact evidence, plan inputs | Medium, differentiator | His machine |
| E11 | Auth defaults: password check, auth on by default, bind localhost, remove mock LDAP claim | High if networked | His machine |
| E12 | Orphan duplicates tier2 cut (~10,600 LOC), workspace 91->~45 | Low-Medium | His machine / CI |
| E13 | Hygiene: untrack 29MB parquet + logs/results, .gitignore fixes, scrub S3 specifics | Low (history rewrite separate decision) | Rumi here (text) / his machine |
| E14 | Publish workflows: fix/delete broken publish-crates, release-v1.8.0 | Medium, release decision | Rumi here (YAML) + his ok |
| E15 | Types: real DATE/TIMESTAMP/TZ, decimal type system-wide | Highest value, biggest | Design + his machine |
| E16 | Scale evidence: SF10, spill/streaming execution, multi-machine distributed proof or demote | Strategic | His machine + hardware |
| E17 | kore-sql split (frontend crate, executor internal) | Medium, compile/review | His machine |
| E18 | Shared-core discipline: regular fileformat<->engine merges for ffi/python, CI on every branch | Structural | Both |

Recommended order (like fileformat #2+#4+#3 first):
1. E1+E2+E3 — low risk, text/YAML, makes every other fix verifiable and
   every claim defensible. One batch.
2. E4+E13+E14 — deletions/hygiene, zero functional loss.
3. E5+E6+E9+E11 — silent-wrong-answer and security stops, each with a
   failing test first.
4. E7+E8 — design decisions (decimal, dialect contract) then implement.
5. E10 — make the differentiator actually prove something.
6. E12+E17+E18 — structure.
7. E15+E16 — the world-class gap, biggest and last.

## Strategic call: what makes Engine world-class

Honestly: it will not out-DuckDB DuckDB on raw single-node SQL soon
(level at SF1/SF3 in-memory is already a strong prototype result; DuckDB
has types, spill, storage, ecosystem, years of edge cases), and it will not
out-Spark Spark on clusters (coordinator-holds-everything, 3 plan shapes,
localhost evidence). Chasing either head-on loses.

The winnable thesis is the one already in the code: **the self-checking,
proof-carrying SQL engine** — every answer verified against a reference
path, every result shipped with a signed, replayable evidence record
(inputs, hashes, switches, engine id), on top of a human-readable evidence
substrate (fileformat .hkore). Nobody else sells "the database that proves
its answers." That is a monopoly-shaped niche: regulated/audit/finance/
science workloads where a wrong silent answer costs more than speed.

What's missing for that thesis to be true:
1. Verify must escape shared semantics — external-oracle differential
   testing in CI, reference-error fails loud, verify on by default in
   evidence mode.
2. Evidence must be cryptographic and exact — signed records, real hash,
   exact float/type encoding, plan-resolved inputs.
3. The silent-wrong-answer class must die (E5-E9) — a proof-carrying
   engine that wraps overflow or drops coercion errors is a contradiction.
4. Types must be real (decimal, date/timestamp/tz) — money and time are
   exactly the audit workloads.
5. Scale evidence: SF10 + spill + one honest multi-machine run, or
   explicitly scope to single-node and win there.
6. Claims discipline: every number reproducible from committed artifacts
   on current code.

Sequence: E1-E3 (trust infrastructure) -> E5/E6/E9/E11 (stop lying
silently) -> E7/E8/E15 (real types) -> E10 (proof that proves) -> E16
(scale evidence). That is the path from strong prototype to a category
DuckDB/Spark don't occupy.
