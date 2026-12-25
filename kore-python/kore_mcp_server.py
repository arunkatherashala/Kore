#!/usr/bin/env python3
"""KORE MCP server — the file format AI agents can use without leaking data.

World-best design (not a regular file reader):
  * Header-first: kore_inspect reads ONLY the human-readable header.
    It never returns row values and reports if a plaintext preview leaks.
  * Token saver: kore_query reads only the columns you name and returns
    aggregates by default. Row values require explicit allow_rows=true
    and are capped.
  * Proof-backed: every answer carries the file SHA-256, rows scanned,
    columns read and a SHA-256 of the canonical result. No silent wrong.
  * Safe filters: structured {column, op, value} — no eval(), ever.
  * Audit: set KORE_MCP_AUDIT=/path/audit.jsonl to log every call
    (tool, file, rows returned — never values).
  * Sandbox: set KORE_MCP_ROOT=/dir to confine all paths to that tree.
  * Zero dependencies beyond kore-fileformat itself: stdio JSON-RPC
    MCP protocol (initialize / tools/list / tools/call / ping),
    newline-delimited and Content-Length framing both accepted.

Run:  pip install kore-fileformat && kore-mcp   (or: kore mcp)
Creator: Sai Arun Kumar Katherashala — KORE, Killer Optimized Record Exchange.
"""
import csv
import hashlib
import json
import math
import os
import re
import statistics
import sys
import tempfile
import time

try:
    import kore_fileformat as kore
except ImportError:  # repo checkout layout (module sits next to kore_fileformat.py)
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    import kore_fileformat as kore

VERSION = "2.0.0"
MAX_ROWS_RETURN = 100
MAX_HEADER_BYTES = 1 << 20


# ---------------------------------------------------------------- helpers
def _root():
    r = os.environ.get("KORE_MCP_ROOT")
    return os.path.realpath(r) if r else None


def safe_path(path, must_exist=True):
    p = os.path.realpath(os.path.expanduser(str(path)))
    root = _root()
    if root and not (p == root or p.startswith(root + os.sep)):
        raise ValueError(f"path outside KORE_MCP_ROOT: {path}")
    if must_exist and not os.path.isfile(p):
        raise FileNotFoundError(f"no such file: {path}")
    return p


def sha256_file(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def canonical_hash(obj):
    return hashlib.sha256(
        json.dumps(obj, sort_keys=True, default=str, separators=(",", ":")).encode()
    ).hexdigest()


def column_hash(values):
    return canonical_hash([repr(v) for v in values])


def sanitize(obj):
    """Strict-JSON-safe copy: NaN/Infinity become strings, never bare tokens."""
    if isinstance(obj, float) and not math.isfinite(obj):
        return "NaN" if math.isnan(obj) else ("Infinity" if obj > 0 else "-Infinity")
    if isinstance(obj, dict):
        return {k: sanitize(v) for k, v in obj.items()}
    if isinstance(obj, (list, tuple)):
        return [sanitize(v) for v in obj]
    return obj


def _require_int(value, name):
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"{name} must be an integer, got {type(value).__name__}")
    return value


def audit(tool, path, rows_returned):
    log = os.environ.get("KORE_MCP_AUDIT")
    if not log:
        return
    try:
        with open(log, "a", encoding="utf-8") as f:
            f.write(json.dumps({
                "ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                "tool": tool, "file": os.path.basename(str(path)),
                "rows_returned": rows_returned}) + "\n")
    except OSError:
        pass  # audit failure must not break the answer; it is opt-in


def read_block(path, columns=None):
    if path.endswith(".hkore"):
        return kore.read_hybrid(path, columns=columns)
    return kore.read_file(path, columns=columns)


def block_columns(block):
    return {c.name: list(c.data) for c in block.columns}


