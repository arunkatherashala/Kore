# MCP_CHECK - kore-mcp pre-registered exit tests (frozen)

Base: origin/master-kore-engine 7c5048da. Crate: kore-mcp. Synthetic data only.
Tests live in kore-mcp/tests/ and drive the built binary over stdio JSON-RPC
(one JSON message per line) and over --http on loopback.

Error convention used below: protocol failures (malformed JSON, unknown method,
unknown tool, bad params) are top-level JSON-RPC `error` objects; tool execution
failures (bad SQL, missing file, refused path) are JSON-RPC errors too, either
a top-level `error` or a `result` with `isError: true`. Either way: a response
arrives, the server stays alive and answers the next request.

(i)   `cargo build --offline --release -p kore-mcp` succeeds. If not, report why
      and the minimal fix.
(ii)  stdio: initialize, tools/list, tools/call for kore_load_csv, kore_load_ndjson,
      kore_list_tables, kore_schema, kore_query on synthetic CSV/NDJSON.
      kore_query results equal DuckDB (duckdb 1.4.3 oracle, same data) on >= 10
      queries (compared as sorted row multisets, floats within 1e-9 relative).
(iii) errors: bad SQL, missing file, unknown tool, malformed JSON each give a
      JSON-RPC error response; no crash, no hang (5 s timeout), and a following
      valid request is still answered.
(iv)  file safety: add `--root <dir>` (default = cwd). Loads of paths outside the
      root, with `..` escaping it, or through a symlink escaping it are refused.
      Paths inside the root still load. (Symlink test skipped and reported if the
      OS refuses to create symlinks.)
(v)   `--http <port>` binds 127.0.0.1 only (a test connects via loopback and checks
      the listener's local address). A non-loopback `--bind <addr>` is refused
      unless KORE_MCP_TOKEN is set; with a token, requests need
      `Authorization: Bearer <token>` (wrong/missing -> 401).
(vi)  kore_query output cap (rows and bytes) with `truncated: true` when hit and
      `truncated: false` otherwise; a query returning 100k rows yields a bounded
      response.
(vii) tools/list: every tool has name, description, inputSchema of type object
      with properties and required keys that reference only declared properties;
      every listed tool is documented in the crate README (kore-mcp/README.md).

Suite gate: `cargo test --offline --release -p kore-mcp` 0 failed. Engine suite
only if a shared crate is touched (base 797/0/14).

## Results

Findings on the base: the binary built, but it had no `--http` transport at all
(documented, not implemented), no path restriction, no output cap, unknown tool
returned a result instead of an error, bool NDJSON columns loaded as all-null,
and a panic in the engine would have killed the server.

Fixes (all in kore-mcp, no shared crate touched): `--root`, `--http`/`--bind`
with token gate (std TcpListener, 127.0.0.1 default), 10,000 row / 1,000,000
byte cap with `truncated`, unknown tool -> -32602, ping, notification handling,
catch_unwind around tools, NDJSON bool columns, README.md.

- (i) PASS: release build succeeds on the base (about 16 min cold).
- (ii) PASS: handshake plus all five tools; kore_query equals DuckDB 12/12 (oracle: tests/oracle.py).
- (iii) PASS: bad SQL, missing file, unknown tool, malformed JSON, non-object JSON, missing args; server answers the next request each time.
- (iv) PASS for `..`, absolute-outside, default-cwd root. Symlink-escape case SKIPPED on this Windows host (OS refused to create a symlink); code path is canonicalize + starts_with, untested here.
- (v) PASS: loopback default, 0.0.0.0 refused without token (exit 2), token gate 401/200, non-loopback with token passes policy.
- (vi) PASS: 100k-row query returns 10,000 rows, truncated true, under 1.2 MB; small query truncated false.
- (vii) PASS: schemas valid; every tool documented in kore-mcp/README.md.

`cargo test --offline --release -p kore-mcp`: 11 passed, 0 failed. Engine suite not run (no shared crate touched).
