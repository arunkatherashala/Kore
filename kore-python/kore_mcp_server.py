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
import array
import csv
import hashlib
import json
import math
import os
import pickle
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


# Proof hashes are cached per file identity: a repeat inspect/query on an
# unchanged file (same inode, mtime_ns, size) must not re-hash the payload.
# That was ~12 ms of every call on a 10 MB file; cached it is microseconds.
_SHA_CACHE = {}


def _sha_key(p):
    try:
        st = os.stat(p)
        return (p, st.st_ino, st.st_mtime_ns, st.st_size)
    except OSError:
        return None


def _sha_store(key, digest):
    if key is not None:
        if len(_SHA_CACHE) >= 128:
            _SHA_CACHE.clear()
        _SHA_CACHE[key] = digest
    return digest


def sha256_file(p):
    key = _sha_key(p)
    if key is not None and key in _SHA_CACHE:
        return _SHA_CACHE[key]
    size = key[3] if key is not None else 0
    if size >= (1 << 20):
        # mmap: hashlib hashes the mapping in place, no read copies
        # (~5% on a 14 MB file; the hash itself is the floor).
        import mmap
        with open(p, "rb") as f:
            with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as mm:
                digest = hashlib.sha256(mm).hexdigest()
    else:
        with open(p, "rb") as f:
            if hasattr(hashlib, "file_digest"):  # C loop, no Python chunk copies
                digest = hashlib.file_digest(f, "sha256").hexdigest()
            else:
                h = hashlib.sha256()
                for chunk in iter(lambda: f.read(1 << 20), b""):
                    h.update(chunk)
                digest = h.hexdigest()
    return _sha_store(key, digest)


def sha256_bytes(p, data):
    """Proof SHA of bytes already read for decoding: one file read serves
    both, instead of the hash thread and the decoder each reading the
    whole file and contending for the same cores. Cached by identity."""
    key = _sha_key(p)
    if key is not None and key in _SHA_CACHE:
        return _SHA_CACHE[key]
    return _sha_store(key, hashlib.sha256(data).hexdigest())


class _ShaAsync:
    """Whole-file proof SHA-256 on a side thread (hashlib releases the
    GIL), started before decode so a cold call overlaps hashing with
    decoding instead of paying both in series. result() re-raises any
    hashing error in the calling thread — proof stays loud, never faked."""

    def __init__(self, p, data=None):
        import threading
        self._box = {}

        def run():
            try:
                self._box["digest"] = (sha256_bytes(p, data) if data is not None
                                       else sha256_file(p))
            except BaseException as e:  # re-raised by result()
                self._box["error"] = e

        self._thread = threading.Thread(target=run, daemon=True)
        self._thread.start()

    def result(self):
        self._thread.join()
        if "error" in self._box:
            raise self._box["error"]
        return self._box["digest"]


def canonical_hash(obj):
    return hashlib.sha256(
        json.dumps(obj, sort_keys=True, default=str, separators=(",", ":")).encode()
    ).hexdigest()


def column_hash(values):
    """SHA-256 of a column's values, representation-independent.

    Numeric columns hash their raw little-endian array bytes (the old
    repr-per-value JSON cost ~440 ms per 1M floats; this is ~10 ms).
    A list of ints/floats hashes identically to the equivalent array, so
    KORE-vs-Parquet comparisons still match. Other columns (str/bool/nulls)
    hash a protocol-5 pickle of the list. Empty hashes the same either way.
    """
    h = hashlib.sha256(b"kore-col-v2\0")
    if isinstance(values, array.array):
        if len(values):
            a = values
            if sys.byteorder == "big":
                a = array.array(values.typecode, values)
                a.byteswap()
            h.update(b"array:" + values.typecode.encode() + b"\0")
            h.update(a)  # buffer protocol: no 8 MB tobytes() copy
        return h.hexdigest()
    vals = values if isinstance(values, list) else list(values)
    if not vals:
        return h.hexdigest()
    first = next((v for v in vals if v is not None), None)
    if isinstance(first, (int, float)) and not isinstance(first, bool):
        try:
            # array() itself rejects None/str; ints only ever hash as 'q'
            # (never lossy 'd'), floats as 'd' — matching the array path.
            code = "q" if isinstance(first, int) else "d"
            h.update(b"array:" + code.encode() + b"\0")
            h.update(array.array(code, vals).tobytes()
                     if sys.byteorder == "little" else
                     _swapped(code, vals))
            return h.hexdigest()
        except (OverflowError, TypeError):
            pass  # out-of-range ints: fall through to pickle
    h.update(b"pickle\0")
    h.update(pickle.dumps(vals, protocol=5))
    return h.hexdigest()


def _swapped(code, vals):
    a = array.array(code, vals)
    a.byteswap()
    return a.tobytes()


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


# Decoded-column cache: an MCP server is long-lived and an agent asks
# several questions about the same file. Re-decoding 1M rows per question
# was most of query/verify cost; an unchanged file (same inode, mtime_ns,
# size — the same identity the SHA cache trusts) decodes once.
# KORE_MCP_CACHE_MB=0 disables; default cap 512 MB approx, oldest evicted.
# kore_benchmark deliberately bypasses this (it measures real reads).
_DECODE_CACHE = {}
_DECODE_CACHE_BYTES = 0


def _block_bytes(block):
    total = 0
    for c in block.columns:
        d = c.data
        if isinstance(d, array.array):
            total += len(d) * d.itemsize
        elif isinstance(d, list):
            total += len(d) * 64  # pointer + object, approx
        else:
            total += len(d) * 8
    return total


def _decode_cache_cap():
    try:
        return int(os.environ.get("KORE_MCP_CACHE_MB", "512")) << 20
    except ValueError:
        return 512 << 20


def _decode_key(path, columns=None):
    try:
        st = os.stat(path)
    except OSError:
        return None
    return (path, st.st_ino, st.st_mtime_ns, st.st_size,
            tuple(columns) if columns else None)


def _decode_cached(path, columns=None):
    if _decode_cache_cap() <= 0:
        return None
    key = _decode_key(path, columns)
    hit = _DECODE_CACHE.get(key) if key is not None else None
    return hit[0] if hit is not None else None


def _decode_store(path, columns, block):
    global _DECODE_CACHE_BYTES
    cap = _decode_cache_cap()
    if cap <= 0:
        return block
    key = _decode_key(path, columns)
    if key is None or key in _DECODE_CACHE:
        return block
    size = _block_bytes(block)
    if size <= cap:
        while _DECODE_CACHE and _DECODE_CACHE_BYTES + size > cap:
            old_key = next(iter(_DECODE_CACHE))
            _DECODE_CACHE_BYTES -= _DECODE_CACHE.pop(old_key)[1]
        _DECODE_CACHE[key] = (block, size)
        _DECODE_CACHE_BYTES += size
    return block


