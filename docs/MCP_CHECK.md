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
