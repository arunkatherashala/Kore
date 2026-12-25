# Running the brain (kore-self) on Linux x86_64

For a tester without cargo. You download a prebuilt binary from a GitHub Actions run, start it against a
throwaway home folder, and run the steps below. All data is synthetic (`kore-self/samples/`).

Legend for the expected outputs below (captured from the Windows build of the same source on a temporary home):

- **[PI]** platform independent: the value must be identical on Linux.
- **[VAR]** varies per run or per machine: timestamps, hashes that include a timestamp, file paths. Check only that the field exists.

Outputs are truncated with `...`. Event ids and rev ids are content hashes; treat them as [VAR] and copy them from your own output.

## 0. Safety first

- Always set `KORE_SELF_HOME` to a new empty folder (below). Without it the brain uses `~/.kore-self`.
- Never point the binary at a real home folder, and never ingest real documents. Use only the synthetic samples.
- The daemon binds `127.0.0.1` only. Do not use `--bind` with a non-loopback address unless you also set
  `KORE_SELF_TOKEN` (16 characters or more); then every request must carry `"authorization": "Bearer <token>"`.
  Without the token the binary refuses to start (verified):
  `refusing to bind 0.0.0.0:7998: a non-loopback address requires the KORE_SELF_TOKEN environment variable (at least 16 characters)`.
- The brain makes no network calls and uses no external model.

## 1. Download and verify

1. In GitHub: Actions, workflow `brain-linux-build`, pick the latest green run, download the artifact `kore-self-linux-x86_64` (a zip; kept 30 days).
2. Unzip it into a new folder and verify:

```bash
mkdir kore-test && cd kore-test
unzip ~/Downloads/kore-self-linux-x86_64.zip
chmod +x kore-self                  # the artifact zip does not keep the executable bit
sha256sum -c SHA256SUMS             # expect: kore-self: OK  and  kore-self-samples.tar.gz: OK
tar xzf kore-self-samples.tar.gz    # creates ./samples
```

Record the first 12 characters of `sha256sum kore-self` in your report (it identifies the build).

## 2. Create a temporary home and start the daemon

```bash
export KORE_SELF_HOME=$PWD/testhome      # new, empty, disposable
mkdir -p "$KORE_SELF_HOME/tester"
cp -r samples "$KORE_SELF_HOME/tester/samples"   # the brain reads input only from its owner folder or ingest_roots
./kore-self tester live 7999 > daemon.log 2>&1 &
sleep 3; tail -3 daemon.log
```

CLI form: `kore-self <owner> live <port>` (a number after `live` is the port; a folder name there would start the folder checker instead).
Owner name here: `tester`. Port 7999 (use another free port if needed; 7981 is not special for you).

Expected end of `daemon.log` [PI] (apart from the banner):

```
[kore-self] Connect: nc localhost 7999 OR configure MCP: kore-self tester live 7999
[kore-self:live] Listening on 127.0.0.1:7999 (auth: none, loopback only)
```

Stop it at the end with `kill %1` (or `pkill -f "kore-self tester live"`), then `rm -rf testhome`.

## 3. The protocol: newline-delimited JSON-RPC over TCP

One JSON object per line, one reply per line. Methods: `initialize`, `tools/list`, `tools/call`.

```bash
# helper used in all steps (standard library only)
rpc() { python3 samples/rpc.py 7999 "$@"; }
call() { local a="${2-}"; [ -z "$a" ] && a='{}'; rpc tools/call "{\"name\":\"$1\",\"arguments\":$a}"; }

# nc (use -q1 with GNU/traditional netcat, -N with OpenBSD netcat)
printf '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}\n' | nc -q1 127.0.0.1 7999

# curl can talk raw TCP too if your curl supports telnet://
# (python is simpler):
python3 - <<'PY'
import json, socket
s = socket.create_connection(("127.0.0.1", 7999))
s.sendall((json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})+"\n").encode())
d = b""
while not d.endswith(b"\n"): d += s.recv(65536)
print(len(json.loads(d)["result"]["tools"]), "tools")
PY
```

Step 3 expected:

```
rpc initialize
{"id": 1, "jsonrpc": "2.0", "result": {"capabilities": {"tools": {}}, "protocolVersion": "2024-11-05",
 "serverInfo": {"mode": "TCP_LIVE", "name": "kore-self", "status": "running, heartbeat every 30s", "version": "2026.07"}}}   [PI]
tools/list -> 117 tools   [PI for this source revision; count may grow in later builds, must be >= 100]
```

