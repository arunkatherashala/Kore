# Live folder checker (`live`), week 1: design

Written 2026-11-12 before the code. Branch `live-w1` from `dev` 8589a219. A local, rule-based data checker: no
language model, no network, no camera or microphone. It reads one folder the owner opts in to, checks CSV and
Parquet files with rules it has accepted from evidence, cites the evidence for every flag, and asks the owner a few
questions a day. Plain labels only: "nightly consolidation" (week 2) is a batch job, nothing more.

## What this is not

* Not open-ended discovery: rules come from one bounded, author-written grammar (below), as in B2 and M3b.
* Not a judge of truth: a finding means "this row breaks a rule that held on the files seen so far", nothing more.
* Not a writer of the folder: the watched folder is read-only for the program (never written, moved or deleted).
* Not an OS file watcher: it polls. Not a 24-hour result: the week-1 demo is about 30 minutes.

## Commands (`kore-self <owner> <mode> ...`; the owner calls the binary `dl`)

* `live <folder>`: the polling loop (gate below). The old `live [port]` MCP daemon is unchanged: with no argument,
  a port number, or an argument starting with `--`, `live` is the daemon as before; any other argument is a folder.
* `live-report [--day YYYY-MM-DD]`: the day's journal as text (numbers only).
* `live-feedback <finding_or_question_id> right|wrong [note]`: one owner outcome event (author owner).
* `live-why <finding_id>`: rule text, the rule revision, its evidence events, feedback; from the log only.
* `live-replay`: re-derives every rule decision and every finding from the log (and from the file bytes when a file
  with the same SHA-256 is still in the folder); prints mismatches.

## Gate (fail closed, each refusal audited, source `authorize`)

1. `controller.txt` parses (`Controller::parse`; an out-of-range `live_*` value makes the whole file invalid).
2. `live_watch = on` (default off). With the key absent nothing is read, nothing is written.
3. `live_folder` equals the CLI folder after canonicalisation (same rules as `safety::safe_path`: no `..`, no NUL,
   symlinks resolved); the folder must exist, be a directory, not be a symlink, and not overlap the owner directory.
