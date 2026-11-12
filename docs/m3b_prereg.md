# Track M3b pre-registration: rules over real values (DRAFT for owner approval)

**DRAFT.** Written 2026-11-12 before any M3b code, build or run. Nothing is coded. The owner approves this text (and
the open questions at the end) before code; after that, nothing under "Measurement" changes after a report run.

## Why

Track M3 (`docs/m3_design.md`, results in `docs/measured.md`, "Track M3"):

* PRIMARY not met: B0 minus LinUCB+file **-0.129 [-0.145, -0.113] (1/0/59)**, reward per energy; M3 not met.
* S5: **96.5%** of (template, file, plan) outcomes were the same on every task of the key. The sniffing plans were
  right on 100% of table tasks; which plan was right was decided by the author-written rendering quirks, per file.
  So M3 mostly tested the generator, and a per-file lookup (the file one-hot of LinUCB+file) is the right tool for it.
* The being's rule machinery (B2 search, `rule` revisions) was never used in M3: 0 rules accepted, the real series
  follow no rule of the B2 grammar.

M3b asks one question: on tasks whose correct answer depends on the **real values** of the file, does a being that
learns **row rules** from its own outcomes find violations better than fair tuned baselines, including an automatic
rule profiler? Product use: a local "check this folder of data files" tool that flags rows and cites a rule for each.

## Source (unchanged from M3)

* `yellow_tripdata_2024-01.parquet`, SHA-256 `c4d59da7bbc8abaeeeb1727947ee93d9891a71acb42854bd80db1571b2030510`
  (code constant), 2,964,624 rows x 19 columns. Same load, caps, cents conversion, fail-closed checks and untrusted-data
  handling as M3 (`world_m3/source.rs`). Only month available: no second month, no second city.
* Known facts (M3, DuckDB): 140,162 NULL rows (exactly payment_type 0); fare < 0 on 37,448; dropoff before pickup 56;
  pickup outside January 18; total_amount != sum of its 8 components (> 1 cent) on 761,838 (675,956 vendor 1);
  RatecodeID 99 on 28,663; distance > 100 miles 59; trips > 24 h 16.
* Not yet computed (pre-code fact step, same DuckDB handling as M3, nothing kept): the count of each truth rule below on
  the whole table and on days 1..24 / 25..31; share of RatecodeID 2 rows with fare_amount = 70.00.

## Truth rules (fixed now; computed from base-table values, never from rendered bytes)

All in integer cents / seconds / hundredths of a mile. A row is a **violation** if any rule fires. NULL never fires a
comparison except where stated; in R1 a NULL component counts as 0 (author choice, stated in the cross-check).

| id | kind | rule | note |
|---|---|---|---|
| R1 | definitional | `abs(total_amount - sum of 8 components) > 1` | identity violation, not a claim the record is false |
| R2 | definitional | `fare_amount < 0` | |
| R3 | definitional | `dropoff < pickup` | |
| R4 | definitional | pickup outside [2024-01-01, 2024-02-01) | the file's month |
| R5 | definitional | any of the 5 nullable columns is NULL | |
| R6 | definitional (dictionary, from memory) | RatecodeID not NULL and not in {1..6} | TLC data dictionary from memory, not read |
| R7 | definitional (fare rule, from memory) | RatecodeID = 2 and fare_amount != 7000 | JFK flat fare $70; kept only if >= 90% of RatecodeID 2 rows have 70.00 (fact step), else dropped before code |
| J1 | judgement, author-defined | duration (dropoff - pickup) > 6 h | threshold chosen by the author now |
| J2 | judgement, author-defined | duration > 0 and distance / duration > 90 mph | NYC streets; author threshold |
| J3 | judgement, author-defined | trip_distance > 100 miles | author threshold |

* J1 to J3 are the author's definitions of "outlier"; a policy that learns them learns the author's thresholds.
* Airport zones (1 Newark, 132 JFK, 138 LaGuardia) are inferred from the file, not proven; no truth rule depends on them.
* Truth cross-check (gate, before tuning): every label of every row of every file of seeds 101..120 recomputed by an
  independent DuckDB query over the Parquet file and over the rendered file (conda env `engines`, `python -I`,
  read-only, nothing installed, outputs deleted). Any disagreement stops the track until explained and fixed.

## World M3b (what changes from M3)

* **One task kind, `audit`**, three templates: `audit_all` (any rule), `audit_money` (R1, R2, R7), `audit_time`
  (R3, R4, J1, J2). The prompt names the family, never the rule, the threshold or the columns involved. R5, R6, J3
  belong to `audit_all` only.