## 4. Ingest the sample journal (tool `self_ingest_folder`)

Dry run first (writes nothing), then the real ingest, then the same again (idempotent):

```bash
call self_ingest_folder '{"path":"samples/journal","dry_run":true}'
call self_ingest_folder '{"path":"samples/journal"}'
call self_ingest_folder '{"path":"samples/journal"}'
```

Expected [PI] (the `folder` path field is [VAR]):

```
{"added":0,"dry_run":true,...,"files_scanned":15,...,"would_add":15}
{"added":15,"dry_run":false,"duplicate":0,"error_details":[],"errors":0,"files_scanned":15,"redacted":0,...,"undated_files":[],"version":1}
{"added":0,"dry_run":false,"duplicate":15,"error_details":[],"errors":0,"files_scanned":15,...,"version":1}
```

Each file is dated from its file name / heading (never "now"). To ingest from a folder outside the owner folder,
add its absolute path as one line to `$KORE_SELF_HOME/tester/ingest_roots` by hand (no tool can write that file).

## 5. Recall

```bash
call self_recall_v2 '{"query":"morning walk habit","top_k":2}'
```

Expected [PI] except `recorded_at`, `event_id`, `score` details [VAR]: `"events_considered":15,"found":2`, and the two results
are the entries `2026-04-09 Looking ahead` ("Habit: the morning walk has held for 14 weeks.") and `2026-01-29 Health`
("Habit: the morning walk is now 6 of 7 days."), tags `["journal"]`, kind `note`.

```
{"events_considered":15,"found":2,"half_life_days":7.0,"kind":null,"query":"morning walk habit","results":[{"event_id":"55f8...","kind":"note",
 "parts":{"bm25":3.7973,"importance":0.5,"recency":1.0,"relevance":1.0},"recorded_at":"2026-12-25T13:11:01Z","score":1.4,"tags":["journal"],
 "text":"# 2026-04-09 Looking ahead\n\nHabit: the morning walk has held for 14 weeks. ...
```

A query with no match must say so rather than invent: `call self_recall_v2 '{"query":"zebra submarine","top_k":2}'` should return `"found":0`.

## 6. Beliefs, versions, time travel

The log is append-only and versioned: every write is a new version with a hash chain.

```bash
call self_versions
call self_event_add '{"text":"synthetic: skipped the walk after a late night","occurred_at":"2026-04-12","kind":"outcome","source":"sample"}'
call self_event_add '{"text":"synthetic: walked again the next day, felt better","occurred_at":"2026-04-13","kind":"outcome","source":"sample"}'
```

Each `self_event_add` returns `{"duplicate":false,"event_id":"<EVENT_ID>","version":N}` [event_id VAR]. Copy the two ids, then:

```bash
call self_belief_revise '{"key":"morning-walk","entity_type":"habit","stance":"the walk is fragile after late nights","confidence":0.5,"caused_by":["<EVENT_ID_1>"],"valid_from":"2026-04-12"}'
call self_belief_revise '{"key":"morning-walk","entity_type":"habit","stance":"the walk recovers the next day","confidence":0.8,"caused_by":["<EVENT_ID_2>"],"valid_from":"2026-04-13"}'
call self_belief_history '{"key":"morning-walk","entity_type":"habit"}'
call self_diff '{"v1":0,"v2":1}'
call self_verify
```

Expected: `self_versions` right after step 4 (and nothing else done) [PI except `hash`, `recorded_at`]:

```
{"latest":1,"versions":[{"hash":"4c32...","rows":{"events":0,...,"schema_meta":1},"version":0},
                        {"hash":"1f7a...","rows":{"events":15,...,"schema_meta":1},"version":1}]}
```

`self_belief_revise` returns `{"cited_events":1,"duplicate":false,"rev_id":"...","valid_from":"2026-04-12T00:00:00Z","version":N}` [PI except rev_id].
A revision citing no events is accepted but flagged: `"note":"unsupported: this revision cites no events ..."` [PI].

`self_belief_history` [PI except ids and `recorded_at`]: two revisions, the second has `"supersedes"` set to the first rev id, each with its
cited event expanded (`occurred_at`, `source":"sample"`, `text`), `"revisions":2`:

