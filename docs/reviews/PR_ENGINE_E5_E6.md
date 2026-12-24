# E5 + E6 — pre-registered failing-test spec (silent wrong answers)

Date: 2026-12-24. Branch `master-kore-engine` @ `3c3a07d`.
Companion to `ENGINE-FIX-PLAN-2026-12-24.md` (findings H1/H2, fixes
E5/E6). This document is the spec only: no Rust code was changed and
nothing was compiled or run for it. Every "current behavior" below is a
code-path deduction from the cited lines, phrased so it becomes a
failing test first on a machine with a Rust toolchain.

## How to use this spec

1. Implement each case as a test **before** fixing anything. Suggested
   homes (none of these `tests/` dirs exist yet):
   - E5: `kore-distributed/tests/e5_fail_loud.rs`
   - E6: `kore-join/tests/e6_join_keys.rs` (plus `kore-core` unit tests
     for `JoinKey`/`compare_join_keys` if the fix lands there)
2. Run against `3c3a07d` and confirm each test fails **for the stated
   reason** (wrong number / wrong row count / `Ok` instead of `Err`),
   not for a setup error. If a case does not reproduce, record that in
   this file — the deduction was wrong and the case is closed, not
   silently dropped.
3. Fix, then re-run: the same tests are the exit criteria. A case is
   done only when its test passes without weakening the assertion.
4. Oracle for every expected value: the same query/data through
   single-node `kore-sql` (`KqlContext`) for E5, and SQL semantics
   (NULL never equals NULL; a value equals only itself) for E6. Where
   single-node semantics themselves are undecided (NaN, cross-type),
   the case says so and the decision must be written down before the
   fix, not after.

Partitioning facts the E5 setups rely on (`kore-distributed/src/lib.rs`):
`DistributedExecutor::new(2).query(sql, data)` splits rows into 2
contiguous slices, `chunk = ceil(n/2)`, each worker runs the **full**
SQL on its slice against a table registered as `data`, and the
coordinator merges with `build_merge_sql` (re-aggregating alias
columns; `COUNT` partials merge as `SUM`, everything else re-applies
the same function). Row order in the setups below is therefore load-
bearing — keep it.

---

## E5 — distributed layer must fail loud, never answer partially

Root causes (`kore-distributed/src/lib.rs`): worker errors are
discarded with `.ok()` in the GROUP BY path (:173) and global-agg path
(:212) and with `filter_map(|r| r.ok())` in the filter path (:251);
merge is textual re-aggregation (`build_merge_sql`, :372), which is
only valid for SUM/COUNT/MIN/MAX; query classification is substring
matching on the SQL text (:135-139).

### D1. Worker error swallowed → partial (or empty) result reported as success

- Setup A (reproducible today, all workers fail):
  `SELECT nope, SUM(v) AS s FROM data GROUP BY nope` over any non-empty
  `data(v)`, 2 workers. Also the global-agg form
  `SELECT SUM(nope) AS s FROM data` and the filter form
  `SELECT nope FROM data`.
- Current (deduced): every worker errors, `.ok()`/`filter_map` drops
  them all, `partial_results`/`parts` is empty, and the call returns
  `Ok(DataBlock::empty())` — success, zero rows, **no columns**.
- Setup B (one partition fails): same shape, but arrange for exactly
  one partition to error (data-dependent scalar error, or an
  error-injection seam added for the test). Partition sums 10 and
  error.
- Current (deduced): returns `Ok` with the surviving partition's
  partial answer (10) — a plausible-looking wrong total.
- Expected: `Err` in both setups, naming the worker/partition. A
  distributed query either answers over all partitions or fails.
- Exit criterion: tests assert `is_err()` for setup A in all three
  strategies (group-by, global agg, filter); setup B asserts `Err`,
  never the partial sum.

### D2. AVG merge is unweighted

- Setup: `data(v)` = `[100, 0, 0]`, 2 workers (slices `[100, 0]` and
  `[0]`). Query: `SELECT AVG(v) AS a FROM data`.
- Current (deduced): partial averages 50 and 0; merge re-applies
  `AVG(a)` → **25**.
