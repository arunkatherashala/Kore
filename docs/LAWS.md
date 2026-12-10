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

Run 2026-12-10 on this machine (8 rayon threads; DuckDB 1.4.3 with 8 threads;
both engines on in-memory tables). The machine was busy and the medians swing a
lot. The min is the steadier number. The brain's 81 codes are in
`scripts/laws/d6_codes.tsv`, one per line. To reproduce:

```
cargo run --release -p kore-sql --example laws_bench -- TAXI.parquet scripts/laws/d6_codes.tsv scripts/laws/queries.tsv OUT 15 > OUT.log
python -I scripts/laws/brain_rules_duckdb.py TAXI.parquet scripts/laws/d6_codes.tsv > OUT.brain.txt
python -I scripts/laws/duck_compare.py TAXI.parquet scripts/laws/queries.tsv OUT 15 OUT.log OUT.brain.txt
```

### The brain's 81 Day6 rules on the full taxi month (2,964,624 rows)

- DuckDB checked all 81 codes with the brain's semantics, independently of
  KORE (`brain_rules_duckdb.py`). **34 of 81 hold exactly** (0 violating rows).
  47 have at least one violating row.
- KORE `register_law_codes`: 66 codes use supported forms. **33 were
  accepted** (they hold exactly), **33 rejected**, and 15 are unsupported
  (`dur` 1, `month` 2, `order` 1, `speed` 1, `neg-with` 8, `idea|..|sum` 2).
  KORE gets 33 where DuckDB gets 34 because one exact rule,
  `neg-with|tolls_amount|fare_amount`, is an unsupported form.
- For all 66 supported codes, KORE's violating-row count is the same as
  DuckDB's (0 differ).
- Accepted: `dom|store_and_fwd_flag|N;Y`; `idea|eq:VendorID:1|thr~RatecodeID~100`,
  `idea|eq:VendorID:1|thr~extra~2000`, `idea|eq:passenger_count:2|thr~extra~2000`,
  `idea|out:PULocationID:265|thr~VendorID~2`; `neg` on DOLocationID,
  PULocationID, RatecodeID, VendorID, passenger_count, payment_type,
  trip_distance; `notnull` on 14 columns; `thr` on Airport_fee (200),
  DOLocationID (500), PULocationID (500), congestion_surcharge (500),
  improvement_surcharge (100), passenger_count (10), payment_type (5).
- Rejected examples (violating rows): `imp|payment_type|2|tip_amount|0` 128,
  `thr|tip_amount|10000` 26, `thr|total_amount|50000` 62, `dom|VendorID|1;2`
  260, `dom|payment_type|1;2;3;4` 140,162, `notnull` on 5 columns with 140,162
  NULLs each, `idea|out:RatecodeID:3;4;5|thr~tolls_amount~1000` 3,782.
- Registration cost (81 codes, every row, plus the content hash): 1,527 ms on
  the taxi month (earlier runs took 1,893 ms and 2,983 ms). 9 laws on the
  2,000,000-row synthetic table took 119 ms. Loading the taxi Parquet file is
  not part of registration and took 5,647 ms.

### LAW-a same answers: PASS

- 28 queries (`scripts/laws/queries.tsv`): 19 on taxi, 9 synthetic; 14
  contradictions, 5 with dropped conjuncts, 9 with no law use. Laws on gave the
  same result as laws off on every query, and DuckDB gave the same result as
  KORE on every query (0 mismatches). Every query got the law use it was
  expected to get.
- `kore-sql/tests/laws.rs`: 35 queries on the synthetic table. Laws on gave the
  same result as laws off, and each query got its expected law use. This
  includes shapes the laws do not apply to: OR, an arithmetic conjunct, a WHERE
  that contradicts itself, UNION ALL, a subquery, IS NULL on a nullable column,
  and `fee = 0` without a not-null fact.
- `imp|payment_type|2|tip_amount|0` (the example in the request) does not hold
  on the month: 128 rows have payment_type 2 and a tip. So `payment_type = 2
  AND tip_amount > 0` (t_n4) is left alone and returns its 128 rows.

### LAW-b exact only: PASS

`law_b_one_violation_rejects` plants 11 single-row violations that cover every
supported form:
- a NULL in a not-null column;
- a value outside a domain;
- 100.01 over a 100.00 threshold;
- a NaN;
- -1 under `neg`;
- 7 over `thr|cnt|6`;
- 0.01 where an implication requires 0;
- both kinds of exception guard, including a NULL guard value.

Each time, exactly the broken laws were rejected with 1 violating row and the
rest were accepted. A planted `flag = C` also breaks the exception rule on
`flag`, and both laws were rejected. No query used a rejected law. On every
planted table, laws on gave the same results as laws off for all 35 queries.
Codes that do not fit (wrong type, missing column, unsupported form) are
reported and not used (`law_b_unsupported_and_mismatched`).

### LAW-c invalidation: PASS

`law_c_change_invalidates` changes the table six ways: re-register with
different content, re-register with the same content, INSERT (append), drop +
register, UPDATE and DELETE. After each, `laws_of` is empty, and a query the
old laws would have answered scans the table and finds the new row. After
`register_law_codes` runs again, the laws are used again. A context clone keeps
the laws because it holds the same table value.

