# E6 join keys: pre-registered exit tests

Committed before the fix, on 0a934425. Spec: PR_ENGINE_E5_E6.md J1-J6.

Decisions:
- NULL matches nothing, not even NULL. Outer joins keep unmatched NULL-key rows.
- Floats match by exact value; -0.0 = 0.0.
- NaN = NaN (all NaN payloads), NaN sorts after every number: the same as kore-sql WHERE / GROUP BY / DISTINCT.
- Int and Float match by exact value (no rounding through f64).
- Every other cross-type pair never matches. This is stricter than the current kore-sql predicate
  (which says '1' = 1 is true); that predicate dialect is E8 and is not changed here.

Exit tests (all must pass after the fix):
- kore-join/tests/e6_join_keys.rs
- kore-sortmerge/tests/e6_join_keys.rs
- kore-sql/tests/e6_join_consistency.rs

Before the first commit, after one red run: two expectations were moved out of `join_agrees_with_where` into a
test that pins them, because the column-to-column predicate (not the join) is what differs: it says NaN <> NaN
and 2^53+1 = 2^53.0 (spec J5 asks to pin current predicate behaviour; changing it is E7/E8).

Correction (2027-01-01): a plain column filter `WHERE a = b` still treats NaN as unequal, so NaN equality matches
GROUP BY and DISTINCT but not WHERE. Open item: make WHERE agree.

Closed (2027-01-02): WHERE and every other comparison now follow the same rule (docs/SQL_SUPPORT.md,
kore-sql/tests/nan_compare.rs).
