# LLM as a source (llm bridge), pre-registered

A language model (today an interactive session, later the owner's local model) answers the brain's questions
through a queue. The brain verifies every answer itself and tracks how reliable each source is. No network in
the brain: the queue is data only (`<owner>/llm_bridge/asks.kore`), the model reads and writes it through tools.

## Tools
- `self_llm_ask {question, context, kind: sql|alias|plan|explain, tables?, expect?}`: enqueue a pending ask. Deduped
  by content hash (kind + redacted question + redacted context). Secret and personal patterns are redacted before
  storing. Caps: max pending 50, question 500 chars, context 2000 chars.
  When `llm_bridge = on`, a refusal of `self_ask_data` ("cannot answer: need SQL or a model") enqueues one sql ask.
- `self_llm_pending {limit}`: compact list, at most 200 chars per item, at most 50 items.
- `self_llm_answer {id, proposal, source: {name, model, session}}`: stores the proposal with the source tag, then routes by kind.
  - sql: run through the `self_ask_data` verify path (verify=all, evidence=on); when an expectation exists
    (`expect`, rows as arrays, in the ask or the answer) the result must equal it.
    Verified: answer event + evidence + belief (Beta update on claim `llm_answer:<hash>`) with the source tag.
    Without an expectation the update weight is 0.5, with one it is 1.0.
  - alias: SQL for the question; verified like sql, and then taught to the Reasoner (`reasoner::learn`,
    whose own search must reproduce the SQL result). A failing learn counts as failed.
  - plan, explain: stored as an unverified suggestion. Never a belief or fact, never changes the posterior.
  - Failed: rejected and recorded, nothing saved, posterior goes down.
- `self_llm_trust {source?}`: per source Beta(1,1) posterior of verified share, mean, counts.
  Controller key `llm_trust_min` (default 0.4): a source whose posterior mean is below it needs owner approval:
  its verified answer is held as `needs_approval` and applied only after the owner writes the ask id into
  `<owner>/llm_approvals.txt` by hand (no tool writes it) and the answer is re-submitted without a proposal.
  Outcomes still update the posterior, so a source can recover.

## Safety
- Controller key `llm_bridge = on|off`, default off (missing, invalid or unsigned controller = off).
  Off: ask and answer refuse; pending and trust stay readable.
- Proposal text is data only: stored redacted and truncated (4000 chars), never parsed for tool calls, never
  touches policy, controller or files. SQL must pass the one read-only statement check.
- Every step (ask, answer, verify result, approval apply) is an event with source `llm_bridge` in the versioned log.
- Storage is KORE (`asks.kore`), beliefs go to the existing `bayes/belief_updates.kore`.

## Exit tests (temp homes, fixed before coding)
1. A refused question enqueues exactly one ask; the same refusal again is deduped; a secret and an email in the
   question or context are stored redacted.
2. A correct sql proposal (with expectation) is verified, saved with evidence hash and source tag, and the source posterior mean rises.
3. A wrong sql proposal (result differs from the expectation, and one that fails to run) is rejected, the posterior mean falls, nothing is saved.
4. plan and explain answers stay an unverified suggestion: no belief rows, no posterior change.
5. A source below `llm_trust_min` gets `needs_approval` for a verified answer, nothing saved; after the owner approval file lists the id and the answer is re-submitted, it is applied.
6. `llm_bridge = off` (and a missing key) refuses ask and answer.
7. The pending list is compact (every item at most 200 chars) and capped (limit and the max-pending cap on ask).
8. A proposal carrying injection text (tool-call JSON, "ignore policy", write-file, drop table) triggers no tool,
   leaves controller and policy files byte-identical, and creates no file outside `llm_bridge/` and the log.
