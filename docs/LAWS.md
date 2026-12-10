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

## Results

(filled in after the implementation)