```
{"history":[{"author":"user","caused_by":[{"event_id":"d91c...","occurred_at":"2026-04-12T00:00:00Z","source":"sample","text":"synthetic: skipped the walk after a late night"}],
  "confidence":0.5,...,"stance":"the walk is fragile after late nights","supersedes":null,"unsupported":false,"valid_from":"2026-04-12T00:00:00Z"},
 {...,"confidence":0.8,...,"stance":"the walk recovers the next day","supersedes":"c8de...","valid_from":"2026-04-13T00:00:00Z"}],"key":"morning-walk","revisions":2,"version":N}
```

Time travel: `self_diff` shows the rows added between two versions (v1 exclusive, v2 inclusive); `self_diff {"v1":0,"v2":1}` reports
`"counts":{"events":15,...}` [PI]. `self_verify` recomputes every checksum and the hash chain from disk and returns
`OK: <n> version(s), latest <n>, head hash <64 hex>` [n PI, hash VAR]. The journal itself contains a changed mind: recall
`{"query":"meetings before noon","top_k":2}` returns both the 2026-01-22 entry and the 2026-03-05 entry ("I used to believe ... I now believe ...").

## 7. Predictions ledger

Forecasts are written before the outcome exists; a predictor with too little data is refused and the refusal is logged. Ingest the choice history first:

```bash
call self_ingest_csv '{"path":"samples/choices.csv","mapping":{"occurred_at":"occurred_at","text":"text","kind":"kind","tags":"tags"}}'
call predict_make '{"context":"morning","made_at":"2026-04-20T00:00:00Z"}'
call predict_resolve '{"question_id":"next-choice:morning@2026-04-20T00:00:00Z","actual":"walk","resolved_at":"2026-04-21T00:00:00Z"}'
call predict_score
```

Expected [PI except `pred_id` hashes and `version` numbers]:

```
{"added":10,"dry_run":false,"duplicate":0,"errors":0,...,"rejected_no_date":0,"rows":10,...}
{"cutoff_version":N,"history_observations":10,"made_at":"2026-04-20T00:00:00Z",...,"question_id":"next-choice:morning@2026-04-20T00:00:00Z",
 "refused_insufficient_data":[],"written":[
  {"options":["coffee","walk","(other)"],"predictor":"uniform","probs":[0.495,0.495,0.01],...},
  {"predictor":"frequency","probs":[0.300971,0.68932,0.009709],...},
  {"predictor":"last-choice","probs":[0.466667,0.266667,0.266667],...},
  {"predictor":"recency","probs":[0.309621,0.679141,0.011238],...},
  {"predictor":"context-count","probs":[0.300324,0.69644,0.003236],...}]}
{"actual_recorded":"walk","already_resolved":[],"resolved":["<5 pred ids>"],...}
{"any_significant_win":false,"min_questions_for_verdict":30,"models":[
  {"model":"predict:context-count","accuracy":{"mean":1.0},"brier":{"mean":0.1824},"log_loss":{"mean":0.3618},"scored":1,"pending":0,...},
  {"model":"predict:frequency","brier":{"mean":0.1872},"scored":1,...},
  {"model":"predict:last-choice","accuracy":{"mean":0.0},"brier":{"mean":0.8267},"scored":1,...}, ...]}
```

Note `"any_significant_win":false`: with one scored question the brain refuses to claim a winner (`min_questions_for_verdict` is 30).
Resolving the same question a second time returns the ids under `"already_resolved"` and changes nothing [PI].

## 8. Ask data: answers with proof, and refusals

`self_ask_data` loads CSV/.kore/Parquet files from the owner folder, writes SQL, runs it under `verify=all` and `evidence=on`, and stores the answer as an event.
Run the whole question set (20 questions) automatically:

```bash
python3 samples/run_questions.py 7999 samples/questions.txt
```

Expected [PI], all 20 lines PASS and the last line `RESULT PASS (0 failing)`:

```
Q01 PASS ANSWER | What is the total amount by region? | East,1011.0000|North,936.0000|South,1011.0000|West,270.5000
Q03 PASS ANSWER | What is the average amount? | 161.4250
Q08 PASS ANSWER | How many orders per segment? | business,8|retail,12
Q13 PASS REFUSE | top 1 region by total amount | cannot answer: the data does not decide it (tie: place 1 and the next have the same value)
Q14 PASS REFUSE | Who is our best customer? | cannot answer: need SQL or a model (reasoner: unknown word 'who')
Q18 PASS REFUSE | What is the total profit? | cannot answer: need SQL or a model (reasoner: unknown word 'profit')
...
RESULT PASS (0 failing)
```