### LAW-d no regressions: PASS

`cargo test --offline --release -p kore-sql -p kore-coord -p kore-io
-p kore-core -p kore-parquet -p kore-ffi --no-fail-fast`: 50 test binaries,
533 passed, 0 failed, 11 ignored. This count includes the new laws tests. The
Python binding smoke test (`scripts/laws/py_smoke.py` against the built
kore_ffi.dll) passed.

### Numbers

Times are in ms: after a warm-up, 15 runs alternating laws on and laws off,
shown as min / median. "Laws off" means the same tables in a context with no
laws. DuckDB runs the same SQL on its own in-memory tables.

| query | law use | on | off | DuckDB |
|---|---|---|---|---|
| t_c1 `Airport_fee > 2` | thr | 0.10 / 0.17 | 5.89 / 9.40 | 0.90 / 1.04 |
| t_c2 `VendorID = 1 AND extra > 20` | idea eq | 0.14 / 0.20 | 9.26 / 18.73 | 0.81 / 1.05 |
| t_c3 `payment_type > 5` GROUP BY | thr | 0.08 / 0.14 | 4.42 / 6.29 | 0.61 / 1.11 |
| t_c4 `store_and_fwd_flag = 'X'` | dom | 0.09 / 0.15 | 2.95 / 5.67 | 6.84 / 11.07 |
| t_c5 `trip_distance < 0` | neg | 0.11 / 0.18 | 3.58 / 11.40 | 0.91 / 1.17 |
| t_c6 `PULocationID > 500` | thr | 0.16 / 0.28 | 9.70 / 20.99 | 0.57 / 1.08 |
| t_c7 `passenger_count = 2 AND extra > 20` GROUP BY | idea eq | 0.14 / 0.26 | 9.45 / 15.84 | 0.75 / 1.26 |
| t_c8 `improvement_surcharge > 1` ORDER BY LIMIT | thr | 0.11 / 0.19 | 3.28 / 9.16 | 1.61 / 2.06 |
| t_c9 `PULocationID <> 265 AND VendorID > 2` | idea out | 0.12 / 0.20 | 9.37 / 15.79 | 1.43 / 1.75 |
| t_d1 3 conjuncts, 2 dropped | neg, thr, notnull | 5.60 / 14.69 | 9.63 / 15.03 | 5.02 / 7.99 |
| t_d2 3 conjuncts, 2 dropped, GROUP BY | thr, neg, notnull | 6.57 / 9.29 | 8.48 / 13.69 | 5.26 / 6.84 |
| t_d3 3 conjuncts, 1 dropped | idea eq, notnull | 7.33 / 17.27 | 11.37 / 23.43 | 3.40 / 4.67 |
| s_c1..s_c5 (synthetic, 2M rows) | contradiction | 0.04-0.07 / 0.09-0.17 | 3.77-6.88 / 7.10-21.14 | 0.65-9.89 / 0.83-17.18 |
| s_d1 | dropped | 3.43 / 5.37 | 4.55 / 5.70 | 4.32 / 6.67 |
| s_d2 | dropped | 4.35 / 18.04 | 6.11 / 15.47 | 3.81 / 10.32 |

**Non-applicable queries.** These have laws registered on the table, but no
law applies. They are compared with the context that has no laws (min ms, on /
off):

| query | on | off |
|---|---|---|
| t_n1 | 5.42 | 5.50 |
| t_n2 | 8.26 | 11.24 |
| t_n3 | 2.94 | 2.95 |
| t_n4 | 4.77 | 4.73 |
| t_n5 | 9.55 | 9.51 |
| t_n6 | 2.99 | 3.23 |
| t_n7 | 1.86 | 1.88 |
| s_n1 | 5.33 | 7.93 |
| s_n2 | 9.15 | 9.58 |

The differences are within noise; no slowdown was seen. One `explain_laws`
call (a fresh parse plus the whole law analysis) bounds what the hook adds. It
took 34-85 us on the non-applicable queries and 61-211 us on the
law-applicable ones.

What the numbers show:
- A contradiction answers in about 0.1 ms. With laws off the same query scans
  for 3-10 ms. DuckDB takes 0.6-1.6 ms, because its own min/max zone maps skip
  most of the data for range predicates. On the text-domain case t_c4, DuckDB
  takes 6.8 ms.
- Dropping implied conjuncts saved 1-4 ms at the min on these queries. The
  medians overlap because of the noise.
- On the queries that must scan (t_d*, t_n*), DuckDB is still faster than
  KORE.

### Limits

- Laws are used only on plain one-table SELECTs whose WHERE is an AND of
  `column op literal` predicates. Joins, subqueries, CTEs, views, OR,
  expressions and functions in WHERE are left as they are, with no law use.
- Integer constants beyond 2^53 are not reasoned about, though laws using them
  are still verified.
- Laws live in memory only. They are lost with the context and must be
  re-verified after any change; there is no incremental re-check on append.
- `last_laws_used` is per thread: it reports the last statement on that thread.
- 15 of the 81 brain codes use forms that v1 does not support: two-column
  timestamp rules, sums with a cent tolerance, and `neg-with`.
- This step does no block skipping with zone maps or Parquet stats.
