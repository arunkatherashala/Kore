# kore-self samples (synthetic)

Everything here is invented test data. It describes no real person, company, account or machine.
Nothing in this folder is private; do not add real data to it.

| Path | What it is | What it shows |
|---|---|---|
| `journal/2026-01-03.md` ... `journal/2026-04-09.md` | 15 dated diary entries (the date is in the file name and the heading) | Beliefs ("I believe ..."), habits, decisions, outcomes and two predictions. `2026-03-05` revises an earlier belief ("I used to believe ... I now believe ..."), so it is the one to use for belief history and time travel. |
| `choices.csv` | 10 dated choice events with `ctx:` and `act:` tags (walk 7x, coffee 3x in the context `morning`) | The input for the predictions ledger (`predict_make`, `predict_resolve`, `predict_score`): the forecasts need history in a context. Ingested with `self_ingest_csv`. |
| `tables/orders.csv` | 20 invented orders (region, product, amount, status) | Tables for `self_ask_data`. East and South have the same total (1011.0000) on purpose, so "top 1 region" must be refused as a tie. |
| `tables/customers.csv` | 10 invented customers (segment) | A second table; "orders per segment" makes the brain join the two. |
| `questions.txt` | 20 questions with the expected behaviour | 12 answerable (exact expected rows), 1 tie, 4 ambiguous, 3 unknown. Every non-answerable question must be refused, never guessed. |
| `rpc.py` | One-shot JSON-RPC client (standard library) | `python3 rpc.py <port> tools/call '{...}'` |
| `run_questions.py` | Runs `questions.txt` against a daemon and prints PASS/FAIL per question | `python3 run_questions.py <port>` |

Storage rule: the runtime store of the brain is `.kore` files. CSV is used here only as an input door
(`self_ingest_csv`, `self_ask_data` read CSV directly), so no conversion script is needed. The brain writes its
own `.kore` files (memories, the versioned log, evidence records) into the test home.

The CI smoke test (`kore-self/ci/linux_smoke.py`) runs a subset of these steps automatically.
The full step-by-step guide with real expected outputs is `docs/LINUX_RUN.md`.