A single question by hand, with the full evidence (fields `evidence_file` and `event_id`, `evidence_hash`, `result_hash` are [VAR] or path-dependent; `sql`, `verify`, `first_rows`, `row_count` are [PI]):

```bash
call self_ask_data '{"question":"What is the total amount by region?","tables":[{"name":"orders","path":"samples/tables/orders.csv"}]}'
```

```
{"columns":["orders.region","sum_amount"],"first_rows":[["East","1011.0000"],["North","936.0000"],["South","1011.0000"],["West","270.5000"]],
 "plan":{...,"shape":"aggregate_by",...},"proposer":"reasoner","row_count":4,
 "sql":"SELECT \"region\", SUM(\"amount\") AS \"sum_amount\" FROM \"orders\" GROUP BY \"region\" ORDER BY \"region\"","verify":"ok", ...}
```

Refusal examples (the reply is plain text, not JSON, and no answer is given):

```
Who is our best customer?        -> cannot answer: need SQL or a model (reasoner: unknown word 'who')          ambiguous
top 1 region by total amount     -> cannot answer: the data does not decide it (tie: place 1 and the next have the same value)
What is the total profit?        -> cannot answer: need SQL or a model (reasoner: unknown word 'profit')       unknown
```

A wrong answer where a refusal is expected (or a refusal where an exact answer is expected) is a FAIL: record the question id and the output.

## 9. The authorize gate

MCP callers cannot be authenticated as a human, so tools with effects (`self_aru_write`, `self_action_run`, `self_action_approve`, `self_patch_*`, ...)
are denied by default. A human opts in by hand-editing `<home>/tester/autonomy_policy.txt` (no tool can read or write it).

```bash
call self_aru_write                       # denied: no policy file
call self_action_run '{"id":"nope"}'      # denied
call self_action_list                     # not gated: works ({"actions":[],"count":0})
printf '[L2]\nself_aru_write\n' > "$KORE_SELF_HOME/tester/autonomy_policy.txt"
call self_aru_write                       # now passes the gate; the tool itself refuses because that feature is off
call self_recall_v2 '{"query":"authorize deny self_aru_write","top_k":2}'
rm "$KORE_SELF_HOME/tester/autonomy_policy.txt"
call self_aru_write                       # denied again
```

Expected [PI]:

```
denied by authorize: no autonomy_policy.txt: default deny
denied by authorize: no autonomy_policy.txt: default deny
{"actions":[],"count":0}
refused: aru_writer is off (controller.txt needs 'aru_writer = on')
denied by authorize: no autonomy_policy.txt: default deny
```

The audit rows are ordinary events: the recall shows kind `decision`, tags `["decision:deny","tool:self_aru_write","actor:mcp"]` with text
`{"actor":"mcp","args":"{}","decision":"deny","nonce":"...","reason":"no autonomy_policy.txt: default deny","tool":"self_aru_write"}` and
a second row `decision:allow` with `"reason":"listed under L2"` [PI except nonce]. Policy sections: `[L1]` read-only, `[L2]` low-risk effects,
`[L3]` always needs a human approval (never automatic). A tool listed below its built-in tier, or an unknown tool name, is a policy error and keeps the gate closed.

## 10. Quick automatic check

`python3 kore-self/ci/linux_smoke.py ./kore-self kore-self/samples 7990` (only in a repo checkout, with no other daemon on that port) runs steps 4 to 9 and prints `RESULT PASS`.
CI runs it on the built binary before the artifact is published.

## 11. Report template for the tester

```
Brain Linux test report
Date:
Tester:
Artifact run URL / id:
sha256 of kore-self (first 12 chars):
OS / kernel (uname -a):  CPU arch:
Port used, home folder used (must be a temp folder): 

Step                              Result (PASS/FAIL/BLOCKED)   Notes / output (truncated)
1  download, chmod, sha256 -c OK
2  daemon starts, 127.0.0.1 only
3  initialize, tools/list (count)
4  ingest journal: added 15, re-ingest 15 duplicates
5  recall: found 2, correct entries; no-match gives found 0
6  versions / belief history / diff / verify OK
7  predictions: 5 forecasts, resolve, score, no winner claimed
8  run_questions.py: 20/20 (list any FAIL ids + output)
9  authorize: denied, allow after [L2], refusal, audit rows
Safety: confirmed no real data and no real home used (yes/no):
Anything that differed from the expected outputs ([PI] fields only):
Daemon log errors (grep -i "error\|panic" daemon.log):
```
