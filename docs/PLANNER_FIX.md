# Planner fix (pre-registered before coding)

## Bug (seen on the live brain)
`self_plan_next {goal}` ignored items stored with `self_ingest` kind `goal` / `decision`.
Ingest logs them as kind `note` with the caller's kind as a tag, and the planner only read
`kind == "decision"`. Result: `goal_matched_items: 0`, evidence "thin", and the only step was
an internal loop decision blob (`carry out decision: {"actor":"being",...}`).

## Fix
1. Ingest keeps the log format: kind stays `note`, the caller's kind stays a tag (no new enum
   values, goldens unchanged). When the caller passes `importance` for a planner kind
   (goal / decision / open / todo), an `importance:<x>` tag is added (recall_v2 already reads it).
2. Planner: an item's kind is its log kind or a kind tag. Goal items are context (listed under
   `goals`); decision items, `open` tags and text starting `Open work:` / `todo` / `open:` are
   open work until an event tagged `done:<event_id>` cites them. Ranking: BM25 relevance to the
   goal (recall_v2), importance, recency. Decision blobs whose text is JSON (loop / controller /
   authorize records) are never steps; they go to a separate `internal` list.
3. Each step: `why` (cited event ids), `exit_test` (the `Exit test: ...` text when present,
   else "define exit test"), `risk`.
4. New tool `self_work_done {event_id, outcome, evidence_event?}` appends an outcome event tagged
   `done:<event_id>`.
5. A non-empty goal that no stored item matches -> `insufficient evidence`.

## Exit tests (temp home)
- (i) after ingesting 2 goals + 6 open-work decisions, the plan for "make KORE engine and brain
  better" has all 6 open items as steps, `goal_matched_items >= 2`, the engine bug (highest
  importance + relevance) first, no internal loop blob in steps.
- (ii) `self_work_done` on one item removes it from the next plan.
- (iii) "Exit test: ..." text is extracted into `exit_test`.
- (iv) an unrelated goal returns "insufficient evidence".
- (v) existing vpr plan tests still pass.

## Result (kore-self/src/planner_fix_exit_tests.rs)
- Score = BM25 relevance (work text without its "Exit test:" part) + importance + 0.2 * recency.
- Test data: engine bug ingested with importance 1.0, the other 5 open items 0.6, goals 0.9.
  With equal importance the brain-binary item wins on relevance ("brain" is rarer than "engine").
- (i)-(v) pass: 6 steps, engine bug first, loop blob only under `internal`; closing one leaves 5;
  exit test extracted; unrelated goal -> insufficient evidence; vpr b1/b2 unchanged and green.
