# Proven data laws in the engine

Branch `engine-laws`, from master-kore-engine 3894759b.

## What

The brain (kore-self) learns rules about data from real files: thresholds,
implications, domains, not-null, exception sets. The engine takes such rules as
candidate *laws*, verifies each one itself on every row of the exact table it
is attached to, and keeps only those that hold 100%. A kept law may then be
used to answer or prune a query without reading the data, and the query can
report which laws it used.

Safety principle: a law is used only if the engine itself verified it on every
row of the exact table content it is attached to. Any change to the table
(re-register, append, replace, UPDATE/DELETE) invalidates it. "Mostly true"
rules are never used. No silent wrong answers.

Scope of this step: laws live in memory only (no .kore format change, no
on-disk change). Code goes in a new module `kore-sql/src/laws/` with one
clearly marked hook in the statement path, so parallel kore-sql work
(joins, aggregation) merges easily.

## Pass criteria (registered before any engine change)

- **LAW-a same answers.** For every test query, the result with laws on equals
  the result with laws off, and equals DuckDB 1.4.3 on the same data. Test
  queries include law-applicable ones (contradiction -> empty result, and the
  right aggregates over empty input: COUNT = 0, SUM = NULL; implied conjuncts
  dropped) and non-applicable ones.
- **LAW-b exact only.** A rule that is not exact on the table (even one
  violating row) is rejected at registration and never used. Tested with
  planted violations (one bad row per law form) on synthetic tables.
- **LAW-c invalidation.** After the table changes (re-register with different
  content, INSERT append, replace), the old laws are not used until they are
  registered and verified again.
- **LAW-d no regressions.** The full kore-sql, kore-coord, kore-io, kore-core,
  kore-parquet and kore-ffi test suites pass with 0 failed.
- **Numbers only.** Milliseconds with laws on vs laws off vs DuckDB for
  law-applicable queries on the NYC taxi month, plus a check that
  non-applicable queries do not slow down. Registration (verification) cost is
  reported separately. No claim beyond the measured numbers.

## Data

- Public NYC TLC yellow taxi, January 2024 (`yellow_tripdata_2024-01.parquet`,
  2,964,624 rows), read-only.
- Synthetic tables with planted laws and planted violations (tests).
- Report how many of the brain's 81 accepted Day6 rules hold exactly on the
  full month (many are expected not to; the count itself is a result).

## Design (as built)

### Law language v1 (brain codes, kore-self `live/forms.rs` at origin/day6-w3)

Supported (map to exact single-row predicates; verified with SQL three-valued
semantics, NULL never violates except `notnull`, as in kore-self `Bound::eval`):

| code | law (holds on every row) |
|---|---|
| `notnull\|c` | c IS NOT NULL |
| `neg\|c` | c IS NULL OR c >= 0 |
| `thr\|c\|X` | c IS NULL OR c <= X' |
| `dom\|c\|a;b;..` | c IS NULL OR c IN (a, b, ..) |
| `imp\|A\|a\|B\|b` | NOT (A = a) OR B IS NULL OR B = b' |
| `idea\|eq:C:v\|thr~D~X` | when C = v: D IS NULL OR D <= X' (also `neg~D`) |
| `idea\|ne:C:v\|thr~D~X` | when C IS NULL OR C <> v: the body |
| `idea\|out:C:v1;v2\|thr~D~X` | when C IS NULL OR C NOT IN (v1, v2): the body |

Stored units (kore-self `live/table.rs`): the brain keeps integer columns as is,
DOUBLE columns with at most 2 decimals as integer hundredths ("Dec2", so money
sums are exact), timestamps as whole seconds. So X' = X on an integer column
and X' = X / 100 (computed once as an f64) on a DOUBLE column:
`thr|Airport_fee|200` is `Airport_fee <= 2.00`, `imp|RatecodeID|99|mta_tax|50`
is `mta_tax = 0.50`, `thr|passenger_count|10` (BIGINT) is `passenger_count <= 10`.
Domain, guard and premise values are category text (integers in decimal) and
must fit the column type (integer or text), else the code is reported as not
fitting. On the taxi month every DOUBLE column has at most 2 decimals and no
NaN (checked with DuckDB), so the brain's Dec2 view and the engine's f64 view
agree. A NaN counts as a violation of `neg`, `thr`, `imp`.

Not supported in v1 (reported as `unsupported`, never used): `dur`, `month`,
`order`, `speed` (two timestamp/number columns; KORE reads Parquet timestamps
as text), `sum` and `idea|..|sum~..` (a tolerance of one cent over a sum of
columns), `neg-with`, `neg-unless`, `sum-if`, and the sign guards `nn:` / `ng:`.

### API

- `KqlContext::register_laws(table, Vec<Law>)` / `register_law_codes(table,
  &[&str])`: verifies every law on every row of the table as registered now
  (parallel full scan), keeps only laws with 0 violating rows, replaces any
  earlier laws of that table. Returns `LawRegistration { accepted, rejected:
  (code, violating rows, first violating row), unsupported: (code, reason),
  rows, content_hash, verify_ms }`.
- `laws_of(table)` (laws usable now), `clear_laws`, `set_laws_enabled(bool)`,
  `last_laws_used()` (audit lines of the last statement on this thread),
  `explain_laws(sql)` (what the laws would do, without running).
- kore-ffi: `kore_session_register_laws`, `kore_session_laws_used`,
  `kore_session_set_laws_enabled`; Python `KoreSession.register_laws(table,
  codes)`, `.laws_used()`, `.set_laws_enabled(on)`.

### Validity (LAW-c)

A table's laws are bound to the exact registered `Arc<DataBlock>` (address held
alive by a `Weak`, the scheme `dateaccel` already uses, plus the row count).
Re-register, INSERT, UPDATE, DELETE, MERGE, drop + register all build a new
`Arc`, so the old laws stop applying at once; `laws_of` is then empty and no
query uses them until `register_laws` verifies again. Re-registering identical
content also needs a new verification (conservative). The 64-bit content hash
is recorded for the audit line only. Clones of a context (CTEs) share the same
table value and so keep its laws.

### Uses (exact)

One hook in `KqlContext::query_statement` (marked `[engine-laws]`), after the
bind check and before the vectorized path. It acts only on a plain one-table
SELECT (no CTE, set operation, join, subquery, view, LATERAL VIEW, PIVOT) whose
WHERE is an AND of simple predicates `column op literal` (`= <> < <= > >=`,
`IN` / `NOT IN` literal lists, `BETWEEN`, `IS [NOT] NULL`, literal on either
side); anything else runs unchanged.

1. Contradiction: per-column facts from the predicates plus the verified laws
   (domains, bounds, not-null; implications and exception rules when the facts
   prove their premise for every remaining row), closed to a fixpoint. If a
   column admits no value, no row can match: the unchanged statement runs over
   an empty copy of the table (same columns and types, 0 rows), so COUNT = 0,
   SUM = NULL, GROUP BY / ORDER BY / LIMIT give what they give on no rows.
2. Implied predicates: a conjunct that the laws and the other remaining
   conjuncts prove true on every row (including non-NULL) is dropped.

A use is made only when a law is needed (a WHERE that contradicts itself is
left to the engine). Each use reports a greedy minimal set of the laws needed:
`law <code> (table <t>, <rows> rows, content <hash>)` plus one action line.
Block skipping with zone maps (optional use 3) is not done in this step.

## Results

(filled in after the implementation)