- Expected: `100/3 ≈ 33.333…` (single-node result).
- Fix direction: workers return SUM+COUNT partials for AVG, or AVG is
  rejected as unmergeable until they do. Silent 25 is the only
  unacceptable outcome.
- Exit criterion: result equals single-node AVG within float tolerance;
  repeat with `GROUP BY` (one group spanning uneven slices) and with
  NULLs in `v` (NULLs excluded from both SUM and COUNT).

### D3. COUNT DISTINCT / SUM(DISTINCT) re-aggregated over partials

- Setup: `data(v)` = `[1, 2, 1, 2]`, 2 workers (slices `[1, 2]`,
  `[1, 2]`). Query: `SELECT COUNT(DISTINCT v) AS c FROM data`.
- Current (deduced): partial counts 2 and 2; `COUNT` partials merge
  as `SUM(c)` → **4**.
- Expected: **2**.
- Variant: `data(v)` = `[10, 20, 10, 20]`,
  `SELECT SUM(DISTINCT v) AS s FROM data` → current (deduced) 30+30 =
  **60**, expected **30**.
- Fix direction: DISTINCT aggregates are not mergeable from scalar
  partials — reject loudly, or ship distinct key sets to the
  coordinator. Either is acceptable; a wrong number is not.
- Exit criterion: correct value, or `Err` that names the unsupported
  shape. Test both variants.

### D4. LIMIT applied per-partition, never re-applied after merge

- Setup: `data(v)` = `[1, 100, 2, 99]`, 2 workers (slices `[1, 100]`,
  `[2, 99]`). Query: `SELECT v FROM data ORDER BY v DESC LIMIT 2`
  (filter strategy: no aggregate).
- Current (deduced): each worker returns its own top-2 (`[100, 1]`,
  `[99, 2]`); coordinator concatenates with no final sort/limit →
  **4 rows**: `[100, 1, 99, 2]`.
- Expected: **2 rows**: `[100, 99]`.
- Variant: same shape with `GROUP BY k ... ORDER BY s DESC LIMIT 1`
  where the global top group is second in one partition.
- Fix direction: ORDER BY/LIMIT are post-merge only; workers must not
  truncate (or must return enough candidates with a proven bound).
- Exit criterion: row count and order equal single-node result.

### D5. HAVING applied per-partition before merge

- Setup: `data(k, v)` = `[(a,10), (b,1), (a,10), (b,1)]`, 2 workers
  (each slice sees `a=10, b=1`). Query:
  `SELECT k, SUM(v) AS s FROM data GROUP BY k HAVING SUM(v) > 15`.
- Current (deduced): no group passes HAVING in either partition, so
  partials are empty/filtered out and the result is `Ok` with **0
  rows** (schema-less if all partials drop).
- Expected: **1 row**: `(a, 20)`.
- Fix direction: HAVING is post-merge only, like LIMIT (D4).
- Exit criterion: result equals single-node result.

### D6. Aggregate projection arithmetic double-counted in merge

- Setup: `data(v)` = `[10, 20]`, 2 workers. Query:
  `SELECT SUM(v) + 1 AS s FROM data`.
- Current (deduced): partials are 11 and 21 (the `+1` applied per
  worker); merge `SUM(s)` → **32**.
- Expected: **31**.
- Fix direction: whitelist mergeable projection shapes (bare
  SUM/COUNT/MIN/MAX, SUM+COUNT for AVG) and reject everything else
  loudly — including arithmetic around aggregates — until a real
  partial-aggregate plan exists.
- Exit criterion: 31, or `Err` naming the unsupported projection.
  Add `SUM(v) * 2` and `COUNT(*) + SUM(v)` as rejection cases if the
  whitelist route is taken.

### D7. Empty input returns a schema-less block

- Setup: `data(k, v)` with 0 rows. Query:
  `SELECT k, SUM(v) AS s FROM data GROUP BY k`. Also a WHERE that
  filters out every row in every partition.
- Current (deduced): `Ok(DataBlock::empty())` — 0 rows **and 0
  columns**, so downstream code cannot tell `k`/`s` ever existed.
  (`kore-coord` exec has the same shape; check it under this case.)
- Expected: 0 rows with columns `(k, s)` and their types, matching
  single-node output for the same query.
