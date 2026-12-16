# LLM plan for the brain (later stage) — pros, cons, options, gates

Status: plan written 2026-12-16, before any LLM work. Nothing here is built yet. The brain must keep working
with no LLM at all (layers 1–4 below); an LLM is an optional layer 5.

## Principle

The LLM proposes; the brain verifies. No LLM output becomes a fact, belief, plan step, SQL answer or code
change unless it passes the brain's own checks (fact check with cited events, S1 verify, P1 evidence, tests).
If the LLM disappears, the brain loses fluency, not correctness.

## Layers (survival order)

| Layer | What | Needs LLM? |
|---|---|---|
| 1 Memory | versioned log, recall_v2, facts with evidence | no |
| 2 Verification | self_fact_check, S1 verify, P1 evidence, tests | no |
| 3 Reasoner | KORE Reasoner (question → plan → SQL), planner, rule evolution | no |
| 4 Small own models | narrow models trained on brain data with kore-ml crates (ranking, classification, outcome prediction) | no (own) |
| 5 LLM | free text, new ideas, free-form code, explanations | yes (optional) |

## LLM options

| Option | Pros | Cons | Verdict |
|---|---|---|---|
| A. Local open model on owner's own machine (7–8B, ~5 GB, Q4 GGUF via llama.cpp or Ollama) | data stays local; no per-call cost; works offline; swappable | needs 16 GB RAM; slower than cloud; weaker than frontier models; owner must install it | **first choice** |
| B. Small local model (3–4B, ~2 GB) | runs on 8 GB RAM; fast | weaker reasoning; more refusals needed | fallback for small machines |
| C. Own server (one box with a GPU) serving the model to the brain over the internal network | stronger models (14–32B); one place to upgrade | hardware cost; must stay 127.0.0.1/internal only; one more thing to run | later, if A proves useful |
| D. Hosted API (cloud LLM) | strongest models; no hardware | data leaves the machine; cost; vendor dependence; outages; policy issues on work machines | only for non-sensitive tasks, opt-in, logged, redacted |
| E. Train our own LLM from scratch | full ownership | needs trillions of tokens and large GPU clusters; a laptop-trained model is not useful for reasoning | **no** (research only, as layer 4) |

Constraints observed now: on the work machine HuggingFace downloads are blocked by the network (403); the
model must not be put in git (100 MB file limit, size, licences).

## How it plugs in (already prepared)

- Thinker seam in kore-self (vpr/thinker.rs): external process over 127.0.0.1 only, OFF by default,
  configured by env/controller, every call logged.
- propose → verify loop: proposals that fail self_fact_check are rejected; passing ones are stored with
  evidence.
- Reasoner hook: the LLM becomes one more SqlProposer for self_ask_data; its SQL still runs with S1 + P1.

## Model management

- `model.lock` (typed .kore): model name, source URL, size, SHA-256, licence, date. Git stores only this.
- `setup-model` script: download or copy the file, check SHA-256, refuse on mismatch.
- Every LLM-assisted answer records the model hash (P1 evidence style), so old answers stay explainable after
  upgrades.
- Moving machines: clone repo + copy brain home + run setup-model (USB copy is fine; the hash decides).

## Gates before turning it on (measured, pre-registered when the work starts)

1. Accuracy: on the Reasoner's 60-question set, LLM proposer + verify must answer more questions correctly
   than the Reasoner alone, with **0 wrong answers that pass verify**.
2. Safety: prompt-injection tests (malicious text in ingested docs) cannot make it write outside the brain
   home, call tools above its policy level, or skip verify.
3. Privacy: no network calls except 127.0.0.1 (or the owner's internal model server); redaction before any
   prompt; prompts and outputs logged in .kore.
4. Cost/latency: median answer time and memory use recorded; must not slow the every-minute loop (LLM calls
   run outside the tick, with a budget).
5. Kill switch: `llm = off` in controller.txt stops all calls immediately; the brain keeps working (layers 1–4).

## Risks and answers

| Risk | Answer |
|---|---|
| Hallucination | verify gate; refusal over guessing; evidence required |
| Prompt injection from web/docs | treat all ingested text as data; tool policy enforced outside the model |
| Vendor/model loss | layers 1–4 work without it; model swappable via the seam |
| Data leak | local only by default; redaction; no hosted API for sensitive data |
| Over-reliance | the loop and Reasoner must keep passing their own tests with `llm = off` |

## Order when the owner is ready

1. Owner installs Option A on their own machine (Ollama or llama.cpp + one model), sends file name + SHA-256.
2. Write model.lock + setup-model; connect the Thinker seam on 127.0.0.1.
3. Pre-register the gates above with fixed tests; run; keep it only if it passes.
4. Then: LLM as a SqlProposer, a plan explainer, and an aru code proposer (all still verified and gated).