# ---------------------------------------------------------------- inspect
def parse_header(path):
    """Read only the KORE2 header. Row values are never touched."""
    with open(path, "rb") as f:
        first = f.readline(4096).decode("utf-8", "replace").strip()
        if not first.startswith("KORE2 offset="):
            return None
        try:
            offset = int(first.split("=", 1)[1])
        except ValueError:
            raise ValueError("corrupt KORE2 header offset")
        if offset <= 0 or offset > MAX_HEADER_BYTES or offset > os.path.getsize(path):
            raise ValueError(f"corrupt KORE2 header offset: {offset}")
        f.seek(0)
        raw = f.read(offset)
    text = raw.decode("utf-8", "replace")
    escaped = "# HeaderEscape: 1" in text
    def _name(token):
        if escaped:
            return re.sub(r"\\x([0-9a-fA-F]{2})", lambda m: chr(int(m.group(1), 16)), token)
        return token
    info = {"layout": None, "rows": None, "columns": [], "preview_rows": 0}
    in_schema = False
    for line in text.splitlines():
        s = line.strip()
        if s.startswith("# Layout:"):
            info["layout"] = s.split(":", 1)[1].strip()
        elif s.startswith("# Rows:"):
            parts = s.replace("# Rows:", "").split()
            if parts:
                info["rows"] = int(parts[0].replace(",", ""))
        elif s == "# Schema:":
            in_schema = True
        elif s.startswith("# Preview"):
            in_schema = False
            # "# Preview (first N rows):" — count only, values never returned
            try:
                info["preview_rows"] = int(s.split("first")[1].split("rows")[0])
            except (IndexError, ValueError):
                info["preview_rows"] = -1
        elif in_schema and line.startswith("#   ") and len(s.split()) >= 2:
            bits = s.lstrip("#").split()
            if bits[-1] in ("I64", "F64", "BOOL", "STR", "STR_DICT", "ARRAY", "STRUCT"):
                info["columns"].append({"name": _name(bits[0]), "type": bits[-1]})
        elif s.startswith("#") and "Hybrid Format" in s and not info["layout"]:
            info["layout"] = "hkore-hybrid"
    info["header_bytes"] = offset
    if info["rows"] is None or not info["columns"]:
        raise ValueError("corrupt KORE2 header: missing rows/schema")
    return info