- Exit criterion: column names/types equal single-node result.

### D8. Classification by substring matching

- Setup: `SELECT 'sum(x)' AS label, v FROM data` over `data(v) =
  [1, 2, 3]`, 2 workers. The literal contains `sum(`; there is no
  aggregate.
- Current (deduced): classified as global aggregation; merge SQL is
  built by text rewriting, so the result is mangled or errors instead
  of returning 3 rows.
- Expected: identical to single-node: 3 rows, `label = 'sum(x)'`.
  (If this exact literal happens to survive the rewrite, substitute a
  case that does not — e.g. a column alias or string containing
  `group by` — and record the substitution here. The point is that
  classification must come from the parsed plan, not the text.)
- Exit criterion: literal/alias cases return single-node results;
  classification reads the AST.

### E5 overall exit criteria

- [ ] D1–D8 tests exist, were confirmed failing on `3c3a07d` for the
      stated reasons, and pass after the fix.
- [ ] Mergeable shapes are an explicit whitelist; anything outside it
      returns `Err`, never a number.
- [ ] Worker errors propagate with partition context in all three
      strategies (and the TCP cluster path is checked for the same
      class of bug — `query_cluster` shares `build_merge_sql`).
- [ ] A differential test compares distributed vs single-node results
      over generated data/queries for every whitelisted shape.

---

## E6 — join keys must be total, typed, and one equality everywhere

Root causes: `JoinKey::from(&Value)` (`kore-core/src/types.rs:214-224`)
maps Float (and anything unlisted) to `JoinKey::Null`, Array/Map to
`JoinKey::Str(format!("{:?}", …))`; `compare_join_keys`
(`types.rs:227-238`) returns `Equal` for `(Null, Null)` and for every
cross-type pair (fallthrough arm). `SortMergeJoin`
(`kore-join/src/sort_merge_join.rs`) uses both, so it is the exposed
surface; `kore-sql`'s own hash join has a separate key function.
`HashJoin`'s key fn (`kore-join/src/hash_join.rs:694-704`) maps NaN to
`Null`, integral floats with `|f| < 9e15` to `Int`, and other floats
to `Str("float#{f:?}")` — a string a genuine string key can collide
with. Predicate equality treats `NaN = NaN` as true
(`kore-sql/src/executor.rs:6620-6622`, Spark semantics).

All setups use the public API:
`SortMergeJoin::join(&left, &right, &JoinConfig::inner("k", "k"))`
and the `HashJoin` equivalent, key column `k` on both sides.

### J1. NULL joins NULL (SortMergeJoin)

- Setup: left `k = [NULL, 1]`, right `k = [NULL, 1]`, inner join.
- Current (deduced): `Null` vs `Null` compares `Equal` → **2 rows**
  (NULL pair + 1 pair).
- Expected: **1 row** (only `1 = 1`). NULL never matches, including
  NULL. Left-join variant: NULL row appears once, unmatched.
- Exit criterion: inner = 1 row; left = 2 rows with the NULL row
  unmatched; same for HashJoin (guard against regression there).

### J2. Every float key joins every other float key (SortMergeJoin)

- Setup: left `k = [1.5, 2.5]`, right `k = [9.5]`, inner join.
- Current (deduced): all three keys become `JoinKey::Null`, compare
  `Equal`, and group-buffer as one key → **2 rows** (full cross
  product).
- Expected: **0 rows**. Companion case: left `[1.5]`, right `[1.5]`
  → exactly **1 row** (equal floats do match — today they match only
  by accident of the same bug).
- Exit criterion: both counts exact; add `-0.0` vs `0.0` (must match:
  they are equal) and `1.5` vs `1.5000000001` (must not).

### J3. Cross-type keys join (SortMergeJoin)

- Setup: left `k = [Int 1]`, right `k = [Str "x"]`, inner join.
- Current (deduced): `(Int, Str)` hits the fallthrough arm →
  `Equal` → **1 row**.
- Expected: **0 rows**, or a type error — pick one, document it.
  Variants that must behave the same way: Int `1` vs Str `"1"`,
  Bool `true` vs Int `1`, Bool `true` vs Str `"true"`.
