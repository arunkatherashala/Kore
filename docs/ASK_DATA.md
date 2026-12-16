# self_ask_data: question over user data -> proven answer (pre-registered)

Written before the code. The exit tests below are fixed now; the code must meet them as written.

## Tool

`self_ask_data {question, tables: [{name, path}], sql?}`

1. Tables are loaded from local `.kore`, `.parquet` or `.csv` files. Every path must resolve (canonical,
   symlinks followed) inside an allowed root: the owner directory or a folder listed by hand in its
   `ingest_roots` file (the same rule as `self_ingest_*`). Anything else is refused before reading.
2. SQL: the caller's `sql` when given (read-only: one SELECT / WITH statement), else a `SqlProposer`.
   Shipped: `TemplateProposer`, deterministic, reads the table schemas and matches common question shapes
   (total X by Y, average / max / min X by Y, count by Y, total X, how many rows, top N Y by X, total X or
   row count between two dates, latest X per K, count distinct C). A hook (`SqlProposer` trait) is left
   for a model-backed proposer; none is implemented here.
3. The query runs in a fresh engine context with `SET verify = 'all'` (S1: fast path checked against the
   reference path) and `SET evidence = on` (P1: evidence record with input content hashes and result hash).
4. Question, SQL, proposer, row count, first rows (capped at 5 rows, cells at 80 chars), verify status,
   result hash and the evidence file are stored as one event (kind `statement`, tag `ask_data`) in the versioned log; the
   evidence record itself is saved as a `.kore` file under the owner directory. All are returned.
5. When no SQL is given and no proposer matches, the tool refuses: `cannot answer: need SQL or a model`.
   Nothing is guessed, no event is stored.

Replay (`ask::replay`): load the recorded inputs again from their recorded locations, check each content
hash, run the recorded SQL, hash the result; it must equal the recorded result hash.

## Exit tests (temp home via the test data root, temp data only)

- (i) 10 template questions on a synthetic sales table (region, product, customer, sale_date, amount)
  give answers equal (same result hash) to hand-written SQL run directly on the same table.
- (ii) every answer in (i) has verify status `ok` and an evidence hash that `replay` reproduces exactly.
- (iii) an unknown question with no SQL is refused with `cannot answer: need SQL or a model`; no event
  is added to the log.
- (iv) a table path outside the allowed roots is refused, and nothing is read.

Existing tests and goldens stay unchanged; README / GUIDE tool tables match the registry.