def kore_inspect(path):
    p = safe_path(path)
    size = os.path.getsize(p)
    header = parse_header(p)
    if header is None:
        raise ValueError("not a KORE2-header file (.kore/.hkore); refusing to guess")
    leak = header["preview_rows"] != 0
    result = {
        "file": os.path.basename(p), "size_bytes": size,
        "layout": header["layout"], "rows": header["rows"],
        "columns": header["columns"], "column_count": len(header["columns"]),
        "header_bytes": header["header_bytes"],
        "preview_leak": leak, "preview_rows_in_header": header["preview_rows"],
        "rows_returned": 0,
        "token_estimate_header_only": max(1, header["header_bytes"] // 4),
        "proof": {"file_sha256": sha256_file(p), "method": "header-only, payload not read for values"},
        "note": "rows/schema are as declared in the header; kore_verify proves them against the payload",
    }
    if leak:
        result["warning"] = ("plaintext preview rows are in the header; "
                             "rewrite with preview_rows=0 (kore_migrate does this)")
    audit("kore_inspect", p, 0)
    return result


# ---------------------------------------------------------------- query
_OPS = {
    "eq": lambda a, b: a == b, "ne": lambda a, b: a != b,
    "gt": lambda a, b: a is not None and a > b,
    "ge": lambda a, b: a is not None and a >= b,
    "lt": lambda a, b: a is not None and a < b,
    "le": lambda a, b: a is not None and a <= b,
    "contains": lambda a, b: a is not None and str(b) in str(a),
    "is_null": lambda a, b: a is None,
    "not_null": lambda a, b: a is not None,
}


def _aggregate(values):
    non_null = [v for v in values if v is not None]
    agg = {"count": len(values), "nulls": len(values) - len(non_null),
           "distinct": len({repr(v) for v in non_null})}
    nums = [v for v in non_null if isinstance(v, (int, float)) and not isinstance(v, bool)]
    if nums and len(nums) == len(non_null):
        agg.update({"sum": sum(nums), "avg": sum(nums) / len(nums),
                    "min": min(nums), "max": max(nums)})
    # No string min/max: those are row values and would leak without allow_rows.
    return agg


def kore_query(path, columns, filter=None, allow_rows=False, limit=20):
    if (not isinstance(columns, (list, tuple)) or not columns
            or not all(isinstance(c, str) and c for c in columns)):
        raise ValueError("columns must be a non-empty list of column names (token saver)")
    if not isinstance(allow_rows, bool):
        raise ValueError("allow_rows must be a boolean")
    _require_int(limit, "limit")
    p = safe_path(path)
    want = list(dict.fromkeys(columns))
    read_cols = list(want)
    if filter:
        if not isinstance(filter, dict) or not isinstance(filter.get("column"), str):
            raise ValueError("filter must be {column, op, value}")
        if filter.get("op") not in _OPS:
            raise ValueError(f"unknown filter op {filter.get('op')!r}; allowed: {sorted(_OPS)}")
        if filter["column"] not in read_cols:
            read_cols.append(filter["column"])
    block = read_block(p, columns=read_cols)
    data = block_columns(block)
    missing = [c for c in read_cols if c not in data]
    if missing:
        raise ValueError(f"unknown columns: {missing}")
    n = block.num_rows
    idx = list(range(n))
    if filter:
        fn, col, val = _OPS[filter["op"]], data[filter["column"]], filter.get("value")
        idx = [i for i in idx if fn(col[i], val)]
    aggregates = {c: _aggregate([data[c][i] for i in idx]) for c in want}
    result = {
        "file": os.path.basename(p), "rows_scanned": n, "rows_matched": len(idx),
        "columns_read": read_cols, "aggregates": aggregates, "rows_returned": 0,
    }
    if allow_rows:
        cap = max(0, min(int(limit), MAX_ROWS_RETURN))
        rows = [{c: data[c][i] for c in want} for i in idx[:cap]]
        result["rows"] = rows
        result["rows_returned"] = len(rows)
        if len(idx) > cap:
            result["rows_truncated_to"] = cap
    result["proof"] = {
        "file_sha256": sha256_file(p),
        "result_sha256": canonical_hash({k: result[k] for k in
                                         ("rows_scanned", "rows_matched", "aggregates")}),
        "columns_not_read": "all others (projection)",
    }
    audit("kore_query", p, result["rows_returned"])
    return result


# ---------------------------------------------------------------- verify
def kore_verify(path):
    p = safe_path(path)
    header = parse_header(p)
    errors = []
    try:
        block = read_block(p)
        data = block_columns(block)
    except Exception as e:  # loud, never silent
        return {"file": os.path.basename(p), "ok": False,
                "errors": [f"{type(e).__name__}: {e}"],
                "proof": {"file_sha256": sha256_file(p)}}
    if header and header["rows"] is not None and header["rows"] != block.num_rows:
        errors.append(f"header rows {header['rows']} != payload rows {block.num_rows}")
    for name, values in data.items():
        if len(values) != block.num_rows:
            errors.append(f"column {name} length {len(values)} != rows {block.num_rows}")
    result = {
        "file": os.path.basename(p), "ok": not errors, "errors": errors,
        "rows": block.num_rows,
        "columns": {name: {"type": getattr(next(c.dtype for c in block.columns if c.name == name), "name", "unknown"),
                           "sha256": column_hash(values),
                           "nulls": sum(1 for v in values if v is None)}
                    for name, values in data.items()},
        "preview_leak": bool(header and header["preview_rows"] != 0),
        "proof": {"file_sha256": sha256_file(p), "method": "full decode + per-column hash"},
    }
    audit("kore_verify", p, 0)
    return result


# ---------------------------------------------------------------- convert
def _infer(values):
    non_null = [v for v in values if v is not None and v != ""]
    def conv(kind):
        out = []
        for v in values:
            if v is None or v == "":
                out.append(None)
            elif kind == "I64":
                out.append(int(v))
            elif kind == "F64":
                out.append(float(v))
            elif kind == "BOOL":
                out.append(str(v).lower() in ("true", "1", "yes"))
            else:
                out.append(str(v))
        return out
    # Codes like 00123, 1_000, nan/inf literals stay strings: inferring a
    # number would silently change the value.
    def _code_like(v):
        s = str(v).strip()
        return ("_" in s or s.lower() in ("nan", "inf", "+inf", "-inf", "infinity")
                or (len(s.lstrip("+-")) > 1 and s.lstrip("+-").startswith("0")
                    and s.lstrip("+-").isdigit()))
    if non_null and not any(_code_like(v) for v in non_null):
        for kind, test in (("I64", int), ("F64", float)):
            try:
                for v in non_null:
                    test(v)
                if kind == "I64" and any("." in str(v) or "e" in str(v).lower() for v in non_null):
                    continue
                return kind, conv(kind)
            except (ValueError, TypeError):
                continue
    if non_null and all(str(v).lower() in ("true", "false") for v in non_null):
        return "BOOL", conv("BOOL")
    return "STR", conv("STR")


def _block_from_columns(cols):
    block = kore.create_data_block()
    for name, (kind, values) in cols.items():
        block.add_column(name, getattr(kore.DataType, kind), values)
    return block


def _typed_column(name, vals):
    """Exact kind for JSON/Parquet values; bool first (bool is an int subclass).
    Anything KORE cannot store exactly is a loud error, never stringified."""
    for v in vals:
        if isinstance(v, (dict, list)):
            raise ValueError(f"column {name!r}: nested values cannot be stored exactly; refusing")
    non_null = [v for v in vals if v is not None]
    if non_null and all(isinstance(v, bool) for v in non_null):
        return "BOOL", vals
    if all(isinstance(v, int) and not isinstance(v, bool) or v is None for v in vals):
        if any(v is not None and not (-(2**63) <= v < 2**63) for v in vals):
            raise ValueError(f"column {name!r}: integer outside I64 range; refusing")
        return "I64", vals
    if all(isinstance(v, (int, float)) and not isinstance(v, bool) or v is None for v in vals):
        return "F64", [None if v is None else float(v) for v in vals]
    if all(isinstance(v, str) or v is None for v in vals):
        return "STR", vals
    bad = next(type(v).__name__ for v in non_null)
    raise ValueError(f"column {name!r}: {bad} values cannot be stored exactly; refusing to stringify")


def kore_convert(src, dst):
    s = safe_path(src)
    d = safe_path(dst, must_exist=False)
    if os.path.realpath(s) == os.path.realpath(d):
        raise ValueError("dst must differ from src (never overwrite in place)")
    src_size = os.path.getsize(s)
    if s.endswith((".csv", ".tsv")):
        with open(s, newline="", encoding="utf-8") as f:
            reader = csv.DictReader(f, delimiter="\t" if s.endswith(".tsv") else ",")
            names = reader.fieldnames
            rows = list(reader)
        if not names or not any(names):
            raise ValueError("CSV has no header row; refusing to guess a schema")
        if len(set(names)) != len(names) or not all(names):
            raise ValueError(f"CSV header has duplicate/empty column names: {names}")
        if any(None in r or any(v is None for v in r.values()) for r in rows):
            raise ValueError("CSV has ragged rows (field count != header); refusing")
        cols = {n: _infer([r[n] for r in rows]) for n in names}
        block = _block_from_columns(cols)
    elif s.endswith(".jsonl"):
        rows = [json.loads(l) for l in open(s, encoding="utf-8") if l.strip()]
        if not rows or not all(isinstance(r, dict) for r in rows):
            raise ValueError("JSONL must contain one JSON object per line; refusing")
        names = list(dict.fromkeys(k for r in rows for k in r))  # union, no silent drop
        cols = {n: _typed_column(n, [r.get(n) for r in rows]) for n in names}
        block = _block_from_columns(cols)
    elif s.endswith(".parquet"):
        try:
            import pyarrow.parquet as pq
        except ImportError:
            raise ValueError("parquet input needs pyarrow: pip install pyarrow")
        table = pq.read_table(s)
        cols = {}
        for field in table.schema:
            t = str(field.type)
            base = t.split("[")[0].removeprefix("dictionary<values=").split(",")[0]
            if base not in ("bool", "int8", "int16", "int32", "int64", "uint8", "uint16",
                            "uint32", "uint64", "float", "double", "string", "large_string"):
                raise ValueError(
                    f"column {field.name!r}: Parquet type {t} cannot be stored exactly; "
                    "refusing to stringify")
            cols[field.name] = _typed_column(field.name, table.column(field.name).to_pylist())
        block = _block_from_columns(cols)
    elif s.endswith((".kore", ".hkore")):
        block = read_block(s)
    else:
        raise ValueError(f"unsupported source type: {src} (csv/tsv/jsonl/parquet/kore/hkore)")

    if d.endswith(".hkore"):
        kore.write_hybrid(d, block, preview_rows=0)
    elif d.endswith(".kore"):
        kore.write_file(d, block, preview_rows=0)
    elif d.endswith(".csv"):
        data = block_columns(block)
        with open(d, "w", newline="", encoding="utf-8") as f:
            w = csv.writer(f)
            w.writerow(list(data))
            for i in range(block.num_rows):
                w.writerow([data[c][i] for c in data])
    elif d.endswith(".parquet"):
        try:
            import pyarrow as pa
            import pyarrow.parquet as pq
        except ImportError:
            raise ValueError("parquet output needs pyarrow: pip install pyarrow")
        pq.write_table(pa.table(block_columns(block)), d, compression="zstd")
    else:
        raise ValueError(f"unsupported destination type: {dst} (kore/hkore/csv/parquet)")

    dst_size = os.path.getsize(d)
    # proof: re-read destination, row count + column hashes must match source block
    src_data = block_columns(block)
    if d.endswith((".kore", ".hkore")):
        back = block_columns(read_block(d))
        verified = all(column_hash(back[c]) == column_hash(src_data[c]) for c in src_data)
    else:
        verified = None
    result = {
        "src": os.path.basename(s), "dst": os.path.basename(d),
        "rows": block.num_rows, "columns": list(src_data),
        "src_bytes": src_size, "dst_bytes": dst_size,
        "size_ratio_dst_over_src": round(dst_size / src_size, 4) if src_size else None,
        "roundtrip_verified": verified,
        "proof": {"dst_sha256": sha256_file(d)},
    }
    audit("kore_convert", s, 0)
    return result


def kore_migrate(path, dst):
    """Self-heal: rewrite any .kore/.hkore as canonical kore-3, preview off."""
    s = safe_path(path)
    d = safe_path(dst, must_exist=False)
    if os.path.realpath(s) == os.path.realpath(d):
        raise ValueError("dst must differ from src (never overwrite in place)")
    before = kore_verify(s)
    if not before["ok"]:
        raise ValueError(f"source does not verify, refusing to migrate: {before['errors']}")
    block = read_block(s)
    if d.endswith(".kore"):
        kore.write_file(d, block, preview_rows=0)
    elif d.endswith(".hkore"):
        kore.write_hybrid(d, block, preview_rows=0)
    else:
        raise ValueError(f"migrate dst must be .kore or .hkore, got: {dst}")
    after = kore_verify(d)
    same = all(before["columns"][c]["sha256"] == after["columns"][c]["sha256"]
               for c in before["columns"])
    result = {"src": os.path.basename(s), "dst": os.path.basename(d),
              "rows": after["rows"], "data_identical": same,
              "preview_leak_before": before["preview_leak"],
              "preview_leak_after": after["preview_leak"],
              "src_bytes": os.path.getsize(s), "dst_bytes": os.path.getsize(d),
              "proof": {"dst_sha256": sha256_file(d)}}
    audit("kore_migrate", s, 0)
    return result


# ---------------------------------------------------------------- benchmark
def kore_benchmark(path, reps=5):
    p = safe_path(path)
    reps = max(1, min(_require_int(reps, "reps"), 20))
    try:
        import pyarrow as pa
        import pyarrow.parquet as pq
    except ImportError:
        raise ValueError("benchmark needs pyarrow for the Parquet side: pip install pyarrow")
    block = read_block(p)
    data = block_columns(block)
    if not data:
        raise ValueError("file has no columns; nothing to benchmark")
    first_col = next(iter(data))
    with tempfile.TemporaryDirectory() as td:
        pq_path = os.path.join(td, "bench.parquet")
        pq.write_table(pa.table(data), pq_path, compression="zstd")

        def timed(fn):
            times = []
            for _ in range(reps):
                t0 = time.perf_counter()
                out = fn()
                times.append((time.perf_counter() - t0) * 1000)
            return statistics.median(times), out

        kore_ms, _ = timed(lambda: read_block(p))
        pq_ms, _ = timed(lambda: pq.read_table(pq_path))
        kore_1col_ms, k1 = timed(lambda: read_block(p, columns=[first_col]))
        pq_1col_ms, p1 = timed(lambda: pq.read_table(pq_path, columns=[first_col]))
        same = column_hash(block_columns(k1)[first_col]) == \
            column_hash(p1.column(first_col).to_pylist())
        result = {
            "file": os.path.basename(p), "rows": block.num_rows, "reps_median_of": reps,
            "kore_bytes": os.path.getsize(p), "parquet_zstd_bytes": os.path.getsize(pq_path),
            "kore_read_ms": round(kore_ms, 2), "parquet_read_ms": round(pq_ms, 2),
            "kore_1col_ms": round(kore_1col_ms, 2), "parquet_1col_ms": round(pq_1col_ms, 2),
            "first_column": first_col, "values_identical": same,
            "note": "same data both sides, median timing, this machine; quote with care",
            "proof": {"file_sha256": sha256_file(p)},
        }
    audit("kore_benchmark", p, 0)
    return result


# ---------------------------------------------------------------- MCP wire
TOOLS = [
    {"name": "kore_inspect",
     "description": "Header-only inspect of a .kore/.hkore file: schema, rows, layout, "
                    "preview-leak check. NEVER returns row values. Start here.",
     "inputSchema": {"type": "object", "properties": {
         "path": {"type": "string"}}, "required": ["path"]}},
    {"name": "kore_query",
     "description": "Query with column projection (token saver). Returns aggregates by "
                    "default; row values only with allow_rows=true (capped 100). "
                    "Safe structured filter, proof hash included.",
     "inputSchema": {"type": "object", "properties": {
         "path": {"type": "string"},
         "columns": {"type": "array", "items": {"type": "string"}},
         "filter": {"type": "object", "properties": {
             "column": {"type": "string"},
             "op": {"type": "string", "enum": sorted(_OPS)},
             "value": {}}, "required": ["column", "op"]},
         "allow_rows": {"type": "boolean", "default": False},
         "limit": {"type": "integer", "default": 20}},
         "required": ["path", "columns"]}},
    {"name": "kore_verify",
     "description": "Full decode + per-column SHA-256 proof. Loud errors, no silent wrong.",
     "inputSchema": {"type": "object", "properties": {
         "path": {"type": "string"}}, "required": ["path"]}},
    {"name": "kore_convert",
     "description": "Convert CSV/TSV/JSONL/Parquet to .kore/.hkore (or back to CSV/Parquet) "
                    "with size comparison and round-trip verification.",
     "inputSchema": {"type": "object", "properties": {
         "src": {"type": "string"}, "dst": {"type": "string"}},
         "required": ["src", "dst"]}},
    {"name": "kore_migrate",
     "description": "Self-heal: rewrite any .kore/.hkore as canonical kore-3 with preview "
                    "off; proves data identical by column hashes.",
     "inputSchema": {"type": "object", "properties": {
         "path": {"type": "string"}, "dst": {"type": "string"}},
         "required": ["path", "dst"]}},
    {"name": "kore_benchmark",
     "description": "Genuine same-data benchmark vs Parquet-zstd: size, full read, "
                    "1-column read, median of reps, values verified identical.",
     "inputSchema": {"type": "object", "properties": {
         "path": {"type": "string"}, "reps": {"type": "integer", "default": 5}},
         "required": ["path"]}},
]

_DISPATCH = {
    "kore_inspect": lambda a: kore_inspect(a["path"]),
    "kore_query": lambda a: kore_query(a["path"], a["columns"], a.get("filter"),
                                       a.get("allow_rows", False), a.get("limit", 20)),
    "kore_verify": lambda a: kore_verify(a["path"]),
    "kore_convert": lambda a: kore_convert(a["src"], a["dst"]),
    "kore_migrate": lambda a: kore_migrate(a["path"], a["dst"]),
    "kore_benchmark": lambda a: kore_benchmark(a["path"], a.get("reps", 5)),
}


def handle(msg):
    if not isinstance(msg, dict):
        return {"jsonrpc": "2.0", "id": None,
                "error": {"code": -32600, "message": "invalid request: expected a JSON object"}}
    method, mid = msg.get("method"), msg.get("id")
    if method == "initialize":
        return {"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "kore-fileformat", "version": VERSION}}}
    if method in ("notifications/initialized", "notifications/cancelled"):
        return None
    if method == "ping":
        return {"jsonrpc": "2.0", "id": mid, "result": {}}
    if method == "tools/list":
        return {"jsonrpc": "2.0", "id": mid, "result": {"tools": TOOLS}}
    if method == "tools/call":
        params = msg.get("params") or {}
        name, args = params.get("name"), params.get("arguments") or {}
        if name not in _DISPATCH:
            return {"jsonrpc": "2.0", "id": mid, "error": {
                "code": -32602, "message": f"unknown tool: {name}"}}
        try:
            out = sanitize(_DISPATCH[name](args))
            return {"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": json.dumps(out, indent=2, default=str, allow_nan=False)}],
                "structuredContent": out, "isError": False}}
        except Exception as e:
            return {"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": f"Error: {type(e).__name__}: {e}"}],
                "isError": True}}
    if mid is None:
        return None
    return {"jsonrpc": "2.0", "id": mid,
            "error": {"code": -32601, "message": f"method not found: {method}"}}


