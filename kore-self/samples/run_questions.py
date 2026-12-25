#!/usr/bin/env python3
"""Run questions.txt against a running kore-self daemon (127.0.0.1 only). Standard library only.
usage: python3 run_questions.py <port> [questions.txt]
Prints PASS/FAIL per question and a final RESULT line; exit code 1 on any FAIL.
The daemon's owner directory must contain samples/tables/orders.csv and customers.csv."""
import json, socket, sys, os
port = int(sys.argv[1])
qfile = sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "questions.txt")
token = os.environ.get("KORE_SELF_TOKEN")
TABLES = [{"name": "orders", "path": "samples/tables/orders.csv"},
          {"name": "customers", "path": "samples/tables/customers.csv"}]
def call(name, args):
    req = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}
    if token: req["authorization"] = "Bearer " + token
    s = socket.create_connection(("127.0.0.1", port), timeout=60)
    s.sendall((json.dumps(req) + "\n").encode())
    d = b""
    while not d.endswith(b"\n"): d += s.recv(65536)
    s.close()
    r = json.loads(d)
    return r["result"]["content"][0]["text"] if "result" in r else json.dumps(r)
bad = 0
for line in open(qfile, encoding="utf-8"):
    if not line.strip() or line.startswith("#"): continue
    qid, kind, q, exp = line.rstrip("\n").split("\t")
    txt = call("self_ask_data", {"question": q, "tables": TABLES})
    try:
        j = json.loads(txt); got = "|".join(",".join(str(c) for c in row) for row in j["first_rows"])
        refused = False
    except Exception:
        got, refused = txt, True
    ok = (not refused and got == exp) if kind == "ANSWER" else (refused and exp in got)
    bad += (not ok)
    print(qid, "PASS" if ok else "FAIL", kind, "|", q, "|", got[:110])
print("RESULT", "PASS" if bad == 0 else "FAIL", f"({bad} failing)")
sys.exit(1 if bad else 0)