- Note: predicate equality currently says `true = 1` (finding H5).
  Join and WHERE must not disagree; whichever semantics is chosen,
  both sides change together or the disagreement is documented as a
  known dialect decision with a test pinning it.
- Exit criterion: all variants 0 rows (or all `Err`), and a
  WHERE-vs-join consistency test for the same value pairs.

### J4. Hash-join string-key collisions

- Setup: left `k = [Float 1.5]`, right `k = [Str "float#1.5"]`,
  inner join via HashJoin.
- Current (deduced): float keys as `Str("float#1.5")`, identical to
  the genuine string key → **1 row**.
- Expected: **0 rows**.
- Variant: Array/Map keys stringify via `{:?}` into `JoinKey::Str`
  (`types.rs:220-221`), so a text key equal to that debug output
  collides the same way. Construct the exact string from the current
  `Debug` output when writing the test; expected 0 rows, or `Err`
  (unsupported key type) — but never a match.
- Fix direction: typed key enum with a Float variant (bit pattern,
  NaN canonicalised — see J6) and explicit Array/Map handling or
  rejection. No key may ever be encoded as a bare string.
- Exit criterion: 0 rows / `Err` for both setups; a genuine
  `"float#1.5"` = `"float#1.5"` string join still returns 1 row.

### J5. Large integral float vs BIGINT disagreement

- Setup: left `k = [Float 9007199254740992.0]` (2^53), right
  `k = [Int 9007199254740992]`, inner join via HashJoin.
- Current (deduced): `|f| < 9e15` is false, so the float keys as
  `Str("float#9007199254740992.0")` and never equals `Int(…)` →
  **0 rows**, while predicate equality `a = b` on the same values is
  true.
- Expected: join agrees with predicate equality (**1 row**), via exact
  int/float comparison — not via f64 rounding. Companion guard:
  Int `9007199254740993` vs Float `9007199254740992.0` must follow
  whatever exact-comparison semantics E7/H4 settles on; pin the
  current predicate behavior in a test now so the change is visible
  when it lands.
- Exit criterion: join row count equals `WHERE a = b` row count for
  both pairs, in HashJoin and SortMergeJoin.

### J6. NaN: join vs WHERE vs sort-merge all disagree

- Setup: left `k = [Float NaN]`, right `k = [Float NaN]`.
- Current (deduced): HashJoin → **0 rows** (NaN keys as `Null`, never
  matches); SortMergeJoin → **1 row** (NaN → `Null`, `Null = Null` is
  `Equal`); predicate `WHERE a = b` → **true** (NaN = NaN, Spark
  semantics, `executor.rs:6620-6622`); GROUP BY/DISTINCT treat all
  NaNs as one key.
- Expected: one canonical answer everywhere. Recommended: keep the
  existing Spark semantics (NaN = NaN is true) and make both joins
  return **1 row**, since predicates, grouping, and DISTINCT already
  agree on it. The alternative (IEEE: NaN matches nothing) is
  acceptable only if predicates/grouping change too.
- Exit criterion: HashJoin, SortMergeJoin, `WHERE a = b`, and
  `GROUP BY` all give the documented answer for NaN; NaN vs non-NaN
  never matches in any of them.

### E6 overall exit criteria

- [ ] J1–J6 tests exist, were confirmed failing on `3c3a07d` for the
      stated reasons, and pass after the fix.
- [ ] `compare_join_keys` has no `Equal` fallthrough: cross-type pairs
      order deterministically (or error), `Null` never equals `Null`
      for matching purposes.
- [ ] `JoinKey` is total and typed (Float by canonical bits, or float
      keys rejected with `Err` everywhere — including SortMergeJoin);
      no `{:?}`-stringified keys.
- [ ] One canonical equality shared by predicate, GROUP BY, DISTINCT,
      HashJoin, and SortMergeJoin, with a consistency test matrix over
      {NULL, NaN, -0.0, 0.0, 1, 1.0, "1", true, 2^53±1}.
- [ ] If SortMergeJoin cannot be made correct, it is deleted rather
      than left as a public wrong-answer API. (`kore-sql` does not
      call it today; verify that still holds before deleting.)
