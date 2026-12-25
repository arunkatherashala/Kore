#!/usr/bin/env python3
"""Tiny JSON-RPC client for a kore-self daemon (127.0.0.1 only). Standard library only.
usage: python3 rpc.py <port> <method> [params-json]
  python3 rpc.py 7999 initialize
  python3 rpc.py 7999 tools/list
  python3 rpc.py 7999 tools/call '{"name":"self_versions","arguments":{}}'
For tools/call the tool's text result is printed; otherwise the whole JSON reply.
If KORE_SELF_TOKEN is set, it is sent as "authorization": "Bearer <token>"."""
import json, os, socket, sys
port, method = int(sys.argv[1]), sys.argv[2]
params = json.loads(sys.argv[3]) if len(sys.argv) > 3 else {}
req = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
if os.environ.get("KORE_SELF_TOKEN"): req["authorization"] = "Bearer " + os.environ["KORE_SELF_TOKEN"]
s = socket.create_connection(("127.0.0.1", port), timeout=60)
s.sendall((json.dumps(req) + "\n").encode())
d = b""
while not d.endswith(b"\n"):
    chunk = s.recv(65536)
    if not chunk: break
    d += chunk
r = json.loads(d)
print(r["result"]["content"][0]["text"] if method == "tools/call" and "result" in r else json.dumps(r))
