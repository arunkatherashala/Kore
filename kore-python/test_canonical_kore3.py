"""Canonical kore-3 layout: exit tests E6-E9 of docs/reviews/PR_CANONICAL_KORE3.md.

E8 runs the Rust reader on Python-written files through the kore-store kore_digest example; set
KORE_DIGEST_BIN to the built example (cargo build -p kore-store --example kore_digest)."""
import math
import os
import struct
import subprocess
from pathlib import Path

import pytest

import kore_fileformat as kore

REPO = Path(__file__).resolve().parent.parent
FIXTURES = REPO / "tests" / "fixtures" / "canonical"
NATIVE = kore.KoreFFI.is_available()


@pytest.fixture
def no_native(monkeypatch):
    monkeypatch.setattr(kore.KoreFFI, "is_available", classmethod(lambda cls: False))


# ── digest (conformance/README.md) ────────────────────────────────────────────

def _fnv(h, data):
    for b in data:
        h = ((h ^ b) * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return h


def digest(block):
    out = [f"rows {block.num_rows}"]
    for c in block.columns:
        dn = c.dtype.name
        ty = {"I64": "i64", "F64": "f64", "BOOL": "bool", "STR": "str", "STR_DICT": "str"}[dn]
        h, nulls = 0xcbf29ce484222325, 0
        for v in c.data:
            if v is None:
                nulls += 1
                h = _fnv(h, b"\x00")
                continue
            if ty == "i64":
                enc = struct.pack("<q", v)
            elif ty == "f64":
                enc = struct.pack("<Q", 0x7FF8000000000001) if v != v else struct.pack("<d", v)
            elif ty == "bool":
                enc = bytes([1 if v else 0])
            else:
                s = v.encode("utf-8")
                enc = struct.pack("<I", len(s)) + s
            h = _fnv(h, b"\x01" + enc)
        out.append(f"{kore._k3_esc(c.name)} {ty} {nulls} {h:016x}")
    return out


def pinned():
    """file name -> (sha256, digest lines) from expected.txt."""
    out, cur = {}, None
    for line in (FIXTURES / "expected.txt").read_text(encoding="utf-8").splitlines():
        if line.startswith("#") or not line.strip():
            continue
        if line.startswith("== "):
            _, name, _, sha = line.split(" ")
            cur = out[name] = (sha, [])
        else:
            cur[1].append(line)
    return out


# ── blocks ────────────────────────────────────────────────────────────────────

def edge_block():
    b = kore.DataBlock()
    big = 2 ** 53 + 1
    b.add_column("i", kore.DataType.I64, [0, -2 ** 63, 2 ** 63 - 1, big, -big, None, 9007199254740993, -1])
    b.add_column("f", kore.DataType.F64, [0.5, float("nan"), -0.0, float("inf"), float("-inf"), None, 1e-300, 1.7976931348623157e308])
    b.add_column("b", kore.DataType.BOOL, [True, False, None, True, True, None, False, False])
    b.add_column("s", kore.DataType.STR, ["", "héllo 🌼", None, "line\nbreak", "# not a header", " sep", "a=b | c]", "x" * 300])
    for name, dt in (("null_i", kore.DataType.I64), ("null_f", kore.DataType.F64),
                     ("null_b", kore.DataType.BOOL), ("null_s", kore.DataType.STR)):
        b.add_column(name, dt, [None] * 8)
    return b


def repeat_block(n=3000):
    b = kore.DataBlock()
    b.add_column("seq", kore.DataType.I64, list(range(10 ** 12, 10 ** 12 + n)))
    b.add_column("cat", kore.DataType.STR, [None if i % 31 == 0 else ["red", "green", "blue"][i % 3] for i in range(n)])
    b.add_column("x", kore.DataType.F64, [i / 7 for i in range(n)])
    b.add_column("flag", kore.DataType.BOOL, [i % 5 == 0 for i in range(n)])
    b.add_column("text", kore.DataType.STR, [f"row {i} ünï" for i in range(n)])
    return b


def empty_block():
    b = kore.DataBlock()
    for name, dt in (("i", kore.DataType.I64), ("f", kore.DataType.F64), ("b", kore.DataType.BOOL), ("s", kore.DataType.STR)):
        b.columns.append(kore.Column(name=name, dtype=dt, data=[]))
    return b


def _values(block):
    return {c.name: (c.dtype.name, list(c.data)) for c in block.columns}


def _same(a, b):
    assert digest(a) == digest(b)
    assert [c.dtype.name for c in a.columns] == [c.dtype.name for c in b.columns]


# ── E6 ────────────────────────────────────────────────────────────────────────

def test_e6_default_layout_is_kore3_without_native(no_native, tmp_path):
    p = tmp_path / "e.kore"
    kore.write_file(p, edge_block())
    raw = p.read_bytes()
    assert raw.startswith(b"KORE2 offset=") and raw.count(b"# Layout: kore-3\n") == 1
    assert b"Preview" not in raw and b"91828" not in raw
    got = kore.read_file(p)
    _same(got, edge_block())
    v = _values(got)
    assert v["i"][1][:5] == [0, -2 ** 63, 2 ** 63 - 1, 2 ** 53 + 1, -(2 ** 53 + 1)]
    assert v["i"][1][5] is None
    f = v["f"][1]
    assert math.isnan(f[1]) and math.copysign(1, f[2]) == -1 and f[3] == math.inf and f[5] is None
    assert v["b"][1][:3] == [True, False, None]
    assert v["s"][1][:4] == ["", "héllo 🌼", None, "line\nbreak"]
    assert v["null_s"] == ("STR", [None] * 8)


@pytest.mark.parametrize("stage", ["auto", "none", "zstd"])
def test_e6_roundtrip_stages(no_native, tmp_path, stage):
    if stage == "zstd" and kore._k3_zstd() is None:
        pytest.skip("zstandard not installed")
    for blk in (edge_block(), repeat_block(), empty_block()):
        p = tmp_path / "r.kore"
        kore.write_file(p, blk, stage=stage)
        _same(kore.read_file(p), blk)


def test_e6_empty_table_and_projection(no_native, tmp_path):
    p = tmp_path / "e.kore"
    kore.write_file(p, empty_block())
    got = kore.read_file(p)
    assert got.num_rows == 0 and [c.name for c in got.columns] == ["i", "f", "b", "s"]
    kore.write_file(p, repeat_block())
    got = kore.read_file(p, columns=["text", "seq"])
    assert [c.name for c in got.columns] == ["text", "seq"] and list(got.columns[1].data)[:2] == [10 ** 12, 10 ** 12 + 1]
    with pytest.raises(KeyError):
        kore.read_file(p, columns=["nope"])
    # one group without min/max: where= skips nothing (same as a native-1 file without row groups)
    assert kore.read_file(p, where=("seq", 0, 1)).num_rows == 3000
    with pytest.raises(KeyError):
        kore.read_file(p, where=("nope", 0, 1))


def test_e6_older_layouts_still_written_on_request(no_native, tmp_path):
    p = tmp_path / "o.kore"
    with pytest.warns(RuntimeWarning):
        kore.write_file(p, edge_block(), layout="python-1")
    assert b"# Layout: python-1" in p.read_bytes()
    assert kore.read_file(p).num_rows == 8
    with pytest.raises(ValueError, match="unknown layout"):
        kore.write_file(p, edge_block(), layout="kore-7")
    with pytest.raises(ValueError, match="row groups"):
        kore.write_file(p, edge_block(), layout="kore-3", row_group_rows=4)


def test_e6_refusals(no_native, tmp_path):
    p = tmp_path / "x.kore"
    kore.write_file(p, repeat_block(50))
    good = p.read_bytes()
    off = int(good[13:23])

    def bad(data, match):
        p.write_bytes(data)
        with pytest.raises((ValueError, KeyError), match=match):
            kore.read_file(p)
    bad(good.replace(b"# Rows: 50", b"# Rows: 51"), "disagrees")
    bad(good.replace(b"#   seq I64", b"#   seq F64"), "disagrees")
    bad(good.replace(b"# Layout: kore-3\n", b"# Layout: kore-3\n# Layout: kore-3\n"), "more than one")
    bad(good + b"\x00", "trailing")
    bad(good[:-1], "truncated")
    flipped = bytearray(good)
    flipped[-3] ^= 1
    bad(bytes(flipped), "checksum")
    flipped = bytearray(good)
    flipped[off - 4] ^= 1
    bad(bytes(flipped), "marker")
    for cut in range(0, len(good), 7):
        p.write_bytes(good[:cut])
        with pytest.raises(Exception):
            kore.read_file(p)


# ── E7: Rust -> Python ─────────────────────────────────────────────────────────

FIXTURE_NAMES = sorted(pinned())


@pytest.mark.parametrize("name", FIXTURE_NAMES)
def test_e7_rust_fixtures_pure_python(no_native, name):
    data = (FIXTURES / name).read_bytes()
    if kore._k3_zstd() is None and name in ("table_auto.kore", "table_zstd.kore", "transforms.kore", "raw_kore3.kore"):
        pytest.skip("zstandard not installed")
    assert digest(kore.kore3_read_bytes(data)) == pinned()[name][1]
    assert digest(kore.read_file(FIXTURES / name)) == pinned()[name][1]


def test_e7_pure_lz4_decoder(no_native, monkeypatch):
    monkeypatch.setattr(kore, "_k3_lz4", lambda: None)
    data = (FIXTURES / "table_lz4.kore").read_bytes()
    assert digest(kore.kore3_read_bytes(data)) == pinned()["table_lz4.kore"][1]


@pytest.mark.skipif(not NATIVE, reason="native library unavailable")
@pytest.mark.parametrize("name", FIXTURE_NAMES)
def test_e7_rust_fixtures_native(name):
    assert digest(kore.read_file(FIXTURES / name)) == pinned()[name][1]


# ── E8: Python -> Rust ─────────────────────────────────────────────────────────

def _rust_digest(paths):
    exe = os.environ.get("KORE_DIGEST_BIN")
    if not exe:
        pytest.skip("KORE_DIGEST_BIN not set (cargo build -p kore-store --example kore_digest)")
    r = subprocess.run([exe, *map(str, paths)], capture_output=True, text=True, encoding="utf-8")
    out, cur = {}, None
    for line in r.stdout.splitlines():
        if line.startswith("== "):
            cur = out[line[3:].rsplit(" ", 1)[0]] = [line.rsplit(" ", 1)[1]]
        else:
            cur.append(line)
    return out


def test_e8_python_files_read_by_rust(no_native, tmp_path):
    stages = ["auto", "none"] + (["zstd"] if kore._k3_zstd() is not None else []) \
        + (["lz4"] if kore._k3_lz4() is not None else [])
    cases = {}
    for bname, blk in (("edge", edge_block()), ("repeat", repeat_block()), ("empty", empty_block())):
        for st in stages:
            p = tmp_path / f"{bname}_{st}.kore"
            kore.write_file(p, blk, stage=st, preview_rows=3)
            cases[str(p)] = digest(blk)
    raw = tmp_path / "raw.kore"
    raw.write_bytes(kore.kore3_payload(repeat_block()))
    cases[str(raw)] = digest(repeat_block())
    got = _rust_digest(cases)
    assert set(got) == set(cases)
    for path, want in cases.items():
        kind = "raw-v3" if path == str(raw) else "kore-3"
        assert got[path] == [kind] + want, path


# ── E9: header byte identity ───────────────────────────────────────────────────

@pytest.mark.parametrize("name", [n for n in FIXTURE_NAMES if n != "raw_kore3.kore"])
def test_e9_header_bytes_identical_to_rust(no_native, name):
    if kore._k3_zstd() is None and name in ("table_auto.kore", "table_zstd.kore", "transforms.kore"):
        pytest.skip("zstandard not installed")
    data = (FIXTURES / name).read_bytes()
    off = int(data[13:23])
    text = data[24:off - 9].decode("utf-8")
    k = text.count("\n#   [")
    block = kore.kore3_read_bytes(data)
    mine = kore.kore3_bytes(block, preview_rows=k)
    assert mine[:int(mine[13:23])] == data[:off]


def test_e6_without_optional_compressors(no_native, monkeypatch, tmp_path):
    """A bare install (no native library, no zstandard, no lz4) still writes and reads kore-3;
    a Zstandard-staged file then fails loudly, naming the missing package."""
    monkeypatch.setattr(kore, "_k3_zstd", lambda: None)
    monkeypatch.setattr(kore, "_k3_lz4", lambda: None)
    p = tmp_path / "bare.kore"
    kore.write_file(p, repeat_block())
    _same(kore.read_file(p), repeat_block())
    with pytest.raises(kore.KoreNativeUnavailable, match="zstandard"):
        kore.read_file(FIXTURES / "table_zstd.kore")
    for name in ("table_plain.kore", "table_lz4.kore", "table_hz.kore", "types_edge.kore", "empty.kore"):
        assert digest(kore.read_file(FIXTURES / name)) == pinned()[name][1]


@pytest.mark.skipif(not NATIVE, reason="native library unavailable")
def test_e4_native1_envelope_read_by_rust(tmp_path):
    """Rust kore_store::canonical::read opens Python native-1 envelopes (previously readable layout)."""
    cases = {}
    for name, kw in (("n1.kore", {}), ("n1_groups.kore", {"row_group_rows": 1000})):
        p = tmp_path / name
        kore.write_file(p, repeat_block(), layout="native-1", **kw)
        cases[str(p)] = digest(kore.read_file(p))
    got = _rust_digest(cases)
    for path, want in cases.items():
        assert got[path] == ["native-1"] + want, path


# ── refusals and the optional zstd extra ───────────────────────────────────────

REFUSALS = FIXTURES / "refusals"


@pytest.mark.parametrize("name", sorted(p.name for p in REFUSALS.glob("*.kore")))
def test_refusal_fixtures_are_refused_loudly(no_native, name):
    with pytest.raises((ValueError, KeyError)) as ei:
        kore.read_file(REFUSALS / name)
    assert str(ei.value)


def test_refusal_fixture_set_is_present():
    assert len(list(REFUSALS.glob("*.kore"))) >= 5


def test_unknown_header_escape_version_message(no_native):
    with pytest.raises(ValueError, match="header escape"):
        kore.read_file(REFUSALS / "unknown_escape.kore")
    with pytest.raises(ValueError, match="unsupported .kore layout"):
        kore.read_file(REFUSALS / "unknown_layout.kore")


def test_zstd_extra_is_optional_in_pyproject():
    text = (REPO / "pyproject.toml").read_text(encoding="utf-8")
    deps = text.split("[project.optional-dependencies]")[1].split("[project.urls]")[0]
    assert "zstd = [" in deps and "zstandard" in deps
    head = text.split("[project.optional-dependencies]")[0]
    assert "dependencies = [" not in head  # no default dependency at all


def test_without_zstandard_writes_uncompressed_and_reads_zstd_with_clear_error(no_native, monkeypatch, tmp_path):
    monkeypatch.setattr(kore, "_k3_zstd", lambda: None)
    p = tmp_path / "nozstd.kore"
    kore.write_file(p, repeat_block())
    data = p.read_bytes()
    _same(kore.read_file(p), repeat_block())
    with pytest.raises(kore.KoreNativeUnavailable, match="zstd extra"):
        kore.read_file(FIXTURES / "table_zstd.kore")
    with pytest.raises(kore.KoreNativeUnavailable, match="zstd extra"):
        kore.write_file(tmp_path / "z.kore", repeat_block(), stage="zstd")
    assert data[:5] == b"KORE2"


def test_with_zstandard_present_zstd_stage_round_trips(no_native, tmp_path):
    pytest.importorskip("zstandard")
    p = tmp_path / "z.kore"
    kore.write_file(p, repeat_block(), stage="zstd")
    _same(kore.read_file(p), repeat_block())
    assert digest(kore.read_file(FIXTURES / "table_zstd.kore")) == pinned()["table_zstd.kore"][1]
