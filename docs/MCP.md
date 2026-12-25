# KORE MCP — the file format AI agents can use without leaking data

KORE (Killer Optimized Record Exchange) by Sai Arun Kumar Katherashala.
`pip install kore-fileformat`, then point any MCP client at the server:

```json
{
  "mcpServers": {
    "kore-fileformat": {
      "command": "python",
      "args": ["/path/to/kore_mcp_server.py"],
      "env": { "KORE_MCP_AUDIT": "/path/to/kore-mcp-audit.jsonl" }
    }
  }
}
```

Zero dependencies beyond `kore-fileformat` itself (pyarrow only for
Parquet convert/benchmark). Stdio JSON-RPC MCP protocol.

## Why this is not a regular file reader

| Regular MCP file tool | KORE MCP |
|---|---|
| Dumps rows into the model's context | `kore_inspect` reads **only the header** — schema/rows/layout, **zero row values** |
| Preview rows leak silently | Preview leak is **detected and flagged**, values never echoed |
| Reads whole file for one column | `kore_query` projects **only named columns** (token saver) |
| Answers you must trust | Every answer carries **file SHA-256 + result SHA-256 proof** |
| `eval()` filters | **Structured filters only** — no code execution |
| Silent corruption | `kore_verify` full-decodes with **per-column hashes**, loud errors |
| — | `kore_migrate` self-heals old/leaky files to canonical kore-3, data-identical proof |

## Tools

- **kore_inspect** `{path}` — header-only: schema, rows, layout, size,
  preview-leak check, header token estimate. Start here, always.
- **kore_query** `{path, columns, filter?, allow_rows?, limit?}` —
  aggregates (count/nulls/distinct/sum/avg/min/max) by default.
  Row values only with `allow_rows=true`, capped at 100.
  Filter: `{column, op, value}`, op in eq/ne/gt/ge/lt/le/contains/is_null/not_null.
- **kore_verify** `{path}` — full decode, per-column SHA-256, header/payload
  row-count check, preview-leak flag.
- **kore_convert** `{src, dst}` — CSV/TSV/JSONL/Parquet → `.kore`/`.hkore`
  (or back to CSV/Parquet), size comparison, round-trip verified by hash.
- **kore_migrate** `{path, dst}` — rewrite as canonical kore-3, preview off,
  proves data identical. Never overwrites in place.
- **kore_benchmark** `{path, reps?}` — genuine same-data vs Parquet-zstd:
  size, full read, 1-column read, median timings, values verified identical.

## Safety knobs

- `KORE_MCP_ROOT=/dir` — confine every path to that tree.
- `KORE_MCP_AUDIT=/path/audit.jsonl` — log every call (tool, file,
  rows returned — never values).

## Tests

```
pip install kore-fileformat pyarrow pytest
python -m pytest tests/test_kore_mcp_server.py
```