def read_block_cached(path, columns=None):
    if _decode_cache_cap() <= 0:
        return read_block(path, columns=columns)
    hit = _decode_cached(path, columns)
    if hit is not None:
        return hit
    return _decode_store(path, columns, read_block(path, columns=columns))


def _kore3_bytes(p):
    """Whole-file bytes when `p` is a kore-3 envelope, else None. Cold
    query/verify read the file ONCE: the same bytes feed the proof SHA
    (side thread) and the decoder, instead of each reading it whole."""
    if p.endswith(".hkore"):
        return None
    try:
        header = parse_header(p)
    except ValueError:
        return None  # generic path raises the precise error
    if header is None or header["layout"] != "kore-3":
        return None
    with open(p, "rb") as f:
        return f.read()


def block_columns(block):
    # No list() copy: numeric columns arrive as array('q'/'d') and every
    # consumer (aggregate/hash/index) is faster on the array than on a
    # 1M-element Python list copy. Callers must not mutate the result.
    return {c.name: c.data for c in block.columns}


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
        file_bytes = os.fstat(f.fileno()).st_size
        if offset <= 0 or offset > MAX_HEADER_BYTES or offset > file_bytes:
            raise ValueError(f"corrupt KORE2 header offset: {offset}")
        f.seek(0)
        raw = f.read(offset)
        payload_magic = f.read(6)
    # A kore-3 payload must carry exactly one known '# Layout:' line; a missing,
    # damaged or unknown layout is a loud error, never a header-only guess that
    # could hide dropped columns. Legacy/hkore envelopes (no Layout) stay valid.
    kore._check_envelope_layout(raw[24:], payload_magic)
    text = raw.decode("utf-8", "replace")
    escaped = "# HeaderEscape: 1" in text
    def _name(token):
        if escaped:
            return re.sub(r"\\x([0-9a-fA-F]{2})", lambda m: chr(int(m.group(1), 16)), token)
        return token
    info = {"layout": None, "rows": None, "columns": [], "preview_rows": 0, "column_stats": {}}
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
        elif s.startswith("# ColumnStats:"):
            # opt-in writer stats: counts only, never values (declared, not proven)
            m = re.match(r"# ColumnStats: (\S+) nulls=(\d+) distinct=(\d+)$", s)
            if m:
                info["column_stats"][_name(m.group(1))] = {
                    "nulls": int(m.group(2)), "distinct": int(m.group(3))}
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
    info["file_bytes"] = file_bytes
    if info["rows"] is None or not info["columns"]:
        raise ValueError("corrupt KORE2 header: missing rows/schema")
    return info