USAGE = """kore-mcp — KORE MCP server (stdio). Creator: Sai Arun Kumar Katherashala.

30-second setup:
  pip install kore-fileformat
  kore-mcp            # serve MCP on stdio (your AI tool launches this)

Add to your AI tool (one line):
  Claude Code:     claude mcp add kore -- kore-mcp
  Cursor:          .cursor/mcp.json   ->  {"mcpServers": {"kore": {"command": "kore-mcp"}}}
  VS Code:         .vscode/mcp.json   ->  {"servers": {"kore": {"type": "stdio", "command": "kore-mcp"}}}
  Claude Desktop:  claude_desktop_config.json, same mcpServers shape as Cursor.

Print a ready config:  kore-mcp --config claude|cursor|vscode
Optional env: KORE_MCP_ROOT=/dir (sandbox), KORE_MCP_AUDIT=/path/audit.jsonl
Tools: kore_inspect kore_query kore_verify kore_convert kore_migrate kore_benchmark
"""

CONFIGS = {
    "claude": {"mcpServers": {"kore": {"command": "kore-mcp"}}},
    "cursor": {"mcpServers": {"kore": {"command": "kore-mcp"}}},
    "vscode": {"servers": {"kore": {"type": "stdio", "command": "kore-mcp"}}},
}


