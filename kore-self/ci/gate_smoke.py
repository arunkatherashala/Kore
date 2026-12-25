import json, socket, subprocess, sys, time, os, shutil, tempfile, glob
BIN, SRC, PORT = sys.argv[1], sys.argv[2], 7999
tmp = tempfile.mkdtemp(prefix="bh-home-")
shutil.copytree(SRC, os.path.join(tmp, "arun"))
env = dict(os.environ, KORE_SELF_HOME=tmp)
env.pop("KORE_SELF_TOKEN", None)
log = open(os.path.join(tmp, "daemon.log"), "w")
p = subprocess.Popen([BIN, "arun", "live", str(PORT)], env=env, stdout=log, stderr=log)
def rpc(m, params=None, i=[0]):
    i[0] += 1
    s = socket.create_connection(("127.0.0.1", PORT), timeout=30)
    s.sendall((json.dumps({"jsonrpc":"2.0","id":i[0],"method":m,"params":params or {}})+"\n").encode())
    d = b""
    while not d.endswith(b"\n"): d += s.recv(65536)
    s.close(); return json.loads(d)
ok = True
try:
    for _ in range(60):
        try: rpc("initialize"); break
        except Exception: time.sleep(1)
    tools = rpc("tools/list")["result"]["tools"]
    names = [t["name"] for t in tools]
    print("tools/list count", len(names), "gated present", [n for n in names if n in ("self_action_run","self_aru_write","self_action_approve")])
    r = rpc("tools/call", {"name":"self_recall_v2","arguments":{"query":"brain","top_k":2}})
    t = json.dumps(r)[:150]; rd = "error" not in r and "denied by authorize" not in t
    print("read tool ok:", rd); ok &= rd
    r = rpc("tools/call", {"name":"self_action_run","arguments":{"id":"nope"}})
    txt = json.dumps(r); den = "denied by authorize" in txt
    print("denied tool (not in policy):", den, txt[:200]); ok &= den
    r = rpc("tools/call", {"name":"self_aru_write","arguments":{}})
    den2 = "denied by authorize" in json.dumps(r); print("self_aru_write denied:", den2); ok &= den2
    r = rpc("tools/call", {"name":"self_action_list","arguments":{}})
    print("self_action_list ungated ok:", "denied by authorize" not in json.dumps(r))
finally:
    p.terminate()
    try: p.wait(15)
    except Exception: p.kill()
    log.close()
# audit rows: scan log segments for authorize rows
hits = 0
for f in glob.glob(os.path.join(tmp, "arun", "log", "**", "*"), recursive=True):
    if os.path.isfile(f):
        b = open(f, "rb").read()
        hits += b.count(b"decision:deny") if b"actor:mcp" in b else 0
print("audit deny markers (actor:mcp):", hits); ok &= hits >= 2
print("RESULT", "PASS" if ok else "FAIL")
shutil.rmtree(tmp, ignore_errors=True)