def kore_inspect(path):
    p = safe_path(path)
    # Proof SHA is the floor (~17 ms on 14 MB); start it before the
    # header parse so the two overlap instead of adding in series.
    # Same whole-file SHA-256 — chunk/tree hashing would change the
    # proof semantics, so it is not done.
    sha = _ShaAsync(p)
    header = parse_header(p)
    if header is None:
        raise ValueError("not a KORE2-header file (.kore/.hkore); refusing to guess")
    size = header["file_bytes"]
    leak = header["preview_rows"] != 0
    result = {
        "file": os.path.basename(p), "size_bytes": size,
        "layout": header["layout"], "rows": header["rows"],
        "columns": header["columns"], "column_count": len(header["columns"]),
        "header_bytes": header["header_bytes"],
        "preview_leak": leak, "preview_rows_in_header": header["preview_rows"],
        "rows_returned": 0,
        "token_estimate_header_only": max(1, header["header_bytes"] // 4),
        "proof": {"file_sha256": sha.result(), "method": "header-only, payload not read for values"},
        "note": "rows/schema are as declared in the header; kore_verify proves them against the payload",
    }
    if header.get("column_stats"):
        result["column_stats"] = header["column_stats"]
        result["column_stats_source"] = "header-declared (opt-in writer stats); kore_verify proves the payload"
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


_NP = False  # False=untried, None=absent, module=ready


def _numpy():
    global _NP
    if _NP is False:
        try:
            import numpy
            _NP = numpy
        except ImportError:
            _NP = None
    return _NP


_NP_DTYPES = {"b": "int8", "B": "uint8", "h": "int16", "H": "uint16",
              "i": "int32", "I": "uint32", "l": "int64", "L": "uint64",
              "q": "int64", "Q": "uint64", "f": "float32", "d": "float64"}


def _np_view(values):
    """Zero-copy numpy view of an array column, or None."""
    np = _numpy()
    if np is None or not isinstance(values, array.array):
        return None
    dtype = _NP_DTYPES.get(values.typecode)
    if dtype is None:
        return None
    return np.frombuffer(values, dtype=dtype)


def _aggregate_np(a, values):
    """Vectorized aggregates. Exactness guards: float sum accumulates in
    numpy longdouble (80-bit, 64-bit mantissa) where the platform has it
    — pairwise f64 loses cancellation cases, longdouble does not at any
    realistic row count — else Python's compensated sum; int sum uses
    numpy only when the total provably fits int64; NaN min/max fall back
    to Python order semantics. Distinct: np.unique counts NaN once and
    -0.0 == 0.0, matching the set path. Large columns run distinct/min/max
    and the sum on two threads (numpy releases the GIL for both): the
    sort and the longdouble sum are independent passes over the column."""
    np = _numpy()
    n = len(a)
    if not n:
        return {"count": 0, "nulls": 0, "distinct": 0}

    def distinct_minmax():
        # Sorted columns (ids, timestamps, amounts) are common: a monotonic
        # scan (~0.3 ms/1M) + diff count replaces np.unique's sort (~18 ms),
        # and endpoints are min/max. Direction from endpoints so random data
        # pays one failed scan (~0.3 ms) before the unique fallback. NaN
        # comparisons are False, so NaN columns always take the fallback.
        if n >= 8192:
            if a[0] <= a[-1] and bool((a[1:] >= a[:-1]).all()):
                return 1 + int(np.count_nonzero(a[1:] != a[:-1])), a[0], a[-1]
            if a[0] > a[-1] and bool((a[1:] <= a[:-1]).all()):
                return 1 + int(np.count_nonzero(a[1:] != a[:-1])), a[-1], a[0]
        # Unsorted large column: the native hash distinct (fx-hash table,
        # ~12 ms/1M random f64 measured) beats np.unique's sort (~20 ms).
        # Same semantics: NaN once, -0.0 == 0.0, Python NaN min/max order.
        if n >= 262144 and a.dtype.kind in "fi" and a.itemsize == 8 \
                and a.flags.c_contiguous:
            native = _native_distinct_minmax_ptr(
                a.ctypes.data, n, a.dtype.kind == "f")
            if native is not None:
                return native
        uniq = np.unique(a)  # sorted: endpoints are min/max for free
        if a.dtype.kind == "f" and np.isnan(uniq[-1]):
            return int(len(uniq)), float(min(values)), float(max(values))
        return int(len(uniq)), uniq[0], uniq[-1]

    def total_sum(lo=None, hi=None):
        if a.dtype.kind == "f":
            if np.finfo(np.longdouble).nmant > np.finfo(np.float64).nmant:
                return float(a.sum(dtype=np.longdouble))
            return float(sum(values))
        if lo is not None and n * max(abs(int(lo)), abs(int(hi))) >= 2**63:
            return sum(values)  # exact Python sum, int64 would overflow
        if lo is None:
            # parallel path: bound the total by the column extremes first
            bound = max(abs(int(a.min())), abs(int(a.max())))
            if n * bound >= 2**63:
                return sum(values)
        return int(a.sum(dtype="int64"))

    if n >= 262144 and (os.cpu_count() or 1) > 1:
        from concurrent.futures import ThreadPoolExecutor
        with ThreadPoolExecutor(max_workers=2) as ex:
            f_distinct = ex.submit(distinct_minmax)
            f_total = ex.submit(total_sum)
            distinct, lo, hi = f_distinct.result()
            total = f_total.result()
    else:
        distinct, lo, hi = distinct_minmax()
        total = total_sum(lo, hi)
    if a.dtype.kind == "f":
        lo, hi = float(lo), float(hi)
    else:
        lo, hi = int(lo), int(hi)
    return {"count": n, "nulls": 0, "distinct": distinct,
            "sum": total, "avg": total / n, "min": lo, "max": hi}


def _native_distinct_minmax_ptr(ptr, n, is_float):
    if n < 262144:
        return None
    try:
        lib = kore._table_lib()
        if lib is None:
            return None
        fn = lib.kore_aggregate_f64 if is_float else lib.kore_aggregate_i64
    except Exception:
        return None
    import ctypes as ct
    distinct = ct.c_uint64(0)
    if is_float:
        lo, hi = ct.c_double(0), ct.c_double(0)
        fn.argtypes = [ct.c_void_p, ct.c_uint64, ct.POINTER(ct.c_uint64),
                       ct.POINTER(ct.c_double), ct.POINTER(ct.c_double)]
    else:
        lo, hi = ct.c_longlong(0), ct.c_longlong(0)
        fn.argtypes = [ct.c_void_p, ct.c_uint64, ct.POINTER(ct.c_uint64),
                       ct.POINTER(ct.c_longlong), ct.POINTER(ct.c_longlong)]
    fn.restype = ct.c_int
    if fn(ptr, n, ct.byref(distinct), ct.byref(lo), ct.byref(hi)) != 0:
        return None
    return int(distinct.value), lo.value, hi.value


def _native_distinct_minmax_array(values):
    if len(values) < 262144 or values.typecode not in "qd":
        return None
    return _native_distinct_minmax_ptr(
        values.buffer_info()[0], len(values), values.typecode == "d")


def _aggregate(values):
    """Aggregates without repr() or intermediate lists.

    Numeric array columns (the common case) use C builtins directly.
    Distinct is by value equality (NaN counts once via a sentinel;
    -0.0 and 0.0 are one distinct value). No string min/max: those are
    row values and would leak without allow_rows.
    """
    if isinstance(values, array.array) and values.typecode in "bBhHiIlLqQfd":
        if len(values) >= 8192:
            a = _np_view(values)
            if a is not None:
                return _aggregate_np(a, values)
            if values.typecode in "qd" and len(values) >= 262144:
                # No numpy: native distinct/min/max beats a Python set
                # by a wide margin. (With numpy present _aggregate_np
                # also prefers native for unsorted columns.)
                native = _native_distinct_minmax_array(values)
                if native is not None:
                    distinct, lo, hi = native
                    if values.typecode == "d":
                        total = math.fsum(values)
                    else:
                        total = sum(values)
                    return {"count": len(values), "nulls": 0,
                            "distinct": distinct, "sum": total,
                            "avg": total / len(values),
                            "min": lo, "max": hi}
        n = len(values)
        agg = {"count": n, "nulls": 0, "distinct": len(set(values))}
        if n:
            total = sum(values)
            agg.update({"sum": total, "avg": total / n,
                        "min": min(values), "max": max(values)})
        return agg
    if isinstance(values, list):
        # C builtins beat a Python loop ~10x on 1M strings. Columns are
        # homogeneous; a heterogeneous list raises in sum/min/max and
        # falls through to the exact single-pass below.
        try:
            nulls = values.count(None)
            vals = values if not nulls else [v for v in values if v is not None]
            agg = {"count": len(values), "nulls": nulls,
                   "distinct": len(set(vals))}
            if vals and isinstance(vals[0], (int, float)) \
                    and not isinstance(vals[0], bool):
                total = sum(vals)
                if isinstance(total, float) and math.isnan(total):
                    # set() counts each NaN object separately; NaN is one value
                    agg["distinct"] = len(
                        {"NaN" if isinstance(v, float) and math.isnan(v) else v
                         for v in vals})
                agg.update({"sum": total, "avg": total / len(vals),
                            "min": min(vals), "max": max(vals)})
            return agg
        except TypeError:
            pass
    count = nulls = num_count = 0
    total = 0
    lo = hi = None
    all_numeric = True
    seen = set()
    for v in values:
        count += 1
        if v is None:
            nulls += 1
            continue
        try:
            seen.add("NaN" if isinstance(v, float) and math.isnan(v) else v)
        except TypeError:  # unhashable (ARRAY/STRUCT values)
            seen.add(repr(v))
        if isinstance(v, (int, float)) and not isinstance(v, bool):
            num_count += 1
            total += v
            if lo is None or v < lo:
                lo = v
            if hi is None or v > hi:
                hi = v
        else:
            all_numeric = False
    agg = {"count": count, "nulls": nulls, "distinct": len(seen)}
    if num_count and all_numeric:
        agg.update({"sum": total, "avg": total / num_count, "min": lo, "max": hi})
    return agg


def _np_mask(col, op, val):
    """Boolean numpy mask for a numeric comparison filter, or None to
    fall back to the exact Python path (strings, nulls, contains...)."""
    if op not in ("eq", "ne", "gt", "ge", "lt", "le"):
        return None
    if isinstance(val, bool) or not isinstance(val, (int, float)):
        return None
    a = _np_view(col)
    if a is None:
        return None
    if a.dtype.kind in "iu" and isinstance(val, float) and not val.is_integer():
        return None  # int column vs fractional value: Python semantics differ
    return {"eq": a == val, "ne": a != val, "gt": a > val,
            "ge": a >= val, "lt": a < val, "le": a <= val}[op]


def _sorted_span(col, op, val):
    """(lo, hi) match span when `col` is an ascending numeric array and
    the filter is a range/equality comparison, else None. Exact: the
    monotonic scan proves ascending (NaN anywhere fails it), and
    searchsorted boundaries are the comparison semantics, -0.0 == 0.0
    included. `ne` is two spans, so it keeps the mask path."""
    if op not in ("eq", "gt", "ge", "lt", "le"):
        return None
    if isinstance(val, bool) or not isinstance(val, (int, float)):
        return None
    if isinstance(val, float) and math.isnan(val):
        return None
    a = _np_view(col)
    if a is None or not len(a):
        return None
    # searchsorted casts the bound to the column dtype: a bound that
    # cannot be represented exactly would shift the span. Those keep
    # the mask path, which compares in Python semantics.
    if a.dtype.kind == "f" and isinstance(val, int) and abs(val) > 2**53:
        return None
    if a.dtype.kind in "iu" and isinstance(val, int) and not -(2**63) <= val < 2**64:
        return None
    if a.dtype.kind in "iu" and isinstance(val, float) and abs(val) > 2**63:
        return None
    if a.dtype.kind in "iu" and isinstance(val, float) and not val.is_integer():
        # fractional bound on an int column: searchsorted still exact
        # for gt/ge/lt/le, but eq can never match
        if op == "eq":
            return (0, 0) if bool((a[1:] >= a[:-1]).all()) else None
    if not bool((a[1:] >= a[:-1]).all()):
        return None
    np = _numpy()
    left = int(np.searchsorted(a, val, side="left"))
    right = int(np.searchsorted(a, val, side="right"))
    return {"eq": (left, right), "gt": (right, len(a)), "ge": (left, len(a)),
            "lt": (0, left), "le": (0, right)}[op]


def _codes_aggregate(codes, n, dict_size=None):
    """count/nulls/distinct from dictionary codes (0 = null) — the exact
    string aggregate, without one Python str per row."""
    if n >= 8192 and isinstance(codes, array.array):
        a = _np_view(codes)
        if a is not None:
            np = _numpy()
            if dict_size is not None and dict_size <= 4_000_000:
                # bincount beats unique ~3x and validates the code range
                counts = np.bincount(a.astype("int64", copy=False)
                                      if a.dtype.kind == "i" else a,
                                      minlength=dict_size + 1)
                if len(counts) > dict_size + 1:
                    raise ValueError("dictionary code out of range")
                nulls = int(counts[0]) if len(counts) else 0
                return {"count": n, "nulls": nulls,
                        "distinct": int(np.count_nonzero(counts)) - (1 if nulls else 0)}
            uniq = np.unique(a)
            nulls = int((a == 0).sum()) if len(uniq) and uniq[0] == 0 else 0
            return {"count": n, "nulls": nulls,
                    "distinct": int(len(uniq)) - (1 if nulls else 0)}
    nulls = codes.count(0) if hasattr(codes, "count") else sum(1 for c in codes if c == 0)
    return {"count": n, "nulls": nulls,
            "distinct": len(set(codes)) - (1 if nulls else 0)}


def _string_aggregates_fast(p, want, data=None):
    """(rows, aggregates) for an unfiltered string-only query on a kore-3
    file, computed from dictionary codes — native dictify when the Rust
    library is present, else the pure-Python dictionary transforms.
    Materializing 1M Python strings was the whole name-query cost
    (native ~190 ms, pure ~137 ms); codes are ~10x less work. None when
    any column is not dictionary-encoded (generic path then runs).
    Corruption raises, exactly like the generic decoder."""
    header = parse_header(p)
    if header is None or header["layout"] != "kore-3":
        return None
    types = {c["name"]: c["type"] for c in header["columns"]}
    if any(types.get(c) not in ("STR", "STR_DICT") for c in want):
        return None
    if data is None:
        with open(p, "rb") as f:
            data = f.read()
    split = kore._k3_split(data)
    if split is None:
        return None
    payload = split[1]
    nrows, entries = kore._k3_directory(payload)
    if header["rows"] != nrows:
        raise ValueError("header rows disagree with payload (corrupt or edited file)")
    by_name = {e[0]: e for e in entries}
    if any(c not in by_name for c in want):
        return None
    # Pure codes first: measured on 1M rows, reading the on-disk
    # dictionary codes directly (~24 ms) beats asking Rust to dictify
    # materialized strings (~96 ms), which beats materializing in
    # Python (~137 ms). Native dictify is the fallback for plain
    # (non-dictionary) string transforms.
    aggregates = {}
    for c in want:
        got = kore._k3_string_codes(payload, by_name[c], nrows)
        if got is None:
            break
        aggregates[c] = _codes_aggregate(got[0], nrows, got[1])
    else:
        return nrows, aggregates
    if os.environ.get("KORE_K3_READER") != "python":
        lib = kore._table_lib()
        if lib is not None:
            r = kore._table_read_cols(lib, payload, list(want), True)
            if r is not None and all(kind == "dict32" for _, kind, *_ in r[1]):
                return nrows, {name: _codes_aggregate(codes, nrows, len(extra[0]) - 1)
                               for name, kind, codes, _valid, extra in r[1]}
    return None


# Unfiltered aggregates are a pure function of file identity + columns;
# an agent re-asking the same question should not re-decode. Same
# identity rule as the SHA/decode caches. Bounded, oldest evicted.
_AGG_CACHE = {}


def _agg_cache_key(p, want):
    try:
        st = os.stat(p)
    except OSError:
        return None
    return (p, st.st_ino, st.st_mtime_ns, st.st_size, tuple(want))


def kore_query(path, columns, filter=None, allow_rows=False, limit=20,
               trust_header_stats=False):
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
    sha = None  # started once the cold/warm path is known (see below)
    if trust_header_stats and not filter and not allow_rows:
        # Explicit opt-in only: answer count/nulls/distinct from the
        # writer's header stats without decoding. Default is False —
        # header stats are declared, not proven, and a lying header must
        # never silently become an answer. Proof says exactly that.
        header = parse_header(p)
        stats = header.get("column_stats") if header else None
        if stats and all(c in stats for c in want):
            aggregates = {c: {"count": header["rows"],
                              "nulls": stats[c]["nulls"],
                              "distinct": stats[c]["distinct"]} for c in want}
            result = {"file": os.path.basename(p), "rows_scanned": header["rows"],
                      "rows_matched": header["rows"], "columns_read": [],
                      "aggregates": aggregates, "rows_returned": 0,
                      "aggregates_source": "header-declared (trust_header_stats=true); "
                                           "payload not decoded, kore_verify proves it"}
            result["proof"] = {
                "file_sha256": _ShaAsync(p).result(),
                "result_sha256": canonical_hash({k: result[k] for k in
                                                 ("rows_scanned", "rows_matched", "aggregates")}),
                "columns_not_read": "all (header stats trusted by caller)"}
            audit("kore_query", p, 0)
            return result
    agg_key = _agg_cache_key(p, want) if not filter and not allow_rows else None
    if agg_key is not None and agg_key in _AGG_CACHE:
        sha = _ShaAsync(p)
        n, aggregates = _AGG_CACHE[agg_key]
        aggregates = {c: dict(a) for c, a in aggregates.items()}
        result = {"file": os.path.basename(p), "rows_scanned": n, "rows_matched": n,
                  "columns_read": read_cols, "aggregates": aggregates, "rows_returned": 0}
        result["proof"] = {
            "file_sha256": sha.result(),
            "result_sha256": canonical_hash({k: result[k] for k in
                                             ("rows_scanned", "rows_matched", "aggregates")}),
            "columns_not_read": "all others (projection)"}
        audit("kore_query", p, 0)
        return result
    # Cold path: read a kore-3 file once; the same bytes feed the proof
    # SHA (side thread) and the decoder. Two whole-file reads (hash +
    # decode) contended for the same cores and cost more than either.
    data_bytes = None if _decode_cached(p, read_cols) is not None else _kore3_bytes(p)
    sha = _ShaAsync(p, data_bytes)
    if agg_key is not None:
        fast = _string_aggregates_fast(p, want, data_bytes)
        if fast is not None:
            n, aggregates = fast
            if len(_AGG_CACHE) >= 128:
                _AGG_CACHE.clear()
            _AGG_CACHE[agg_key] = (n, {c: dict(a) for c, a in aggregates.items()})
            result = {"file": os.path.basename(p), "rows_scanned": n, "rows_matched": n,
                      "columns_read": read_cols, "aggregates": aggregates, "rows_returned": 0}
            result["proof"] = {
                "file_sha256": sha.result(),
                "result_sha256": canonical_hash({k: result[k] for k in
                                                 ("rows_scanned", "rows_matched", "aggregates")}),
                "columns_not_read": "all others (projection)"}
            audit("kore_query", p, 0)
            return result
    if data_bytes is not None and not kore.KoreFFI.is_available():
        block = _decode_store(p, read_cols,
                              kore.kore3_read_bytes(data_bytes, read_cols))
    else:
        # Native library present: its mmap reader is zero-copy and
        # faster than decoding the in-memory bytes; the bytes are
        # still used for the proof SHA and string aggregates.
        block = read_block_cached(p, columns=read_cols)
    data = block_columns(block)
    missing = [c for c in read_cols if c not in data]
    if missing:
        raise ValueError(f"unknown columns: {missing}")
    n = block.num_rows
    if filter:
        fn, col, val = _OPS[filter["op"]], data[filter["column"]], filter.get("value")
        span = _sorted_span(col, filter["op"], val) if n >= 8192 else None
        if span is not None:
            # Ascending filter column (ids/timestamps): the match set is
            # one contiguous span. Aggregate slice views in place — no
            # boolean mask, no gathered copy of every wanted column.
            lo_i, hi_i = span
            matched = hi_i - lo_i
            aggregates = {}
            for c in want:
                a = _np_view(data[c]) if isinstance(data[c], array.array) else None
                aggregates[c] = (_aggregate_np(a[lo_i:hi_i], a[lo_i:hi_i])
                                 if a is not None else
                                 _aggregate(data[c][lo_i:hi_i]))
            idx = range(lo_i, hi_i)
            result = {
                "file": os.path.basename(p), "rows_scanned": n,
                "rows_matched": matched, "columns_read": read_cols,
                "aggregates": aggregates, "rows_returned": 0,
            }
            if allow_rows:
                cap = max(0, min(int(limit), MAX_ROWS_RETURN))
                rows = [{c: data[c][i] for c in want} for i in idx[:cap]]
                result["rows"] = rows
                result["rows_returned"] = len(rows)
                if matched > cap:
                    result["rows_truncated_to"] = cap
            result["proof"] = {
                "file_sha256": sha.result(),
                "result_sha256": canonical_hash({k: result[k] for k in
                                                 ("rows_scanned", "rows_matched", "aggregates")}),
                "columns_not_read": "all others (projection)",
            }
            audit("kore_query", p, result["rows_returned"])
            return result
        mask = _np_mask(col, filter["op"], val) if n >= 8192 else None
        if mask is not None and all(isinstance(data[c], array.array) for c in want):
            # Vectorized: mask + gathered aggregates, no 1M Python index list.
            matched = int(mask.sum())
            aggregates = {}
            for c in want:
                a = _np_view(data[c])
                aggregates[c] = (_aggregate_np(a[mask], a[mask])
                                 if a is not None else
                                 _aggregate(data[c][i] for i in _numpy().flatnonzero(mask)))
            idx = _numpy().flatnonzero(mask) if allow_rows else None
        else:
            idx = [i for i, v in enumerate(col) if fn(v, val)]
            matched = len(idx)
            aggregates = {c: _aggregate(data[c][i] for i in idx) for c in want}
    else:
        # No filter: aggregate the column in place. Building list(range(n))
        # plus a gathered copy per column was most of the old query cost.
        idx = None
        matched = n
        aggregates = {c: _aggregate(data[c]) for c in want}
        if agg_key is not None:
            if len(_AGG_CACHE) >= 128:
                _AGG_CACHE.clear()
            _AGG_CACHE[agg_key] = (n, {c: dict(a) for c, a in aggregates.items()})
    result = {
        "file": os.path.basename(p), "rows_scanned": n, "rows_matched": matched,
        "columns_read": read_cols, "aggregates": aggregates, "rows_returned": 0,
    }
    if allow_rows:
        cap = max(0, min(int(limit), MAX_ROWS_RETURN))
        take = idx[:cap] if idx is not None else range(min(cap, n))
        rows = [{c: data[c][i] for c in want} for i in take]
        result["rows"] = rows
        result["rows_returned"] = len(rows)
        if matched > cap:
            result["rows_truncated_to"] = cap
    result["proof"] = {
        "file_sha256": sha.result(),
        "result_sha256": canonical_hash({k: result[k] for k in
                                         ("rows_scanned", "rows_matched", "aggregates")}),
        "columns_not_read": "all others (projection)",
    }
    audit("kore_query", p, result["rows_returned"])
    return result


# ---------------------------------------------------------------- verify
def _dict_column_hash(codes, words):
    """Canonical SHA-256 of a dictionary-encoded string column, from
    codes + dictionary without materializing one Python str per row
    (the pickle-of-list hash cost ~57 ms per 1M rows; this is ~5 ms).
    Canonical: distinct words sorted, codes remapped to that order, so
    the same values hash identically whatever dictionary order the
    writer chose (migrate before/after compares equal). Null is code 0.
    Length-prefixed UTF-8 words, then little-endian u32 codes."""
    # Large dictionary: sort the UTF-8 bytes with numpy instead of
    # Python strings. UTF-8 byte order is codepoint order, so the
    # distinct order — and therefore the hash value — is identical;
    # np.unique also returns the code remap (inverse) for free, where
    # the Python path pays sorted() + an index dict + a lut loop
    # (~46 ms at 50k words, this is ~36 ms). Guards: a NUL byte would
    # be conflated with numpy's fixed-width padding, and very long
    # words would blow up the padded array — both keep the exact
    # Python path below.
    np = _numpy() if len(words) >= 1024 else None
    if np is not None:
        enc = list(map(str.encode, words[1:]))
        if enc and max(map(len, enc)) <= 128 and b"\x00" not in b"".join(enc):
            uniq, inv = np.unique(np.asarray(enc), return_inverse=True)
            distinct_b = uniq.tolist()
            lut_np = np.empty(len(words), dtype="uint32")
            lut_np[0] = 0
            lut_np[1:] = inv.astype("uint32") + 1
            h = hashlib.sha256(b"kore-col-v3\0str-dict\0")
            lengths = array.array("I", map(len, distinct_b))
            if sys.byteorder == "big":
                lengths.byteswap()
            h.update(lengths)
            h.update(b"".join(distinct_b))
            a = _np_view(codes) if isinstance(codes, array.array) else None
            if a is not None and len(codes) >= 8192:
                remapped = lut_np[a.astype("int64", copy=False)
                                  if a.dtype.kind == "i" else a]
                h.update(remapped.astype("<u4", copy=False))
                return h.hexdigest(), len(a) - int(np.count_nonzero(a))
            lut = array.array("I", lut_np.tolist())
            remapped = array.array("I", map(lut.__getitem__, codes))
            if sys.byteorder == "big":
                remapped.byteswap()
            h.update(remapped)
            nulls = codes.count(0) if hasattr(codes, "count") \
                else sum(1 for c in codes if c == 0)
            return h.hexdigest(), nulls
    distinct = sorted({w for w in words[1:]})
    index = {w: i + 1 for i, w in enumerate(distinct)}
    lut = array.array("I", [0] + [index[w] for w in words[1:]])
    h = hashlib.sha256(b"kore-col-v3\0str-dict\0")
    # Lengths array + one joined blob: a per-word encode/update loop
    # over a 50k dictionary cost ~17 ms, this is ~4 ms. Lengths are
    # byte lengths, so word boundaries stay unambiguous.
    joined = "".join(distinct)
    if joined.isascii():
        lengths = array.array("I", map(len, distinct))
        blob = joined.encode("ascii")
    else:
        enc = list(map(str.encode, distinct))
        lengths = array.array("I", map(len, enc))
        blob = b"".join(enc)
    if sys.byteorder == "big":
        lengths.byteswap()
    h.update(lengths)
    h.update(blob)
    a = _np_view(codes) if isinstance(codes, array.array) else None
    if a is not None and len(codes) >= 8192:
        remapped = _numpy().asarray(lut, dtype="uint32")[a.astype("int64", copy=False)
                                                        if a.dtype.kind == "i" else a]
        h.update(remapped.astype("<u4", copy=False))
        nulls = len(a) - int(_numpy().count_nonzero(a))
    else:
        remapped = array.array("I", map(lut.__getitem__, codes))
        if sys.byteorder == "big":
            remapped.byteswap()
        h.update(remapped)
        nulls = codes.count(0) if hasattr(codes, "count") else sum(1 for c in codes if c == 0)
    return h.hexdigest(), nulls


def _verify_kore3(p, header, data_bytes):
    """Verify a kore-3 file column by column from one read of the bytes:
    dictionary string columns hash from codes (no per-row strings),
    other columns decode + hash, all in parallel. Same proof shape as
    the generic path; corruption raises and the caller reports it loud.
    Returns (rows, columns_info, errors)."""
    split = kore._k3_split(data_bytes)
    if split is None:
        return None
    payload = split[1]
    nrows, entries = kore._k3_directory(payload)
    errors = []
    if header and header["rows"] is not None and header["rows"] != nrows:
        errors.append(f"header rows {header['rows']} != payload rows {nrows}")
    header_types = {c["name"]: c["type"] for c in header["columns"]} if header else {}

    def one(entry):
        name, dtype = entry[0], entry[1]
        got = kore._k3_string_codes(payload, entry, nrows, with_words=True)
        if got is not None:
            codes, words = got
            digest, nulls = _dict_column_hash(codes, words)
            return name, {"type": header_types.get(name, "STR"),
                          "sha256": digest, "nulls": nulls}
        col = kore._k3_decode_column(payload, entry, nrows)
        values = col.data
        nulls = 0 if isinstance(values, array.array) \
            else values.count(None) if isinstance(values, list) \
            else sum(1 for v in values if v is None)
        return name, {"type": header_types.get(
                          name, getattr(col.dtype, "name", "unknown")),
                      "sha256": column_hash(values), "nulls": nulls}

    if nrows >= 8192 and len(entries) > 1:
        from concurrent.futures import ThreadPoolExecutor
        with ThreadPoolExecutor(max_workers=min(len(entries),
                                                os.cpu_count() or 2)) as ex:
            columns_info = dict(ex.map(one, entries))
    else:
        columns_info = dict(map(one, entries))
    return nrows, columns_info, errors


# Verify is a pure function of file identity (same rule as the SHA and
# decode caches): a repeat verify of an unchanged file returns the
# cached proof instead of re-decoding and re-hashing every column.
_VERIFY_CACHE = {}


def kore_verify(path):
    p = safe_path(path)
    cache_key = _sha_key(p)
    if cache_key is not None and cache_key in _VERIFY_CACHE:
        cached = _VERIFY_CACHE[cache_key]
        audit("kore_verify", p, 0)
        return {**cached, "errors": list(cached["errors"]),
                "columns": {k: dict(v) for k, v in cached["columns"].items()},
                "proof": dict(cached["proof"])}
    header = parse_header(p)
    data_bytes = _kore3_bytes(p)
    sha = _ShaAsync(p, data_bytes)  # proof hash overlaps decode + hashes
    if data_bytes is not None:
        try:
            verified = _verify_kore3(p, header, data_bytes)
        except Exception as e:  # loud, never silent
            return {"file": os.path.basename(p), "ok": False,
                    "errors": [f"{type(e).__name__}: {e}"],
                    "proof": {"file_sha256": sha.result()}}
        if verified is not None:
            nrows, columns_info, errors = verified
            result = {
                "file": os.path.basename(p), "ok": not errors, "errors": errors,
                "rows": nrows, "columns": columns_info,
                "preview_leak": bool(header and header["preview_rows"] != 0),
                "proof": {"file_sha256": sha.result(),
                          "method": "full decode + per-column hash "
                                    "(dictionary strings hashed from codes)"},
            }
            if cache_key is not None:
                if len(_VERIFY_CACHE) >= 128:
                    _VERIFY_CACHE.clear()
                _VERIFY_CACHE[cache_key] = result
            audit("kore_verify", p, 0)
            return result
    errors = []
    try:
        block = read_block_cached(p)
        data = block_columns(block)
    except Exception as e:  # loud, never silent
        return {"file": os.path.basename(p), "ok": False,
                "errors": [f"{type(e).__name__}: {e}"],
                "proof": {"file_sha256": sha.result()}}
    if header and header["rows"] is not None and header["rows"] != block.num_rows:
        errors.append(f"header rows {header['rows']} != payload rows {block.num_rows}")
    for name, values in data.items():
        if len(values) != block.num_rows:
            errors.append(f"column {name} length {len(values)} != rows {block.num_rows}")
    def _nulls(values):
        return 0 if isinstance(values, array.array) \
            else values.count(None) if isinstance(values, list) \
            else sum(1 for v in values if v is None)

    items = list(data.items())
    types = {c.name: getattr(c.dtype, "name", "unknown") for c in block.columns}
    if block.num_rows >= 8192:
        from concurrent.futures import ThreadPoolExecutor
        with ThreadPoolExecutor(max_workers=min(2 * len(items),
                                                os.cpu_count() or 2)) as ex:
            hash_f = {name: ex.submit(column_hash, v) for name, v in items}
            null_f = {name: ex.submit(_nulls, v) for name, v in items}
            columns_info = {name: {"type": types[name],
                                   "sha256": hash_f[name].result(),
                                   "nulls": null_f[name].result()}
                            for name, _ in items}
    else:
        columns_info = {name: {"type": types[name], "sha256": column_hash(v),
                               "nulls": _nulls(v)} for name, v in items}
    result = {
        "file": os.path.basename(p), "ok": not errors, "errors": errors,
        "rows": block.num_rows,
        "columns": columns_info,
        "preview_leak": bool(header and header["preview_rows"] != 0),
        "proof": {"file_sha256": sha.result(),
                  "method": "full decode + per-column hash"},
    }
    if cache_key is not None:
        if len(_VERIFY_CACHE) >= 128:
            _VERIFY_CACHE.clear()
        _VERIFY_CACHE[cache_key] = result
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


_CONVERT_EXTS = (".csv", ".tsv", ".json", ".jsonl", ".ndjson", ".parquet",
                 ".feather", ".arrow", ".ipc", ".orc", ".avro", ".xlsx",
                 ".kore", ".hkore")


def _ext(p):
    return os.path.splitext(p)[1].lower()


def _need(mod, fmt):
    try:
        import importlib
        return importlib.import_module(mod)
    except ImportError:
        raise ValueError(f"{fmt} needs the optional {mod} package: pip install {mod}")


def _rows_to_block(rows, fmt):
    if not rows or not all(isinstance(r, dict) for r in rows):
        raise ValueError(f"{fmt} must contain one object per row; refusing")
    names = list(dict.fromkeys(k for r in rows for k in r))  # union, no silent drop
    cols = {n: _typed_column(n, [r.get(n) for r in rows]) for n in names}
    return _block_from_columns(cols)


def _arrow_table_to_block(table, fmt):
    cols = {}
    for field in table.schema:
        t = str(field.type)
        base = t.split("[")[0].removeprefix("dictionary<values=").split(",")[0]
        if base not in ("bool", "int8", "int16", "int32", "int64", "uint8", "uint16",
                        "uint32", "uint64", "float", "double", "string", "large_string"):
            raise ValueError(
                f"column {field.name!r}: {fmt} type {t} cannot be stored exactly; "
                "refusing to stringify")
        cols[field.name] = _typed_column(field.name,
                                         table.column(field.name).to_pylist())
    return _block_from_columns(cols)


def _read_any(s):
    """Read any supported format into a block. Returns (block, warnings)."""
    ext, warnings = _ext(s), []
    if ext in (".csv", ".tsv"):
        with open(s, newline="", encoding="utf-8") as f:
            reader = csv.DictReader(f, delimiter="\t" if ext == ".tsv" else ",")
            names, rows = reader.fieldnames, list(reader)
        if not names or not any(names):
            raise ValueError("CSV has no header row; refusing to guess a schema")
        if len(set(names)) != len(names) or not all(names):
            raise ValueError(f"CSV header has duplicate/empty column names: {names}")
        if any(None in r or any(v is None for v in r.values()) for r in rows):
            raise ValueError("CSV has ragged rows (field count != header); refusing")
        if any(r[n] == "" for r in rows for n in names):
            warnings.append("csv/tsv: empty cells read as null "
                            "(the format cannot distinguish empty string from null)")
        return _block_from_columns(
            {n: _infer([r[n] for r in rows]) for n in names}), warnings
    if ext == ".json":
        with open(s, encoding="utf-8") as f:
            data = json.load(f)
        if isinstance(data, dict) and isinstance(data.get("rows"), list):
            data = data["rows"]
        return _rows_to_block(data if isinstance(data, list) else [], "JSON"), warnings
    if ext in (".jsonl", ".ndjson"):
        rows = [json.loads(l) for l in open(s, encoding="utf-8") if l.strip()]
        return _rows_to_block(rows, "JSONL"), warnings
    if ext == ".parquet":
        pq = _need("pyarrow.parquet", "parquet")
        return _arrow_table_to_block(pq.read_table(s), "Parquet"), warnings
    if ext in (".feather", ".arrow", ".ipc"):
        pa = _need("pyarrow", "feather/arrow")
        with pa.memory_map(s, "r") as src:
            try:
                table = pa.ipc.open_file(src).read_all()
            except pa.ArrowInvalid:
                src.seek(0)
                table = pa.ipc.open_stream(src).read_all()
        return _arrow_table_to_block(table, "Feather/Arrow"), warnings
    if ext == ".orc":
        orc = _need("pyarrow.orc", "orc")
        return _arrow_table_to_block(orc.read_table(s), "ORC"), warnings
    if ext == ".avro":
        fastavro = _need("fastavro", "avro")
        with open(s, "rb") as f:
            rows = list(fastavro.reader(f))
        return _rows_to_block(rows, "Avro"), warnings
    if ext == ".xlsx":
        openpyxl = _need("openpyxl", "xlsx")
        ws = openpyxl.load_workbook(s, read_only=True, data_only=True).active
        rows = list(ws.iter_rows(values_only=True))
        if not rows or not any(v is not None for v in rows[0]):
            raise ValueError("XLSX has no header row; refusing to guess a schema")
        names = [str(v) for v in rows[0]]
        if len(set(names)) != len(names):
            raise ValueError(f"XLSX header has duplicate column names: {names}")
        warnings.append("xlsx: Excel stores numbers as float64, so integers above "
                        "2^53 may already be rounded in the source file, and empty "
                        "cells read as null")
        cols = {}
        for i, n in enumerate(names):
            vals = [(r[i] if i < len(r) else None) for r in rows[1:]]
            # Excel dates/bools: bool exact, dates loud via _typed_column
            cols[n] = _typed_column(n, vals)
        return _block_from_columns(cols), warnings
    if ext in (".kore", ".hkore"):
        return read_block(s), warnings
    raise ValueError(f"unsupported source type: {s} "
                     f"({'/'.join(e[1:] for e in _CONVERT_EXTS)})")


def _write_any(block, d):
    """Write block to any supported format. Returns warnings (known losses)."""
    ext, warnings = _ext(d), []
    data = block_columns(block)
    names = list(data)
    if ext == ".hkore":
        kore.write_hybrid(d, block, preview_rows=0)
    elif ext == ".kore":
        kore.write_file(d, block, preview_rows=0)
    elif ext in (".csv", ".tsv"):
        if any(v == "" for c in names for v in data[c]):
            warnings.append("csv/tsv: empty strings and nulls both write as empty "
                            "cells; reading back gives null (format limit)")
        warnings.append("csv/tsv: all values write as text; types are re-inferred "
                        "on read")
        with open(d, "w", newline="", encoding="utf-8") as f:
            w = csv.writer(f, delimiter="\t" if ext == ".tsv" else ",")
            w.writerow(names)
            for i in range(block.num_rows):
                w.writerow([data[c][i] for c in names])
    elif ext in (".json", ".jsonl", ".ndjson"):
        rows = [{c: data[c][i] for c in names} for i in range(block.num_rows)]
        with open(d, "w", encoding="utf-8") as f:
            if ext == ".json":
                json.dump(rows, f, ensure_ascii=False)
            else:
                for r in rows:
                    f.write(json.dumps(r, ensure_ascii=False) + "\n")
    elif ext in (".parquet", ".feather", ".arrow", ".ipc", ".orc"):
        pa = _need("pyarrow", ext[1:])
        types = {c.name: getattr(c.dtype, "name", "") for c in block.columns}
        table = pa.table({c: pa.array(list(data[c]),
                                       type={"I64": pa.int64(), "F64": pa.float64(),
                                             "BOOL": pa.bool_()}.get(types[c],
                                                                     pa.string()))
                          for c in names})
        if ext == ".parquet":
            _need("pyarrow.parquet", "parquet").write_table(
                table, d, compression="zstd")
        elif ext == ".orc":
            _need("pyarrow.orc", "orc").write_table(table, d)
        else:
            with pa.OSFile(d, "wb") as sink:
                with pa.ipc.new_file(sink, table.schema) as writer:
                    writer.write_table(table)
    elif ext == ".avro":
        fastavro = _need("fastavro", "avro")
        avro_type = {"I64": "long", "F64": "double", "BOOL": "boolean"}
        schema = {"type": "record", "name": "kore", "fields": [
            {"name": c.name,
             "type": ["null", avro_type.get(getattr(c.dtype, "name", ""), "string")],
             "default": None} for c in block.columns]}
        rows = [{c: data[c][i] for c in names} for i in range(block.num_rows)]
        with open(d, "wb") as f:
            fastavro.writer(f, schema, rows)
    elif ext == ".xlsx":
        openpyxl = _need("openpyxl", "xlsx")
        if any(isinstance(v, int) and not isinstance(v, bool) and abs(v) > 2**53
               for c in names for v in data[c] if v is not None):
            warnings.append("xlsx: integers above 2^53 lose precision in Excel "
                            "(float64 cells)")
        if any(v == "" for c in names for v in data[c]):
            warnings.append("xlsx: empty strings read back as null (empty cells)")
        wb = openpyxl.Workbook()
        ws = wb.active
        ws.append(names)
        for i in range(block.num_rows):
            ws.append([data[c][i] for c in names])
        wb.save(d)
    else:
        raise ValueError(f"unsupported destination type: {d} "
                         f"({'/'.join(e[1:] for e in _CONVERT_EXTS)})")
    return warnings


def kore_convert(src, dst):
    s = safe_path(src)
    d = safe_path(dst, must_exist=False)
    if os.path.realpath(s) == os.path.realpath(d):
        raise ValueError("dst must differ from src (never overwrite in place)")
    src_size = os.path.getsize(s)
    block, warnings = _read_any(s)
    warnings += _write_any(block, d)
    dst_size = os.path.getsize(d)
    # proof: re-read destination; values must match the source block exactly.
    # Known format losses (csv/xlsx) show up here as verified=False + warnings,
    # never as a silent pass.
    src_data = block_columns(block)
    try:
        back_block, _ = _read_any(d)
        back = block_columns(back_block)
        verified = (list(back) == list(src_data) and all(
            column_hash(back[c]) == column_hash(src_data[c]) for c in src_data))
    except Exception as e:
        verified = False
        warnings.append(f"destination re-read failed: {type(e).__name__}: {e}")
    result = {
        "src": os.path.basename(s), "dst": os.path.basename(d),
        "rows": block.num_rows, "columns": list(src_data),
        "src_bytes": src_size, "dst_bytes": dst_size,
        "size_ratio_dst_over_src": round(dst_size / src_size, 4) if src_size else None,
        "roundtrip_verified": verified,
        "warnings": warnings,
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
         "trust_header_stats": {"type": "boolean", "default": False},
         "limit": {"type": "integer", "default": 20}},
         "required": ["path", "columns"]}},
    {"name": "kore_verify",
     "description": "Full decode + per-column SHA-256 proof. Loud errors, no silent wrong.",
     "inputSchema": {"type": "object", "properties": {
         "path": {"type": "string"}}, "required": ["path"]}},
    {"name": "kore_convert",
     "description": "Convert any format to any format: csv/tsv/json/jsonl/parquet/"
                    "feather/orc/avro/xlsx/.kore/.hkore in both directions, with "
                    "size comparison, round-trip verification and loss warnings.",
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
                                       a.get("allow_rows", False), a.get("limit", 20),
                                       a.get("trust_header_stats", False)),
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
            out = _DISPATCH[name](args)
            try:
                # Fast path: strict dumps succeeds => no NaN/Infinity to
                # sanitize, skip the recursive copy. Compact separators:
                # indent=2 was pure token waste for an AI consumer.
                text = json.dumps(out, default=str, allow_nan=False,
                                  separators=(",", ":"))
            except ValueError:
                out = sanitize(out)
                text = json.dumps(out, default=str, allow_nan=False,
                                  separators=(",", ":"))
            return {"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": text}],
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
Convert one file:      kore-mcp convert <src> <dst>   (csv/tsv/json/jsonl/parquet/
                       feather/orc/avro/xlsx/.kore/.hkore, both directions)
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
    if args and args[0] == "convert":
        if len(args) != 3:
            print("usage: kore-mcp convert <src> <dst>", file=sys.stderr)
            return 2
        try:
            print(json.dumps(kore_convert(args[1], args[2]), indent=2))
        except Exception as e:
            print(f"error: {e}", file=sys.stderr)
            return 1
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
            sys.stdout.write(json.dumps(resp, separators=(",", ":")) + "\n")
            sys.stdout.flush()


if __name__ == "__main__":
    sys.exit(main())