* **Answer**: a set of `trip_id`s, each optionally with one cited rule id of the policy's own (empty set allowed).
* **Feedback after each task**: the per-row binary label (violation yes / no) of every row of the file. Not which
  rule fired. The same feedback goes to every policy.
* **Files never repeat in a life** (a fresh file per task, rows sampled as in M3 from M3's slices day / vendor / zone /
  night / airport / misc, sizes 40..700), so no policy can memorise labels by file or trip_id.
* **Stream**: every policy sees the same fixed sequence of 300 tasks per world (no energy-limited life), so all
  policies see exactly the same rows and labels. Energy is accounted and reported, and bounded by a guard.
* **One loader for everyone**: the M3 sniff loader. Naive loaders are removed in M3b. Rendering quirks stay (realism),
  but gate G2 below proves the loader reads 100% of tuning files exactly, so a quirk cannot decide an outcome.
* Days: the stream uses pickups on days **1..24** only. Days **25..31** are the OOD pool (below). The 18 out-of-month
  and 56 time-order rows go by trip_id: even into `misc` of the stream, odd into the OOD pool.
* Energy (author constants, fixed now): load as World T's sniff energy by rows; evaluation of one check on one row =
  1 / `EVALS_PER_ENERGY` (E1's rate); a discovery or profiling pass is charged the same way per candidate x row.

## Determinism gates (before any report run; stop if failed)

* **G1 (M3 S5 analogue).** On tuning seeds, every policy at its tuned setting: for keys (template, quirk signature,
  plan) with >= 5 tasks, where quirk signature = (delimiter, decimal comma, CRLF, BOM, padding, NULL token, US
  timestamps), the share of keys with the identical per-task score on every task of the key must be **< 20%**, AND the
  leave-one-out R^2 of per-task score on the key one-hot (predict a task from the mean of the other tasks of its key)
  must be **< 0.10**. Else the track stops before the report run and is redesigned under a new prereg.
* **G2 (loader exact).** Every rendered file of seeds 101..120, loaded by the sniff loader, joined on `trip_id` with
  the base table: 0 value differences. Else stop.
* **G3 (paths agree).** The being's native and KORE SQL rule evaluation flag the identical row sets on every tuning
  task. M3b runs only on a commit that contains the KORE SQL ORDER BY tie fix (unstable per-key sort; `grp_top3` right
  on 74.6% in M3), being fixed on a separate branch; the commit sha is logged at genesis. M3 report seeds 401..460 are
  never re-run.

## Candidate: B-rules (the being)

* **Reused**: the versioned log, fold, replay, controller, KILL and `authorize()`; the B2 acceptance shape
  (`discover.rs`: every third example held out, minimum training and held-out support, never applicable-and-wrong,
  smallest form first, no larger form that only repeats a smaller one); the `rule` note + `rule` revision with
  `caused_by` citing the evidence events (author `rule:being-discover`), `supersedes` for a replaced rule; B14's
  retirement on evidence (`rule_retired` note, Wilson upper bound); the M3 chooser (B0, `learner.rs`) for plan choice.
* **New** (`world_m3b/row_rules.rs`, opt-in): a bounded, author-written row-rule grammar over a row's columns and
  three derived terms (duration, speed, distance), enumerated and sorted by size:
  * `null(c)`; `neg(c)` (c < 0); `order(a, b)` (a < b, same type); `dom(c, V)` (c not in V, V = values seen on
    label-negative rows, categoricals only);
  * `sum(y, S, tol)`: `abs(y - sum S) > tol`, y a money column, S a subset of the other money columns, |S| <= 8,
    tol in {0, 1} cent (NULL as 0);
  * `imp(c = v -> d != k)`: c in {RatecodeID, VendorID, payment_type}, k a value seen on label-negative rows;
  * `thr(f > k)`: f a derived term, k from fixed ladders (duration 1, 2, 4, 6, 12, 24 h; speed 50, 70, 90, 120 mph;
    distance 50, 100, 200 miles).
  * The grammar contains the forms of R1..R7 and J1..J3 and about 2,500 other forms. This is stated as a limit: it
    measures search and verification inside an author-written space, as B2 did, not open discovery.
* **Examples**: a revealed row (values from the file in the sandbox, label from the outcome event). The outcome event
  holds the file name, its digest and the positive trip_ids; examples of every third task are held out.
* **Acceptance** of a form r: never fires on a label-negative row (training or held out); fires on >= `K_TRAIN`
  training and >= `K_VAL` held-out positives not already explained by a smaller accepted rule. A wider threshold that
  explains the same positives is rejected in favour of the stricter one; a later form that explains a superset at
  equal precision supersedes the old revision. A rule that later fires on a revealed negative is retired (logged).
* **Per task**: apply live rules, cite the rule for each flagged row (lowest rule id on ties). The chooser picks among
  three plans by its usual estimate: `rules-native`, `rules-sql` (same flags, different energy), `rules+scan` (also
  runs a discovery pass this task). A discovery pass also runs every 10 tasks.
* **Storage**: rules and evidence live only in the being's log (`.kore` segments) and checkpoints (`.kore`). Per-seed
  measurement tables are written as `.kore` (`docs/data/m3b_*.kore`, policy, seed, scores, energy, counts; no values
  from the file). No JSON or JSONL file is written. Rendered files stay in memory in measurement lives, as in M3.
* **Switch**: controller key `world_m3b_run` (default off, fail closed), tier L2 like `world_m3_run`. With it off,
  every existing world and golden test is byte-identical.

## Baselines (same stream, same rows, same feedback; each tuned on seeds 101..120 with 6 configurations)

| policy | definition | grid (6 values) |
|---|---|---|
| GE-sup (profiler) | Rust, in the harness, no package. Every 10 tasks re-profiles all label-negative rows seen so far, over the same columns and derived terms as the being: per column not-null, min/max, value set (<= 50 distinct), per-categorical-value min/max of money columns, order of column pairs, `sum(y, S)` identities with |S| <= k found by exhaustive search; adopts every expectation that holds on 100% of profiled rows and has support >= m; flags rows breaking any adopted expectation, cites it | (k, m) in {2, 8} x {5, 20, 100} |
| GE-unsup (profiler) | same, but profiles all seen rows ignoring labels (as profiling tools are used in practice), adopts expectations holding on >= tau of rows, min/max taken as the q and 1-q quantiles | (tau, q) in {0.99, 0.999} x {0, 0.001, 0.01} |
| LinUCB+file | M3's strongest. Per row, arms {flag, pass}; context: bias, scaled numeric columns, the 3 derived terms, NULL indicators, one-hots of VendorID, RatecodeID, payment_type, plus a one-hot of the file's slice and template (files never repeat, so "file" = slice x template). Reward +1 flag on violation, -1 flag on clean, 0 pass | alpha 0.1, 0.3, 1, 3, 10, 30 |
| LinUCB | same without the file one-hot | alpha as above |
| UCB1 | arms per (cell = VendorID x RatecodeID x payment_type x NULL pattern) x {flag, pass}, same reward | c 0.01, 0.03, 0.1, 0.3, 1, 3 |
| random | flag each row with probability p | p 0.02, 0.05, 0.1, 0.2, 0.3, 0.5 |
| always-X | always pass; always flag; always flag rows with any NULL | none |

* Selection rule for every tuned policy: highest mean PRIMARY metric on 101..120. Grid edge: one extension by two
  values on that side, reported. The being's 6 configurations: (`K_TRAIN`, `K_VAL`) in {(3,1), (5,2), (8,3), (12,4),
  (20,6), (30,10)}, chooser beta 0.5 (M3).