4. No `KILL` file. KILL is checked again before every file and every step, and during the poll sleep (100 ms).
5. `authorize()` allows the internal tool `live_watch` at tier L2 (listed under `[L2]` in `autonomy_policy.txt`).
6. Disk guard: free disk of the owner directory (the scheduler's `free_disk_mb`) >= `live_min_free_disk_mb`.

Controller keys (range; default). Any value outside its range: the controller is invalid (fail closed).

| key | range | default |
|---|---|---|
| `live_watch` | on / off | off |
| `live_folder` | a path, 1..1024 bytes | none (required) |
| `live_poll_secs` | 5..3600 | 60 |
| `live_max_polls` | 1..1000000 | 1000000 |
| `live_max_files_per_run` | 1..100000 | 1000 |
| `live_max_rows_per_run` | 1..1000000000 | 10000000 |
| `live_max_energy_per_run` | 1..1000000000000 | 1000000000 |
| `live_max_file_mb` | 1..1024 | 64 |
| `live_max_rows_per_file` | 1..1000000 | 100000 |
| `live_max_findings_per_file` | 0..100000 | 1000 |
| `live_max_rules` | 1..1000 | 200 (raised from 64 after a dry run on the taxi slices reached 64) |
| `live_questions_per_day` | 0..50 | 10 |
| `live_min_free_disk_mb` | 1024..1048576 | 4096 |

Energy: one unit per 1,000 (row x form) evaluations, plus 1 per file.

## Files (untrusted data)

* Only regular files directly in the folder named `*.csv` / `*.parquet` (any case); no recursion, no symlinks; the
  canonical path must stay inside the canonical folder. Sorted by name.
* Identity = SHA-256 of the bytes (blake3 is not in the offline crate registry; SHA-256 is already used). A file is
  processed once per content; the processed set is folded from the log, so a restart skips what is done. A refused
  file (too large, malformed) is also recorded once, with the reason.
* Caps: file size, rows, 64 columns, 64 KiB per line, 4 KiB per cell, column names 1..64 printable characters.
  Over a cap or malformed: the file is refused with a reason, never a panic (Parquet decoding also runs under
  `catch_unwind`). Parquet: hashed before and after the decode; a change in between skips the file for this poll.
* Column types: Int; Dec2 (every value has at most 2 decimals and the column is not Int: kept as integer cents, so
  money sums are exact integers); Ts (`YYYY-MM-DD hh:mm:ss` text, or a Parquet timestamp; seconds); Str.

## Rule grammar (bounded, author-written; the M3b forms R1..R7, J1..J3 are expressible, none is built in)

Each form is a violation predicate; NULL never fires except `notnull`. Families (one accepted rule per family):

* `notnull(c)`; `neg(c)` (c < 0, Int/Dec2); `thr(c > k)`, k on the ladder {1, 2, 5} x 10^e, e = 0..8 (stored units);
* `order(a, b)`: b < a, two Ts columns; `dur(a, b) > h` hours {1, 2, 4, 6, 12, 24}; `speed(a, b, d) > m` mph
  {50, 70, 90, 120} for a Dec2 column d whose name contains "distance" (hundredths of a mile);
* `month(c, YYYY-MM)`: Ts c outside that month (the month of >= 90% of the file's rows when first proposed);
* `dom(c, V)`: c not in V, for a column with at most 32 distinct values; V = values with a pooled share of at least
  1 per mille over every file seen (recomputed from per-file value counts stored in the log);
* `sum(y, S, tol 1)`: |y - sum S| > 1 cent, y a Dec2 column, S = all other Dec2 columns, or all but one (NULL = 0);
* `imp(c = v -> d = k)`: c categorical, d Dec2, k the value of d on >= 90% of the file's rows with c = v (>= 20 rows).

Taxi mapping: R1 = sum(total_amount, all but trip_distance); R2 = neg(fare_amount); R3 = order(pickup, dropoff);
R4 = month(pickup, 2024-01); R5 = notnull(c); R6 = dom(RatecodeID, V); R7 = imp(RatecodeID = 2 -> fare = 7000);
J1 = dur > 6 h; J2 = speed > 90; J3 = thr(trip_distance > 10000) (hundredths of a mile).

## Evidence and acceptance (B2 shape)

* Example = one processed file in which the form applies to >= 20 rows. Positive if violations <= 10 per mille
  (1%) of the applicable rows, else negative. Per form, examples in log order; every third (3rd, 6th, ...) is held
  out. (Changed while building, before any demo run: a 1-per-mille floor retired a rule as soon as a file had a
  few findings; 1% keeps the rule and flags them.)
* Owner feedback per form: right / wrong counts (below).
* Accept (profiling path): >= 3 training and >= 1 held-out positives, precision (pos / (pos + neg)) >= 0.9 on
  training AND on held-out, and feedback precision >= 0.9 when there is feedback.
* Accept (feedback path): >= 3 owner "right" answers and feedback precision >= 0.9 (for forms that are common, so
  not rare enough for profiling, e.g. negative fares on 1.3% of taxi rows).
* Family winner: among passing forms, first those whose pooled violation share is <= 1 per mille (so a threshold
  flags at most about 0.1% of rows, not 1%), then the most positive support, then grammar order (smallest k first).
* Retire: an accepted rule that no longer passes (new negative examples or "wrong" answers), or is replaced by a
  better family member. At most `live_max_rules` accepted at once (most support first).
* Each acceptance / retirement is a `rule` revision, key `live/<family>`, author `rule:live-b2`, `caused_by` the
  evidence events (the most recent 64 example files plus every feedback event on the form, capped at 64),
  `supersedes` the family's previous revision. A decision step runs after every file and before every poll when new
  feedback exists; its decisions are listed in a `live_decide` event so replay can compare them.

## Findings, questions, feedback

* Finding = one event per (file, row, rule): finding id, file SHA-256, row index, the accepted rule revision id
  (whose causes are the evidence). At most `live_max_findings_per_file` events per file; the rest are counted.
* Questions (owner's time budget, `live_questions_per_day`, default 10): 3 of 10 (`(3q + 5) / 10`) are reserved
  for RANDOM UNFLAGGED rows, drawn by a seeded draw (seed = SHA-256 of file hash and day, logged) over the rows of
  the file just checked; the rest go to the most uncertain item of that file: fewest owner answers on the form
  first, then the least support; candidates near the threshold (pooled violation share <= 10x the floor) count.
  At most one question of each kind per file, so the first files of a day use the budget (limit).
* Answers: finding question / finding: right = the flag is correct, wrong = the row is fine. Row question:
  right = the row is fine, wrong = it should have been flagged; every candidate form firing on that row gets a
  "right" (on wrong) or "wrong" (on right), and a random-row "wrong" counts as a miss.
* Questions expire after 48 h: logged as `live_expired`, never counted as right. An expired id is refused.
* Recall estimate: TP = flagged rows x feedback precision; FN = unflagged rows x miss share of answered random-row
  questions; recall = TP / (TP + FN), printed with both sample sizes, "too few samples" when random answers < 10 or
  finding answers < 5.

## Storage (KORE only)

* The versioned log (sources `live`, `live-owner`), `<owner>/live/journal.kore` (typed rows, no JSON text column),
  `<owner>/live/health.kore`; and `<owner>/sched/health.kore` replaces the scheduler's `sched_health.jsonl`
  (the JSONL writer is removed). A test checks the owner directory holds no `.json` / `.jsonl` file.

## Demo and the 24-hour run

Demo: `kw/live-demo/` (taxi slices, never committed), temp home `kw/live-demo-home/`, about 30 minutes, one slice
added every few minutes. The 24-hour command for the owner (controller with `live_poll_secs = 60`,
`live_max_polls = 1440`, `live_watch = on`, `live_folder = <folder>`; `live_watch` under `[L2]`):

```
# once, by hand (a fresh home; the folder holds the files to watch; the owner adds files during the day)
mkdir -p C:/Users/skathera/kw/live-demo-home/day1/demo
printf '[L2]\nlive_watch\n' > C:/Users/skathera/kw/live-demo-home/day1/demo/autonomy_policy.txt
printf 'live_watch = on\nlive_folder = C:/Users/skathera/kw/live-demo/folder\nlive_poll_secs = 60\nlive_max_polls = 1440\nlive_questions_per_day = 10\n' > C:/Users/skathera/kw/live-demo-home/day1/demo/controller.txt
# the run (about 24 h: 1440 polls of 60 s); stop early with: touch C:/Users/skathera/kw/live-demo-home/day1/demo/KILL
KORE_SELF_HOME=C:/Users/skathera/kw/live-demo-home/day1 C:/Users/skathera/kw/target-dev/release/kore-self.exe demo live C:/Users/skathera/kw/live-demo/folder
# afterwards (read-only)
KORE_SELF_HOME=C:/Users/skathera/kw/live-demo-home/day1 C:/Users/skathera/kw/target-dev/release/kore-self.exe demo live-report
KORE_SELF_HOME=C:/Users/skathera/kw/live-demo-home/day1 C:/Users/skathera/kw/target-dev/release/kore-self.exe demo live-replay
```

Answers during the run: `kore-self demo live-feedback <id> right|wrong [note]` from another shell (same
`KORE_SELF_HOME`). A file check or decision records the state it was computed from (`basis=` = number of live
events folded), so an answer written by the other process between the fold and the commit does not break the
replay; the commit retries when the log changed under it.

## Limits (stated now)

* The grammar is author-written; R1 (26% of taxi rows) and R2 (1.3%) are not rare, so profiling cannot accept them;
  only owner answers can. Thresholds come from a ladder, not from the data.
* One file = one example: few files give weak support (3 + 1 examples, the weakest part, as in B2).
* Question placement favours the first files of a day; the random draw covers one file, not the whole day.
* The log grows by about 25 KB per file (evidence lines); a 24-hour run at one file a minute is ~36 MB.

## Week 2 (design notes only, nothing built)

* Nightly consolidation (a batch job, run once a day under the same gate and a new key, default off): fold the
  day's log once, write a compact state table (per-form counts, accepted set, open questions) as a KORE file
  so that a restart folds only the tail (today every step folds the whole log); drop forms that were never
  near acceptance after N files; re-run every decision from the compact state and compare (replay as the guard).
* Curiosity budget: a share of the daily question budget (key, default 0, fail closed) for forms whose
  acceptance is closest to flipping (one more example or answer decides it), measured against the plain
  "most uncertain" order on the same days before it may be switched on.
* Needed first: a test that the compact state equals the full fold; per-day random draws over the whole day
  (not the first files); a recall estimate per rule family; the 24-hour run's health numbers (fold time per
  step as the log grows).

### Week 2 additions from the 24-hour run (owner, 2026-11-13)

* **Poisoning fix.** Found on a throwaway copy of day1: one 44-row file with 4 outlier rows (9%) retired the speed
  and passenger-count rules and loosened duration (4 h -> 24 h) and the distance/fare/total thresholds 2.5-5x,
  because a file counts against a rule when more than 1% of its rows break it. Fix: weigh evidence by rows, not
  files; rows that break an accepted rule are not evidence against it; a rule supported by many files cannot be
  retired by one small file. **Owner feedback can still change or retire a rule even when data cannot.**
  Test, pass/fail written down before the fix is built: the same 44-row poisoning file (4 outliers: 210.82 mi in
  3 h 06 min, the same in 3 s, 2.14 mi in 23 h, 3 s / 0.08 mi / 8 passengers) is fed to a copy of the same state
  before and after the fix. Pass = after the fix no accepted rule is retired or loosened by that file, all 4
  outlier rows are still flagged, and a "wrong" owner answer still retires or replaces the rule it names.
  Before the fix the test is expected to fail (it did on 2026-11-13).
  *As built (branch live-w2):* key `live_robust_evidence` (default off, on/off only; off = the decisions and the
  log are byte-identical to week 1). When on, a rule that is accepted now is judged by `check_robust`: the same
  support and feedback conditions, but each split's precision is measured on the applicable rows of its example
  files, not on the count of files; and it stays while it passes unless the family winner is a *stricter* form of
  it (smaller threshold, smaller normal set). Rules not accepted yet are decided as in week 1. The decide event
  header carries ` robust=on`, so `live-replay` re-derives each step with the options it was taken with.
  What was built differs from the sentence above in one point: rows that break an accepted rule still count (as
  rows) against it; one small file cannot outweigh many, a large file with many broken rows still can.
  *Result (2026-11-13, copies of the day1 state after 11 files, binary live-w2):* plain: the poisoning file made
  6 decisions (retired dom:passenger_count and the speed rule; duration 4 h -> 24 h; distance 50 -> 500 mi, fare
  and total $200 -> $1,000): **fail**, as expected. Robust: 0 decisions; all 4 outlier rows flagged (11 findings:
  speed, distance, fare, total, duration, passenger count); one "wrong" answer on the 4 h rule then replaced it
  with 24 h at the next step: **pass** on all three. `live-replay` on both copies: 0 mismatches.
* **Answers per rule.** q7 (210.82 mi, 3 h 06 min) was answered "wrong (row fine)", but the row is still flagged by
  4 other rules (speed, distance, fare, total): one answer reaches only the rule behind that question. A question
  on a flagged row must list every rule that fired on it, and the owner answers each rule (right/wrong per rule);
  a row-level "the row is fine" answer is recorded as wrong on every listed rule only when the owner says so.
  *As built (branch live-w2):* a finding question lists every accepted rule that fired on its row (`R|finding id|code`
  lines in the question event; logged findings only, so each listed rule has an id that can be answered); rule 1 is
  the question's own finding. The question text names them ("Rules that fired on this row: 1 = ... (F...); 2 = ...")
  and `live-report` shows each with its own status. `live-feedback <question id> right|wrong` answers rule 1 only (as
  in week 1); `live-feedback <finding id> ...` answers that rule; `live-feedback <question id> right|wrong --all-rules`
  gives the one answer to every listed rule that is still open (event field `scope=all`). No key: it adds text and
  one option, and an answer without `--all-rules` does exactly what it did in week 1. Questions asked before this
  build list no rules. Test: `a_finding_question_lists_every_rule_that_fired_and_each_answer_reaches_only_its_rule`
  (a row breaking the sum and the time order: the question id credits only rule 1; `--all-rules` credits both;
  replay 0 mismatches).
* **Conditional sign rule `neg-unless`.** q9 (Q5d9a9f119e88, row 1567 of file 7) and q10 (Q497a529b3293, row 2768
  of file 8) are dispute/refund rows (payment_type = 4) where every amount is negative, flagged only by
  `Airport_fee >= 0`. Owner: negatives are normal on payment_type 3/4 rows and wrong on normal paid trips. The
  grammar cannot say this today (`neg` has no condition; `imp` is "c = v implies d = k", not "unless c in V").
  New form `neg-unless(d, c, V)`: d < 0 and c not in V, c categorical with at most 32 values, V = the values of c
  on which d is negative on >= 90% of the negative rows (>= 20 negative rows), one family with `neg(d)` (the
  stricter form with the same support wins, as today). Additive: a new form in the grammar behind a key (default
  off, fail closed); existing accepted rules unchanged while it is off. Test, pass/fail written down before it is
  built: on a copy of the day1 state with the key on, `neg|Airport_fee` is replaced by
  `neg-unless|Airport_fee|payment_type|3;4`; rows 1567 (file 7) and 2768 (file 8) are no longer flagged; a
  synthetic payment_type = 1 row with Airport_fee -1.75 is still flagged; with the key off, findings are identical
  to today. q9 and q10 stay open (owner, 2026-11-13) until this is built, so their answers are not taken against
  the whole `neg` rule.
  *As built (branch live-w2):* key `live_neg_unless` (default off). When on, each checked file also stores, for
  every number column d with negative rows, the value counts of each categorical column on those rows (`U|` lines,
  file header `negu=on`); `neg-unless` statistics come from these counts (files checked before carry none: no
  example). Proposal per d, from the pooled counts: at least 20 negative rows; V = the most frequent values of c
  until they cover >= 90% of them (NULL never in V, at most 4 values); one guard added before the first run: V
  must be rare, at most 10% of all rows of c (otherwise "unless VendorID = 2", 75% of all rows, would qualify);
  the rarest qualifying c wins. Family `neg:d`; on a tie with `neg(d)` the refinement wins, and under
  `live_robust_evidence` it may replace an accepted `neg(d)` (it is not loosening by one file: it needs its own
  B2 support). The decide event header carries ` neg_unless=on`. Unit test
  `neg_unless_is_proposed_from_pooled_counts_and_refines_the_plain_sign_rule`.
  *Deviation from the written test:* it cannot run "on a copy of the day1 state": the day1 file events carry no
  counts and files already checked are not checked again. Run instead: three fresh homes fed the same 11 day1 file
  copies one by one in the day1 order, then the synthetic payment_type = 1 row (41-row file): A = week 1 binary,
  B = live-w2 key off, C = live-w2 key on.
  *Result (2026-11-13):* key off identical: A and B have the same findings and decisions (196 findings, 73
  decisions); the only difference is the per-rule question text of the item above: **pass**. Key on (C):
  `neg-unless` was never proposed, so `neg|Airport_fee` was not replaced: **fail**; rows 1567 and 2768 still
  flagged: **fail**; the synthetic payment_type = 1 row flagged: **pass** (by `neg|Airport_fee`); replay 0
  mismatches. Why: the data does not support "unless payment_type 3 or 4". In the 6 CSV day1 files 11 rows have a
  negative Airport_fee: 7 on payment_type 4, 1 on 3, **3 on 2 (cash)**, so {3, 4} covers 73% (< 90%), and {2, 3, 4}
  is 18% of all rows (not rare). The 3 cash rows are full reversals too (fare, surcharge, total and Airport_fee
  all negative). The pattern in the data is "the whole row is a reversal", not a payment type. No threshold was
  changed after this run (that would be tuning on the test); a different form is the owner's decision.
  Seen on the way: in the fresh runs `neg|Airport_fee` was itself retired by the last, 41-row file (1 negative
  row = 2.4% > 1%), the poisoning weakness again; with `live_robust_evidence` on it would stay.
  Owner (2026-11-13): `live_neg_unless` stays off.
* **Generic sign rule `neg-with` (owner, 2026-11-13; written before any code).** "d < 0 is fine when another
  column e of the same row is also < 0", with e learned from the data, never named by hand. Form
  `neg-with(d, e)`: violation = d < 0 and not e < 0 (e NULL counts as not negative). Family `neg:d` (one rule per
  d, as today). Key `live_neg_with`, default off, on/off only; off = week 1 decisions and log.
  How e is learned (fixed now, before any run): each file checked with the key on stores, for every number column
  d, its negative rows n_d and, for every other number column e, how many of them also have e < 0 (`W|` lines),
  plus the rows with e < 0 per column. Pooled over those files, a candidate e for d needs: at least 20 negative
  rows of d; e < 0 on at least 90% of them; e < 0 on at most 10% of all rows (a rare sign, like the rarity guard of
  `neg-unless`). The best e: the highest share, then the rarest, then the column name. The statistics of
  `neg-with(d, e)` come from the same counts, and acceptance is B2 as today (3 + 1 example files at precision
  0.9). On a tie with `neg(d)` the refinement wins; under robust it may replace an accepted `neg(d)`.
  **Test, pass/fail written down before the build:**
  - Data. Training: the 12 day1 slices (offsets k x 240,000, k = 0..11), fed one by one in that order to a fresh
    home with the key on (home B: the same with the key off). Held-out: 12 new slices of 3,000 rows at offsets
    k x 240,000 + 120,000 of the same January file (rows never used by day1 or any test), made by the same
    `demo.rs` helper with an offset, then fed one by one to a copy of each trained home. If the held-out slices
    hold fewer than 20 rows with Airport_fee < 0, more slices are added at offsets k x 240,000 + 60,000, then
    + 180,000, before anything else is looked at; if still fewer than 20, the test is "not decidable".
  - Ground truth on held-out rows with Airport_fee < 0 (owner's words: "negatives are normal on reversal rows,
    wrong on normal paid trips"): a row is a reversal when fare_amount < 0 and total_amount < 0; else it is a
    normal trip whose negative Airport_fee is wrong.
  - P1: after training, the accepted rule of family `neg:Airport_fee` is `neg-with|Airport_fee|e` for some e the
    brain chose (any e passes; which e is reported).
  - P2: on held-out, at most 10% of the reversal rows with Airport_fee < 0 are flagged by the `neg:Airport_fee`
    rule (week 1 flags all of them while `neg|Airport_fee` is accepted).
  - P3: on held-out, every normal-trip row with Airport_fee < 0 is flagged; and one synthetic held-out row
    (payment_type 1, positive fare and total, Airport_fee -1.75) added as the last file is flagged.
  - P4: every other `neg-with(d, e)` the brain accepts (generic: any d) is listed, and on held-out each one
    breaks on at most 1% of its applicable rows (a valid rule, not a hole).
  - P5: key off (home B) gives the same findings and decisions as the week 1 binary on the same feed.
  - P6: `live-replay` 0 mismatches on both homes.
  Pass = P1..P6 all pass. Nothing is tuned after the held-out run; a failure is reported as it is.
  *As built (branch live-w2, 3c82b9d3):* as written above (`W|d|e|n` lines, file header `negw=on`, decide header
  ` neg_with=on`); `demo.rs` takes `LIVE_DEMO_OFFSET` (held-out slices) and `LIVE_DEMO_ALL_CSV` (CSV copies of the
  same rows, used only to count the ground truth, never fed). Unit test
  `neg_with_learns_the_companion_column_from_counts_and_refines_the_plain_sign_rule`.
  *Result (2026-11-13; training = the 12 day1 slices regenerated, the 11 compared byte-identical to day1's; held-out
  = 12 slices at + 120,000, 36,000 rows, 56 with Airport_fee < 0, so decidable; homes W key on, WB key off, WA week
  1 binary):*
  - P1 **pass**: `neg|Airport_fee` was replaced during training by `neg-with|Airport_fee|fare_amount` (e chosen by
    the brain).
  - P2 **pass**: held-out reversal rows with Airport_fee < 0 flagged by the rule: 0 of 56 (key off: 56 of 56).
  - P3 **pass**, with a limit: the held-out slices hold no normal trip with a negative Airport_fee (all 56 are
    reversals), so only the synthetic row tests it; it is flagged.
  - P4 **pass**: 8 `neg-with` rules accepted (Airport_fee, congestion_surcharge, extra, improvement_surcharge,
    mta_tax, tolls_amount, total_amount with e = fare_amount; fare_amount with e = improvement_surcharge); each
    breaks on 0 of 36,000 held-out rows.
  - P5 **pass**: WB and WA have the same findings and decisions (523 findings); the reports differ only in the
    free-disk number.
  - P6 **pass**: `live-replay` 0 mismatches on W and WB.
  Effect: with the key on, 436 findings instead of 523 over the same 25 files. Not tested (no labels): a reversal
  row that is itself wrong is no longer flagged by these sign rules; other rules (sum, thresholds) still apply.
* **Planted-errors recall test (owner, 2026-11-14; written before any data is made).** How many known errors does
  the checker find? Nothing here touches the day1 or day2 homes; everything runs in fresh homes under scratch.
  - Training: a fresh home fed the 12 day1 slices (scratch copies) one by one, with the day2 settings
    (`live_robust_evidence = on`, every other Week 2 key off), binary live-w2.
  - Test files: 4 new slices of 3,000 rows at offsets k x 240,000 + 180,000, k = 0..3 (rows used by no day1, day2,
    held-out, smoke or 44-row file; checked by range before planting), written as CSV. 100 errors are planted, 25
    per file, in rows chosen by a fixed seed (different rows for every error, none in the first 40 rows), 10 of each
    type below. Each plant changes only the named fields; `total_amount` is recomputed so the sum stays right,
    except in type 1.
    1. total wrong: `total_amount` + 5.00.
    2. time order: dropoff 10 minutes before pickup.
    3. long trip: dropoff = pickup + 10 h (distance unchanged).
    4. too fast: distance 80 miles, dropoff = pickup + 10 min.
    5. negative tip on a card trip: payment_type 1, `tip_amount` -3.00.
    6. passengers: `passenger_count` 9.
    7. rate code: `RatecodeID` 7 (not a TLC code).
    8. wrong month: pickup and dropoff moved to 2023-06 (same times of day).
    9. huge fare: `fare_amount` 900.00 (distance and times unchanged).
    10. old surcharge: payment_type 1, `improvement_surcharge` 0.30.
  - Control: the same 4 files without the plants, fed to a second copy of the trained home.
  - "Caught" = at least one finding (any rule) on the planted row. The answer key (file, row, type) is written to a
    file before the test files are fed.
  - P1: at least 80 of the 100 planted rows are caught.
  - P2: each type: at least 7 of 10 caught (a type below that is a named gap, reported as such).
  - P3: findings on rows that were not planted: at most 5 more than the control run on the same rows.
  - P4: `live-replay` 0 mismatches on both homes.
  Pass = P1..P4. Nothing is tuned after the run; misses are listed by type with the rule that would be needed.
  *Result (2026-11-14, binary live-w2 w2c, robust on; answer key sha256 fbe2fb52...):* **90% on the 10 known
  planted types; this is not the real recall** (real errors are of unknown kinds and frequencies; the random
  unflagged-row answers are the only real-recall estimate, still too few). P1 **pass**: 90 of 100
  caught (all 90 by a finding the control does not have). P2 **fail**: types 2-10 caught 10 of 10 each; type 1
  (total + 5.00) **0 of 10**, a named gap. P3 **pass**: on the other rows the test and the control have the same
  findings (difference 0). P4 **pass**: replay 0 mismatches on both homes. Overall: **fail** (P2).
  Why type 1 is missed: no `sum(total_amount, ...)` rule was ever accepted. In the 12 training slices 23.2% of the
  rows break every sum form: 7,863 of 36,000 have total = parts - 2.50 (on these rows `extra` already holds the
  2.50 congestion surcharge, e.g. extra 3.50 = 1.00 + 2.50), 257 have -4.25, 189 have -1.75. One sum over fixed
  columns cannot hold for both kinds of rows. Needed: a sum rule with a learned condition (which rows count
  `congestion_surcharge` inside `extra`), or the owner's reading of the TLC data dictionary (Week 3 "trusted
  reading"). Not built; nothing tuned.
* **Conditional sum `sum-if` (owner, 2026-11-14; written before any code).** The brain learns the condition
  itself; no column or value is named by hand. Form `sum-if(y, S, z, c, V)`: on rows with c in V, y = sum of S
  without z; on the other rows, y = sum of S (S, z: Dec2 columns as in `sum`; NULL = 0; tolerance 1 cent).
  Family `sum:y` (one rule per y, as today). Key `live_sum_if`, default off, on/off only; off = week 1.
  How it is learned (fixed now): each file checked with the key on stores, for every `sum` form (y, S) it
  evaluates whose violation share in that file is between 1% and 50%, and for every z in S and every categorical
  column c (at most 32 values): per value v of c, the rows, the violations of sum(y, S) and of sum(y, S - z). Pooled
  over those files, V = the values of c on which sum(y, S - z) breaks on at most 1% of the rows while sum(y, S)
  breaks on more than 50%; the candidate needs >= 20 rows in V, sum(y, S) breaking on at most 1% of the rows
  outside V, and V not all values of c. The best candidate per y: the fewest pooled violations, then the fewest
  values in V, then the codes. Its statistics come from the same counts; acceptance is B2 as today.
  **Test, pass/fail written down before the build:**
  - Training: a fresh home fed the 12 day1 slice copies one by one, `live_robust_evidence = on` and
    `live_sum_if = on` (every other Week 2 key off). Control home: the same with `live_sum_if` off.
  - Test: the same 4 planted files and answer key as the planted-errors test (sha256 fbe2fb52...), fed after the
    training to a copy of each home; the unplanted control files to a second copy.
  - P1: after training, a `sum-if` rule for `total_amount` is accepted (c, V and z are whatever the brain chose;
    reported).
  - P2: type 1 (total + 5.00): at least 7 of 10 caught.
  - P3: types 2-10 each still at least 7 of 10; on the unplanted rows the key-on test copy has at most 5 more
    findings than its own control copy.
  - P4: on the frozen held-out rows (read only, evaluated by a script, never fed) the learned rule breaks on at
    most 1% of the rows.
  - P5: with the key off, findings and decisions equal the planted-errors run (the earlier binary, same feed).
  - P6: `live-replay` 0 mismatches on every home.
  Pass = P1..P6. Nothing is tuned after the test; a failure is reported as it is.
  *As built (d5dac2fc):* as written (`S|z|c|v|n|vf|vm|code` lines, file header `sumif=on`, decide header
  ` sum_if=on`); unit test `sum_if_learns_the_condition_from_counts_and_refines_the_plain_sum`.
  *Result (2026-11-14, binary w2d; homes S key on, K key off):* P1 **fail**: no `sum-if` rule was proposed.
  P2 **fail**: type 1 caught 0 of 10. P3 **pass** (no change: 483 / 360 findings, as without the key). P4 not
  reached (no rule). P5 **pass**: key off gives 483 / 360 findings, as the earlier planted-errors run. P6 **pass**:
  replay 0 mismatches on all 4 homes. Overall **fail**.
  Why (measured on the 36,000 training rows): for VendorID 1 (8,892 rows) the full sum breaks on 93.4%, the sum
  without congestion_surcharge on 5.0%, the sum without congestion_surcharge **and** Airport_fee on 0.0%; for
  VendorID 2 (27,108 rows) the full sum breaks on 0.2%. VendorID 1 rows carry both the congestion surcharge and
  the airport fee inside `extra`. The form drops one column z; one column is not enough (5.0% > 1%), so V stayed
  empty. Needed: z as a set of up to 2 columns (learned the same way). Not built; nothing tuned.
* **`sum-if` with a 2-column set (owner, 2026-11-14; written before any code; final limit: 2 columns; if this
  fails, the next route is the Week 3 dictionary, not a bigger form).** z becomes a set Z of 1 or 2 columns of S:
  on rows with c in V the sum is S without Z. Code `sum-if|y|S|Z|c|V` (Z, S, V sorted, `;`-joined; old 1-column
  codes read the same). Counts: as before, for every sum form with a 1%..50% violation share in the file, now for
  every Z (each column and each pair of columns of S). Proposal and thresholds unchanged (inside V: S - Z breaks
  on <= 1% and S on > 50%; >= 20 rows in V; outside V: S breaks on <= 1%; V not every value); best per y: fewest
  pooled violations, then fewer columns in Z, then fewer values in V, then the code. Same key `live_sum_if`.
  **Test (same data, homes and answer key as the 1-column test):**
  - P1: after training a `sum-if` rule for `total_amount` is accepted (Z, c, V reported).
  - P2: type 1: at least 7 of 10 caught.
  - P3: types 2-10 each at least 7 of 10; unplanted rows: at most 5 more findings than the own control copy.
  - **P4 (must pass): on the frozen held-out rows (read only, script, never fed) the accepted rule breaks on at
    most 1% of the rows.**
  - P5: key off = the earlier planted-errors run (findings and decisions). P6: replay 0 mismatches on every home.
  - Reported in any case: how many (sum, Z, c) combinations were counted, how many met the proposal criteria
    (candidates), and for every candidate its break rate on the held-out rows; a candidate breaking on more than
    1% there is counted as a fake rule.
  Pass = P1..P6.
  *Result (2026-11-15, c96bf75c, binary w2e; homes S2 key on, K2 key off):* **pass**.
  - P1 pass: `sum-if|total_amount|<the 8 parts>|Airport_fee;congestion_surcharge|VendorID|1` accepted (Z, c and V
    chosen by the brain). Survey: 180 (sum, Z, c) combinations counted, 1 candidate.
  - P2 pass: type 1 caught 10 of 10. P3 pass: types 2-10 10 of 10 each; unplanted rows: test - control = 0.
  - P4 pass: frozen held-out, 36,000 rows: the rule breaks on 73 (0.20%; VendorID 1: 0 of 8,669; VendorID 2: 73 of
    27,331). Fake rules: 0 of 1 candidate.
  - P5 pass: key off 483 / 360 findings, as the earlier run. P6 pass: replay 0 mismatches on all 4 homes.
  On the known planted types: 100 of 100 (not the real recall). With the key on, the control files get 61 more
  findings (421 vs 360): real rows where the learned sum breaks; not yet reviewed by the owner.
* **Night re-check (owner, 2026-11-14; plan before code).** Rules learned later never reach files checked
  earlier: a row that today's rules would flag stays unflagged in the log. `kore-self <owner> live-recheck <folder>`
  re-checks every file of the opted-in folder whose bytes are already in the log (same SHA-256), with the rules
  accepted now. Key `live_recheck` (default off, on/off only). Gate as for `live`: valid controller,
  `live_watch = on`, `live_recheck = on`, the CLI folder equal to `live_folder`, no KILL (checked before every
  file), `live_watch` allowed under [L2], free disk above `live_min_free_disk_mb`; each refusal is audited.
  What it writes: one `live_recheck` event per file: header `live recheck sha=... step=<decision steps so far>
  basis=<live events so far> now=<findings now> new=<n> cleared=<m>`, then `+|row|family|code|rev` for each finding
  the rules give now whose finding id was not logged before, and `-|finding id|family` for each logged finding of
  that file the rules now accepted do not give (capped at `live_max_findings_per_file` lines each). Nothing else:
  no evidence, no learning, no questions, no rule decisions; the original findings stay as they were (append only).
  `live-report` gets a "re-check" section (files re-checked, new, cleared, examples); `live-replay` re-derives each
  re-check event from the state at its basis and the file bytes (when the file is still in the folder).
  "Night": the owner runs it (or schedules it later; no scheduler is added now). Files no longer in the folder or
  changed are skipped and counted. Tests: key off -> refused and audited; a rule accepted after a file was checked
  gives `+` lines on a re-check; a retired rule gives `-` lines; the accepted rules and the open questions are the
  same before and after; KILL before a file stops it; replay 0 mismatches.
* **Builds.** One `CARGO_TARGET_DIR` per worktree: a shared target folder reused another worktree's stale crate
  (cargo trusts file times). The live binary always runs from a copy in `kw/live-bin/`, never from a target folder.

## Day2 result and robust compare (2026-11-16)

* Day2 (binary w2c, robust on): 12/12 files, 36,000 rows, 328 findings, 1 decision (retire
  `imp:passenger_count=5:improvement_surcharge`, held 7+/1-), 20 questions (10 answered right, refund rows open),
  replay 0 mismatches. Three stops from outside: 11-14 11:55 disk_low (254 MB); 11-15 ~20:23 feeder and live killed
  from outside (restart 11-16 00:12); 11-16 ~10:22 live stopped after the last file (no exit line); KILL 16:05.
* Robust on vs off on day2-start copies, same 12 files: on 328 findings (equal to the real run), off 247; off
  loosens `thr:extra` 10 -> 20 and `thr:tolls_amount` 20 -> 50. With the owner's answers matched by file + row only
  1 of 8 matched (all compare runs in one day, cap 10 questions a day) and changed nothing. The 81 rows only robust
  flags: 68 `extra` (CSV part: VendorID 1, pickup LGA, extra 10.25 / 11.75) and 13 `tolls_amount` 20..50 (mostly
  RatecodeID 3, Newark). They look like normal rows: robust kept the old strict thresholds (too careful here).

## Week 3 (pre-registered 2026-11-16, before any code)

### Trusted reading (owner ok 2026-11-16)

1. Sources: only files the owner approves, listed with their SHA-256 (TLC data dictionary: the PDF SHA-256 and the
   owner's .txt copy SHA-256 are both recorded). Local only, no network; key `read_trusted` default off, fail closed.
2. What is read is stored only as a guess (".kore" event: claim, source SHA-256, line), never as a rule.
3. Each guess is tested on the training slices: supported / contradicted / not testable. The frozen held-out is the
   final check only.
4. A guess becomes a rule only with the owner's approval; without approval no decision changes (key off: replay and
   decisions identical).
5. Cross-checks to run: the +2.50 sum breaks (owner: reporting quirk), VendorID 1 `extra`, refund rows, RatecodeID 99,
   passenger_count 0 (owner: missing value).
* Pass/fail: P1 every guess cites source SHA-256 + line; P2 no network use (test); P3 no rule changes without approval;
  P4 approved rules do not raise the frozen held-out break rate; P5 every contradicted guess is in the report.

### thr-if: a threshold with a condition (owner ok 2026-11-16)

Form `ThrIf(x, c, V, T)`: for rows with `c = V`, `x <= T`; other rows keep the plain `thr:x` threshold. Code
`thr-if|x|c|V|T`, family `thr:x`, may refine `thr:x` under robust. The brain picks `c`, `V` and `T` itself from the
data (one condition column with few distinct values, one value); no column names are written in the code. Key
`live_thr_if` default off.
* P1 learning: on the day2-start copy + day2 files with the key on, the brain itself proposes and accepts a `thr-if`
  for `extra` and for `tolls_amount`; the report lists how many (x, c, V) candidates were tried and which.
* P2 the 81 rows: at least 90% of the 81 rows that only robust flags are no longer flagged, robust still on.
* P3 no loss: rows with `c != V` get exactly the findings they get with the key off; on the planted test (+180000)
  the planted threshold types are still caught 10/10 each (on known planted types; not real recall).
* P4 frozen held-out (compulsory): each accepted `thr-if` breaks on at most 0.5% of the held-out rows with `c = V`;
  fake rules (accepted, then more than 1% breaks on held-out) = 0; candidates tried and fakes are reported.
* P5 key off: findings and decisions equal to before. P6 replay 0 mismatches.
* Limit: one condition column, one value. If it fails, the conditions go to the dictionary route.

### Day3 (owner ok 2026-11-16)

Home = day2 end copy (`kw/live-demo-home/day3`, untouched start copy `day3-start`); controller = day2 plus
`live_neg_with = on` only (robust on, sum-if off); binary w2e; data offset +30000 (overlap 0 by range and by row
content with day1, day2, held-out, planted, smoke, poison and synthetic files).
* Pass/fail: P1 refund rows (fare < 0) stop getting `neg` findings once a `neg-with` rule is accepted; P2 the refund
  questions stop; P3 other findings behave as in day2 (no new rule family beyond what the data supports); P4 replay 0
  mismatches; P5 disk never below 8 GB.

### Auto-resume after a reboot or a sleep (owner ok 2026-11-17; used from day4)

Why: the day1 and day2 runs stopped 3 times because the laptop rebooted unexpectedly (Kernel-Power 41, bugcheck 0,
one 0x133 on 11-13); day3 slept 01:18-10:03 (Kernel-Power 506/507), the process lived but the feeder's 2-hour
counter paused.

| # | Part | As built |
|---|---|---|
| A1 | Run lock | `<home>/demo/live/run_lock.kore` (KORE rows, written once) with an OS file lock (`File::try_lock`) held for the whole run, taken after the KILL check and before the authorize step. The OS drops the lock when the process ends, also on a crash or a reboot, so a stale lock never blocks. A second start is refused and audited (`live_running`). |
| A2 | Start script | `scripts/live_run.sh`: starts the live checker; if it ends within 10 s (refused, e.g. already running) no feeder is started. |
| A3 | Feeder by the clock | the next file is due `interval` seconds after the last `added ... epoch=` line of feeder.log; an overdue file (after a sleep or a reboot) is added at once, one at a time. |
| A4 | Start after logon | a Task Scheduler task at logon of the owner's user, created by the owner by hand. |
| A5 | Safety | resume = the log has runs without a stop event (`live run start` minus `live run stop` minus the runs already covered by a `live resume` event; counted, not ordered: events carry whole seconds). Before a resume: KILL absent, at most 3 resumes per UTC day, free disk at least 8192 MB, replay 0 mismatches; otherwise refused and audited (`live_resume_limit`, `live_resume_disk_low`, `live_resume_replay`). |
| A6 | Key | `live_auto_resume`, default off: no lock file, no resume, nothing changes. |
| A7 | Report | `live resume stopless_runs=k ...` event; with the key on, `live-report` adds `runs: n started, m stopped with a stop event, r resumed`. |

* Limits: the run resumes **only after the owner logs on** (a logon task, not a service; nothing runs before logon).
  A sleep is not a stop: the process continues after wake and the feeder catches up by the clock. The reboots
  themselves are a laptop problem (reported to IT by the owner), not fixed here.
* Results (2026-11-17, branch resume-w3, binary kore-self-resume-w3 cfb8d0e2...): kore-self tests 728 passed,
  0 failed (golden tests unchanged). P1 duplicate start refused by the lock (test and script: `live exit=3 at start
  ... no feeder`, one feeder) **pass**; P2 resume after a run without a stop event logged **pass**; P3 KILL: no resume
  **pass**; P4 replay 0 mismatches after a resume, no file checked twice **pass**; P5 the 4th resume on one day refused
  **pass**; P6 key off: no lock file, no resume, run as before **pass**; P7 script on a scratch home: an overdue file
  added at once, then one file per interval (21 s, 21 s with interval 20 s), `runs:` line in the report, replay 0
  **pass**. Not tested: a real reboot and the logon task (the owner creates it for day4).

### Own ideas (S1, owner ok 2026-12-03; pre-registered before code)

What: a key `live_idea_search` (default off). The brain is not given whole rules: it gets pieces, a condition
(`c = V`, `c != V`, `e < 0`, `e >= 0`) and a body (`x <= k`, `x >= 0`, `y = sum S`). After each file it looks at the
rows where its own plain rules break, searches for the condition that explains at least 90% of those breaks, and
writes new rules from the pieces: the plain rule "unless the condition" (same family, may refine it) and, on the
rows of the condition, its own body (a threshold, or a sum without 1..3 columns found by search). New rules are
normal forms: they are counted on the next files and accepted only on evidence (train and held files, precision
0.9), like every other rule. No column name and no value is written in the code. It is a bounded search over these pieces, nothing more.
* P1 blind test (main): with `live_neg_with` and `live_sum_if` off and no thr-if form, on the day2-start copy and the
  day2 files, the brain accepts own-idea rules equivalent to at least 2 of 3: neg-with (Airport_fee unless fare < 0),
  sum-if (total without Airport_fee and congestion when VendorID = 1), thr-if (extra or tolls with a condition).
* P2 fake rules: on the frozen held-out, every accepted own-idea rule breaks on at most 1% of its applicable rows.
* P3 a new rule we never wrote that the owner marks right (owner's answer).
* P4 the 81 rows only robust flags: fewer flagged with the key on.
* P5 replay 0 mismatches. P6 key off: findings and decisions equal to before.
* Limits: one condition per rule; condition values must be categorical; taxi table data only.
* Result (2026-12-04, branch idea-w3, binary kore-self-idea-w3b 588e008f...; day2-start copy + the 12 day2 files,
  robust on, `live_neg_with` and `live_sum_if` off, key on; control = the same with the key off):
  * First run (before the fixes below): sum-if found, but `neg(Airport_fee)` got "unless VendorID = 2" (a tie
    broken by code order) and 42 own rules were accepted, most of them copies of plain thresholds under a condition
    that holds on almost every row (`store_and_fwd_flag = N`); the 81 rows were not helped. Fixes, written before the
    second run: a condition that holds on more than half of the rule's rows is not an explanation; between two own
    ideas the one that checks more rows wins a tie; an accepted rule is replaced by its own exception when that
    exception passes and is strict ("own reflection").
  * P1 **pass** (3 of 3 found by the search, no form written for them): sum-if
    `sum(total_amount, all 8) unless VendorID = 1` + `when VendorID = 1: total = the 6 without Airport_fee and
    congestion`; neg-with as `Airport_fee >= 0 unless mta_tax < 0` (the same form; the brain chose mta_tax, not
    fare_amount: on refund rows both are negative) and `tolls_amount >= 0 unless fare_amount < 0`; thr-if
    `extra <= 10 unless VendorID = 1` + `when VendorID = 1: extra <= 20`, and `tolls_amount <= 20 unless
    RatecodeID = 3` (Newark).
  * P2 **pass**: 15 own-idea rules accepted, frozen held-out (36,000 rows, read-only script) fake rules 0; highest
    break share 0.27% (`sum ... unless VendorID = 1`, the +2.50 rows).
  * P4 **pass**: findings 266 with the key on vs 328 off; `thr:extra` 86 -> 30, `thr:tolls_amount` 46 -> 43 (the
    tolls exception was accepted late in the run).
  * P5 **pass**: replay 0 mismatches. P6 **pass**: key off = 328 findings, equal to the real day2; unit test: the
    check with the key off equals the check before.
  * P3 **open**: a new rule for the owner to judge.
  * Tests: kore-self 730 passed, 0 failed.

### Own ideas S1b: a value set in the condition (owner ok 2026-12-04 "81 rows (tolls)"; pre-registered before code)

Why (read-only diagnosis of the S1 run): `tolls_amount <= 20` broke on 46 rows in the 12 day2 files; the S1 exception
`unless RatecodeID = 3` was born only at file 4 (the first file where one value explained 90% of the breaks) and was
accepted after file 8, so 43 rows were still flagged. On the 6 day2 CSV files the 16 breaking rows are trips to
Newark or out of the city: `RatecodeID` in {3, 4} explains 10 of 16 (the set holds on 87 of 18,000 rows),
`DOLocationID` in {1, 265} explains 12 of 16 (95 rows); no single value explains 90%.
What: a key `live_idea_sets` (default off, used only with `live_idea_search` on). New condition piece
`c not in {v1, v2, v3}` (code `out:c:v1;v2;v3`, an exception: same family, may refine the plain rule). Search: for each
Int or Str column that is not a body column (values 1..32 characters of [A-Za-z0-9_.-]), take the values of the
breaking rows by count (each at least 2 breaking rows), at most 3, until they explain at least 70% of the breaks; the
set must hold on at most half of the rule's rows, its share of breaks must be at least 10 times its share of rows,
and outside the set the rule may break on at most 2 per mille. A one-value set of a categorical column is skipped
(that is the S1 `c != v`). Own reflection, only when a value-set exception is among the candidates: among strict
exceptions of the same body the one with the fewest pooled breaks wins, then the wider one. The gate is unchanged
(train 3, held 1, precision 0.9, strict 1 per mille).
* T1 (main): `thr:tolls_amount` findings at most 32 (25% fewer than the S1 run's 43), and the accepted tolls rule is a
  value-set exception.
* T2 fake rules: on the frozen held-out every accepted own-idea rule breaks on at most 1% of its applicable rows.
* T3 S1 P1 still 3 of 3 (sum-if, neg-with, thr-if found).
* T4 total findings at most the S1 run's 266.
* T5 replay 0 mismatches; with `live_idea_sets` off the run equals the S1 run (266 findings); unit test.
* T6 tests pass; at most 20 own-idea rules accepted.
* Limits: one column per condition (no "or" across columns), at most 3 values, the same taxi data.
* First run (2026-12-04, binary kore-self-idea-w3c 219ed51c...): T1 **fail**: `thr:tolls_amount` 42 findings (S1 43).
  The brain found `tolls_amount <= 20 unless DOLocationID in {1, 265}` (Newark airport and outside the city), but
  only at file 9 of 12, so the plain rule flagged almost every row before. Cause: on file 3 (7 breaks: RatecodeID
  3, 3, 3, 4, 4, 1, 1) the values with equal break counts were taken in value order, so `1` (the common standard
  rate) came before `4` and the set {1, 3} was refused; {3, 4} was never proposed. T4 pass (241 <= 266), T5 pass
  (replay 0; sets off = 266, equal to S1). Fix, written before the second run: between values with the same number
  of breaking rows the one on fewer rows of the file is taken first (the rarer value explains more).
* Second run (2026-12-04, binary kore-self-idea-w3d 4aa7df84..., same inputs; control with `live_idea_sets` off):
  * T1 **fail**: `thr:tolls_amount` 40 findings (needed at most 32). The brain proposed `unless DOLocationID = 265` at
    file 2, `unless RatecodeID in {3, 4}` at file 3 and `unless DOLocationID in {1, 265}` at file 8. The first one was
    accepted after file 5 but misses Newark (10 rows flagged on file 6). `{3, 4}` broke on 5 of about 12,000 rows,
    but it waited for a held file and was only accepted after file 11. In the end `tolls_amount <= 20 unless
    DOLocationID in {1, 265}` (Newark airport, outside the city) was accepted. The gate was not changed. Inside 12
    files the train 3 + held 1 wait is the limit.
  * T2 **pass**: 16 own-idea rules accepted, frozen held-out fake 0. The tolls rule breaks on 7 of 35,700 rows (0.02%),
    the highest share is 0.27% (`sum ... unless VendorID = 1`, the +2.50 rows, the same as S1).
  * T3 **pass**: sum-if (the same 2 rules as S1), neg-with now `Airport_fee >= 0 unless fare_amount < 0` (the form
    the owner wrote), thr-if: `extra <= 10 unless PULocationID in {138, 70}` (LaGuardia and the zone next to it)
    + `when VendorID = 1: extra <= 20`, tolls as above; also `fare_amount <= 200 unless DOLocationID = 265` and
    `total_amount <= 200 unless RatecodeID in {4, 5}`.
  * T4 **pass**: findings 239 vs 266 (S1) and 328 (key off). `thr:fare_amount` 14 -> 8, `thr:total_amount` 21 -> 19,
    the neg families 67 -> 51 (the refund exceptions were accepted earlier); `thr:extra` 30 (unchanged).
  * T5 **pass**: replay 0 mismatches; with sets off the run is 266 findings, equal to S1; unit test.
  * T6: 16 <= 20 accepted own-idea rules. The neg exceptions changed their condition 2 to 3 times during the run
    (mta_tax, fare_amount, improvement_surcharge: on refund rows all are negative): 105 decisions vs 89 in S1.
  * Tests: kore-self 731 passed, 0 failed (`--no-fail-fast`). One earlier full run had 1 failure in
    `kill_during_a_run_stops_it...`, a timing test (kill switch against 5000 steps in 300 ms) under load. It passed 3 of 3
    alone and in the full rerun. It is not live code.

### Own ideas S1c: back-check of a new idea on the files already seen (owner ok 2026-12-04 "yes fix chayu"; pre-registered before code)

Why: in the S1b run the right tolls exceptions were born at files 2, 3 and 8, but each new idea starts with no
evidence, so it waits 4 more files for the gate (train 3, held 1). What: a key `live_idea_backcheck` (default off,
used only with `live_idea_search` on). When a file gives new own ideas, the brain reads again the files it already
checked that are still in the folder with the same sha (the most recent first, at most 6), counts only the new ideas
on them, and writes one `live_backcheck` event per file (`E|code|rows|breaks` lines, like a file event). The fold adds
these counts as evidence of that file (once per idea and file). The idea was built from the new file only, so the
older files are evidence it did not see. The gate is unchanged. The replay re-derives every back-check from the bytes.
* T1 (main): `thr:tolls_amount` findings at most 32 (the S1b target).
* T2 fake rules: on the frozen held-out every accepted own-idea rule breaks on at most 1% of its applicable rows.
* T3 S1 P1 still 3 of 3.
* T4 total findings at most the S1b run's 239.
* T5 replay 0 mismatches, back-checks re-derived from bytes; with the key off the run equals the S1b run (239).
* T6 tests pass; at most 20 own-idea rules accepted.
* Limits: only files still in the folder (the day1 files of the history are elsewhere and are not read); at most 6.
* Result (2026-12-04, binary kore-self-idea-w3e 05738781..., the S1b inputs with `live_idea_sets` on; control:
  the same with `live_idea_backcheck` off):
  * T1 **pass**: `thr:tolls_amount` 27 findings (S1b 40, S1 43, key off 46). The first tolls exception accepted is now
    `unless RatecodeID in {3, 4}` (no detour through `unless DOLocationID = 265`), later `unless DOLocationID in
    {1, 265}`.
  * T2 **pass**: 16 own-idea rules, frozen held-out fake 0, highest share 0.27% (`sum ... unless VendorID = 1`).
  * T3 **pass**: sum-if, neg-with (`Airport_fee >= 0 unless fare_amount < 0`), thr-if (extra and tolls) as in S1b.
  * T4 **pass**: findings 230 vs 239 (S1b). `sum:total_amount` went up 20 -> 24: the sum exception was accepted
    earlier (more files checked with it), and the 4 more rows are the known +2.50 rows (owner: a reporting quirk).
  * T5 **pass**: replay 0 mismatches; 45 back-check events, all re-derived from the bytes (0 log only); with the key
    off the run is 239 findings, equal to S1b; unit test (off: the idea is not accepted after 5 files; on: it is).
  * T6: 16 <= 20 own-idea rules; decisions 100 (S1b 105).
  * Tests: kore-self 732 passed, 0 failed (`--no-fail-fast`).

## D1: a second dataset, no code change (owner ok 2026-12-05 "yes mama continue"; pre-registered before the run)

Why: every result so far is on the NYC taxi table. The question is whether the same binary and keys learn rules on
data from another domain with no rule and no column name written for it. Data: NOAA GHCN-Daily, station
USW00094728 (New York Central Park), the public file
`https://www.ncei.noaa.gov/data/global-historical-climatology-network-daily/access/USW00094728.csv`, downloaded
2026-12-05, sha256 `f8177a16adb625d044489aa6d5d4496925b600568c5fa9646116887da58f11b4`, 57,670 rows, 124 columns
(only the header was read before this was written). Preparation, mechanical only (scripts/noaa_prepare.py): drop
the 59 `*_ATTRIBUTES` columns and the 5 station columns (STATION, LATITUDE, LONGITUDE, ELEVATION, NAME: one station)
because the checker takes at most 64 columns; keep the row order (by date); cut into files of 3000 rows; the last 20%
of the rows (the most recent years) go to `kw/frozen/noaa-heldout` and are never fed to a run. Run: a fresh home (no
taxi history), the S1c binary, keys `live_robust_evidence`, `live_idea_search`, `live_idea_sets`,
`live_idea_backcheck` on, every other key at its default, one poll per file.
Ground truth written now from the GHCN-Daily documentation (values that can never be true): precipitation, snowfall
and snow depth are never negative; a wind direction is at most 360 degrees; the weather-type flags `WT**` are 1
when set; the daily maximum temperature is at least the minimum (TMAX >= TMIN).
* D1 the run reads every file, 0 refused, replay 0 mismatches.
* D2 rules for at least 2 of the 3 "never negative" columns (PRCP, SNOW, SNWD) are accepted.
* D3 fake rules: on the frozen held-out every accepted rule (all forms, not only own ideas) breaks on at most 1% of
  its applicable rows; reported per rule.
* D4 injected errors: a copy of the held-out with 60 rows changed (20 negative PRCP, 20 negative SNWD, 20 wind
  directions of 999) is checked with the accepted rules by a read-only script; at least 80% of the changed values are
  flagged by some accepted rule, and on the unchanged rows at most 1% are flagged.
* D5 limits, stated now: TMAX >= TMIN can not be written in the grammar (no "a <= b" for two number columns; `order`
  is for timestamps only), so it is expected to be missed; the rules are one station's history (1869 on), so
  "normal" values of old decades may differ from new ones (D3 measures that).
* Result (2026-12-05, binary kore-self-idea-w3e 05738781..., home and outputs in `kw/data-noaa`; 16 files fed,
  1869-01-01..1995-04-26; held-out 11,534 rows, 1995-04-27..2026-12-01, sha256 list `kw/frozen/noaa-heldout.SHA256SUMS`):
  * D1 **pass**: 16 of 16 files, 0 refused; replay 0 mismatches, 36 back-checks re-derived from the bytes.
  * D2 **pass** (3 of 3): `PRCP >= 0`, `SNOW >= 0`, `SNWD >= 0` accepted. 31 rules accepted in all, among them
    own ideas: `PRCP <= 100 mm unless WT16 = 1` (WT16 = rain) + `when WT16 = 1: PRCP <= 200 mm`,
    `SNOW <= 20 mm unless TMAX < 0`, `SNWD <= 20 mm unless TMIN < 0`, `TMAX >= 0 unless TMIN < 0` (a weaker
    consequence of TMAX >= TMIN, found without a form for it); the weather flags `WT03/04/16/18 = 1`.
  * D3 **fail**: 1 fake rule of 31 (scripts/rules_eval.py). `SNWD in {0, 25, 51, 76, ..., 305}` breaks on 298 of
    10,696 held-out rows (2.79%): until about 2003 snow depth was recorded in whole inches (multiples of 25.4 mm),
    later values are 30, 50, 80, 150 mm. The rule was true of the history, not of the quantity. The other 30 rules
    break on at most 0.28%.
  * D4 **fail**: 41 of 60 changed values flagged (68%, needed 80%): PRCP 20/20, SNWD 20/20, WDF2 1/20. The fed
    years have no wind direction at all (WDF2 is empty on all 46,136 rows), so no wind rule could be learned. Unchanged
    rows flagged: 315 of 11,474 (2.75%, needed at most 1%), almost all by the SNWD value set.
  * The held-out has now been looked at: any change made because of these results needs a new held-out to be judged.

## D2: drift, the brain retires a rule the new files keep breaking (owner ok 2026-12-05 "A"; pre-registered before code)

Why: D1 found a rule that was true of the history and not of the quantity (`SNWD` in whole inches until about 2003).
With `live_robust_evidence` an accepted rule is judged by all rows of its history, so the longer the history, the more
new breaking files it takes to retire it. What: a key `live_drift` (default off). An accepted rule (or a candidate)
whose last 3 counted files (at least MIN_ROWS rows each) all broke it on more than 1% of their rows (the per-file
limit of the gate) is not kept: it is retired with the reason `drift`, and it is not accepted again until one of
its last 3 files is good again. Nothing else changes. Judged on data not looked at before: NOAA GHCN-Daily station
USW00094789 (New York JFK airport), same source and preparation as D1, a fresh home; the first 80% of the rows are
fed in date order, the last 20% are frozen in `kw/frozen/noaa-jfk-heldout`.
* R1 (main): on the JFK held-out, accepted rules at the end that break on more than 1% of their rows: 0 with the key on;
  the count with the key off is reported (same run otherwise).
* R2 no wrong retire: every rule retired for drift breaks on more than 1% of its applicable held-out rows (judged by
  the read-only script), or is replaced in the same step by a rule of its family.
* R3 replay 0 mismatches with the key on; with the key off the run equals the run before (taxi day2 S1c setup: 230
  findings); unit test.
* R4 the taxi day2 S1c setup with the key on: at most 230 findings, frozen taxi held-out fake 0.
* R5 tests pass.
* Limits: 3 files is a fixed window; a slow change (less than 1% per file) is not seen; a rule retired for drift has
  to wait for a good file to come back.
* Result (2026-12-05, binary kore-self-drift-d2 1f136d9a...; JFK file sha256
  `fd10d55de8a5017b8b26ba2b289d5d09e68f23f7f1fb7d4ace9d89dd33ce802a`, 28,619 rows; 8 files fed,
  1948-07-17..2011-03-24; held-out 5,723 rows, 2011-03-25..2026-12-01; homes and outputs in `kw/data-noaa-jfk`):
  * R1 **fail**: 1 rule of 68 breaks on more than 1% of the held-out with the key on, the same as with it off:
    `SNWD in {0, 25, 51, ..., 356}` (3.92%). The key never fired. Snow days are few, so even after the change to
    mm the value set broke on 0.13% to 0.74% of the rows of each fed file, always below the 1% per-file limit
    (the stated limit "a slow change is not seen" is the case here). The two runs accepted the same 68 rules.
  * R2 pass, but there was nothing to judge: no rule was retired for drift.
  * R3 **pass**: replay 0 mismatches (27 back-checks from bytes); taxi day2 with the key off: 230 findings, equal to S1c;
    unit test (60 good files then 3 broken: robust keeps the rule, drift retires it, a good file brings it back).
  * R4 **pass**: taxi day2 with the key on: 230 findings, decisions identical to S1c (so held-out fake 0 as S1c).
  * What this shows: a fixed per-file share cannot see a change in a rare column. A test that compares the recent
    break rate with the rule's own past rate (here 0.74% against about 0.3%) could, but that is a new design to be
    pre-registered and judged on new data.
  * R5 **pass**: kore-self 733 passed, 0 failed (`--no-fail-fast`).

## D3: rate drift, the recent break rate against the rule's own past (owner ok 2026-12-06 "yes chayu"; pre-registered before code)

Why: D2 missed the SNWD change because a rare column never breaks on 1% of a file. What: a key `live_drift_rate`
(default off). For a rule, the window is its last 3 counted files (at least MIN_ROWS rows each) and the past is every
counted file before them. With v and n the breaks and rows of the window and e = past breaks x n / past rows (the
breaks the past rate expects): drift when v >= 10, v >= 1.5 x e and (v - e)^2 >= 9 x e (about 3 standard deviations
of a count). A rule in drift is not kept or accepted (reason `drift`), as in D2; it comes back when the window no
longer is. The numbers 10, 1.5 and 3 were chosen after looking at the JFK fed files of D2 (SNWD: past 34 breaks in
11,830 rows, window 44 in 7,896, e = 22.7); so JFK is not the judge. Judge: NOAA GHCN-Daily station USW00014732
(New York LaGuardia), not looked at before, same source and preparation, fresh home, first 80% fed in date order,
last 20% frozen in `kw/frozen/noaa-lga-heldout`; keys as D2 plus `live_drift_rate`.
* T1 (main): on the LaGuardia held-out, accepted rules at the end that break on more than 1% of their rows: 0 with the
  key on; the count with the key off is reported.
* T2 no wrong retire: every rule retired for rate drift breaks on the held-out at a rate at least 1.5 times its rate
  in the fed files, or breaks on more than 1% of its held-out rows.
* T3 JFK (diagnostic only): the D2 run again with the key on; the SNWD value set is not accepted at the end.
* T4 taxi day2 S1c setup with the key on: at most 230 findings, held-out fake 0; every rate-drift retire is listed.
* T5 replay 0 mismatches; with the key off the runs equal the runs before; unit test; tests pass.
* Limits: a change smaller than 1.5 times or with fewer than 10 breaks in 3 files is not seen; one window size.
* Result (2026-12-06, binary kore-self-drift-d3 a210bd4a...; LaGuardia file sha256
  `3ca254143a360cf407a9764d56627d00ff95a593af62fbbcf5079cf894c17a7f`, 31,825 rows; 9 files fed,
  1939-10-07..2009-06-20; held-out 6,365 rows, 2009-06-21..2026-12-01; outputs in `kw/data-noaa-lga`):
  * T1 **fail**: on the LaGuardia held-out 1 of 61 accepted rules breaks on more than 1%, with the key on and off:
    `SNWD in {0, 25, 51, ...}` (3.58% on, 3.49% off). With the key on the early value set (with 330) was held back
    and a later one was accepted at step 13; it was not in drift at the end. The fed years stop in mid-2009; with
    3000-row files (about 8 years each) only the last file is mostly after the change, so the 3-file window still
    mixes old and new years.
  * T2 pass, nothing to judge on LaGuardia: no rule was retired for rate drift (1 retire in each run, the same one).
  * T3 (diagnostic) JFK: the SNWD value set was retired and is not accepted at the end; JFK held-out fake 0 of 67.
  * T4 **pass on the numbers, with a cost**: taxi day2 207 findings (S1c 230), own-idea held-out fake 0. The 207 is not
    an improvement: rate drift retired or replaced plain rules whose day2 break rate was above their day1 past
    (`neg(Airport_fee)` and `neg(tolls_amount)` retired, `tolls <= 20` -> `tolls <= 50`, `total <= 200` -> `total <=
    500`, `extra <= 10` -> `extra <= 20`, `dur <= 4 h` -> `6 h` -> `4 h`). Most came back later, but the run
    flagged fewer rows while looser rules were in place. `extra <= 10 unless PULocationID in {138, 70}` is no longer
    accepted at the end (plain `extra <= 20`). 110 decisions vs 100.
  * T5 **pass**: replay 0 mismatches in all runs; taxi day2 with the key off: 230 findings, decisions identical to S1c; unit test. Tests: kore-self 734 passed, 0 failed.
  * Verdict: rate drift sees a change in a rare column (JFK), but on taxi it also fires on ordinary day-to-day
    variation of strict rules and loosens them; on LaGuardia the file size hides the change. Not ready to use; the
    key stays off.

## D4: drift without loosening, smaller files (owner ok 2026-12-06 "both is best"; pre-registered before code)

Why: in D3 a rule in drift was replaced by a looser rule of its family (`tolls <= 20` -> `tolls <= 50`), and the
3000-row files (about 8 years of one station) hid the change at LaGuardia. What: a key `live_drift_strict` (default
off, used with `live_drift` or `live_drift_rate`): a candidate is not kept or accepted while a stricter form of its
family (`stricter`: a smaller threshold, or a value set that is a subset) is in drift. The family then has no rule,
or an exception idea (which is not looser). Files: the D1 preparation with 1000 rows per file (an optional argument
of scripts/noaa_prepare.py; 3000 stays the default). Judge: NOAA GHCN-Daily station USW00014734 (Newark airport),
not looked at before, fresh home, first 80% fed in date order, last 20% frozen in `kw/frozen/noaa-ewr-heldout`;
keys as D3 (`live_drift`, `live_drift_rate` on) plus `live_drift_strict`.
* U1 (main): on the Newark held-out, accepted rules at the end that break on more than 1%: 0; the same run with
  `live_drift_rate` and `live_drift_strict` off is reported.
* U2 no loosening: on taxi day2 (S1c setup + `live_drift_rate` + `live_drift_strict`), no decision accepts a `thr` or
  `dur` threshold larger than the one of the rule it replaces; own-idea held-out fake 0; findings reported.
* U3 replay 0 mismatches; with the key off the runs equal D3; unit test; tests pass.
* Limits: a family can stay without a rule while its stricter form is in drift; the window is still 3 files.
* Result (2026-12-06, binary kore-self-drift-d4 f049033d...; Newark file sha256
  `222f7dfc104a8f68d5e41d6f7d3881989fb8af5c446451f15bf0fdaf3c92ee27`, 64,384 rows; 1000-row files, 52 fed,
  1843-05-01..1991-09-01; held-out 12,876 rows, 1991-09-02..2026-12-02; outputs in `kw/data-noaa-ewr`, runs
  `u4-on` and `u4-base`; the runs `u-*`, `u2-*`, `u3-*` did not start: a script bug wrote the controller twice and the
  checker refused it, fail closed):
  * U1 **pass, but it proves little**: key on 59 rules, held-out fake 0. The base run (`live_drift_rate` and
    `live_drift_strict` off) is also fake 0 with 74 rules: the fed years end in 1991, before the snow-depth change,
    so there was no change to catch. The 15 rules only the base run has (`TMAX <= 50 C`, `PRCP <= 100 mm`,
    `WDF1 <= 500`, `AWND`, `WSF1`, ...) all hold on the held-out (fake 0): rate drift took them away for nothing.
  * U2 **pass as written**: on taxi day2 no `replace` moves a `thr` or `dur` rule to a larger threshold (the
    replaces are to exception ideas with the same threshold). But a looser rule still came in once by another path:
    `extra <= 10` was retired for drift; after its window cleared it was no longer strict, and the normal gate
    accepted `extra <= 20`, later replaced by `extra <= 10 unless PULocationID in {138, 70}`. Findings 180 (S1c 230):
    12 families were retired at some point (S1c: 1), so for a while they had no rule. Own-idea held-out fake 0.
  * U3: replay 0 mismatches (both Newark runs: 153 back-checks from bytes; taxi); unit test.
  * Verdict for D2..D4: drift by a break rate fires on ordinary variation (taxi day to day, 150 years of one station)
    as well as on real changes; it removes more good rules than bad ones. The keys stay off. The SNWD value set is
    better handled by not trusting value sets of number columns, or by the owner's "wrong" answers (S3).
  * Tests: kore-self 734 passed, 1 failed in the full run: my new key test used `yes` as a bad value, but `yes` is a valid on value; changed to `maybe`, the test passes (rerun alone).

## S3: own ideas from the owner's "wrong" answers (owner ok 2026-12-06 "both is best"; pre-registered before code)

Why: an owner's "wrong" today only lowers the feedback precision of the rule (with 3 "wrong" and no "right" the rule
is retired, and a looser one can take its place). What: a key `live_learn_from_wrong` (default off). Before a file is
checked, for each rule with at least 2 findings in one file answered "wrong" (and not used before), the brain reads
that file again (only if it is still in the folder with the same sha), takes the rows answered "wrong" as the rows to
explain, and runs the S1 search (with `live_idea_sets` on also the value sets) with a minimum of 2 rows instead of 3.
The new ideas are counted on that file (one `live_wrongidea` event) and back-checked on the other files still in the
folder (S1c `live_backcheck` events). From there the gate decides as for every form (train 3, held 1, precision 0.9).
Test (scratch copies only, no day home): the day2-start copy, the 12 day2 files fed one by one, S1 search
(`live_idea_search`) **off**, `live_robust_evidence` on; after file 1 the 5 saved owner labels
(`kw/live-labels/thr_if_labels_2026-11-16.txt`: 3 `thr:extra` rows, VendorID 1; 2 `thr:tolls_amount` rows, Newark; all
"wrong") are given with `live-feedback`; control: the same with the key off.
* W1 (main): with the key on, exceptions of `extra <= 10` and of `tolls_amount <= 20` built from the labelled rows are
  accepted (any condition), and at the end both families are an exception of the original threshold, not a looser
  threshold.
* W2: `thr:extra` + `thr:tolls_amount` findings over the run fewer than the control.
* W3 fake rules: on the frozen taxi held-out every rule accepted through the key breaks on at most 1%.
* W4 replay 0 mismatches (the `live_wrongidea` events re-derived from bytes); key off equals before; unit test; tests.
* Limits: the answered rows must be in one file still in the folder; one condition per idea, as S1.
* First run (2026-12-06, binary kore-self-s3 7b4f1671...): W1 **fail**, W2 **fail** (key on and off both 216
  findings; `thr:extra` 18 + `thr:tolls_amount` 2 in both). The search worked: from the 3 labelled rows it built
  `extra <= 10 unless VendorID = 1` (0 breaks on all 12 files) and from the 2 tolls rows `tolls <= 20 unless
  RatecodeID = 3` and `unless DOLocationID = 265`. But the 3 "wrong" answers had already retired `extra <= 10`,
  and the gate took `extra <= 20` (more support) before the idea had its 4 files; own reflection only looks at
  exceptions of the accepted rule's own body, so the idea (body `extra <= 10`) never got in. Fix, written before
  the second run: with the key on, own reflection also takes a passing strict exception whose body is a stricter form
  of the accepted rule (`extra <= 10 unless VendorID = 1` replaces `extra <= 20`). The decide header gets `wrong=on`.
* Second run (2026-12-06, binary kore-self-s3b 2e777f30..., same inputs; control with the key off):
  * W1 **pass**: at the end `thr:extra` is `extra <= 10 unless VendorID = 1` (the owner's note on the 3 rows: "VendorID
    1 extra quirk") and `thr:tolls_amount` is `tolls <= 20 unless RatecodeID = 3` (note: "Newark tolls normal"), both
    exceptions of the original threshold, built only from the 5 labelled rows (S1 search off). The control ends with
    `extra <= 20` and `tolls <= 50` (the "wrong" answers retired the rules and looser ones came in).
  * W2 **fail**: `thr:extra` + `thr:tolls_amount` findings 19 + 13 = 32 with the key on, 18 + 2 = 20 in the control.
    The control flags fewer because its rules got looser (`tolls <= 50` flags almost nothing); with the key on the
    strict rules stay, and of the 13 tolls findings 10 are trips out of the city (DOLocationID 265), 1 to Newark
    airport with RatecodeID 5 and 2 to Staten Island (214); S1b showed the out-of-city trips are mostly fine too. The pre-registered measure was the wrong one for this; it stays a fail.
  * W3 **pass**: 4 rules accepted through the key, frozen taxi held-out fake 0 (highest 0.06%, the tolls rule). One of
    them is odd but harmless: `when passenger_count = 2: tolls <= 50` (0 breaks).
  * W4 **pass**: replay 0 mismatches, both `live_wrongidea` events re-derived from bytes; with the key off the run
    (216 findings) has the same decisions as the binary before S3; unit test.
  * Tests: kore-self 736 passed, 0 failed (`--no-fail-fast`).

## P1: power cut at every byte (owner ok 2026-12-06 "edi manaki help avuthadi anta use chayu"; pre-registered before code)
Idea taken from the owner's Ghost VM capsule (checkpoint and resume after power loss). The memory of the brain is the
versioned log, so P1 tests the log. Model of a power cut: every write before an fsync may be lost or cut at any byte;
fsync and rename order hold (the protocol relies on that, and we say so).
Reference: formats V1 (whole MANIFEST replaced), V3 (default, journal MANIFEST) and V4 (journal plus dictionary);
the genesis plus 6 commits each (events, revisions, a 200-event commit). The file bytes after every commit are kept.
Crash states for commit i, built from the bytes of versions i-1 and i:
- every new file of the commit as a temp file never renamed, cut at 0, 1, half, all-but-one and all bytes,
  the earlier new files of the commit already renamed;
- all new files renamed and, in journal mode, the MANIFEST cut at every byte of its new record;
  in whole-file mode, MANIFEST.tmp cut at every byte with the old MANIFEST in place.
Pass, over 100% of the states (one failing state fails the step):
- P1a: the log opens; its version is i-1 (or i only for the complete record); the row content equals the reference at that version.
- P1b: after `recover`, `verify` passes.
- P1c: the same commit done again (same input, same clock) leaves a directory byte-identical to the run without a cut.
Not covered and said so: a disk that lies about fsync, reordered writes after fsync, checkpoints, forget and index runs
(they have their own crash tests), the live run loop (P2), start at boot (P3).

## P2 + C2: a power cut between the saves of a live run, and fuel (owner ok 2026-12-06 "yes start chayu"; pre-registered before code)
One file is several saves: the file result, then the back-check (S1c), then the decision step. P1 shows that one save
is all or nothing; P2 asks whether the run as a whole ends the same when the power goes between two saves.
Setup: 6 files (the S1c back-check files), robust, idea, sets, backcheck and `live_auto_resume` on.
Reference: one run without a cut. For every save k of the reference run (k = 1..K), a fresh home: save k fails before
anything is written (the power went), the run ends without its stop event; then runs again until one ends normally.
Digest compared: accepted rules, the evidence counts of every form, the findings (file, row, rule), the back-checked
pairs, the files seen. (Step numbers and times may differ.)
- P2a: the digest equals the reference for 100% of k.
- P2b: the replay shows 0 mismatches for 100% of k.
- C2 (fuel): with `live_max_files_per_run = 1` (the fuel of one run), runs again and again until all files are done
  give the reference digest.
Expected before the code: P2a fails for the cuts after a file result and before its back-check or its decision,
because a restarted run skips a file it has seen. If so, the fix is a new key `live_finish_pending` (default off):
at the start of a run, a file whose result is saved but whose back-check or decision is missing is finished first.
P2a/P2b are then run with the key off (the gap, recorded) and on (must pass).

### P1 result (2026-12-06, tests `versioned::tests_p1`)
| Format | Crash states (every byte) | P1a opened, right version and content | P1b verify after recover | P1c byte-identical after redo |
|---|---|---|---|---|
| V1 (whole MANIFEST) | 11,446 | 11,446 | 11,446 | 11,446 |
| V3 (default, journal) | 3,194 | 3,194 | 3,194 | 3,194 |
| V4 (journal plus a dictionary object) | 3,381 | 3,381 | 3,381 | 3,381 |
P1 passes: 18,021 states, 0 failing. No production code changed. A first run left the V4 dictionary out (its default
threshold is 1000 events, the sweep has 200): found by the equal V3/V4 counts, fixed with a small policy, checked by
an assert that a dictionary object was written. The every-byte sweep takes about 13 minutes and is `#[ignore]`
(`cargo test --bin kore-self tests_p1 -- --ignored`); the normal suite runs the 5-cut form (all 3 formats).

### P2 + C2 result (2026-12-06, tests `live::tests::p2_*`, `c2_*`)
| Run | Saves of the reference run | Cuts ending differently | Replay mismatches |
|---|---|---|---|
| `live_finish_pending` off (default) | 17 | 3 (saves 9, 10, 11) | 0 |
| `live_finish_pending` on | 17 | 0 | 0 |
| C2: `live_max_files_per_run = 1`, 6 runs | | digest equal | 0 |
P2a fails with the key off, as expected before the code: saves 9 to 11 are the back-checks of f3, the file where the
idea is born; after a cut there, a new run skips f3, so the idea never gets the evidence of f0 to f2 and a different
rule is accepted. With the key on, a run first finishes that file (its back-check, then a decision step with
`trigger=pending:<sha>`): P2a and P2b pass for 17 of 17 cuts. C2 passes. Key off is unchanged (no new event, no new branch).
Honest limits: the cut is a save that fails as a whole (P1 covers a save cut inside); one machine, one file set;
journal tables of the live directory are not part of the digest.

## C1: the brain capsule, one signed KORE file (owner ok 2026-12-06 "yes"; pre-registered before code)
The owner directory (the versioned log, controller.txt, autonomy_policy.txt, the live KORE tables) packed into one
`.kore` file: a header row, one row per file (relative path, SHA-256, bytes as hex) and an HMAC-SHA256 row over the
header and the (path, length, SHA-256) list. The key is a file of the owner, at least 32 bytes, never written into the
capsule or the log. Commands: `kore-self <owner> capsule-export <out.kore> <keyfile>`,
`kore-self <owner> capsule-import <in.kore> <keyfile>`. Export refuses while a live run holds the run lock and never
overwrites; import writes only into an owner directory that does not exist (or is empty), through a staging directory
renamed at the end. Left out of the capsule: the run lock and temp files.
- C1a: export after 3 files, import as a new owner: the log verifies, its content hash and the P2 digest equal the
  original, the replay shows 0 mismatches; then both get the same 3 more files: equal digests.
- C1b: one byte flipped at 300 places spread over the capsule: every import is refused with nothing written, or (a byte
  the KORE reader does not use) gives a home byte-identical to the original. 0 imports with different content.
- C1c: wrong key, key shorter than 32 bytes, missing signature row: refused, nothing written.
- C1d: a target owner that already has files: refused, its files untouched.
- C1e: a capsule signed with the right key but holding a path with `..` or an absolute path: refused.
- C1f (time gap, key `live_note_gap`, default off): a run with the key on writes one event `live gap secs=N last=<time>`
  (seconds since the newest event before its start); key off writes none; the replay shows 0 mismatches either way.
HMAC is written here from SHA-256 (no new crate) and checked with the RFC 4231 test cases 1, 2 and 6.
Not covered and said so: no encryption (the capsule is readable by whoever has the file); no key generation command
(the owner makes the key file); hex doubles the size; the controller's live_folder is a path of the old machine.

### C1 result (2026-12-06, tests `live::tests::c1_*`, `capsule::tests`)
| Test | Result |
|---|---|
| C1a move after 3 files, then 3 more files on both | home byte-identical, content hash, P2 digest and replay 0: equal; after 3 more files the digests are equal (back-checks included) |
| C1b one byte flipped at 300 places (capsule 34,318 bytes) | 103 refused with nothing written, 197 imported byte-identical, 0 with different content |
| C1c wrong key, 31-byte key, no signature row; export over an existing file | all refused, nothing written |
| C1d target owner with files | refused, its files unchanged |
| C1e right key, path `../evil.txt`, `/etc/evil`, `C:/evil`, `log/../../evil` | all refused |
| C1f `live_note_gap` | on: `live gap secs=N last=<time>` events; off: none; replay 0 both |
| HMAC-SHA256 | RFC 4231 cases 1, 2, 6 match |
C1 passes. Honest note on C1b: 197 of 300 flips changed bytes the KORE reader does not use (probably the column
statistics, which copy long strings); the signature covers the content, not every byte of the file. To check the file
itself, the export prints `capsule_sha256`; compare it after the copy. CLI check on a temp home: `capsule-export`,
`capsule-import` as a new owner, `live-replay` 0 mismatches for both, `live-report` identical after the owner line,
a wrong key refused with exit 3. Full suite 747 passed, 0 failed.

## C3: signed hand-edited files (owner ok 2026-12-06 "yes"; pre-registered before code)
Idea from the Ghost VM capsule: a signed capability mask. Here the mask is `autonomy_policy.txt` (which tools, which
tier) with `controller.txt`, `thinker.txt` and `advisor.txt` (what runs, which program). Tools already cannot read or
write them (safe_path); C3 also catches a change made outside the tools: another program, an LLM with a shell, a sync.
- `kore-self <owner> sign-hand-files <keyfile>` (by the human) writes `signed_files.kore`: per present file its
  SHA-256, and an HMAC-SHA256 over the owner name and that list. The new file is reserved for tools too.
- Switch: the environment variable `KORE_SELF_SIGN_KEY` (path of the key file, outside the data root). Not set: nothing
  changes. Set: every load of those 4 files checks the signature first; any problem fails closed (policy: deny
  everything; controller: the runs do not start; thinker/advisor: no program is run). The KILL file is never signed:
  stopping must always work.
Pass:
- C3a: variable not set: all earlier tests unchanged (the full suite).
- C3b: set, signed: a listed L2 tool is allowed and a live run works as before.
- C3c: set, one byte changed in the policy (a tool added), in controller.txt, in thinker.txt: refused (deny all, run
  not started, program not run), the reason names the signature.
- C3d: set, no `signed_files.kore`, a wrong key, a key shorter than 32 bytes, a key inside the data root: deny all.
- C3e: a file present but not in the signed list: refused. A signed file deleted: the old rule (missing: deny).
- C3f: `signed_files.kore` is reserved (safe_path refuses it); a capsule moved under another owner name needs a new
  signature (the owner name is signed).
Not covered and said so: whoever can change the environment of the brain's process (the launcher) can switch C3 off;
the key file must be kept by the owner outside the data root.

### C3 result (2026-12-06, test `live::tests::c3_*`)
C3a to C3f pass in one test: off unchanged; on and not signed: deny all and the run does not start; signed: as
before; a tool added to the policy, a comment added to the controller, another thinker command: refused, the reason
names the signature; a file not in the list refused, a deleted one reads as missing; a wrong key, a 31-byte key, a key
inside the data root: deny all; `signed_files.kore` reserved; the same files under another owner name: refused until
signed again. CLI check on a temp home: refused before signing, a run after `sign-hand-files`, deny all after a line
was added to the policy. The measurement examples include the real `thinker_cmd.rs`: they get a shim that refuses when
`KORE_SELF_SIGN_KEY` is set (fail closed). Full suite: 746 passed, 1 failed
(`auto_resume_one_run_per_owner...`, in a run that took 4.7 hours under load; it counts resumes per day; it passed
3 of 3 times alone). The owner's day3 brain (`kw/live-demo-home/day3/demo`) was signed with the owner's ok; the
check takes effect only with a C3 binary and `KORE_SELF_SIGN_KEY` set.

## Day4: the new keys in a real run (owner ok 2026-12-06 "ok start"; pre-registered before the run)
Brain: a copy of the day3 brain (`kw/live-demo-home/day3` stays as it is: 7 of 12 files, stopped). Data: the 5 day3
files it has not seen (taxi_08 to taxi_12, `kw/live-day3/staging`), one every 2 hours; the 7 files it has seen are
in the folder too (known by SHA-256, not checked again; the back-check can read them). Binary: release build of
1cfd9f1b. Controller: day3's lines plus `live_auto_resume`, `live_finish_pending`, `live_note_gap`,
`live_learn_from_wrong`, `live_idea_search`, `live_idea_sets`, `live_idea_backcheck` on; `live_max_polls = 720`.
The hand-edited files are signed and the run has `KORE_SELF_SIGN_KEY` set. Stop: `day4/demo/KILL`.
Pass:
- R1: the replay at the end shows 0 mismatches.
- R2: the rules accepted at the end raise 0 flags on the frozen taxi held-out (read-only evaluation).
- R3: every run start after the first has a `live gap` event; every run ends with a stop event or is resumed.
- R4: when the owner answers "wrong" on at least 2 rows of one rule in one file, a `live_wrongidea` event follows.
  No such answers: R4 is "not tested", not a fail.
- R5: no deny for a signature reason during the run (the signed files are not changed).

Provenance note on the Day4 answers (written 2026-12-07, during the run). Two answers were recorded with
`live-feedback`: Q32f11c4a55f1 (row 1403 of taxi_08, not flagged) = right, and Q575710b76cf4 (row 1240 of taxi_08,
finding Fc3613be7d0e5, rule `tolls_amount >= 0`) = wrong. The verdicts and notes first came from another assistant.
The owner has not checked these rows and has not confirmed the verdicts. The log stores them as owner answers.
Claude only checked the row values in the brain's log (`live-why`, `self_sql`, read-only):
- row 1403: payment_type=1, no negative amounts, 15.60 + 0.00 + 0.50 + 2.40 + 0.00 + 1.00 + 2.50 + 0.00 = total 22.00.
- row 1240: payment_type=4 (dispute); every non-zero amount is negative (fare -54.10, extra -5.00, mta_tax -0.50,
  tolls -6.94, improvement_surcharge -1.00, congestion -2.50, Airport_fee -1.75, tip 0.00); the sum is total -71.79.
These checks confirm the data facts the notes describe. They are not owner decisions. Effect on the results: one
"wrong" on one rule is below the 2-row limit, so R4 stays "not tested" either way. The rule `neg:tolls_amount` has
feedback 0 right / 1 wrong from this unconfirmed answer. Report any later result that uses this feedback with this note.

Owner decision (2026-12-07, asked one question at a time, owner's words): "Row 1403 = right, ide naa nirnayam. Row 1240 =
right (wrong kaadu). Paata "wrong" answer ni naa kotha answer tho maarchandi. Owner confirmed 2026-12-07."
- Q32f11c4a55f1 (row 1403) = right is now the owner's own answer. It was already in the log, so it was not
  recorded again.
- Q575710b76cf4 (row 1240): the owner's answer is **right** (the flag is correct). The log still holds the earlier
  "wrong", because the brain refuses a second answer to the same question ("already answered"). No correction is
  possible until a later, pre-registered addition. Until then every Day4 number that uses the feedback on
  `neg:tolls_amount` is wrong by this one answer, and the report says so.
- In the same form the owner answered Q25479ce654d3 (taxi_09 row 1999), Q0f4ff2327891 (taxi_09 row 21) and
  Qfcb938907679 (taxi_10 row 1263) = right. They were recorded with `live-feedback`, with an empty note.
- Next form: Q43c991a0b1c7 (taxi_10 row 1270, `total_amount <= 20000 unless DOLocationID in {265}`) = wrong.
  Recorded, empty note. Owner confirmed it when asked again (owner's words): "Row 1270 = wrong. Row fine, flag tappu.
  Ide naa sontha nirnayam, alaane unchu. Newark rate (RatecodeID=3) trip lo total 200 dollars kante ekkuva undadam
  normal, DOLocationID=1 ki exception kavali. Owner confirmed 2026-12-07." The log keeps the empty note, because a
  second answer is refused.
- taxi_11 (added 14:17): Qe232a438bd45 (row 204, rule total = sum of the parts unless VendorID = 1; parts 49.20,
  total 51.70) = right. Owner form answer. Recorded, empty note.
- Provenance, rows 204 and 1270: the reviewing session says it gave its own opinion on these rows in its own
  session (204: right, 1270: wrong). This session's forms showed only the rule, the row values and the sum, with no
  verdict. The owner chose the same verdicts in this session's forms, and confirmed 1270 again in their own words.
  Both are counted as owner answers, with this note next to them.
- taxi_12 (added 16:24): row 2355 had 4 rules fire (VendorID=1, RatecodeID=99, 0 seconds, 0 miles, 0 passengers,
  location 264, payment_type=1, improvement_surcharge 0.00, mta_tax 0.00). Owner form answers: rule 1 (Qa6f0225eceba,
  RatecodeID=99 -> improvement_surcharge) = right, rule 2 (Fb6a4c60a5128, RatecodeID=99 -> mta_tax) = right.
  Rule 4 (F064f30c3daec, payment_type=1 -> improvement_surcharge) = right was recorded with a form text. That text
  may have come from the reviewing session. Rule 3 (Fde9d87ff1ecb, VendorID=1 -> improvement_surcharge): the first
  form answer was the reviewing session's opinion, so it was not recorded. The reviewing session then proposed
  "right, right" and a line for the owner to type. The owner then typed it: "Rule 3 right, Rule 4 right". Rule 3 was
  recorded with that note, and rule 4 stands as confirmed. Both count as owner answers given after a suggestion.
- Owner ok, same form: after Day4, add an owner-correction event that stands over an earlier answer (append-only,
  off by default, pre-registered, with tests). Then record row 1240 = right as a correction.

### Day4 result (run 2026-12-07 07:49 to 20:42 local, binary kore-self-d4r, home kw/live-demo-home/day4)
Run: 720 polls, stop `max_polls` (natural, no KILL), exit 0, run.err empty. 5 new files (taxi_08 to taxi_12) checked at
polls 1, 124, 243, 364 and 481, 15,000 rows, 112 findings, 16 decisions, 8 questions, 0 refused. Free disk 36 GB.
- R1 **pass**: `live-replay` 0 mismatches (99 decisions, 872 findings, 36 files of which 12 re-checked from bytes,
  30 back-checks).
- R2: 75 rules accepted at the end. `scripts/rules_eval.py` on the frozen taxi held-out (36,000 rows, SHA256SUMS
  checked, read-only, never fed) evaluates 52 of them: **fake 0** (no rule breaks on more than 1%; highest is
  `idea|ne:VendorID:1|sum~total_amount~...`, 73 of 27,331 rows, 0.27%). The other 23 rules use forms the script does
  not evaluate (dur, imp, month, neg-with, order, speed): **not tested**. As written, R2 says "raise 0 flags". The 52
  evaluated rules raise 170 flags in total (fare 22, tolls idea 22, total 31, sum idea 73, tip 13, distance 7, tip
  negative 1, mta 1). So R2 **fails as written**. It passes under the fake-rule standard used for day3 (T2). Both
  are reported here, and the wording is not changed after the result.
- R3: the run start has a `live resume` event (5 earlier runs without a stop event) and a `live gap` event, and the
  run ends with `live run stop reason=max_polls`. So R3 **passes as written**. **Defect G1**: the gap value is wrong:
  `live gap secs=0 last=2026-12-07T12:49:43Z`. The newest event before the run was 2026-11-21T15:55:12 (about 16
  days). The code takes the event just before the start event, and that is this run's own authorize audit and
  resume event (`run.rs:622-632`).
- R4 **not tested**: two "wrong" answers (row 1240 on `neg|tolls_amount`, row 1270 on the total idea), each one row
  of a different rule. The 2-row limit was not reached, and there were 0 `live_wrongidea` events. **Finding L1**: after
  the owner's "wrong" on row 1270 (rule `total_amount <= 20000 unless DOLocationID in {265}`, owner: "Newark rate trip
  lo total 200 dollars kante ekkuva undadam normal, DOLocationID=1 ki exception kavali"), step 44 replaced the idea with
  the plain `thr|total_amount|20000` ("more support or a stricter form", idea feedback 0+/1-, plain form 0+/0-). The
  owner's answer said the flag was wrong, and the result is a stricter rule: it now also flags DOLocationID 265.
  This is the opposite of what the answer meant.
- R5 **pass**: 0 denies for a signature reason. The only deny is the end-of-run budget audit
  (`controller_live_max_polls`, "limit 0, requested 5").
Answer provenance: see the notes above. Row 1240 still holds the earlier "wrong" (FC correction comes next), so the
`neg:tolls_amount` feedback counts are off by this one answer.

## G1: gap note from the newest event before the run (pre-registered 2026-12-07, before the fix)
Defect from Day4 R3. `live gap` took the event just before the run's start event. That event is the run's own
authorize audit or resume event, so Day4 showed `secs=0` after a 16-day pause. Fix: with `live_note_gap` on, the run
reads the newest event before it writes anything, and the gap runs from that event to the start event. The text
format does not change.
Pass: G1a, new test `g1_the_gap_starts_at_the_newest_event_before_the_run`: the second run's gap names the newest
event of the first run as `last`. G1b: the C1f test and the full suite pass. G1c: replay 0.
### G1 result (2026-12-07): G1a pass (the new test fails on the old code with `secs=0` and passes on the fix), G1b pass (C1f passes; full kore-self suite 753 passed, 0 failed, 8 ignored), G1c pass (the test's replay shows 0 mismatches).

## FC: owner correction of an answer (owner ok 2026-12-07; pre-registered before code)
Why: the log refuses a second answer to a question or finding ("already answered"), so a wrong owner answer stays
forever (Day4 row 1240). FC adds one new owner event. Nothing is deleted.
- `kore-self <owner> live-correct <finding_or_question_id> right|wrong [note]` writes `live correction target=<id>
  verdict=<v> replaces=<event id of the answer now standing> author=owner` (tags `live`, `live_correction`). It
  needs `live_watch` and the new key `live_allow_correction` (default off, fail closed). It is refused when the id
  has no answer, when the verdict is the same as the standing answer, and while KILL exists.
- Fold: the correction removes the credit that the replaced answer gave (each rule's right/wrong count, and the
  random-row miss count) and gives the opposite credit to the same rules. Every id that the replaced answer
  answered (the finding and its question, or every rule of an `--all-rules` answer) now shows the new verdict and
  note. A correction can itself be corrected: `replaces` names the event standing at that time. A correction whose
  `replaces` is not the standing answer is ignored.
- Decisions made before the correction stay in the log as they were. The next step re-decides with the corrected
  counts.
Pass (all in tests on temp roots; golden tests unchanged):
- FC1: with the key off the command is refused and nothing is written. With the key on: a finding answered wrong
  then corrected to right moves the rule's feedback from 0/1 to 1/0, and the report shows "answered right".
- FC2: a random unflagged-row answer corrected from right to wrong raises the miss count by 1. Corrected back, it
  is 0 again.
- FC3: refused for an unanswered id, for the same verdict, and while KILL exists. A correction event whose
  `replaces` is not the standing answer changes nothing.
- FC4: after a correction and one more step, `live-replay` shows 0 mismatches.
- FC5: a log without a correction event folds exactly as before (all existing live tests pass).
Known limit: an older binary does not know the event. It folds that log with the old counts, so its replay can
show mismatches for steps after the correction. Use the new binary on a log that has a correction.
FC result (2026-12-07): test `fc_owner_correction_replaces_the_standing_answer_and_the_log_replays` covers
FC1 to FC4 and passes. FC5: all 40 live tests pass, and the full kore-self suite passes 752 of 752 (8 ignored). Not
yet used on the Day4 brain: that waits for the end of the run.
FC on Day4 (2026-12-07 20:48 local, after the run; backup of the finished home in `kw/day4-end-backup`): binary
`kw/live-bin/kore-self-fc.exe` (release of 2e75f8c4, sha256 29e3acb916aae68a...). `live_allow_correction = on` was
added to the Day4 controller and the hand files re-signed. Then `live-correct Q575710b76cf4 right` was run with the
owner's words as the note. Result: the finding shows "owner feedback: right", and the rule `neg:tolls_amount` feedback
went from 0 right / 1 wrong to 1 right / 0 wrong. `live-replay` gives 0 mismatches with the new binary and also with
kore-self-d4r: no decision comes after the correction yet.

## K1: maximum KORE (owner 2026-12-07 "maximum manam .kore a use chayali ok"; pre-registered before code)
Inventory of what the default build writes that is not a typed KORE table: `log/MANIFEST` (JSON lines; the hash
chain), `memories.kore` / `becoming.kore` / the autonomy state (a KORE file holding one JSON text payload), the day
scripts' `run.out` / `run.log` / `feeder.log` (text). Hand-edited settings stay `.txt` (typed by hand). Behind the
off-by-default `legacy-narration` feature: `self_broadcast` writes `MIND_<time>.kore` that is JSON text inside, and the
mortality export writes `.json` files. Order: K1a script logs, K1b JSON payloads to typed columns, K1c MANIFEST
(own pre-registration, P1 sweep again), K1d the legacy feature.
K1a pass:
- `kore-self --kore-note <file.kore> key=value ...` appends one row (all values text, plus `ts`) to a KORE table;
  refuses a name not ending in `.kore`, a bad key, a repeated key, no pairs, and a file that is not a KORE table.
- A day script template that writes its log rows with it and keeps no `run.out` (the run summary is already the final
  row of `live/health.kore` and the stop event).
- A test: after live runs, every file of the owner directory is `.kore`, except the hand-edited files and
  `log/MANIFEST` (named, until K1c).

### K1a result and `--kore-dump` (2026-12-07)
K1a passes: `--kore-note` tests, the owner-directory test (only KORE, the hand-edited files and `log/MANIFEST`), and
the day template on a temp home (log rows start, added f1, added f2, done, exit 0 in `runlog.kore`; no other file).
A first template check used `live_poll_secs = 2` (below the minimum 5): the brain refused it (exit 3), and the dump
showed it; with 5 the run ends normally. `kore-self --kore-dump <file.kore> [max_rows]` prints any plain KORE table as
tab-separated text (header `name:type`, null cells empty). It does not read the versioned log segments (their own
encoding; read them through the log, e.g. `self_sql`). Full suite before the dump: 750 passed, 0 failed.

## B0: KORE against Parquet, SQLite, CSV, JSON (owner 2026-12-07 "start chayu"; pre-registered before the run)
Data: `tpch_1m.parquet` (TPC-H lineitem, 1M rows, public benchmark data generated earlier; read-only copy). One
machine; the Day4 live run is running at the same time (noise; Day4 waits 2 hours between files). Formats, each
written from the same in-memory table: KORE (`KoreWriter::write_file`, defaults), Parquet uncompressed, Snappy and
Zstd (parquet 59, one row group), CSV, JSON lines, SQLite 3.50.4 (Python stdlib, one table, no index, imported from
the CSV). Measured, median of 5 runs: file size, write time, read time back into memory; 3 SQL queries (count + sum;
group by 2 columns with sum and count; a filter with count) on the KORE engine (table in memory; also file read plus
query) and on SQLite (file on disk), with the answers compared (sums to 1e-6 relative).
Rules written before the run: a format "wins" a measure when its median is the best of all formats; a query whose
answers differ is reported as a correctness failure, not timed; every number is reported, a loss as much as a win.
No claim from B0 beyond this machine, this table and these 3 queries.

### B0 result (2026-12-07, `examples/bench_b0.rs`, `scripts/bench_b0_sqlite.py`; medians of 5)
Change from the pre-registration, made before the timed run: the table has 7 columns (no `l_returnflag`,
`l_linestatus`), so q2 groups by `l_tax`. q3 selects 0 rows on this table in both engines (kept as written).
| Format | Size (bytes) | Write ms | Read ms |
|---|---|---|---|
| KORE | 11,855,391 | **153** | **94** |
| Parquet Zstd | **10,355,369** | 619 | 221 |
| Parquet Snappy | 21,874,598 | 547 | 181 |
| Parquet none | 45,009,348 | 475 | 153 |
| CSV | 51,204,718 | 1,144 / 4,823 (2 runs) | - |
| JSON lines | 145,247,015 | 6,544 | - |
| SQLite (Python import) | 62,291,968 | 4,446 | - |
| Query | KORE in memory ms | KORE file read + query ms | SQLite on disk ms | Answers |
|---|---|---|---|---|
| q1 count + sum | **31** | 126 | 163 | equal |
| q2 group by l_tax | **57** | 174 | 991 | equal (sums to 1e-9) |
| q3 filter, 0 rows | **143** | 364 | 151 | equal |
Wins by the rule: KORE write, read, q1, q2, q3 (in memory, q3 by 8 ms); Parquet Zstd size (KORE 14% larger). With
the file read counted, SQLite wins q3 (151 against 364). Honest limits: one run of the whole bench per side, the Day4
run at the same time (CSV writes went from 1,144 to 4,823 ms between two runs); the Parquet times use our own reader,
which converts to KORE columns (pyarrow could be faster); Parquet Zstd at its default level; the SQLite write is a
Python import (not comparable to a native writer); SQLite has no index and runs from disk, the KORE engine holds the
table in memory; one table, 3 queries. B0 shows KORE is competitive here, not that it is best in general.

### B0b: the fileformat writers on the same table (2026-12-07, owner: "filefromat branch lo kore size kuda chinadi")
B0 used the brain's copy of kore-store (the old default writer). The format's home `fileformat` (5bcb2d41) has the
opt-in version-4 compact container and the version-6 rule mode. Run from a separate worktree `kw/ff-b0` (own target
dir; the bench example `kore-store/examples/b0_sizes.rs` stays local, nothing pushed to fileformat), reading the B0
`t.kore` (old format, read back by the new reader), median of 5, every cell checked equal to the input (lossless).
Parquet Zstd levels 19 and 22 added to the brain bench for fairness (a second full run).
| Format | Size (bytes) | Write ms | Read ms |
|---|---|---|---|
| **KORE v6 rule mode (zstd 19)** | **5,637,649** | 28,700 | 443 |
| **KORE v6 rule mode** | 5,720,004 | 2,245 | 411 |
| KORE v4 compact, zstd 19 | 7,189,886 | 17,965 | 139 |
| KORE v4 compact | 8,534,389 | 664 | 103 |
| Parquet Zstd 22 | 8,652,153 | 34,566 | 282 |
| KORE v4 quick | 8,873,155 | 330 | 151 |
| Parquet Zstd 19 | 8,864,131 | 25,043 | 343 |
| Parquet Zstd default | 10,355,369 | 867 | 319 |
| KORE default (brain copy, B0) | 11,855,391 | 180 | 105 |
On this table the fileformat writers are smaller than every Parquet level: rule mode 34% below Parquet Zstd 22 and
45% below Parquet Zstd default; v4 compact at its default level is just below Parquet Zstd 22 (1.4%) while writing
52x faster. Costs: rule mode reads 4x slower than v4 compact and writes 3x slower; zstd 19 writes take 18-29 s.
Same limits as B0 (one machine, Day4 running, our own Parquet reader, one table). Next: the format sync
(fileformat kore-store into the brain, old files must still read) so the brain itself can write these.

## F1: format sync, fileformat kore-store into the brain (owner 2026-12-07 "yes do both"; pre-registered before code)
Branch `format-sync-w3` from idea-w3 23c05990. The brain's kore-store is fileformat bbbefd2c with no local change
(`git diff bbbefd2c HEAD -- kore-store` is empty); the home is origin/fileformat 5bcb2d41 (+7,410 / -19 lines in
kore-store, additions only to the public API: rule mode, key index, v4 options). The earlier `format-sync` branch
(from `dev`, not in idea-w3's history) did the same for dev; its two steps are reused here by cherry-pick:
9419eecd (compatibility fixtures written by bbbefd2c before the replacement, and their tests) and 07cdf70a (the
mechanical copy `git checkout origin/fileformat -- kore-store`). Nothing is written to fileformat.
Pass:
- F1a: the fixture tests pass before the replacement (on the brain's current kore-store).
- F1b: after the replacement, kore-store's own tests and the fixture tests pass; Cargo.toml of kore-store unchanged.
- F1c: the full kore-self suite passes (known timing flake `auto_resume_one_run...` is rerun alone if it fails); the
  golden tests pass with their files unchanged.
- F1d: a copy of the real Day3 brain log (local, not committed) opens with the new code to the same content hash and
  live-replay mismatches as with the Day4 binary (old code): 0.

### B0b corrections (2026-12-07, from a review)
- "52x faster" compared v4 compact with Parquet Zstd 22; against Parquet Zstd default it is 0.66 s vs 0.87 s,
  about **1.3x**. The max-level comparison is not the fair one for speed.
- v4 compact 8.53 MB vs Parquet Zstd 22 8.65 MB (1.4%) is within what one run can tell apart: **the same size**.
- Rule mode wins on size only; it reads slower than every Parquet level (411 ms vs 282-343 ms).
- TPC-H lineitem is generated by dbgen: its columns hold generator relations that rule mode may find; a real-data run
  (taxi) is needed before saying anything about real data.
- Commit 2499d7e0 says "Parquet Zstd best on size": true for the brain's old default writer (B0); B0b adds the
  fileformat writers. Both statements hold for what each measured.
- Both benches ran once (median of 5 inside) with the Day4 run active; they are repeated after Day4.

### B0c: real data (2026-12-07; the review asked for it)
NYC taxi: the 6 CSV slices of `kw/live-day3/staging` (18,000 rows, 19 columns). NOAA Central Park: the 16 files of
`kw/data-noaa/files` (46,136 rows, 60 columns; the frozen 20% is not in them). Loaded by `bench_b0` from a CSV folder
(types inferred: Int64, Float64, else text), then the same writers; fileformat writers from `kw/ff-b0`; median of 5,
every KORE variant lossless. One run each, Day4 active (sizes are exact; times are noisy).
| Bytes | taxi | NOAA |
|---|---|---|
| KORE v6 rule mode | **198,239** | **147,666** |
| KORE v4 compact | 275,888 | 181,581 |
| Parquet Zstd 22 | 287,778 | 282,608 |
| Parquet Zstd default | 321,215 | 305,913 |
| KORE v4 quick | 334,390 | 187,782 |
| Parquet Snappy | 419,241 | 482,419 |
| KORE default (brain copy) | 442,930 | 421,987 |
| CSV | 1,676,206 | 3,774,392 |
| JSON lines | 7,496,311 | 33,112,736 |
| ms (write / read) | taxi | NOAA |
|---|---|---|
| KORE v4 compact | 1,095 / 44 | 113 / 15 |
| KORE v4 quick | 62 / 37 | 21 / 18 |
| KORE v6 rule mode | 4,682 / 71 | 8,354 / 53 |
| Parquet Zstd default | 35 / 13 | 119 / 120 |
| KORE default | 16 / 5 | 55 / 115 |
On real data the size result holds: rule mode is 31% (taxi) and 48% (NOAA) below Parquet Zstd 22, v4 compact 4% and
36% below it. Speed is mixed: on the small taxi table v4 compact writes 31x slower than Parquet Zstd (its zstd-19 on
payloads below 256 KiB is the default) and reads 3x slower; `quick()` writes fast but is then larger than Parquet
Zstd on taxi. On NOAA v4 compact writes as fast as Parquet Zstd and reads 8x faster. Rule mode costs seconds to write.
Two small real tables are not "real data in general"; the times need a quiet repeat.

### B0 / B0b / B0c caveats (2026-12-07, second review)
- What may be said: on these 3 tables (TPC-H lineitem 1M, taxi 18k, NOAA 46k) the fileformat KORE writers were the
  smallest. Not "KORE is best": 3 tables, one machine.
- The Parquet side was not tuned: default writer properties (dictionary on), one row group, no per-column encodings
  (DELTA_BINARY_PACKED, BYTE_STREAM_SPLIT) or dictionary page limits. A tuned Parquet writer may close part of the gap.
- For the brain (3,000-row files, written often): rule mode costs seconds per file, so it fits archives, not the live
  log; v4 `quick()` fits the live log on speed but was larger than Parquet Zstd on taxi.
- F1 adds to its pass list: the every-byte power-cut sweep P1 (`tests_p1 -- --ignored`, 3 formats) on the synced code.

### F1 pass criteria, fixed before any F1 result is read (2026-12-07, third review)
- Suite: kore-store and kore-self 100% pass. The one known timing flake (`auto_resume_one_run...`) counts as a pass
  only if it then passes 3 of 3 times alone; any other failure fails F1.
- P1 sweep on the synced code: 0 failing states and the same counts as before (V1 11,446; V3 3,194; V4 3,381).
  fileformat says the default and v3 writers give the same bytes as bbbefd2c, so the counts should not move; a
  changed count fails F1 until it is explained by a byte change in a segment.
- F1d on a copy of the day3 home only (the day3 original and the day4 home are not opened): with the new binary the
  log verifies, the content hash equals the old binary's, live-replay shows 0 mismatches with both binaries;
  tamper: one byte flipped in a copied segment, the new binary's verify reports it (and the old one's too).
- Day4 health (`live-report`, read-only, through the Day4 binary) is checked before and after the P1 sweep.

### F1 result (2026-12-07)
| Check | Result | Criteria |
|---|---|---|
| F1a fixtures before the replacement | kore-store `dev_fixtures` 4/4, kore-self `tests_format_sync` 2/2 | pass |
| F1b kore-store after | 117 passed, 0 failed; kore-store Cargo.toml unchanged | pass |
| F1c kore-self full suite | 753 passed, 0 failed (no flake this time) | pass |
| P1 every-byte sweep on the synced code | V1 11,446 / V3 3,194 / V4 3,381 = 18,021 states, 0 failing, counts identical | pass |
| F1d day3 copy, old binary (d4r, 1cfd9f1b) | verify OK, 114 versions, head hash f7ce432a..., replay 0 | pass |
| F1d day3 copy, new binary (f1, synced) | verify OK, 114 versions, head hash f7ce432a... (same), replay 0 | pass |
| Reverse: 3 events written by the new binary | old binary verifies, same head hash 4c479be0..., replay 0 with both | pass |
| Tamper (9 cases, both binaries the same) | byte flip in the first, a middle and the last segment, truncated segment: checksum mismatch; deleted segment: segment missing; extra segment: not listed in MANIFEST; two segments swapped: checksum mismatch; MANIFEST row count changed at version 0 and at version 50: hash chain broken at that version | pass |
| Day4 health before / after the sweep | 1 / 2 files checked, run.err empty | pass |
F1 passes on every pre-registered criterion. Notes: the sweep took 35 min (13 min alone) under load; Day4's
taxi_09 was added at 09:57 instead of about 09:49 (the feeder sleeps in 10 s steps; the load stretched them), noted
as timing noise of the Day4 run. All checks ran on copies under `kw/f1d-check`; the day3 original and the day4 home
were only read through `live-report`. The live brain still runs the old binary; switching it is after Day4.

## W1: parallel v6 rule writer, same bytes (pre-registered 2026-12-07 19:40, before any W1 timing or check below)
Change (fileformat copy `kw/ff-b0`, local branch `w1-parallel` from fileformat 5bcb2d41):
- `kore-store/src/rules/cross.rs` `top()`: the chosen relation candidates (at most 8) are encoded in parallel. The
  result keeps the search order.
- `kore-store/src/rules/mod.rs` `write_explained`: the cross-column search runs at the same time as the v4 base and
  the within-column rules (`rayon::join`). It reads only the columns.
Profile behind it (W1 profile, taxi 18k x 19, shared machine): v6 rules about 1.7 s wall at 8 threads, cross search
about 1.2 s of it. These are estimates of the win, not results.
Pass (all must hold; checked after Day4 on a quiet machine):
- W1a: for taxi (`bench-b0/w_taxi_csv/t.kore`), NOAA and TPC-H lineitem 1M, all 6 `b0_sizes` formats are
  byte-identical (sha256) to the fileformat 5bcb2d41 output, with `RAYON_NUM_THREADS=1` and with 8 threads.
- W1b: 100 writes of v6 rules and v6 rules z19 per thread count (1 and 8) on taxi all have the same sha256 as
  W1a.
- W1c: a synthetic table built so that two cross candidates give equal-size payloads gives the same winner and
  the same bytes, with 1 and 8 threads and in 100 writes each.
- W1d: the kore-store test suite passes 100%.
Measured only after W1a to W1d pass (no pass/fail on speed; numbers only): v6 rules write ms, median of 5, 1 and 8
threads, old and new, with Parquet zstd measured in the same session on the same tables.
Push to `fileformat` only with the owner's ok.

### W1 result (2026-12-07, after Day4; local fileformat copy, not pushed to `fileformat`)
| Check | Result |
|---|---|
| W1a | pass: 3 tables x 6 formats, old and new, 1 and 8 threads: all sha256 the same (v6_rules f56897861ffb8334..., v6_rules_z19 83f86f2cb371db9f... on taxi) |
| W1b | pass: 400 writes (v6 rules and z19, 1 and 8 threads, 100 each): 1 distinct output per group, sha256 = W1a |
| W1c | pass: tie table (c = 3*a+7, b a copy of a): two candidates at 37 bytes (`3*a+7`, `3*b+7`); winner `3*a+7` and the same hash in 100 writes at 1 and at 8 threads |
| W1d | pass: kore-store suite 118/118 |

Speed (numbers only, no pass/fail; `b0_sizes` medians of 5, same session, machine not fully quiet), write ms:
| Table | Threads | v6 rules old | v6 rules new | v4 compact old | v4 compact new |
|---|---|---|---|---|---|
| taxi 18k x 19 | 8 | 2,620 | 1,573 | 330 | 344 |
| taxi | 1 | 7,933 | 7,175 | 1,599 | 1,634 |
| NOAA | 8 | 5,989 | 5,584 | 143 | 175 |
| NOAA | 1 | 31,259 | 31,044 | 547 | 575 |
| TPC-H lineitem 1M | 8 | 2,181 | 2,076 | 871 | 958 |
| TPC-H | 1 | 6,871 | 4,836 | 2,685 | 1,941 |
Noise: W1 does not touch v4 compact, yet old and new v4 differ by up to 28% (TPC-H 1 thread). So only the taxi 8-thread
v6 gain (1.67x) is clearly above noise. NOAA and TPC-H at 8 threads (5-7%) are inside the noise. With 1 thread W1
does the same work, so the TPC-H 1-thread gap is noise too.

Parquet in the same session (`bench_b0`, 8 threads, medians of 5; sizes in bytes, write ms):
| Table | v6 rules (W1a) | Parquet zstd (level 3) | Parquet zstd 19 | Parquet zstd 22 |
|---|---|---|---|---|
| taxi | 198,239 / 1,573 ms | 321,215 / 49 ms | 287,778 / 443 ms | 287,778 / 401 ms |
| NOAA | 147,666 / 5,584 ms | 305,913 / 51 ms | 282,608 / 446 ms | 282,608 / 331 ms |
| TPC-H | 5,720,004 / 2,076 ms | 10,355,369 / 846 ms | 8,864,131 / 25,186 ms | 8,652,153 / 37,348 ms |
Plain reading: v6 rules files are smaller than every Parquet level on all three tables (taxi 31% smaller than zstd 22,
NOAA 48%, TPC-H 34%). Parquet zstd 3 writes much faster (taxi 32x, NOAA 109x, TPC-H 2.5x). On TPC-H, v6 is both smaller
and faster than Parquet zstd 19/22. The v6 write time is still the slow part; the cross-column search is the next target.

## Day5: fast run (owner ok 2026-12-07 "yes": files 1 min apart, poll 5 s; pre-registered before the run)
Goal: the Day4 keys plus G1 and FC on new data, in about 20 minutes instead of 12 hours. Brain: a copy of the finished
Day4 home (`kw/live-demo-home/day4` stays as it is; `kw/day4-end-backup` is a second copy). Data: 12 new slices of
3,000 rows of the same January taxi file at offsets k x 240,000 + 90,000, k = 0..11 (36,000 rows). No earlier run,
test or held-out used these rows (used offsets: + 0, + 30,000, + 120,000 frozen held-out, + 180,000). Made by the
`demo.rs` helper (source SHA-256 checked). Feeder: one file every 60 s. Binary: release build of the G1 commit, copied
to a new name in `kw/live-bin`. Controller: Day4's lines with `live_folder` = the Day5 folder, `live_poll_secs = 5`,
`live_max_polls = 240`. Binary `kw/live-bin/kore-self-g1.exe` = release of 21d9c097, sha256 ba60bb9bc740438f... The hand-edited files are signed again; the run has `KORE_SELF_SIGN_KEY` set. Stop:
`day5/demo/KILL`.
Count watch (owner: "manam count check chesi kuda chayali if something wrong we can stop"): every 30 s a script
compares the files added by the feeder with the files the brain checked. It creates KILL if a file is checked twice,
if a non-empty run.err appears, or if a file added more than 5 minutes ago is still not checked.
Pass:
- F1: the replay at the end shows 0 mismatches.
- F2: exactly the 12 new files are checked, each once, 36,000 rows. The count watch never fires.
- F3 (G1 in a real run): the run's `live gap` event names as `last` the newest event of the Day4 home before the
  run, and `secs` > 0. Read before the start on a scratch copy of the Day4 home (`self_sql`): 2026-12-08T01:48:45Z,
  the FC correction of row 1240.
- F4: on the frozen taxi held-out (read-only script, never fed) no accepted rule breaks on more than 1% of its
  applicable rows (the T2 fake-rule standard). The flag count and the forms the script does not evaluate are listed;
  they are not pass/fail.
- F5: exit 0, empty run.err, stop `max_polls`, 0 denies for a signature reason.
Numbers only (no pass/fail): time from "added" to the file's check event (median, max), total wall time, log growth.
Not tested by this run: anything that needs real time (2-hour spacing, a day boundary for the question budget, a gap of
days), and owner answers (the owner is on a break; questions stay open).

### Day5 result (run 2026-12-07 23:15:08 to 23:40:51 local, binary kore-self-g1, home kw/live-demo-home/day5)
Run: 240 polls, stop `max_polls`, exit 0, run.err empty. 12 files, 36,000 rows, 221 findings, 11 decisions,
10 questions (open; the owner is on a break), 0 refused. Wall 1,542 s (the feeder ended at 23:27:48; the rest is
polls until the budget). Count watch: 43 checks, never fired, the last one "added=12 checked=12".
- F1 **pass**: `live-replay` (on a copy of the home) 0 mismatches (110 decisions, 1,093 findings, 48 files of which
  12 re-checked from bytes, 75 back-checks).
- F2 **pass**: the 12 new files were checked once each, 3,000 rows each (36,000). Findings per file 31, 20, 20, 13,
  34, 14, 24, 17, 9, 11, 21, 7.
- F3 **pass**: `live gap secs=8783 last=2026-12-08T01:48:45Z`, the FC correction of row 1240, as read before the run.
- F4 **pass**: 75 rules accepted at the end. `scripts/rules_eval.py` on the frozen taxi held-out (SHA256SUMS checked,
  read-only) evaluates 52: fake 0, highest `idea|ne:VendorID:1|sum~total_amount~...` 73 of 27,331 rows (0.27%). Flags
  in total 109 (Day4: 170). Not evaluated by the script (23): dur, imp, month, neg-with, order, speed.
- F5 **pass**: 0 denies for a signature reason. The only deny is the end-of-run budget audit.
Numbers only: from "added" to the file's check event 1 to 8 s (median 4 s; whole-second timestamps, poll 5 s). Log
422 KB -> 571 KB (428,672 -> 584,683 bytes). Day4 checked 5 files in 12 h 53 min; Day5 checked 12 in 12 min.
Observations (not pass/fail):
- L1 seen again from the other side: the plain `thr|total_amount|20000` that L1 put in place is gone. At step 54 the
  new data replaced it with an exception idea. This is the data, not a fix; L1 is still open.
- `thr:total_amount` changed 4 times in 5 files between two exception ideas (`out:DOLocationID:264;265` and
  `out:RatecodeID:4;5`). It did not settle; at the end it is the RatecodeID one.
- The two RatecodeID=99 rules the owner answered "right" on Day4 (row 2355, rules 1 and 2) were accepted at the run
  start and retired after the first new file: held rows 146+/97- (precision below 0.9), feedback 1+/0-. The owner's
  answer said the flag on that row was right; the new rows say the rule breaks too often. Both stay in the log.
Correction to the pre-registration text: the list of used offsets left out + 60,000. Earlier runs used it (24
files). No file anywhere uses + 90,000 except the 12 Day5 slices, so the data choice holds.

## LQ: opt-in v4 quick writer for the brain log (owner 2026-12-08 "Brain log ni v4 quick format ki marchadam start cheyyu"; pre-registered before code)
Today the brain log writes format 3 (DEFAULT_FORMAT). Format 4 (`docs/log_format4.md`) stores kore-store v4 compact
segments: about 10% fewer bytes per event than format 3 at 100k events, but commits 2 to 7 times slower. kore-store
`CompactOptions::quick()` (fileformat) is a faster v4 search with zstd level 3; it writes the same v4 container.
Change (additive, branch `log-quick-w3` = format-sync-w3 + idea-w3 + kore-store from fileformat 5c17c157):
- controller key `log_v4_quick` (default off, fail closed like `fast_open`). On, a format-4 log writes its new
  segments with `CompactOptions::quick()` (plus the same shared dictionary). Any other format: the key does nothing.
  The reader does not change: a quick segment is a normal v4 segment.
- a hand command `kore-self <owner> log-upgrade-v4`: the existing `upgrade_to_v4` (one schema_meta commit; old
  segments stay as they are; older binaries refuse the log after it). Never run by the live checker.
Pass (all must hold):
- LQa: a format-4 log written with the key on and one written with it off give the same SQL results, the same
  time-travel answers at every version and the same `get_event` answers (hashes), and both open again after a restart.
- LQb: `verify` passes on the quick log and fails after any one-byte change of a quick segment (every segment of a
  test log, one flip each).
- LQc: with the key off every written byte is as before: the existing golden and format tests pass unchanged; the
  full kore-self suite and the kore-store suite pass.
- LQd: a copy of the Day5 home, upgraded with `log-upgrade-v4` and with the key on: `live-replay` shows 0 mismatches
  before and after a short live run on 12 more new slices (offset + 150,000, unused by any earlier run; the same
  checks F1, F2, F5 as Day5).
Numbers only (no pass/fail): bytes per event of the new segments (format 3, format 4, format 4 quick) on the same
events, commit ms, open ms, measured in one session.

### LQ result (2026-12-08, code 3eea6613, binary kore-self-lq sha256 4439988a): all pre-registered criteria pass
- LQa **pass**, LQb **pass** (`versioned::tests_v4::lq_a_*`, `lq_b_*`).
- LQc **pass**: full kore-self suite 0 failed (lib 647 passed / 6 ignored, e2e 96 passed / 3 ignored, the other
  binaries all pass); kore-store 117 passed; golden and format tests unchanged.
- LQd **pass**. Three copies of the Day5 home ran side by side on the same 12 new slices (offset + 150,000), same
  pacing, binary kore-self-lq, 13:14:36 to 13:50:54: `lq` (upgraded with `log-upgrade-v4`, key on: the LQd home),
  and two comparison homes for the numbers only, `c-f3` (not upgraded, format 3) and `c-f4` (upgraded, key off).
  - F1: `live-replay` on a copy, before the run 0 mismatches (110 decisions, 1,093 findings) in all three homes;
    after the run 0 mismatches (114 decisions, 1,242 findings, 60 files of which 12 re-checked from bytes) in all three.
  - F2: 12 files checked, each once, 36,000 rows; the count watch never fired (0 FIRE in three watches).
  - F5: exit 0, empty run.err, stop `max_polls` (240), refused 0.
  - The three runs gave the same summary (4 decisions, 149 findings, 0 questions) and the same replay counts.
Numbers only (one session, same 216 new events, 239 new rows in 73 new segments per home):

| | format 3 | format 4 | format 4 quick |
|---|---|---|---|
| new segment bytes per event (events table) | 478.5 | 298.8 | 382.2 |
| new segment bytes, all tables | 106,085 | 67,244 | 85,305 |
| shared dictionary (written once, first commit) | none | 118,440 | 118,432 |
| log folder growth in the run (segments + dictionary + MANIFEST) | 130,617 | 210,400 | 228,453 |

- On segments alone format 4 is 38% smaller than format 3 and the quick writer is 20% smaller than format 3, but
  28% bigger than plain format 4 (zstd 3 instead of 9/19). The dictionary is a one-time cost; with these per-event
  sizes it is paid back after about 660 events (format 4) or about 1,230 events (quick). In this short run (216
  events) both format-4 logs grew more than format 3.
- Commit ms and open ms: measured by process wall time over stdio (init + one `self_sql`, and the same plus 20
  `self_event_add`, 3 repeats per home, on copies). Open varied 1.5 to 7.8 s and the per-add values ranged from
  -25 to 472 ms (negative = noise bigger than the signal). No conclusion on speed from this machine; a timing inside
  the process is needed.
- Not shown: speed gain of the quick writer in a live run; behaviour past one dictionary; a longer run.

### LQt: in-process open and commit timing (numbers only; pre-registered before measuring)
LQ could not say anything about speed because the stdio wall-clock timing was too noisy. LQt measures inside one
process (new example `kore-self/examples/lq_timing.rs`, release build), numbers only, no pass/fail.
- Homes: copies of `live-demo-home/c-f3` (format 3, quick off), `c-f4` (format 4, quick off) and `lq` (format 4,
  quick on), each copied into a fresh scratch folder; the originals are never opened by the example. The log is
  `<copy>/demo/log`.
- Reported per copy before timing: number of segment files and log folder bytes.
- Warm-up: one open per home, not counted.
- Open: 20 opens per home, interleaved round-robin (c-f3, c-f4, lq, c-f3, ...), each open timed alone with
  `Instant` around `VersionedLog::open` with the home's `OpenOptions { fast_open, v4_quick }`; the log is dropped
  before the next open. Reported: median, p90, min in ms.
- Commit: on one open log per home, 50 single-event commits per home, interleaved round-robin in the same order,
  each timed alone (append of one event + commit). Reported: median, p90, min in ms, and log folder bytes written
  per commit (folder size after minus before, mean over the 50 and median).
- If p90 > 3x median for a row, the row is called noisy in the result.
- Not changed after seeing results.

### LQt result (2026-12-08, code 5fd86a63 + `examples/lq_timing.rs`, release, one run 15:52:29 to 15:52:35): numbers only
Copies of the three LQd homes (originals unchanged: log bytes 715,300 / 795,537 / 813,590 before and after), one
process, `fast_open` off (no home sets it), as pre-registered.

| | format 3 (`c-f3`) | format 4 (`c-f4`) | format 4 quick (`lq`) |
|---|---|---|---|
| log at start: segments / log bytes | 373 / 715,300 | 374 / 795,537 | 374 / 813,590 |
| open median / p90 / min ms (20 opens) | 15.85 / 16.92 / 13.62 | 15.54 / 16.99 / 13.82 | 15.71 / 17.28 / 13.71 |
| commit median / p90 / min ms (50 commits) | 5.68 / 7.80 / 4.17 | 6.34 / 8.45 / 4.35 | 6.06 / 8.38 / 4.37 |
| bytes written per commit, mean / median (range) | 687.6 / 688 (686-688) | 732.3 / 733 (730-733) | 735.6 / 736 (734-736) |

- Warm-up opens (not counted): 21.60, 17.92, 15.86 ms.
- No row is noisy by the pre-registered rule (p90 <= 1.4x median everywhere).
- Open time is the same in all three formats within about 0.3 ms (2%), well inside the spread of each row. The
  stdio numbers of LQ (1.5-7.8 s) were process start and tool overhead, not the log open (about 16 ms).
- Commit: format 3 is about 0.4-0.7 ms faster at the median; the quick writer is about 0.3 ms faster than plain
  format 4. The differences are smaller than each row's p90-median spread, so no ordering is claimed.
- Bytes per commit include the segment file and the MANIFEST line (one events segment per commit). For one event
  format 4 writes about 45 bytes more than format 3, and quick about 3 bytes more than plain format 4; the
  per-event saving of LQ (format 4 38% smaller) shows up only in larger segments.
- Limits: one machine, one run, about 1,641 events per log, single-event commits only, OS file cache warm
  (copies read just before), the dictionary was already present (no dictionary write measured).

## L1: an owner answer counts for every form of the family that the row breaks (pre-registered before code)
Defect from Day4 R4 (finding L1). The owner answered "wrong" on row 1270 (rule `total_amount <= 20000 unless DOLocationID in {265}`). Feedback is kept per rule code, so only that idea got the wrong (0+/1-). The plain form `thr|total_amount|20000` also breaks on row 1270 but had no feedback (0+/0-), so it won the family ("more support or a stricter form"). The owner's answer said the flag was wrong, and the result flags the same row again.
Change: new key `live_family_feedback` (default off, fails closed). When on, an owner answer on a finding of rule X (row r) also counts for each other form c of the same family that breaks on r, in the accept/replace choice: "wrong" gives c a wrong and "right" gives c a right. A form that does not break on r gets nothing. The row is read from the finding event's `row:` line (the log alone, so replay stays pure). X keeps its own count as today.
Pass:
- L1a: a test with the Day4 shape: plain threshold accepted, its exception idea accepted after it, the owner answers "wrong" on a row that both break. With the key on, the next decision does not choose any form that breaks on that row, unless that form's feedback precision (with the counted answer) is >= 0.9.
- L1b: in the same test, an exception form that does not break on the row (its set also holds the row's value) gets no count and can still win.
- L1c: with the key off, every decision is the same as before (all existing tests pass, golden tests unchanged).
- L1d: the replay of the test log shows 0 mismatches; the full kore-self suite passes.
Not tested by L1: the Day4 log itself (its logged decisions were made with the key off; turning it on for an old log would change past decisions, so the key applies from the first run that has it on).

### S1: where a commit's time goes, and batched commits (pre-registered before measuring)
Base 76f0bae7 (branch `speed-commit-w3`). LQt (branch `log-quick-w3`, fb26cf54) measured one single-event commit at about
6 ms median in all three formats, open about 16 ms; compression level made no difference. S1 asks where those ~6 ms
go and whether several events in one commit cost less per event. Speed is numbers only, no pass/fail. Correctness
has pass/fail.

Method: one process, release build, new example `kore-self/examples/s1_commit_phases.rs`. Batching uses the existing
`append_events(&[NewEvent])` (one slice = one commit); no new write API. Phase timers live inside the commit path
behind a new cargo feature `commit-phase-timing` (default off). With the feature off the timer macro expands to the
plain expression, so normal builds run the same code. Timers only read `Instant::now()`; they never touch the data.

Phases timed (ms per commit, median and p90 over the timed commits):
- recover: `recover_next` (removes leftover temp names for the next two versions; format 4 also scans for stray dictionaries);
- conflict: `check_manifest_unchanged` (MANIFEST length and tail read);
- stage: validate the batch and register ids in the in-memory index;
- dict: format 4 dictionary choice, and a dictionary write if one happens (reported, expected rare);
- encode: segment encode plus its sha256;
- segment write: create the temp file and write the bytes;
- segment fsync: `sync_all` of the segment;
- segment rename: temp name to final name;
- directory fsync: `sync_dir` of the table folder (and of the log folder when the MANIFEST is rewritten whole);
- MANIFEST write: entry hash chain and JSON line, open for append and write;
- MANIFEST fsync: `sync_all` of the MANIFEST;
- other: wall time of `append_events` (timed in the example) minus the sum of the phases above.

Homes: fresh copies of `C:/Users/skathera/kw/live-demo-home/{c-f3,c-f4,lq}/demo/log` into
`C:/Users/skathera/AppData/Local/Temp/claude/7f7596edcdf0d251/75ecfc96-88bb-4174-9290-83105f566c76/scratchpad/s1/`;
`lq` is opened with `v4_quick` on, the others with defaults (`fast_open` off). Originals are only read by the copy;
their log bytes are listed before and after.

Batch sizes 1, 10 and 100 events per commit. Order: per home one warm-up commit per batch size (not counted), then
30 rounds; each round does, for each home in turn, one commit of 1, one of 10 and one of 100 events. So 30 timed
commits per home per batch size (3,330 events per home plus 111 warm-up). Each event has a unique text of about the
size of a live note.

Reported: ms per commit and ms per event (commit time / batch size), median and p90, per home and batch size; ms per
phase per batch size; bytes per event = (log folder bytes after minus before) / batch size, mean. A row with p90 > 3x
median is called noisy in the result.

Correctness pass criteria (S1c), per home, after all appends:
- S1c1: every commit returns `created` and as many event ids as events sent; a fresh `open_with` has `event_count` =
  start count + all sent events.
- S1c2: for every sent event, `get_event` on the fresh reopened log returns a row whose sha256 over all fields equals
  the sha256 of the row `get_event` gave on the writing log right after the run, and whose source, occurred_at, kind
  and text equal what was sent.
- S1c3: `verify` passes on the reopened log.
- S1c4: on a further copy of the log, one byte in the middle of the last 100-event events segment is flipped;
  `verify` must fail (the copy used for S1c1-S1c3 stays unchanged and still verifies).
- S1c5: the timers do not change bytes: a deterministic run (fresh log, fixed clock, the same 1/10/100 batches) built
  without and with the feature gives the same sha256 over every file of the log.
- S1c6: the full `kore-self` suite passes in the release build; every target compiles; golden tests unchanged.
Not changed after seeing results.

### S1 result (2026-12-09, code = this commit, `examples/s1_commit_phases.rs`, release; run 08:40:22 to 08:41:08 local)
Correctness: all pre-registered checks pass.
- S1c1 PASS in all three homes: every commit `created` with one id per event; reopened `event_count` = start + 3,441
  sent (5,082 / 5,082 / 5,092).
- S1c2 PASS: 0 of 3,441 rows differ per home (row sha256 writer vs reopened, and source/occurred_at/kind/text vs sent).
- S1c3 PASS: `verify` passes on each reopened log.
- S1c4 PASS: one flipped byte in the middle of the last 100-event segment (e.g. byte 1932 of
  `events/0000000413.kore`, 3,864 bytes, in `c-f3`) gives "checksum mismatch in segment" in all three; the unflipped
  copy still verifies.
- S1c5 PASS: the deterministic run gives the same sha256 over all files (`9dd62fa9...`) for the old code (before the
  timers), the new code with the feature off, and the new code with the feature on.
- S1c6 PASS: `cargo test -p kore-self --offline --release` (feature off): 8 test targets, 764 passed, 0 failed, 9 ignored; every target compiled; no golden file changed.
- Originals untouched: log bytes and tree sha256 equal before and after (715,300 / 795,537 / 822,557). Note: `lq`
  now has 822,557 bytes and 1,651 events, not the 813,590 / 1,641 of LQt; it changed between LQt and S1, not by S1.

Commit time and size per batch (feature on; 30 timed commits per cell; ms per event = commit ms / batch):

| home | batch | commit median / p90 ms | per event median ms | bytes per event |
|---|---|---|---|---|
| format 3 (`c-f3`) | 1 | 10.85 / 14.40 | 10.85 | 698.7 |
| | 10 | 10.14 / 12.85 | 1.01 | 105.6 |
| | 100 | 11.47 / 15.43 | 0.115 | 42.2 |
| format 4 (`c-f4`) | 1 | 11.44 / 15.51 | 11.44 | 741.1 |
| | 10 | 13.01 / 15.58 | 1.30 | 112.1 |
| | 100 | 32.47 / 52.01 | 0.325 | 42.0 |
| format 4 quick (`lq`) | 1 | 12.04 / 13.72 | 12.04 | 743.6 |
| | 10 | 11.78 / 14.20 | 1.18 | 113.6 |
| | 100 | 11.99 / 14.12 | 0.120 | 41.9 |

A second run with the timers compiled out (feature off) gave commit medians 9.6 / 8.9 / 9.7 (f3), 10.5 / 11.4 / 27.8
(f4), 9.7 / 9.6 / 11.3 (quick) ms for batch 1 / 10 / 100, the same bytes, and S1c1-S1c4 PASS again.

Phases, batch 1, median ms per commit (p90 in the example output):

| phase | f3 | f4 | f4 quick |
|---|---|---|---|
| recover (21 `remove_file` on names that do not exist; f4 also lists dicts) | 1.44 | 1.83 | 2.04 |
| conflict (MANIFEST length + tail read) | 0.40 | 0.44 | 0.39 |
| stage | 0.02 | 0.02 | 0.02 |
| dict | 0.00 | 0.00 | 0.00 |
| encode + sha256 | 0.07 | 0.31 | 0.14 |
| segment write (create + write) | 1.86 | 1.88 | 1.97 |
| segment fsync | 1.39 | 1.40 | 1.29 |
| segment rename | 2.06 | 1.84 | 2.09 |
| directory fsync | 0.08 | 0.07 | 0.07 |
| MANIFEST write (hash chain, JSON, open append, write) | 0.58 | 0.56 | 0.65 |
| MANIFEST fsync | 0.90 | 0.89 | 1.00 |
| other (wall minus phases: clock, index/head update after the commit point) | 1.43 | 1.52 | 1.47 |

At batch 100 the file phases stay the same (segment write 1.8-2.5, fsync 0.9, rename 1.7-2.1, recover 1.7-2.2 ms);
what grows is stage (0.3 ms) and encode: 0.30 ms (f3), 0.70 ms (quick) and 19.1 ms (plain f4, p90 24.5).

Reading:
- Where the ~11 ms go (batch 1): about 80% (8.7 of 10.9 ms in f3) is file-system calls, not computing. The two fsyncs together are only
  about 2.3 ms. The larger part is file metadata work: rename about 2 ms, create+write about 1.9 ms, and `recover`
  about 1.4-2 ms for removing 21 names that are not there. Encode, stage and the hash chain are under 0.4 ms. Why
  create, rename and failed removes cost about 0.1-2 ms each on this machine is not measured here (a file filter
  such as a virus scanner is a guess, not shown).
- Batching: with 100 events per commit the time per event falls from about 11 ms to about 0.12 ms in format 3 and
  format 4 quick (about 90x), and to 0.33 ms in plain format 4 (its encode is about 19 ms per 100 events). A commit of
  10 or 100 costs about the same as a commit of 1 in f3 and quick. Bytes per event fall from about 700-745 to about
  42 (100 per commit), because the per-commit MANIFEST line and segment header are shared.
- Noise: no row is noisy by the pre-registered rule (p90 <= 1.6x median for commit times; no phase p90 > 3x median, phases under 0.05 ms not judged).
- This machine was slower today than in LQt: single-event commits took about 9.6-12 ms here against about 6 ms in
  LQt, in both the timed and the untimed build. So compare phases with each other, not with LQt.

Limits: one machine, one run per build, one process, warm OS cache, 30 commits per cell, about 1,650 events per log
at start, no dictionary write in the timed commits (dict phase about 0), events only (no revisions), no crash
testing of batched commits beyond the existing suite, and batching here is measurement only: the live loop still
commits one event at a time; changing that is a separate decision.


### S3: faster file check, same results (pre-registered before code)
Goal: make the check of one file faster with exactly the same results. In the LQ run the time from a file being
added to it being checked was 1-8 s (median 4 s); that time also holds the wait for the next poll (`live_poll_secs`
5 there), which S3 does not change.

Baseline (code 76f0bae7 plus a test-only phase timer, `live::s3_bench`, release build, this machine, 2026-12-09,
another agent's builds running at the same time, so the numbers are noisy). Inputs: the 12 staging slices of LQ
(3,000 rows each, read only) and a scratch copy of the LQ home (`lq/demo`, never the original). "fresh": an empty
owner with the LQ controller keys, the 12 slices added one at a time, one run (one poll) per slice. "home": the copy
of the LQ home (after its 12 files), then the 6 CSV slices with one more line end (same rows, new sha) added one at a
time. ms per new file, mean of 3 repetitions (a first single run in brackets, less load):

| phase (per new file) | fresh | home |
|---|---|---|
| fold (open log + fold the state; calls per run = 1 per poll + 2 per file in the folder) | 184 per call [44] | 535 per call [230] |
| file already seen (each older file of the folder, before the new one: fold, learn_from_wrong, fold) | 2,110 per run [523] | 2,749 per run [1,221] |
| process_file of the new file, total | 1,894 [895] | 3,169 [1,242] |
| - check_table (all) | 522 [406] | 680 [397] |
| -- prep (categories, proposals, bind) | 77 [63] | 97 [59] |
| -- rule evaluation over rows | 93 [77] | 179 [93] |
| -- own-idea search (`live_idea_search`) | 346 [262] | 389 [236] |
| - file events, commit, journal | 3 / 105 / 30 | 2 / 236 / 61 |
| - back-check (fold, read, parse, eval, commit; 45 back-check events in 11 files) | 624 [247] | 0 (no new idea) |
| - decision step (fold / compute / commit) | 157 / 21 / 105 | 734 / 132 / 293 |
| one run (one poll, all files of the folder) | 5,410 [1,752] | 10,114 [3,844] |

Where the time goes: folding the log again and again (before every file of the folder, twice with
`live_learn_from_wrong` on, then again in the back-check and the decision step), then the own-idea search and the
rule evaluation, then log commits.

Planned change, behind a new controller key `live_parallel_check` (default off; on/off only; an invalid value makes
the controller invalid, fail closed; the same pattern as the other `live_*` keys in `being/live_ctl.rs`, validated by
`controller.rs`):
1. Skip repeated work: a fold cache. The folded state is kept with the exact bytes of the log's MANIFEST read before
   the log was opened; a later fold reads the MANIFEST again and, when its bytes are equal, uses a copy of the kept
   state instead of opening and folding the log again. Any commit (this process or another) changes the MANIFEST, so
   it folds again. MANIFEST not readable: no cache (the plain fold). One cache per thread and owner; read only, it
   writes nothing.
2. In `check_table`, the rule evaluation over the rows runs per form in parallel (rayon, already a dependency), and
   the own-idea search runs per breaking rule in parallel, the candidate ideas are counted in parallel; every result
   is merged in the fixed order of the sequential code (form order, then the same sorting), so the output is the
   same value.
Not changed: what is written, when it is written, the order of the events, the commit grouping, the event texts
(the key is not in any header), the decisions code.

Pass criteria:
- S3a: with the key on, the findings, decisions, questions and every log event's content are identical to key off
  on the same inputs. Compared after the same sequence of files: the replay output (`report::replay` JSON) is equal,
  and a content hash of the log is equal, where (as in the existing replay tests) times are left out: the hash is over
  every event's source, kind, tags and text, and every revision's entity type, key, stance, confidence, rationale,
  author and causes, with recorded/occurred/valid-from times left out, event ids replaced by their position in the
  log, and the run-only values `nonce=`, `wall_ms=` and `live gap secs=` blanked. Tested by a suite test on a
  synthetic folder that exercises own ideas, value sets, back-checks, a synthetic "wrong" test answer and
  `live_learn_from_wrong`, and by the S3 bench on the 12 staging slices (fresh and home).
- S3b: `live-replay` shows 0 mismatches on a key-on test home (the suite test and the bench homes).
- S3c: key off = same bytes as before (no key-off code path changes its output; golden tests unchanged); the full
  kore-self suite passes; every example and test target compiles.
Numbers only (not a pass criterion): ms per file check, key off vs key on, per phase, same machine, same session,
off and on runs alternated, 3 repetitions each.

### S3 result (2026-12-09, tests `live::tests::s3_*`, `being::live_ctl::tests::s3_*`, bench `live::s3_bench`)
Change as pre-registered: key `live_parallel_check` (default off, on/off only, fail closed); with it on (1) a fold
cache keyed by the exact MANIFEST bytes (`run::fold_cached`, used by the poll, every file, the back-check and the
decision step), (2) `check_table_par`: the rule evaluation per form, the own-idea search per breaking rule
(`own_ideas_par`) and the counts of the candidate ideas run on rayon and are merged in the sequential order. Key off
calls the unchanged sequential code (`check_table_sets` = `check_table_par(.., false)`) and the plain fold. The replay
always uses the sequential code, so a key-on log is checked by the old path.

- S3a **pass**. Suite test `s3_parallel_check_gives_the_same_log_and_the_log_replays` (15 files, own ideas, value
  sets, 10 back-checks, a synthetic "wrong" test answer on two findings, 1 `live_wrongidea`, 10 questions, 16
  decision steps, 402 findings): the same summary, P2 digest, replay output and log digest (5,387 lines) key off and
  key on. `s3_parallel_check_table_is_the_same_value`: `check_table_par(.., true)` == sequential on 6 tables x 3
  modes, `own_ideas_par` == `own_ideas_with`. Bench on the 12 staging slices, off/on alternated, 3 repetitions
  each of "fresh" and "home": log digest equal 6/6, replay output equal 6/6.
  Two harness points found on the way (not changes of the criteria, the compared content is the same): (a) the
  authorize audit carries the folder path and a JSON `"nonce":"..."`, so both sides use the same owner name and
  folder path and the JSON nonce is blanked like `nonce=`; revision and event ids inside texts (e.g. a finding's
  `rev=`) are replaced by their position like the ids themselves; (b) without a pause, 5 of 8 earlier fresh
  repetitions differed by one or two missing `live gap` events. Cause: two runs ending in the same second write the
  same `live gap secs=0 last=..` text in the same second; event ids are content hashes, so the log keeps it once.
  It depends on the speed, not the key: key off against key off (`S3_PAR=offoff`) differed the same way in 1 of 3
  repetitions, and one key-off side lost the event instead of the key-on side. The final test and bench put the runs
  1.1 s apart (outside the timed part).
- S3b **pass**: `report::replay` 0 mismatches on every key-on home (suite test; bench 92 decisions / 179 findings
  fresh, 115 decisions / 1,304 findings home, all repetitions); `kore-self <owner> live-replay <folder>` (CLI) on
  copies of the key-on bench homes: 0 mismatches (fresh: 92 decisions, 12 files re-checked from bytes; home: 115
  decisions, 1,304 findings).
- S3c: key off runs the code it ran before (the phase timer records only in test builds); golden tests not touched.
  Full suite (`cargo test -p kore-self --offline --release`, every example and test target compiled): 0 failed
  (bin 653 passed / 7 ignored, e2e 96 passed / 3 ignored, cli_bind 4, e2e_advisor 5, e2e_being 4, e2e_chat 3,
  e2e_ingest 1, e2e_versioned 1). **pass**.

Numbers only (ms, release, this machine, same session, off and on alternated, median over files of the mean of 3
repetitions; the machine was shared with other builds, the means carry spikes up to 19 s, so medians):

| phase | fresh off | fresh on | home off | home on |
|---|---|---|---|---|
| process_file of the new file | 1,092 | 771 | 1,570 | 1,272 |
| - check_table | 344 | 206 | 449 | 266 |
| -- rule evaluation | 71 | 42 | 120 | 93 |
| -- own-idea search | 209 | 84 | 258 | 99 |
| -- prep (not parallel) | 57 | 59 | 59 | 72 |
| - commit (file events) | 52 | 59 | 140 | 169 |
| - back-check | 305 | 361 | - | - |
| - decision step (its fold always follows a commit: no cache hit) | 181 | 152 | 454 | 634 |
| folds per run (all calls) | 497 | 54 | 1,724 | 478 |
| files already seen, per run | 448 | 58 | 1,396 | 205 |
| one run (one poll, all files of the folder) | 1,806 | 1,561 | 7,714 | 4,876 |

- Gain: the own-idea search 2.5x, the check 1.7x, the repeated folds 4-9x; per run (one poll) 14% (fresh) and 37%
  (home, 6 to 18 files in the folder). The decision step, the commits and the back-check commits are not faster
  (log writes; `versioned/` was left alone).
- Not stable under load: in a session with a heavier load from other builds (4 alternated repetitions, fresh) the
  key-on side was slower per new file (median 2,512 against 1,157 ms), and phases that are not parallel at all
  (prep 59 to 281 ms, parse 12 to 47 ms) were 3-5x slower too, so the rayon threads competed with the other load;
  only the fold cache gained there (files already seen 716 to 127 ms per run). A first, lighter session gave
  983 to 558 ms per new file (fresh) and 1,437 to 1,248 (home).
- Not measured: a real live run with the key on (the 1-8 s "added to checked" time also holds the poll pause of 5 s,
  which S3 does not change); memory of the cached state (one copy per owner and thread).

### LB: batched commits in the live loop (pre-registered before code)
Base 1473cdac (branch `live-batch-w3`). S1 measured a single-event commit at about 10-12 ms (about 80% file-system
calls) and a 100-event commit at about 0.12 ms per event. The live checker still saves the events of one file in
several commits: the S3 `live_wrongidea` notes and their back-checks, the file event with its findings and
questions, one S1c back-check note per older file, then the decision event with its `rule` revisions.

Change (additive): new controller key `live_batch_commit` (default off; validated like the other `live_*` keys, so
a bad value makes the controller invalid and nothing runs). On, the saves made while one file is checked are kept
in memory and written as one `commit_batch` (events in the same order, then the revisions; the log already allows
revisions to cite events of the same batch) when the file's check ends (normally or by a KILL stop, which saves
what the key-off run would have saved). Read-your-writes: every read of the log during the file's check (the folds
before the back-checks and the decision) sees the log plus the kept events, each with the event id the log will
give it (sha256 of source, occurred_at, text, as today) and no duplicate; a read while kept revisions exist first
writes the kept batch (a flush point). The journal rows of the file are written after its commit. If the check
fails with an error, the kept events are dropped (nothing about the file is saved; it is checked again on the next
run). Key off: no code path changes. Not batched: run start/stop, gap and resume notes, expiry and the feedback
decision step (they are not part of a file's check).

Pass (all must hold):
- LBa: two fresh test homes, key off and key on, the same files and the same steps (back-checks on, a synthetic
  test "wrong" answer between two runs so that `live_wrongidea` notes and their back-checks happen). The live events
  (sources live and owner) are equal in content and order: source, kind, tags and text, with event ids compared
  after mapping each id to its position in the log (ids are sha256 over `occurred_at`, a timestamp by design, like
  `occurred_at` and `recorded_at`, which are left out), and the `nonce=` and `wall_ms=` fields of the run start/stop
  texts left out (random and timing by design). Revisions equal in entity type, key, stance, confidence,
  rationale, author and causes (mapped the same way; `valid_from` and `recorded_at` left out). The folded findings,
  decisions (history), questions, accepted rules, evidence counts, back-checks and file order are equal. And the ids
  the kept batch gave to the reads are the ids the log stored after the commit.
- LBb: `live-replay` shows 0 mismatches on the key-on test home and on a key-on scratch copy of
  `kw/live-demo-home/lq` after a run on new slices.
- LBc: crash safety. (1) A test hook makes the batched commit of a file fail as a crash would (the kept events are
  dropped, nothing written): the log keeps the version it had before that file (no event of the file in it,
  `verify` passes); the next run checks that file exactly once (one `live_file` event per sha) and ends with the
  same folded state as a run without the crash, with 0 replay mismatches. (2) The P2 power-cut sweep
  (`live::tests::p2_*`, a cut at every save) run with the key on and `live_finish_pending` on: every cut ends like
  the run without a cut and replays with 0 mismatches.
- LBd: key off gives the same bytes as before: the existing tests pass unchanged (golden tests unchanged), and the
  full `kore-self` suite passes in the release build.
Numbers only (no pass/fail): commits per checked file and ms per checked file (run `wall_ms` / files), key off vs
key on, on two scratch copies of `kw/live-demo-home/lq` with the same 12 new files (the halves of the 6 CSV slices
in `kw/live-lq/staging`, since the slices themselves are already in the lq log), one run each.
Not changed after seeing results.

### LB result (2026-12-09, code = this commit, release build; binary sha256 192f0c07)
All pre-registered criteria pass.
- LBa **pass** (`live::tests::lb_a_b_key_on_gives_the_same_content_order_and_ids_as_key_off_and_replays`): two
  fresh test homes, key off and key on, 7 files in two runs, a synthetic test "wrong" answer on two findings between
  the runs (L1 files, so `live_wrongidea` notes, back-checks, questions and decisions all happen). The content string
  (live events: id position, source, kind, tags, text; revisions with causes; folded findings, questions, answers,
  history, accepted rules, evidence counts, back-checks, file order, steps, `n_live`) is equal. The ids the kept
  batch gave to the reads equal the ids the log returned for the batched commits, and each is in the log.
  Two test-harness fixes before the first pass, neither a change of criterion: both homes now watch the same folder
  path (the run start text holds a hash of the folder path), and revision causes are compared as sorted positions (the
  log stores causes sorted by event id, a hash over `occurred_at`).
- LBb **pass**: the same test, replay of the key-on home 0 mismatches; and the key-on scratch copies of
  `kw/live-demo-home/lq` after a run on 12 new files: `live-replay` 0 mismatches (115 decisions, 1,304 findings,
  60 files against the log only, 12 re-checked from bytes), the same counts as the key-off copies.
- LBc **pass**: (1) `live::tests::lb_c_a_crash_before_the_batched_commit_leaves_the_log_and_the_file_is_checked_once_on_restart`:
  the test hook fails the first file's batched commit; the run ends with an error, the log has no event of the file
  (only the authorize and run start events), `verify` passes; the next run checks all 6 files, each exactly once (one
  `live_file` event per sha), replay 0 mismatches, and the P2 digest equals a key-on run without the crash.
  (2) `live::tests::lb_c_p2_power_cut_at_every_save_with_the_key_on_ends_like_the_run_without_a_cut`: P2 sweep with
  the key on and `live_finish_pending` on, 8 saves, a cut at each: 0 failing.
- LBd **pass**: key off runs no new code path (`process_file` returns the old steps unchanged; the hooks in `load`,
  `commit` and `journal` do nothing without a kept batch). Full suite `cargo test -p kore-self --offline --release`:
  8 test targets, 768 passed, 0 failed, 9 ignored (S1: 764; +4 LB tests, `being::live_ctl::tests::lb_batch_commit_key_rules_fail_closed`
  and the three above); no existing test or golden file changed.
- Originals: the tree sha256 of `kw/live-demo-home/lq` was the same before and after the runs (bc2e54c1);
  `kw/live-lq/staging` was only read.

Numbers only. Test home (7 files): saves key off 26, key on 15 (8 batched commits: one per checked file and one for
the S3 wrong-answer search that runs before an already seen file and writes no file event; the same events are
saved there with the key off). Scratch copies of the lq home (format 4 quick), 12 new files of 1,500 rows (the halves
of the 6 CSV slices of `kw/live-lq/staging`), one run each, `live_max_polls = 1`, all 12 files in one poll:

| run (order) | key | commits in the run | commits per file | run `wall_ms` | ms per file |
|---|---|---|---|---|---|
| 1 | off | 42 | 3.08 (37 / 12; 5 per run) | 24,959 | 2,080 |
| 2 | on | 17 | 1.00 (12 / 12; 5 per run) | 72,259 | 6,022 |
| a | on | 17 | 1.00 | 57,004 | 4,750 |
| b | off | 42 | 3.08 | 50,745 | 4,229 |
| c | off | 42 | 3.08 | 28,128 | 2,344 |
| d | on | 17 | 1.00 | 18,901 | 1,575 |

(commits = MANIFEST lines added by the run; per file = commits minus the 5 run-level saves, which are not part of a
file's check and are the same with both keys.) All six runs gave the same summary (12 files, 18,000 rows,
62 findings, 10 questions) and the same replay counts.
- Commits per checked file fall from about 3.1 (file, decision, about 1.1 back-check notes) to 1.
- Time per file: no conclusion. The same key varied 2.1-4.2 s (off) and 1.6-6.0 s (on) between runs; this machine
  was under heavy other load during the session (other builds; simple `grep` calls took over 2 minutes). By S1, the
  25 commits saved per run are worth about 0.25-0.3 s of a 19-72 s run, below this noise. A quieter machine and
  more runs are needed for a time number.

Limits: one machine under load, 6 measured runs, CSV only (no parquet), format 4 quick only for the real-data runs
(the tests use the default format), no KILL inside a batched check tested beyond the existing kill tests with the
key off (the key-on KILL path saves what is kept, by code reading), no concurrent `live-feedback` writer during a
batched check tested, the run-level saves (start, stop, gap, resume, expiry, the feedback decision step, the P2
finish of a pending file) stay one commit each, and the key is not yet used in any real live run.

### Day6 merge: `live_parallel_check` (S3) and `live_batch_commit` (LB) together (2026-12-09, branch `day6-w3`)
Branch `day6-w3` = speed-check-w3 (33167a0f, S3) merged with live-batch-w3 (e4e455c9, S1 + LB) and log-quick-w3
(fb26cf54, LQt). Both keys stay default off; `BOOL_KEYS` now has 19 keys.
Defect found in the merge (fixed): the S3 fold cache (`run::fold_cached`) is keyed by the bytes of the log's
MANIFEST. With `live_batch_commit` on, the saves of a file's check are kept in memory until the file's batched
commit, so the MANIFEST does not change while they are pending; a cached fold during the check (after
`learn_from_wrong`, in the back-check and in the decision step) returned the state without the kept events. Fix:
while any event or revision is kept (`batch::pending()`), `fold_cached` does the plain fold (`run::load`, the log
plus the kept events, with the LB flush point for kept revisions) and stores nothing. After the batched commit the
MANIFEST differs, so the cache folds again; after a dropped batch (error) the MANIFEST is unchanged and the cached
state is the log's state without the dropped events, which is correct.
Test `live::tests::day6_parallel_check_and_batch_commit_together_give_the_same_log_as_both_off`: the S3 sequence
(15 files, own ideas, back-checks, a synthetic "wrong" test answer, `live_wrongidea`, questions) with both keys off
and both keys on gives the same log digest, replay output, P2 digest and summary; the key-on log replays with
0 mismatches. Without the fix the same test fails (the first decision step with both keys on had `basis=1`
instead of `basis=4`: it did not see the file it was deciding on).

## Day6: a real run with the owner's 10 Day5 answers and the new keys on (pre-registered before the run)
Home: a copy of `kw/live-demo-home/lq` (Day5 + LQd + the owner's 10 literal answers to the Day5 questions, recorded 2026-12-08 with `live-feedback`), named `kw/live-demo-home/day6`. Controller: the copy's keys plus `live_family_feedback = on`, `live_parallel_check = on`, `live_batch_commit = on`, and live_folder set to `kw/live-day6/folder`; re-signed. Binary `kore-self-d6` (the merge of speed-check-w3, live-batch-w3 and log-quick-w3). 12 new slices at offset + 210,000 (unused by any earlier run), one every 60 s, poll 5 s, live_max_polls 240, as Day5.
Pass (all must hold):
- D6-F1: `live-replay` on a copy of the home shows 0 mismatches before and after the run.
- D6-F2: exactly the 12 new files are checked, each once, 36,000 rows; the count watch never fires.
- D6-F4: on the frozen taxi held-out (read-only `rules_eval.py`, never fed), no accepted rule at the end breaks on more than 1% of its evaluated rows.
- D6-F5: exit 0, empty run.err, stop `max_polls`, refused 0.
- D6-A: the owner said "wrong" (the row is fine) on 5 flagged rows: Day5 Q2 (row 2264 of taxi_01_rows_90000.csv), Q4 (row 160 of taxi_02_rows_330000.parquet), Q6 (row 15 of taxi_03_rows_570000.csv), Q8 (row 2312 of taxi_05_rows_1050000.csv), Q9 (row 408 of taxi_06_rows_1290000.parquet). At the end of the run, no accepted rule breaks on any of these 5 rows, unless that rule's feedback precision (counting family answers) is >= 0.9. Checked with `rules_eval.py` on a CSV holding exactly these 5 rows, taken from the original slices.
Numbers only (no pass/fail): added-to-checked seconds (median, max), ms per file check, commits per file, log bytes growth, accepted rules count, and for the 2 rows the owner said "right" on (Q7 row 2963 of taxi_04_rows_810000.parquet, Q10 row 1659 of taxi_07_rows_1530000.csv) whether an accepted rule still flags them; compared with Day5 and LQd where the same number exists.

### Day6 result (run 2026-12-09 15:12:11 to 15:34:41 local, binary kore-self-d6, home kw/live-demo-home/day6)
Code: branch `day6-w3`, merge a3435703 (speed-check-w3 + live-batch-w3 + log-quick-w3, with the fold-cache fix of
"Day6 merge" above); pre-registration 610a9827. Binary `kw/live-bin/kore-self-d6.exe` sha256 684c1a10d5a5adb9...
Run: 240 polls, stop `max_polls`, exit 0, run.err empty; 12 files, 36,000 rows, 12 decisions, 10 questions (open),
0 refused, run `wall_ms` 1,347,627. The feeder added a file every 64-82 s (60 s sleep plus the copy on a loaded
machine), the last at 15:25:24. Count watch: 26 checks, never fired, the last "added=12 checked=12".
All pre-registered criteria pass.
- D6-F1 **pass**: `live-replay` on copies of the home. Before the run: 0 mismatches (114 decisions, 1,242 findings,
  48 files against the log, 12 re-checked from bytes, 113 back-checks). After the run: 0 mismatches (126 decisions,
  2,386 findings, 60 files against the log, 12 re-checked from bytes, 146 back-checks).
- D6-F2 **pass**: the 12 new files were checked once each (one journal `file` row each), 3,000 rows each. Findings
  per file 13, 12, 7, 7, 17, 14, 9, 14, 17, 24, 10, 20,733 (logged 1,000, the `live_max_findings_per_file` cap).
- D6-F4 **pass**: 81 rules accepted at the end. `rules_eval.py` (kw/idea-w3/scripts, read-only; held-out
  SHA256SUMS 26 OK) on `kw/frozen/heldout-2024-01-off120000/csv` evaluates 54: fake 0, highest
  `idea|ne:VendorID:1|sum~total_amount~...` 73 of 27,331 rows (0.27%), then
  `idea|out:RatecodeID:3;4;5|thr~tolls_amount~1000` 40 of 35,454 (0.11%). Flags in total 121 (Day5: 109).
  Not evaluated by the script (27): dur 1, imp 14, month 2, neg-with 8, order 1, speed 1.
- D6-F5 **pass**: exit 0, run.err empty, stop `max_polls`, refused 0.
- D6-A **pass**: on a CSV of exactly the 5 "wrong" rows (rebuilt from the Day5 slices, regenerated with
  `LIVE_DEMO_OFFSET=90000` into a scratch folder, as CSV; the row numbers are 0-based data rows, which matches the
  Day5 question texts, e.g. Q2 row 2264: trip_distance 42.80, fare_amount 250.00, total_amount 329.70; 1-based did
  not match any of the 7 rows), `rules_eval.py` with the 81 accepted rules: 0 rules break on any of the 5 rows.
  Before the run (the lq home's 78 rules) 2 did: `thr|tip_amount|5000` (Q2) and
  `idea|out:DOLocationID:1;265|thr~tolls_amount~2000` (Q8). The feedback decision step at the run start replaced
  `thr:tip_amount` by `thr|tip_amount|10000`, `thr:tolls_amount` by `idea|out:RatecodeID:3;4;5|thr~tolls_amount~1000`
  and `thr:total_amount` by `thr|total_amount|50000`. No exception through the 0.9 precision clause was needed.
Numbers only:
- Added to checked (feeder time after the move to the file's batched commit time in the MANIFEST, whole seconds):
  -1 to 5 s, median 2.5 s, max 5 s (the -1 is second rounding; the feeder writes its time after the move). Day5 and
  LQd: 1 to 8 s, median 4 s (Day5, to the check event).
- ms per file check: not measured inside the process in this run. Upper bound: the added-to-commit time above (at
  most 5 s, which holds the poll wait of up to 5 s). Run `wall_ms` / files = 112 s is mostly polls, not checks.
- Commits per file: 1.00. The run added 18 MANIFEST versions (332 to 349): 4 at the run start, one per checked file
  (336 to 347, 12-26 events each, 1,008 for file 12), 2 at the end. Day5 and LQd (key off): about 3.1 per file (LB).
- Log bytes: 822,557 to 970,297 (+147,740) for 1,144 new logged findings. LQd (the same log format, 149 new
  findings): folder growth 228,453 incl. the 118,432-byte shared dictionary written once; Day5 (format 3): +156,011.
- Accepted rules: 81 (Day5 end 75, lq home before this run 78).
- The 2 rows the owner said "right" on: Q10 (row 1659 of taxi_07_rows_1530000.csv) is still flagged by an accepted
  rule, `idea|out:DOLocationID:264;265|thr~fare_amount~20000` (fare 234.00; `rules_eval.py`). Q7 (row 2963 of
  taxi_04_rows_810000.parquet: payment_type 2, tip_amount 10.00) is still flagged by the accepted
  `imp|payment_type|2|tip_amount|0`. That is an imp form, which the script does not evaluate, so this was read by
  hand from the row and the rule text.
Observations (not pass/fail):
- File 12 (source rows 2,850,000 + 3,000, near the end of the January file) has payment_type 0 and no
  passenger_count, RatecodeID, store_and_fwd_flag, congestion_surcharge or Airport_fee on all 3,000 rows. Every
  `notnull` rule on those columns and `dom|payment_type|1;2;3;4` broke on all 3,000 rows, and both VendorID sum
  ideas broke on about 1,330 rows each. The decision step after file 12 did not retire them, and no file came after
  it, so they are still accepted at the end. The held-out (offset 120,000) has no such rows, so F4
  does not see it. This is the data, not the merge. The next run on such rows would show whether drift or retirement
  follows.
- `imp|RatecodeID|99|improvement_surcharge|100` and `...|mta_tax|50` were accepted, retired and accepted again
  within the last three files (held precision near 0.9 and the owner's Day4 "right"). They are not settled.
- By hand, none of the 27 forms the script skips break on the 5 "wrong" rows either (for example Q2 is 42.80 miles
  in 51 min 22 s, 49.99 mph, under `speed|...|50`). This is not part of the pre-registered check.
Limits: one run of 22 minutes on one loaded machine. Whole-second times. No in-process timing. `rules_eval.py`
evaluates 54 of 81 rules. D6-A covers 5 rows and is a check on the script's forms only. The questions stay open
(no owner answers recorded in this run). The family-feedback, parallel-check and batch-commit keys were on
together, so this run cannot say which key caused which effect. File 12's null rows came on the last file.
Originals: `kw/live-demo-home/lq` had the same tree sha256 list before and after (395 files); `kw/live-lq` was not
touched.

### QF: full results and no per-query table copies (pre-registered before code)

Context (checked on ae3a3527 before any change): `self_query` (main.rs) renders
through `kore_query::block_to_display`, which prints at most 100 rows and cuts
cells; `self_sql` (log_tools.rs) cuts its text table at 200 rows. Both print
numbers as text. `self_query` builds a new `KqlContext` on every call and
registers `block.clone()` of every session table in `dml_tables` (a deep copy
of all column vectors), so QF-c applies to `self_query`. `self_sql` builds its
tables from the opened log snapshot on each call (no stored table is cloned);
that is a different cost and is out of scope here.

Change, additive only:
- New optional arguments on `self_query` and `self_sql`: `format` (`"text"`
  default, or `"json"`), `limit` and `offset` (non-negative integers, honoured
  in json mode). In json mode the tool text is one JSON object:
  `{"columns":[{"name","type"}], "rows":[[...]], "total_rows", "offset",
  "returned"}` with ints as JSON integers, floats unrounded, bools as bools,
  NULL as null. No row cap unless `limit` is given.
- `self_query` keeps one cached `KqlContext` holding the session tables; it is
  dropped and rebuilt only when `dml_tables` changes (`self_dml`, `self_load`).
  `memories` is still rebuilt on every call, as before.

Criteria (fixed now, not changed after results):
- **QF-a**: with `format:"json"` both tools return every row as typed JSON
  (ints as ints, floats unrounded, NULL as null); `limit`/`offset` page
  correctly. Without `format` the output is byte-identical to before (a test
  compares the default output to `block_to_display` / the old render), and all
  existing tests and golden files pass unchanged.
- **QF-b**: a 5,000-row result comes back complete in json mode
  (`total_rows = returned = 5000`, all values checked) on both tools.
- **QF-c**: `self_query` no longer deep-copies session tables per query; the
  answers on a synthetic 500k-row session table are identical before and
  after, and ms per query before/after is recorded (release build).
- **QF-d**: the full kore-self test suite passes with 0 failed.

### QF result (2026-12-09, code = this commit, release build, tests `tests_qf::*`)

- **QF-a: pass.** `self_query` and `self_sql` take `format` (`text` default |
  `json`), `limit`, `offset`. Json mode returns
  `{"columns":[{"name","type"}],"rows":[[..]],"total_rows","offset","returned"}`
  (`self_sql` adds `version`, `recorded_at`), ints as JSON ints, floats in
  shortest exact round-trip form (0.1+0.2 comes back as 0.30000000000000004),
  bools as bools, NULL as null; paging checked (offset 1 limit 2, offset past
  the end, negative limit rejected, unknown format rejected). Default output is
  byte-identical: `qf_a_default_text_output_unchanged` compares the new
  `self_query` output with the old handler body run verbatim on five queries
  (including an error and a 300-row cut); `self_sql` default equals
  `format:"text"` and still cuts at 200 rows. No golden file or existing test
  was changed.
- **QF-b: pass.** 5,000-row results come back complete in json mode on both
  tools (`total_rows = returned = 5000`; every id, string and float checked;
  NULLs where expected). Text mode still shows 100 / 200 rows as before.
- **QF-c: applied, pass.** Before: `self_query` built a new `KqlContext` and
  `block.clone()`d every session table on every call. Now `KoreSelf.query_ctx`
  holds one copy, built on first use and dropped when `self_dml` or `self_load`
  change `dml_tables`; `memories` is rebuilt per call as before.
  `self_sql_explain` uses the same context. Answers identical: same answer
  hashes in the before and after runs, and the interleaved bench asserts old
  == new text on every round. Synthetic table: 500,000 rows (id int, v float
  with NULL every 97th, s text). Clone of that table alone: 46-52 ms.
  Interleaved in one process (old handler body vs new tool call, 15 rounds,
  two runs), ms per query old -> new:
  - `SELECT COUNT(*) AS n FROM big`: 133.7 -> 67.7; 136.0 -> 63.3
  - `SELECT id, s FROM big WHERE id < 5`: 324.4 -> 222.7; 304.5 -> 232.5
  - `SELECT COUNT(*), SUM(id) ... WHERE id >= 250000`: 566.1 -> 421.8; 253.1 -> 139.0

  Separate runs (20 reps, before = pre-change binary) were 148.5 / 218.9 /
  157.7 ms before and 141.9 / 628.7 / 697.8 then 102.2 / 380.2 / 336.1 ms
  after; this machine was under heavy outside load (shell commands timing out)
  so the separate runs swing by 3x and are not a fair comparison; the
  interleaved numbers are the measurement.
- **QF-d: pass.** `cargo test --release -p kore-self`: 777 passed, 0 failed,
  12 ignored (including the two new `#[ignore]` benches).

Limits: the cached context keeps a second resident copy of the session tables
between queries (before, that copy existed only during a query). NaN and
infinity have no JSON form and come back as null. `limit`/`offset` are read
only in json mode. `self_sql` still opens the log and builds its tables per
call (not a stored-table copy; not changed here). Clients parsing floats must
use an exact parser to get the exact value (serde_json's default reader is
not; Python's `json` is). The engine returns COUNT as float, so json mode
shows `500000.0`, typed as the engine typed it.
