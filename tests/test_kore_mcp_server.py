"""Genuine tests for the KORE MCP server. Run: python -m pytest tests/test_kore_mcp_server.py
Requires: pip install kore-fileformat (pyarrow for convert/benchmark tests)."""
import csv
import json
import os
import subprocess
import sys

import pytest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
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