def main(argv=None):
    args = list(sys.argv[1:] if argv is None else argv)
    if args and args[0] in ("-h", "--help", "help"):
        print(USAGE)
        return 0
    if args and args[0] in ("-V", "--version", "version"):
        print(f"kore-mcp {VERSION} (kore-fileformat {getattr(kore, '__version__', '?')})")
        return 0
    if args and args[0] == "--config":
        name = args[1].lower() if len(args) > 1 else "claude"
        if name not in CONFIGS:
            print(f"unknown config: {name} (use claude|cursor|vscode)", file=sys.stderr)
            return 2
        print(json.dumps(CONFIGS[name], indent=2))
        return 0
    if args:
        print(f"unknown argument: {args[0]}\n\n{USAGE}", file=sys.stderr)
        return 2
    stream = sys.stdin.buffer
    while True:
        line = stream.readline()
        if not line:
            return 0
        line = line.strip()
        if not line:
            continue
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":", 1)[1])
            while True:  # consume remaining headers
                h = stream.readline()
                if h in (b"\r\n", b"\n", b""):
                    break
            payload = stream.read(length)
        else:
            payload = line
        try:
            msg = json.loads(payload)
        except ValueError:
            continue
        try:
            resp = handle(msg)
        except Exception as e:  # one bad message must never kill the server
            resp = {"jsonrpc": "2.0", "id": msg.get("id") if isinstance(msg, dict) else None,
                    "error": {"code": -32603, "message": f"internal error: {type(e).__name__}: {e}"}}
        if resp is not None:
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()


if __name__ == "__main__":
    sys.exit(main())
