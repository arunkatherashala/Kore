"""Preview rows off by default, loud layout rejection, header escaping
(exit tests E1, E2, E4, E5 of docs/reviews/PR_PREVIEW_DEFAULT.md)."""
import pytest
import kore_fileformat as kore

NATIVE = kore.KoreFFI.is_available()
EVIL = "a\n# Layout: evil"


def _block(names=("id", "name")):
    b = kore.DataBlock()
    b.add_column(names[0], kore.DataType.I64, [91827, 91828, 91829, 91830, 91831, 91832, 91833])
    b.add_column(names[1], kore.DataType.STR,
                 ["zebra-secret", "yak-secret", "xerus-secret", "wolf-secret", "vole-secret", "urial-secret", "tapir-secret"])
    return b


@pytest.fixture(params=["python-1", "native-1", "legacy"])
def mode(request, monkeypatch):
    # kore-3 is the default layout now (tested in test_canonical_kore3.py); pin the older layouts
    if request.param in ("python-1", "native-1"):
        monkeypatch.setenv("KORE_LAYOUT", request.param)
    if request.param == "python-1":
        monkeypatch.setattr(kore.KoreFFI, "is_available", classmethod(lambda cls: False))
        monkeypatch.setattr(kore, "_native_fallback_warned", True)
    elif not NATIVE:
        pytest.skip("native library unavailable")
    elif request.param == "legacy":
        monkeypatch.setenv("KORE_LEGACY_LAYOUT", "1")
    return request.param


def _write(path, block, mode, **kw):
    kore.write_file(path, block, **kw)
    return kore.kore_header(path)


def test_default_has_no_row_data(tmp_path, mode):
    p = tmp_path / "d.kore"
    h = _write(p, _block(), mode)
    assert "91828" not in h and "Preview (first 0 rows)" in h
    if mode != "legacy":  # legacy dialect needs its string dictionary in the header
        assert "secret" not in h
    else:
        assert h.count("StringDictJ") == 1  # documented format question, only the dict
        assert "id=" not in h and "name=" not in h
    assert kore.read_file(p).num_rows == 7


def test_opt_in_and_cap_and_none(tmp_path, mode):
    p = tmp_path / "d.kore"
    h = _write(p, _block(), mode, preview_rows=5)
    assert h.count("#   [") == 5 and "91828" in h
    assert _write(p, _block(), mode, preview_rows=None).count("#   [") == 0
    assert _write(p, _block(), mode, preview_rows=-3).count("#   [") == 0
    big = kore.DataBlock()
    big.add_column("x", kore.DataType.I64, list(range(500)))
    assert _write(p, big, mode, preview_rows=10**9).count("#   [") == kore.MAX_PREVIEW_ROWS


def test_injection_roundtrip(tmp_path, mode):
    p = tmp_path / "d.kore"
    h = _write(p, _block((EVIL, "[b c")), mode, preview_rows=2)
    assert sum(l.startswith("# Layout:") for l in h.split("\n")) <= 1
    assert not any(l.startswith("# Layout: evil") for l in h.split("\n"))
    got = kore.read_file(p)
    assert [c.name for c in got.columns] == [EVIL, "[b c"]
    assert list(got.columns[0].data)[:2] == [91827, 91828]


def test_hybrid_default_and_none(tmp_path):
    p = tmp_path / "d.hkore"
    kore.write_hybrid(p, _block())
    assert "91828" not in kore.read_hybrid_header(p)
    kore.write_hybrid(p, _block(), preview_rows=None)
    h = kore.read_hybrid_header(p)
    assert "91828" not in h and "ALL rows" not in h
    kore.write_hybrid(p, _block(), preview_rows=3)
    assert kore.read_hybrid_header(p).count("#   [") == 3
    kore.write_hybrid(p, _block((EVIL, "n")))
    assert not any(l.startswith("# Layout: evil") for l in kore.read_hybrid_header(p).split("\n"))
    assert kore.read_hybrid(p).columns[0].name == EVIL


def _patch_layout(path, new):
    raw = path.read_bytes()
    old = b"# Layout: " + next(n for n in (b"native-1", b"python-1", b"kore-3") if b"# Layout: " + n in raw)
    assert old in raw
    path.write_bytes(raw.replace(old, b"# Layout: " + new.ljust(len(old) - 10).encode()))


def test_unknown_layout_refused_with_name(tmp_path, monkeypatch):
    p = tmp_path / "d.kore"
    kore.write_file(p, _block())
    _patch_layout(p, "zzz-9")
    for kw in ({}, {"columns": ["id"]}):
        with pytest.raises(ValueError, match="zzz-9"):
            kore.read_file(p, **kw)


def test_hybrid_refuses_kore_v3(tmp_path):
    p = tmp_path / "d.kore"
    kore.write_file(p, _block())
    with pytest.raises(ValueError, match="read_file"):
        kore.read_hybrid(p)


def test_read_kore_refuses_envelope(tmp_path):
    p = tmp_path / "d.kore"
    kore.write_file(p, _block())
    with pytest.raises(ValueError, match="read_file"):
        kore.read_kore(p)
    q = tmp_path / "raw.kore"
    kore.write_kore(q, _block())
    assert kore.read_kore(q).num_rows == 7