* GE-sup is designed to be strong: same hypothesis space, same rows, the labels; it lacks only the held-out
  verification, retirement and logged evidence. A tie with GE-sup is a likely outcome and would be reported as one.
* Reference only, no claim: truth oracle (F1m = 1), and "grammar oracle" (the best fixed set of grammar forms in
  hindsight per world).

## Measurement (pre-registered once approved)

* Seeds: tuning **101..120** only (cross-check, gates, tuning, naming the strongest baseline). Report seeds
  **461..520** (n = 60), never used by any measurement (1..60, 201..260, 261..320, 321..380, 401..460 are used or
  reserved). The report runs **once**.
* **Metric F1m** (per world, pooled over its 300 tasks): harmonic mean of row **precision** (flagged rows that are
  violations / flagged rows) and **macro recall** (mean over truth rules with >= 1 positive in the world's stream of
  the share of that rule's rows flagged). Empty flag set: precision 0, F1m 0.
* Why F1m and not reward per energy: (1) it scores the product's job, finding real violations; (2) reward per energy
  in M3 rewarded cheap plan choice, which a per-file key exploits, and its sign depended on the reward design (S6: 9 of
  9 points); (3) R1 is about 26% of rows and would dominate plain micro-F1, macro recall gives each rule equal weight;
  (4) every policy can be scored, citations not needed. Energy is bounded by the guard instead.
* **PRIMARY**: B-rules minus the strongest baseline, the one of {GE-sup, GE-unsup, LinUCB+file, LinUCB, UCB1, random,
  always-X} with the highest tuned F1m on 101..120, named in the log before the report run. Paired 95% t-CI (59 df,
  2.001): **lower bound > 0 AND mean >= +0.02 AND at least 36 of 60 wins.**
* **Guard E (energy)**: B-rules' mean energy per world <= 1.5 x the strongest baseline's.
* **Guard W (wrong rules)**: a wrong rule is an accepted rule that fires on any label-negative row of the full month
  table. Wrong rules accepted per life: mean <= 0.1, and no accepted rule with full-table precision < 0.9.
* **M3b is met** only if the PRIMARY, Guard E, Guard W and S1 all hold.
* SECONDARY (all reported, W/T/L and paired CI where paired; none claimed as a win):
  * S1: B-rules minus each baseline, one-sided paired t "<= 0", Holm over all baselines at family-wise 0.05.
  * S2: per truth rule, precision and recall of every policy; median task of first correct flag per rule.
  * S3: rules: accepted, retired, superseded, wrong (full-table precision), by form; which truth rules were found.
  * S4: citations: share of B-rules' and GE's flagged violations whose cited rule matches a truth rule the row
    violates (fixed form-to-truth mapping, written with the code before tuning); share of flags with a citation.
  * S5: plain micro-F1 and energy of every policy; B-rules with the chooser fixed to `rules-native` (chooser ablation).
  * S6 OOD: no other month exists. After the stream, every policy is frozen (no feedback, no learning) and run on 50
    files from the OOD pool (days 25..31 and odd trip_ids of the misc rows). Leakage guard: a test proves no row of the
    OOD pool appears in any stream file of any tuning or report seed, and tuning reads no OOD row. Same population and
    month, so this is held-out rows, not new data. B-rules minus each baseline on F1m.
  * S7: gates G1..G3 numbers; wall time per life, peak memory (< 1 GB target), discovery and profiling cost.

## Decision rule

* PRIMARY, guards and S1 hold: M3b met; B-rules may become the M3b default only with the owner's approval.
* PRIMARY fails: recorded as negative in `docs/measured.md` under "Track M3b"; nothing is re-tuned on report seeds;
  a next candidate needs its own prereg.
* If GE-sup is the strongest baseline and the PRIMARY fails, the reading is "verified rule learning adds nothing over
  supervised profiling of the same space here", reported as such.

## Stop rule

* One fact step, one cross-check pass, gates G1..G3, one tuning pass (plus at most one edge extension), one report run
  of the PRIMARY, guards, S1..S7. Before the report run the track stops for: hash mismatch, cross-check disagreement,
  a failed gate, failed golden or replay test, free disk below 4 GB, or a commit without the ORDER BY fix.
* After the report run no constant, rule, threshold, grammar or checker changes; a fix is a new world version with new
  seeds. Negative results are reported as negative.

## Limits stated now

* One month of one city's yellow-taxi records, one file; tuning, report and OOD draw from the same month.
* The truth rules are author-written: R6 and R7 rest on the TLC dictionary and fare rules from memory; J1..J3 are
  the author's outlier thresholds. A violation of R1 is a broken identity, not proof that a record is wrong.
* The grammar is author-written and contains the truth forms; derived terms (duration, speed) are given to every
  policy, not found by any.
* The label reveals violation yes / no for every row after each file; a real folder of files has no such labels.
  The product setting (no labels) is closest to GE-unsup, not to B-rules.
* Templates, slices, sizes, quirks, energies and the 300-task stream are author-written.

## What this is not

* Not open-ended discovery: a search in a bounded, author-written grammar, verified on the being's own outcomes.
* Not a data-quality product evaluation on other datasets, and not a claim about other months or cities.
* Not a claim of thinking, understanding or being alive. No LLM is involved in any policy.

## Open questions for the owner

1. PRIMARY metric F1m (precision x macro recall over truth rules) with an energy guard, as written, or reward per
   energy as in M3.
2. Truth set: keep R6, R7 (from memory, R7 subject to the 90% fact check) and J1..J3 with these thresholds?
3. Feedback: per-row labels after every file (as written), or labels only on a fraction of files (closer to product use).
4. Include GE-unsup in the "strongest baseline" set, or report it only as a secondary (it does not use the labels).
5. Approve report seeds 461..520, the 300-task stream, days 25..31 as OOD pool, and thresholds (+0.02, 36/60, 1.5x).
