"""Genuine tests for the KORE MCP server. Run: python -m pytest tests/test_kore_mcp_server.py
Requires: pip install kore-fileformat (pyarrow for convert/benchmark tests)."""
import csv
import json
import os
import subprocess
import sys

import pytest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "kore-python"))
import kore_fileformat as kore
import kore_mcp_server as mcp

SECRET = "alice_secret_value"


@pytest.fixture()
def sample(tmp_path):
    block = kore.create_data_block()
    block.add_column("id", kore.DataType.I64, list(range(1000)))
    block.add_column("name", kore.DataType.STR, [SECRET] + [f"user{i}" for i in range(999)])
    block.add_column("amt", kore.DataType.F64, [i * 1.5 for i in range(1000)])
    path = str(tmp_path / "sample.kore")
    kore.write_file(path, block, preview_rows=0)
    return path


def test_inspect_never_leaks_rows(sample):
    out = mcp.kore_inspect(sample)
    assert out["rows"] == 1000 and out["rows_returned"] == 0
    assert out["preview_leak"] is False
    assert SECRET not in json.dumps(out)
    assert [c["name"] for c in out["columns"]] == ["id", "name", "amt"]


def test_inspect_flags_preview_leak(tmp_path):
    block = kore.create_data_block()
    block.add_column("name", kore.DataType.STR, [SECRET, "bob"])
    path = str(tmp_path / "leaky.hkore")
    kore.write_hybrid(path, block, preview_rows=2)
    out = mcp.kore_inspect(path)
    assert out["preview_leak"] is True
    assert SECRET not in json.dumps(out)  # flagged, never echoed


def test_query_aggregates_no_rows_by_default(sample):
    out = mcp.kore_query(sample, ["amt"])
    assert out["rows_returned"] == 0 and "rows" not in out
    assert out["aggregates"]["amt"]["sum"] == pytest.approx(sum(i * 1.5 for i in range(1000)))
    assert out["proof"]["result_sha256"]


def test_query_filter_and_capped_rows(sample):
    out = mcp.kore_query(sample, ["id"], {"column": "id", "op": "gt", "value": 990},
                         allow_rows=True, limit=500)
    assert out["rows_matched"] == 9
    assert out["rows_returned"] == 9  # under the 100 cap
    with pytest.raises(ValueError):
        mcp.kore_query(sample, ["id"], {"column": "id", "op": "eval", "value": 1})


