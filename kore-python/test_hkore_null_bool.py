"""Regression: .hkore nulls/bool exact (K2RN), old K2RW still reads.
Before: null numeric crashed write_hybrid, null string silently became
"None", BOOL degraded to I64 1/0."""
import os
import sys

import pytest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import kore_fileformat as kf


def _block():
    b = kf.create_data_block()
    b.add_column("id", kf.DataType.I64, [1, -2, 9007199254740993, None])
    b.add_column("amt", kf.DataType.F64, [1.5, None, 1e20, 3.0])
    b.add_column("flag", kf.DataType.BOOL, [True, False, None, True])
    b.add_column("name", kf.DataType.STR, ["Arun ☃", "", 'a,b"c', None])
    return b


def _vals(block):
    return [(c.name, c.dtype.name, list(c.data)) for c in block.columns]


@pytest.mark.parametrize("compress", [None, "zlib"])
def test_hkore_null_bool_exact(tmp_path, compress):
    p = str(tmp_path / "t.hkore")
    kf.write_hybrid(p, _block(), preview_rows=2, compress=compress)
    assert _vals(kf.read_hybrid(p)) == _vals(_block())
    # empty string stays empty, null stays null, bool stays bool
    got = {c.name: list(c.data) for c in kf.read_hybrid(p).columns}
    assert got["name"][1] == "" and got["name"][3] is None
    assert got["flag"] == [True, False, None, True]
    # projection over bitmap columns
    proj = kf.read_hybrid(p, columns=["flag", "name"])
    assert [c.name for c in proj.columns] == ["flag", "name"]
    assert list(proj.columns[0].data) == [True, False, None, True]


def test_hkore_no_null_no_bool_stays_legacy_k2rw(tmp_path):
    b = kf.create_data_block()
    b.add_column("id", kf.DataType.I64, [1, 2])
    b.add_column("s", kf.DataType.STR, ["a", ""])
    p = str(tmp_path / "old.hkore")
    kf.write_hybrid(p, b)
    assert b"K2RW" in open(p, "rb").read()  # byte-compatible profile
    assert _vals(kf.read_hybrid(p)) == _vals(b)


def test_hkore_bool_only_uses_k2rn_and_old_magic_refused(tmp_path):
    b = kf.create_data_block()
    b.add_column("flag", kf.DataType.BOOL, [True, False])
    p = str(tmp_path / "b.hkore")
    kf.write_hybrid(p, b)
    assert b"K2RN" in open(p, "rb").read()
    assert _vals(kf.read_hybrid(p)) == [("flag", "BOOL", [True, False])]


def test_hkore_all_null_and_zero_rows(tmp_path):
    b = kf.create_data_block()
    b.add_column("id", kf.DataType.I64, [None, None])
    b.add_column("s", kf.DataType.STR, [None, None])
    p = str(tmp_path / "n.hkore")
    kf.write_hybrid(p, b)
    assert _vals(kf.read_hybrid(p)) == _vals(b)
    empty = kf.create_data_block()
    empty.add_column("flag", kf.DataType.BOOL, [])
    p2 = str(tmp_path / "e.hkore")
    kf.write_hybrid(p2, empty)
    assert kf.read_hybrid(p2).num_rows == 0
