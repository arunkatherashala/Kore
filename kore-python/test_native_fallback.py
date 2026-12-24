"""write_file/read_file must work when the native kore-ffi library is absent.

A plain `pip install kore-fileformat` ships no native library, so write_file
falls back to the pure-Python "python-1" layout and read_file decodes it.
These tests simulate the missing library; they need no Rust toolchain.
"""

import math
import warnings
from pathlib import Path

import pytest

import kore_fileformat as kore


@pytest.fixture
def no_native(monkeypatch):
    monkeypatch.setattr(kore.KoreFFI, "is_available", classmethod(lambda cls: False))
    monkeypatch.setattr(kore, "_native_fallback_warned", False)
    # python-1 is no longer the default (kore-3 is); these tests pin the python-1 layout
    monkeypatch.setenv("KORE_LAYOUT", "python-1")


def _block():
    block = kore.DataBlock()
    block.add_column("id", kore.DataType.I64, [1, 2, None, 4])
    block.add_column("score", kore.DataType.F64, [1.5, None, 3.25, float("nan")])
    block.add_column("name", kore.DataType.STR, ["alpha", "", None, "héllo 🌼"])
    block.add_column("flag", kore.DataType.BOOL, [True, False, None, True])
    return block


def _cols(block):
    return {c.name: (c.dtype, list(c.data)) for c in block.columns}


def test_write_read_roundtrip_without_native(no_native, tmp_path):
    path = tmp_path / "data.kore"
    with pytest.warns(RuntimeWarning, match="pure-Python"):
        kore.write_file(path, _block())

    assert b"# Layout: python-1" in path.read_bytes()

    got = kore.read_file(path)
    assert got.num_rows == 4
    cols = _cols(got)
    assert cols["id"] == (kore.DataType.I64, [1, 2, None, 4])
    assert cols["name"] == (kore.DataType.STR, ["alpha", "", None, "héllo 🌼"])
    assert cols["flag"] == (kore.DataType.BOOL, [True, False, None, True])
    dtype, score = cols["score"]
    assert dtype == kore.DataType.F64
    assert score[:3] == [1.5, None, 3.25]
    assert math.isnan(score[3])


def test_fallback_warns_only_once(no_native, tmp_path):
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        kore.write_file(tmp_path / "a.kore", _block())
        kore.write_file(tmp_path / "b.kore", _block())
    fallback = [w for w in caught if "pure-Python" in str(w.message)]
    assert len(fallback) == 1


def test_single_column_read_without_native(no_native, tmp_path):
    path = tmp_path / "data.kore"
    kore.write_file(path, _block())

    got = kore.read_file(path, columns=["name", "id"])
    assert [c.name for c in got.columns] == ["name", "id"]
    assert list(got.get_column("id").data) == [1, 2, None, 4]

    with pytest.raises(KeyError):
        kore.read_file(path, columns=["nope"])


def test_empty_and_zero_row_blocks_without_native(no_native, tmp_path):
    empty = tmp_path / "empty.kore"
    kore.write_file(empty, kore.DataBlock())
    got = kore.read_file(empty)
    assert got.num_rows == 0
    assert got.num_columns == 0

    zero = kore.DataBlock()
    zero.add_column("id", kore.DataType.I64, [])
    zero.add_column("name", kore.DataType.STR, [])
    path = tmp_path / "zero.kore"
    kore.write_file(path, zero)
    got = kore.read_file(path)
    assert got.num_rows == 0
    assert _cols(got) == {
        "id": (kore.DataType.I64, []),
        "name": (kore.DataType.STR, []),
    }


def test_native_layout_file_without_library_is_a_clear_error(no_native, tmp_path):
    path = tmp_path / "data.kore"
    kore.write_file(path, _block())
    # Same-length layout marker: pretend this file was written natively.
    path.write_bytes(path.read_bytes().replace(b"python-1", b"native-1"))
    with pytest.raises(kore.KoreNativeUnavailable, match="KORE_FFI_LIB"):
        kore.read_file(path)


def test_where_needs_native_layout(no_native, tmp_path):
    path = tmp_path / "data.kore"
    kore.write_file(path, _block())
    with pytest.raises(ValueError, match="where="):
        kore.read_file(path, where=("id", 1, 3))


def test_loader_candidates_env_and_bundled(monkeypatch):
    monkeypatch.setenv("KORE_FFI_LIB", "/opt/kore/libkore_ffi.so")
    candidates = kore.KoreFFI._candidates()
    # the bundled _kore_native/ library (present only in a platform wheel) comes before the override
    first_other = [c for c in candidates if "_kore_native" not in c][0]
    assert first_other == "/opt/kore/libkore_ffi.so"
    module_dir = str(Path(kore.__file__).resolve().parent)
    assert any(c.startswith(module_dir) for c in candidates)


def test_w6_bundled_library_is_tried_before_env_and_other_paths(monkeypatch, tmp_path):
    """Order: package-dir _kore_native/ first, then KORE_FFI_LIB, then the older locations."""
    pkg = tmp_path / "_kore_native"
    pkg.mkdir()
    bundled = pkg / ("kore_ffi.dll" if __import__("sys").platform == "win32" else "libkore_ffi.so")
    bundled.write_bytes(b"")
    monkeypatch.setattr(kore, "__file__", str(tmp_path / "kore_fileformat.py"))
    monkeypatch.setenv("KORE_FFI_LIB", "/opt/kore/libkore_ffi.so")
    candidates = kore.KoreFFI._candidates()
    assert candidates[0] == str(bundled.resolve()) or Path(candidates[0]) == bundled.resolve()
    assert candidates[1] == "/opt/kore/libkore_ffi.so"
    assert candidates.index("/opt/kore/libkore_ffi.so") < len(candidates) - 1
