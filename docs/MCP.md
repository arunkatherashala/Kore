# KORE MCP — the file format AI agents can use without leaking data

KORE (Killer Optimized Record Exchange) by Sai Arun Kumar Katherashala.

## 30-second setup (one command)

```bash
pip install kore-fileformat
kore-mcp --help     # server ships in the package; your AI tool launches `kore-mcp`
```

Then add **one line** to your AI tool:

```bash
# Claude Code
claude mcp add kore -- kore-mcp
```

```jsonc
// Cursor — .cursor/mcp.json        // Claude Desktop — claude_desktop_config.json
{"mcpServers": {"kore": {"command": "kore-mcp"}}}
```

```jsonc
// VS Code — .vscode/mcp.json
{"servers": {"kore": {"type": "stdio", "command": "kore-mcp"}}}
```

Print a ready-made config any time: `kore-mcp --config claude|cursor|vscode`.
`kore mcp` and `python -m kore_mcp_server` do the same thing.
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
  Files written with opt-in `write_file(..., header_stats=True)` also
  carry per-column null/distinct counts in the header (counts only,
  never values; off by default, older readers ignore the lines);
  inspect reports them as header-declared, `kore_verify` proves payload.
- **kore_query** `{path, columns, filter?, allow_rows?, limit?, trust_header_stats?}` —
  aggregates (count/nulls/distinct/sum/avg/min/max) by default.
  Row values only with `allow_rows=true`, capped at 100.
  Filter: `{column, op, value}`, op in eq/ne/gt/ge/lt/le/contains/is_null/not_null.
  String aggregates read dictionary codes directly — no per-row strings.
  `trust_header_stats=true` (explicit opt-in, default false) answers
  count/nulls/distinct from writer header stats without decoding and
  labels the result header-declared; by default stats are never trusted
  and the payload is decoded and proven.
- **kore_verify** `{path}` — full decode, per-column SHA-256, header/payload
  row-count check, preview-leak flag. Dictionary string columns are
  hashed from codes + sorted dictionary (same values, same hash,
  regardless of writer dictionary order). A repeat verify of an
  unchanged file returns the cached proof.
- **kore_convert** `{src, dst}` — any format to any format:
  csv/tsv/json/jsonl/parquet/feather/orc/avro/xlsx/`.kore`/`.hkore` in both
  directions (also `kore convert <src> <dst>` / `kore-mcp convert <src> <dst>`),
  size comparison, destination re-read and verified by hash; known format
  losses (CSV empty-vs-null, XLSX float64 integers) come back in `warnings`
  with `roundtrip_verified: false`, never silent. Parquet/Feather/ORC need
  `pyarrow`, Avro needs `fastavro`, XLSX needs `openpyxl` — missing optional
  packages are a loud error naming the install command.
- **kore_migrate** `{path, dst}` — rewrite as canonical kore-3, preview off,
  proves data identical. Never overwrites in place.
- **kore_benchmark** `{path, reps?}` — genuine same-data vs Parquet-zstd:
  size, full read, 1-column read, median timings, values verified identical.

## Safety knobs

- `KORE_MCP_ROOT=/dir` — confine every path to that tree.
- `KORE_MCP_AUDIT=/path/audit.jsonl` — log every call (tool, file,
  rows returned — never values).
- `KORE_MCP_CACHE_MB=512` — decoded-column cache cap (repeat questions
  about an unchanged file skip re-decoding; `0` disables). If numpy is
  installed, numeric aggregates/filters are vectorized automatically.
  Cold calls overlap the proof SHA-256 with decoding, decode large
  multi-column files in parallel (`KORE_K3_PARALLEL=0` disables), and
  hash verify columns in parallel. No format change: older readers read
  the same files.

## Tests

```
pip install kore-fileformat pyarrow pytest
python -m pytest tests/test_kore_mcp_server.py
```