def test_verify_and_corruption_is_loud(sample, tmp_path):
    assert mcp.kore_verify(sample)["ok"] is True
    bad = tmp_path / "bad.kore"
    data = bytearray(open(sample, "rb").read())
    bad.write_bytes(bytes(data[: len(data) // 2]))  # truncated payload
    out = mcp.kore_verify(str(bad))
    assert out["ok"] is False and out["errors"]


def test_convert_csv_roundtrip(tmp_path):
    src = tmp_path / "in.csv"
    with open(src, "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["id", "name", "amt"])
        for i in range(500):
            w.writerow([i, f"user{i}", i * 2.5])
    dst = str(tmp_path / "out.kore")
    out = mcp.kore_convert(str(src), dst)
    assert out["rows"] == 500 and out["roundtrip_verified"] is True
    assert out["dst_bytes"] > 0 and out["size_ratio_dst_over_src"] is not None


def test_migrate_removes_preview_leak(tmp_path):
    block = kore.create_data_block()
    block.add_column("name", kore.DataType.STR, [SECRET, "bob"])
    src = str(tmp_path / "old.hkore")
    kore.write_hybrid(src, block, preview_rows=2)
    out = mcp.kore_migrate(src, str(tmp_path / "new.kore"))
    assert out["data_identical"] is True
    assert out["preview_leak_before"] is True and out["preview_leak_after"] is False


def test_benchmark_genuine(sample):
    pytest.importorskip("pyarrow")
    out = mcp.kore_benchmark(sample, reps=3)
    assert out["values_identical"] is True
    assert out["kore_bytes"] > 0 and out["parquet_zstd_bytes"] > 0
    assert out["kore_1col_ms"] >= 0


def test_mcp_stdio_protocol(sample):
    msgs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
        {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
         "params": {"name": "kore_inspect", "arguments": {"path": sample}}},
    ]
    proc = subprocess.run(
        [sys.executable, os.path.join(os.path.dirname(__file__), "..", "kore_mcp_server.py")],
        input="\n".join(json.dumps(m) for m in msgs), capture_output=True, text=True, timeout=60)
    replies = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
    assert [r["id"] for r in replies] == [1, 2, 3]
    names = [t["name"] for t in replies[1]["result"]["tools"]]
    assert names == ["kore_inspect", "kore_query", "kore_verify",
                     "kore_convert", "kore_migrate", "kore_benchmark"]
    assert SECRET not in proc.stdout


# --- regressions from the 2026-12-25 full test (97-check stdio probe) ---
def test_query_string_aggregates_do_not_leak_values(sample):
    out = mcp.kore_query(sample, ["name"])
    assert SECRET not in json.dumps(out)  # no string min/max without allow_rows


def test_inspect_hkore_thousands_of_rows(tmp_path):
    block = kore.create_data_block()
    block.add_column("id", kore.DataType.I64, list(range(5000)))
    path = str(tmp_path / "big.hkore")
    kore.write_hybrid(path, block, preview_rows=0)
    out = mcp.kore_inspect(path)  # header writes "# Rows: 5,000"
    assert out["rows"] == 5000 and out["preview_leak"] is False


def test_inspect_escaped_column_names(tmp_path):
    block = kore.create_data_block()
    block.add_column("my col", kore.DataType.I64, [1, 2])
    path = str(tmp_path / "esc.kore")
    kore.write_file(path, block, preview_rows=0)
    assert mcp.kore_inspect(path)["columns"][0]["name"] == "my col"


def test_convert_jsonl_bool_and_extra_keys(tmp_path):
    src = tmp_path / "in.jsonl"
    src.write_text('{"id": 1, "flag": true}\n{"id": 2, "flag": false, "extra": "x"}\n')
    out = mcp.kore_convert(str(src), str(tmp_path / "out.kore"))
    assert out["roundtrip_verified"] is True and "extra" in out["columns"]
    types = {c["name"]: c["type"] for c in mcp.kore_inspect(str(tmp_path / "out.kore"))["columns"]}
    assert types["flag"] == "BOOL"


def test_convert_refuses_silent_loss(tmp_path):
    nested = tmp_path / "n.jsonl"
    nested.write_text('{"obj": {"a": 1}}\n')
    with pytest.raises(ValueError):
        mcp.kore_convert(str(nested), str(tmp_path / "n.kore"))
    dup = tmp_path / "d.csv"
    dup.write_text("id,id\n1,2\n")
    with pytest.raises(ValueError):
        mcp.kore_convert(str(dup), str(tmp_path / "d.kore"))
    with pytest.raises(ValueError):  # never overwrite in place
        mcp.kore_convert(str(dup), str(dup))


def test_convert_csv_leading_zeros_stay_strings(tmp_path):
    src = tmp_path / "codes.csv"
    src.write_text("code\n00123\n00456\n")
    mcp.kore_convert(str(src), str(tmp_path / "codes.kore"))
    out = mcp.kore_query(str(tmp_path / "codes.kore"), ["code"], allow_rows=True)
    assert out["rows"][0]["code"] == "00123"


def test_convert_parquet_bool_and_date(tmp_path):
    pa = pytest.importorskip("pyarrow")
    pq = pytest.importorskip("pyarrow.parquet")
    import datetime
    src = str(tmp_path / "in.parquet")
    pq.write_table(pa.table({"flag": [True, False], "id": [1, 2]}), src)
    out = mcp.kore_convert(src, str(tmp_path / "out.kore"))
    assert out["roundtrip_verified"] is True
    types = {c["name"]: c["type"] for c in mcp.kore_inspect(str(tmp_path / "out.kore"))["columns"]}
    assert types["flag"] == "BOOL"
    date_src = str(tmp_path / "date.parquet")
    pq.write_table(pa.table({"d": [datetime.date(2026, 1, 1)]}), date_src)
    with pytest.raises(ValueError):  # DATE must not silently stringify
        mcp.kore_convert(date_src, str(tmp_path / "date.kore"))


def test_migrate_dst_extension_checked(sample, tmp_path):
    with pytest.raises(ValueError):
        mcp.kore_migrate(sample, str(tmp_path / "out.csv"))
    out = mcp.kore_migrate(sample, str(tmp_path / "out.hkore"))
    assert out["data_identical"] is True


def test_protocol_batch_does_not_crash_server(sample):
    msgs = [json.dumps([{"jsonrpc": "2.0", "id": 1, "method": "ping"}]),
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "ping"})]
    proc = subprocess.run(
        [sys.executable, os.path.join(os.path.dirname(__file__), "..", "kore_mcp_server.py")],
        input="\n".join(msgs), capture_output=True, text=True, timeout=60)
    replies = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
    assert replies[0]["error"]["code"] == -32600
    assert replies[1]["result"] == {}


def test_nan_output_is_strict_json(tmp_path):
    block = kore.create_data_block()
    block.add_column("x", kore.DataType.F64, [1.0, float("nan"), float("inf")])
    path = str(tmp_path / "nan.kore")
    kore.write_file(path, block, preview_rows=0)
    resp = mcp.handle({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                       "params": {"name": "kore_query",
                                  "arguments": {"path": path, "columns": ["x"],
                                                "allow_rows": True}}})
    json.dumps(resp, allow_nan=False)  # must not raise


# --- ns optimization regressions (2026-12-25) ---
def test_sha256_cache_invalidates_on_change(tmp_path):
    p = tmp_path / "f.bin"
    p.write_bytes(b"aaaa")
    first = mcp.sha256_file(str(p))
    assert mcp.sha256_file(str(p)) == first  # cached, same identity
    p.write_bytes(b"bbbb")  # same size, new mtime
    os.utime(p, ns=(0, 123456789))
    assert mcp.sha256_file(str(p)) != first


def test_column_hash_representation_independent():
    from array import array
    assert mcp.column_hash(array("q", [1, 2, 3])) == mcp.column_hash([1, 2, 3])
    assert mcp.column_hash(array("d", [1.5, 2.5])) == mcp.column_hash([1.5, 2.5])
    assert mcp.column_hash(array("q", [])) == mcp.column_hash([])
    assert mcp.column_hash([True, False]) != mcp.column_hash([1, 0])
    assert mcp.column_hash(["a", None]) != mcp.column_hash(["a", "None"])


def test_aggregate_fast_paths_exact():
    from array import array
    agg = mcp._aggregate(array("d", [1.0, 2.0, 2.0]))
    assert agg == {"count": 3, "nulls": 0, "distinct": 2,
                   "sum": 5.0, "avg": 5.0 / 3, "min": 1.0, "max": 2.0}
    agg = mcp._aggregate([1.0, float("nan"), float("nan"), None])
    assert agg["count"] == 4 and agg["nulls"] == 1 and agg["distinct"] == 2
    agg = mcp._aggregate(["b", "a", "b", None])  # no string min/max leak
    assert agg == {"count": 4, "nulls": 1, "distinct": 2}
    agg = mcp._aggregate([1, "a"])  # heterogeneous: exact fallback, no sum
    assert agg["distinct"] == 2 and "sum" not in agg


def test_one_command_surface(capsys):
    assert mcp.main(["--help"]) == 0
    out = capsys.readouterr().out
    assert "pip install kore-fileformat" in out and "kore-mcp" in out
    assert mcp.main(["--config", "cursor"]) == 0
    assert json.loads(capsys.readouterr().out) == {
        "mcpServers": {"kore": {"command": "kore-mcp"}}}
    assert mcp.main(["--config", "vscode"]) == 0
    assert json.loads(capsys.readouterr().out)["servers"]["kore"]["command"] == "kore-mcp"
    assert mcp.main(["--config", "nope"]) == 2
    capsys.readouterr()


def test_decode_cache_invalidates_on_change(tmp_path):
    from array import array
    p = tmp_path / "c.kore"
    for vals, expect in (([1, 2, 3], 6), ([10, 20], 30)):
        block = mcp.kore.create_data_block()
        block.add_column("x", mcp.kore.DataType.I64, vals)
        mcp.kore.write_file(str(p), block, preview_rows=0)
        out = mcp.kore_query(str(p), ["x"])
        assert out["aggregates"]["x"]["sum"] == expect
        assert out["rows_scanned"] == len(vals)


def test_numpy_aggregate_and_filter_exact():
    pytest.importorskip("numpy")
    from array import array
    vals = array("d", [i * 0.5 for i in range(20000)] + [float("nan")] * 3)
    agg = mcp._aggregate(vals)
    assert agg["count"] == 20003 and agg["distinct"] == 20001  # NaN once
    assert agg["sum"] != agg["sum"]  # NaN sum, not silently dropped
    ints = array("q", [2**62] * 20000)  # total overflows int64: exact Python sum
    agg = mcp._aggregate(ints)
    assert agg["sum"] == 20000 * 2**62 and agg["distinct"] == 1


def test_parallel_decode_matches_sequential(tmp_path, monkeypatch):
    # Wide enough to cross the parallel threshold; results and column
    # order must be identical, and a corrupt column must still fail loud.
    n = 60000
    block = kore.create_data_block()
    block.add_column("id", kore.DataType.I64, list(range(n)))
    block.add_column("amt", kore.DataType.F64, [i * 0.25 for i in range(n)])
    block.add_column("name", kore.DataType.STR, [f"n{i % 5000}" for i in range(n)])
    block.add_column("grp", kore.DataType.I64, [i % 97 for i in range(n)])
    path = str(tmp_path / "wide.kore")
    kore.write_file(path, block, preview_rows=0)
    monkeypatch.setenv("KORE_K3_PARALLEL", "0")
    seq = kore.read_file(path)
    monkeypatch.delenv("KORE_K3_PARALLEL")
    par = kore.read_file(path)
    assert [c.name for c in par.columns] == [c.name for c in seq.columns]
    for a, b in zip(seq.columns, par.columns):
        assert list(a.data) == list(b.data)
    raw = bytearray(open(path, "rb").read())
    raw[-10] ^= 0xFF
    bad = str(tmp_path / "bad.kore")
    open(bad, "wb").write(raw)
    with pytest.raises(Exception):
        kore.read_file(bad)


def test_float_sum_cancellation_exact():
    # Pairwise f64 would lose the 1.0s against 1e16; the aggregate must not.
    pytest.importorskip("numpy")
    from array import array
    vals = array("d", [1e16] + [1.0] * 20000 + [-1e16])
    agg = mcp._aggregate(vals)
    assert agg["sum"] == 20000.0


def test_proof_sha_matches_file(sample):
    out = mcp.kore_query(sample, ["amt"])
    assert out["proof"]["file_sha256"] == mcp.sha256_file(sample)
    out = mcp.kore_verify(sample)
    assert out["ok"] is True
    assert out["proof"]["file_sha256"] == mcp.sha256_file(sample)


def test_string_query_from_codes_exact_with_nulls(tmp_path):
    # Dictionary-encoded strings aggregate from codes, no str materialization;
    # result must equal the generic aggregate exactly, nulls included.
    block = kore.create_data_block()
    vals = [None, "a", "b", "a", None, "c"] * 3000
    block.add_column("name", kore.DataType.STR, vals)
    path = str(tmp_path / "codes.kore")
    kore.write_file(path, block, preview_rows=0)
    mcp._AGG_CACHE.clear()
    out = mcp.kore_query(path, ["name"])
    assert out["aggregates"]["name"] == {"count": 18000, "nulls": 6000, "distinct": 3}
    assert out["aggregates"]["name"] == mcp._aggregate(vals)
    # repeat served from aggregate cache, identical result
    assert mcp.kore_query(path, ["name"])["aggregates"] == out["aggregates"]


def test_header_stats_opt_in_counts_only(tmp_path):
    block = kore.create_data_block()
    block.add_column("name", kore.DataType.STR, [SECRET, "bob", None, "bob"])
    block.add_column("amt", kore.DataType.F64, [1.5, None, 1.5, float("nan")])
    path = str(tmp_path / "stats.kore")
    kore.write_file(path, block, preview_rows=0, header_stats=True)
    out = mcp.kore_inspect(path)
    assert out["column_stats"] == {"name": {"nulls": 1, "distinct": 2},
                                   "amt": {"nulls": 1, "distinct": 2}}  # NaN counts once
    assert SECRET not in json.dumps(out)  # counts only, never values
    # payload unchanged in meaning: normal readers still open it exactly
    back = kore.read_file(path)
    assert back.columns[0].data == [SECRET, "bob", None, "bob"]
    # default write has no stats lines (bytes/compat unchanged)
    plain = str(tmp_path / "plain.kore")
    kore.write_file(plain, block, preview_rows=0)
    assert "column_stats" not in mcp.kore_inspect(plain)
    with pytest.raises(ValueError):
        kore.write_file(str(tmp_path / "x.kore"), block, layout="python-1", header_stats=True)


def test_sorted_aggregate_distinct_exact():
    # Monotonic fast path must equal the generic aggregate exactly:
    # ascending, descending, duplicates, -0.0/0.0, NaN (fallback), random.
    from array import array as _array
    cases = [
        _array("d", [float(i // 3) for i in range(30000)]),
        _array("d", [float(30000 - i // 3) for i in range(30000)]),
        _array("q", [i // 7 for i in range(30000)]),
        _array("d", [-0.0, 0.0] * 10000),
        _array("d", [float(i) for i in range(20000)] + [float("nan")]),
        _array("d", [float((i * 7919) % 20011) for i in range(30000)]),
    ]
    for vals in cases:
        agg = mcp._aggregate(vals)
        assert agg["distinct"] == len({("NaN" if v != v else v) for v in vals})
        assert agg["count"] == len(vals) and agg["nulls"] == 0
        if agg["sum"] == agg["sum"]:  # no NaN: endpoints are min/max
            assert agg["min"] == min(vals) and agg["max"] == max(vals)


def test_large_unsorted_aggregate_exact():
    # >=262144 unsorted values take the native hash distinct when the
    # library is present (np.unique otherwise); either way exact,
    # including NaN once and -0.0 == 0.0.
    from array import array as _array
    vals = _array("d", [float((i * 2654435761) % 1000003) / 7.0
                        for i in range(300000)])
    vals[0] = float("nan")
    vals[1] = -0.0
    vals[2] = 0.0
    agg = mcp._aggregate(vals)
    expect = len({("NaN" if v != v else v) for v in vals})
    assert agg["distinct"] == expect and agg["count"] == 300000
    ints = _array("q", [(i * 2654435761) % 1000003 - 500000
                        for i in range(300000)])
    agg = mcp._aggregate(ints)
    assert agg["distinct"] == len(set(ints))
    assert agg["min"] == min(ints) and agg["max"] == max(ints)
    assert agg["sum"] == sum(ints)


def test_trust_header_stats_opt_in_only(tmp_path):
    block = kore.create_data_block()
    block.add_column("name", kore.DataType.STR, ["a", "b", None, "b"] * 3000)
    path = str(tmp_path / "stats.kore")
    kore.write_file(path, block, preview_rows=0, header_stats=True)
    trusted = mcp.kore_query(path, ["name"], trust_header_stats=True)
    assert trusted["aggregates"]["name"] == {"count": 12000, "nulls": 3000, "distinct": 2}
    assert trusted["columns_read"] == []
    assert "header-declared" in trusted["aggregates_source"]
    # default: payload is decoded and proven, stats never silently trusted
    mcp._AGG_CACHE.clear()
    proven = mcp.kore_query(path, ["name"])
    assert proven["aggregates"]["name"] == trusted["aggregates"]["name"]
    assert proven["columns_read"] == ["name"]
    assert "aggregates_source" not in proven


def test_sorted_span_filter_exact(tmp_path):
    import array as _array
    if mcp._numpy() is None:
        pytest.skip("sorted span needs numpy")
    col = _array.array("q", [i // 3 for i in range(30000)])  # ascending, dupes
    for op, val in [("eq", 100), ("gt", 100), ("ge", 100), ("lt", 100),
                    ("le", 100), ("eq", 100.5), ("gt", 100.5), ("ne", 100)]:
        span = mcp._sorted_span(col, op, val)
        if op == "ne":
            assert span is None
            continue
        lo, hi = span
        expect = [v for v in col if mcp._OPS[op](v, val)]
        assert list(col[lo:hi]) == expect, (op, val)
    # unrepresentable bounds keep the mask path
    fcol = _array.array("d", [float(i) for i in range(10000)])
    assert mcp._sorted_span(fcol, "eq", 2**53 + 1) is None
    assert mcp._sorted_span(col, "gt", float("nan")) is None
    # end to end through kore_query
    block = kore.create_data_block()
    block.add_column("id", kore.DataType.I64, list(range(20000)))
    block.add_column("amt", kore.DataType.F64, [float(i) for i in range(20000)])
    path = str(tmp_path / "sorted.kore")
    kore.write_file(path, block, preview_rows=0)
    out = mcp.kore_query(path, ["amt"], {"column": "id", "op": "gt", "value": 19990},
                         allow_rows=True)
    assert out["rows_matched"] == 9 and out["rows_returned"] == 9
    assert out["aggregates"]["amt"]["sum"] == sum(range(19991, 20000))


def test_verify_dictionary_hash_stable_and_cached(tmp_path):
    names = [f"user-{i % 500}" for i in range(20000)]
    block = kore.create_data_block()
    block.add_column("name", kore.DataType.STR, names)
    path = str(tmp_path / "dict.kore")
    kore.write_file(path, block, preview_rows=0)
    first = mcp.kore_verify(path)
    assert first["ok"] and first["columns"]["name"]["nulls"] == 0
    # repeat verify of the unchanged file returns the cached proof
    second = mcp.kore_verify(path)
    assert second == first
    # migrate rewrites the file; the column hash must not change even
    # if the writer's dictionary order does
    out_path = str(tmp_path / "dict-migrated.kore")
    mig = mcp.kore_migrate(path, out_path)
    assert mig["data_identical"] is True
    assert (mcp.kore_verify(out_path)["columns"]["name"]["sha256"]
            == first["columns"]["name"]["sha256"])


def test_native_aggregate_exact_when_present():
    import array as _array
    vals = _array.array("d", [1.0, -0.0, 0.0, float("nan"), float("nan")] * 60000)
    native = mcp._native_distinct_minmax_array(vals)
    if native is None:
        pytest.skip("native library with kore_aggregate_f64 not present")
    distinct, lo, hi = native
    assert distinct == 3 and lo == 0.0 and hi == 1.0
    ivals = _array.array("q", [5, -3, 5, 9] * 80000)
    assert mcp._native_distinct_minmax_array(ivals) == (3, -3, 9)


def test_dict_column_hash_large_dictionary_order_stable():
    # >=1024 dictionary words take the numpy bytes-sort path; the hash
    # must stay canonical (same values, any dictionary order, duplicate
    # dictionary entries) and identical for the NUL/long-word fallbacks.
    import array as _array
    import random as _random
    rng = _random.Random(7)
    words = [f"user-{i}" for i in range(5000)] + ["éclair", "user-1"]
    codes = _array.array("H", [rng.randrange(len(words) + 1)
                               for _ in range(50000)])
    digest, nulls = mcp._dict_column_hash(codes, [None] + words)
    assert nulls == list(codes).count(0)
    perm = list(range(len(words)))
    rng.shuffle(perm)
    remap = {old + 1: new + 1 for new, old in enumerate(perm)}
    codes2 = _array.array("H", [0 if c == 0 else remap[c] for c in codes])
    words2 = [words[old] for old in perm]
    assert mcp._dict_column_hash(codes2, [None] + words2) == (digest, nulls)
    # NUL in a word and >128-byte words keep the exact Python path
    for extra in ("a\x00b", "x" * 200):
        w = words + [extra]
        c = _array.array("H", list(codes) + [len(w)])
        d1, _ = mcp._dict_column_hash(c, [None] + w)
        w2 = list(reversed(w))
        remap = {old + 1: len(w) - old for old in range(len(w))}
        c2 = _array.array("H", [0 if x == 0 else remap[x] for x in c])
        assert mcp._dict_column_hash(c2, [None] + w2)[0] == d1


# --- convert: all formats, both directions (2026-12-25 unlock) ---
def _tricky_block():
    block = kore.create_data_block()
    block.add_column("id", kore.DataType.I64, [1, -2, 9007199254740993, None])
    block.add_column("amt", kore.DataType.F64, [1.5, None, 1e20, 3.0])
    block.add_column("flag", kore.DataType.BOOL, [True, False, None, True])
    block.add_column("name", kore.DataType.STR, ["Arun ☃", "", 'a,b"c', None])
    return block


@pytest.mark.parametrize("ext", ["json", "jsonl", "ndjson", "parquet", "feather",
                                 "arrow", "orc", "avro", "kore", "hkore"])
def test_convert_kore_to_format_exact(tmp_path, ext):
    if ext in ("parquet", "feather", "arrow", "orc"):
        pytest.importorskip("pyarrow")
    if ext == "avro":
        pytest.importorskip("fastavro")
    src = str(tmp_path / "in.kore")
    kore.write_file(src, _tricky_block(), preview_rows=0)
    dst = str(tmp_path / f"out.{ext}")
    out = mcp.kore_convert(src, dst)
    assert out["roundtrip_verified"] is True, out
    back = str(tmp_path / "back.hkore")
    out2 = mcp.kore_convert(dst, back)  # format -> .hkore, nulls/bool exact
    assert out2["roundtrip_verified"] is True, out2


@pytest.mark.parametrize("ext", ["csv", "tsv", "xlsx"])
def test_convert_lossy_formats_warn_not_silent(tmp_path, ext):
    if ext == "xlsx":
        pytest.importorskip("openpyxl")
    src = str(tmp_path / "in.kore")
    kore.write_file(src, _tricky_block(), preview_rows=0)
    out = mcp.kore_convert(src, str(tmp_path / f"out.{ext}"))
    assert out["warnings"], out  # known loss named, never silent
    assert out["roundtrip_verified"] is False  # empty/big-int loss is honest


def test_convert_json_in_and_tsv_jsonl_out(tmp_path):
    src = tmp_path / "in.json"
    src.write_text('[{"id": 1, "flag": true, "name": null},'
                   ' {"id": 2, "flag": false, "name": "x"}]')
    out = mcp.kore_convert(str(src), str(tmp_path / "o.hkore"))
    assert out["roundtrip_verified"] is True
    for ext in ("tsv", "jsonl", "json"):
        out = mcp.kore_convert(str(tmp_path / "o.hkore"),
                               str(tmp_path / f"o.{ext}"))
        assert out["rows"] == 2
    with pytest.raises(ValueError):  # unsupported still loud
        mcp.kore_convert(str(src), str(tmp_path / "o.xyz"))
