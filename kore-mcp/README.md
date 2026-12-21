# kore-mcp

MCP (Model Context Protocol) server exposing KORE SQL tools. One JSON-RPC 2.0
message per line on stdio, or POST bodies over HTTP.

    kore-mcp [--root <dir>] [--http <port> [--bind <addr>]]

- `--root <dir>`: the only directory the load tools may read (default: the
  current directory). Paths outside it, `..` escapes and symlink escapes are refused.
- `--http <port>`: HTTP transport on 127.0.0.1. A non-loopback `--bind` is
  refused unless `KORE_MCP_TOKEN` is set; with a token every request needs
  `Authorization: Bearer <token>`.
- Query output is capped at 10,000 rows / 1,000,000 bytes; the response carries
  `truncated: true` when a cap was hit.

## Tools

- `kore_query(sql)`: run a SQL query; returns columns, rows, row_count, returned_rows, truncated, timing_ms.
- `kore_load_csv(path, table)`: load a CSV (header row required) from under the root into a table.
- `kore_load_ndjson(path, table)`: load newline-delimited JSON objects from under the root.
- `kore_list_tables()`: list registered tables with row counts.
- `kore_schema(table)`: column names, types and null counts.
- `kore_sample(table, n)`: first n rows (default 10, max 1000, same output cap).
- `kore_benchmark(sql, iters)`: time a query (default 3 runs, max 20).

Errors: malformed JSON, unknown methods and unknown tools are JSON-RPC `error`
objects; tool failures (bad SQL, missing or refused file) return a result with
`isError: true`. The server keeps running after either.
