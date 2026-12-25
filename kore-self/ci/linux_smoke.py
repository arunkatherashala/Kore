#!/usr/bin/env python3
"""Smoke test for a built kore-self binary (Linux, macOS or Windows). Standard library only.
usage: python3 linux_smoke.py <binary> <samples dir> [port]
Uses a temporary home (KORE_SELF_HOME), binds 127.0.0.1 only, never touches any other home.
Prints PASS/FAIL per check and a final RESULT line; exit code 1 on any failure."""
import json, os, shutil, socket, subprocess, sys, tempfile, time
BIN, SAMPLES = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
PORT = int(sys.argv[3]) if len(sys.argv) > 3 else 7999
OWNER = "tester"
home = tempfile.mkdtemp(prefix="kore-smoke-")
shutil.copytree(SAMPLES, os.path.join(home, OWNER, "samples"))
env = dict(os.environ, KORE_SELF_HOME=home)
env.pop("KORE_SELF_TOKEN", None)
log = open(os.path.join(home, "daemon.log"), "w")
proc = subprocess.Popen([BIN, OWNER, "live", str(PORT)], env=env, stdout=log, stderr=log)
fails = []
def rpc(method, params=None):
    s = socket.create_connection(("127.0.0.1", PORT), timeout=60)
    s.sendall((json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}) + "\n").encode())
    d = b""
    while not d.endswith(b"\n"):
        chunk = s.recv(65536)
        if not chunk: break
        d += chunk
    s.close()
    return json.loads(d)
def tool(name, args=None):
    r = rpc("tools/call", {"name": name, "arguments": args or {}})
    return r["result"]["content"][0]["text"] if "result" in r else json.dumps(r)
def jtool(name, args=None):
    t = tool(name, args)
    try: return json.loads(t)
    except Exception:
        print("RAW non-JSON response from", name, ":", t[:600]); fails.append(name + " (non-JSON)"); return {}

def check(name, cond, detail=""):
    print(("PASS " if cond else "FAIL ") + name, detail[:120])
    if not cond: fails.append(name)
try:
    for _ in range(60):
        try: rpc("initialize"); break
        except Exception: time.sleep(1)
    else:
        check("daemon starts", False); raise SystemExit(1)
    n = len(rpc("tools/list")["result"]["tools"])
    check("tools/list has >= 100 tools", n >= 100, f"count={n}")
    j = jtool("self_ingest_folder", {"path": "samples/journal"})
    check("ingest journal adds 15", j.get("added") == 15 and j.get("errors") == 0, json.dumps(j)[:100])
    j = jtool("self_ingest_folder", {"path": "samples/journal"})
    check("re-ingest is idempotent (15 duplicates)", j.get("added") == 0 and j.get("duplicate") == 15)
    j = jtool("self_recall_v2", {"query": "morning walk habit", "top_k": 2})
    check("recall finds the walk entries", j.get("found") == 2 and "walk" in j["results"][0]["text"])
    j = jtool("self_ingest_csv", {"path": "samples/choices.csv", "mapping": {"occurred_at": "occurred_at", "text": "text", "kind": "kind", "tags": "tags"}})
    check("ingest choices.csv adds 10", j.get("added") == 10)
    j = jtool("predict_make", {"context": "morning", "made_at": "2026-04-20T00:00:00Z"})
    check("predict_make writes 5 forecasts", len(j.get("written", [])) == 5)
    j = jtool("predict_resolve", {"question_id": "next-choice:morning@2026-04-20T00:00:00Z", "actual": "walk", "resolved_at": "2026-04-21T00:00:00Z"})
    check("predict_resolve resolves 5", len(j.get("resolved", [])) == 5)
    j = jtool("predict_score")
    check("predict_score scores the question", all(m["scored"] == 1 for m in j["models"]))
    t = tool("self_verify")
    check("self_verify OK", t.startswith("OK"), t)
    qs = subprocess.run([sys.executable, os.path.join(SAMPLES, "run_questions.py"), str(PORT), os.path.join(SAMPLES, "questions.txt")],
                        capture_output=True, text=True)
    check("20 questions: answers match, refusals refuse", qs.returncode == 0, qs.stdout.strip().splitlines()[-1] if qs.stdout else qs.stderr)
    t = tool("self_aru_write")
    check("gated tool denied without policy", "denied by authorize" in t, t)
    with open(os.path.join(home, OWNER, "autonomy_policy.txt"), "w") as f: f.write("[L2]\nself_aru_write\n")
    t = tool("self_aru_write")
    check("gated tool passes the gate once listed under L2", "denied by authorize" not in t, t)
    j = jtool("self_recall_v2", {"query": "authorize deny self_aru_write", "top_k": 2})
    tags = [x for r in j["results"] for x in r["tags"]]
    check("audit rows for deny and allow exist", "decision:deny" in tags and "decision:allow" in tags, str(tags))
finally:
    proc.terminate()
    try: proc.wait(15)
    except Exception: proc.kill()
    log.close()
    shutil.rmtree(home, ignore_errors=True)
print("RESULT", "PASS" if not fails else "FAIL " + ", ".join(fails))
sys.exit(1 if fails else 0)
