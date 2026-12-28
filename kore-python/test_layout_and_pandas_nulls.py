"""Regression tests: damaged '# Layout:' must never silently drop columns,
and pandas nulls round-trip as missing values (never the literal 'nan').

Review finding (1.9.0 / fileformat branch): damaging a byte in the
'# Layout: kore-3' header made read_file / to_pandas / to_arrow / kore inspect
return only the numeric columns with no error, because the reader fell back to
the legacy path. A kore-3 payload now requires exactly one known Layout line.
Pre-Layout legacy envelopes (version-2 payload, no Layout line) stay readable.
"""
import math

import pytest

import kore_fileformat as kore


def _block():
    b = kore.DataBlock()
    b.add_column("i", kore.DataType.I64, [1, None, 3])
    b.add_column("f", kore.DataType.F64, [1.5, None, 3.5])
    b.add_column("s", kore.DataType.STR, ["a", None, "c"])
    b.add_column("flag", kore.DataType.BOOL, [True, None, False])
    return b


def _written(tmp_path):
    p = tmp_path / "t.kore"
    kore.write_file(p, _block())
    return p, p.read_bytes()


def _with_layout(raw, layout: bytes):
    """Same envelope with the Layout value replaced and the offset fixed up."""
    data = raw.replace(b"# Layout: kore-3", b"# Layout: " + layout)
    off = int(raw[13:23]) + len(layout) - len(b"kore-3")
    return data[:13] + f"{off:010d}".encode() + data[23:]


DAMAGED = [
    # one damaged byte in the prefix: the line is no longer a Layout line
    lambda raw: raw.replace(b"# Layout: kore-3", b"# LayouX: kore-3"),
    # one damaged byte in the value
    lambda raw: raw.replace(b"# Layout: kore-3", b"# Layout: kore-X"),
    # Layout line blanked out (same length, offset still valid)
    lambda raw: raw.replace(b"# Layout: kore-3", b"#" + b" " * 15),
    # a different known layout, and a future layout, over a kore-3 payload
    lambda raw: _with_layout(raw, b"native-1"),
    lambda raw: _with_layout(raw, b"python-1"),
    lambda raw: _with_layout(raw, b"kore-9"),
    # duplicate Layout lines
    lambda raw: _with_layout(raw.replace(b"# Layout: kore-3\n",
                                          b"# Layout: kore-3\n# Layout: kore-3\n"), b"kore-3"),
]


@pytest.mark.parametrize("damage", DAMAGED)
def test_damaged_layout_is_loud_everywhere(tmp_path, damage):
    p, raw = _written(tmp_path)
    p.write_bytes(damage(raw))
    with pytest.raises(ValueError, match="(?i)layout"):
        kore.read_file(p)
    with pytest.raises(ValueError, match="(?i)layout"):
        kore.read_file(p, columns=["i"])
    with pytest.raises(ValueError, match="(?i)layout"):
        kore.kore_header(p)
    with pytest.raises(ValueError, match="(?i)layout"):
        kore._cli_inspect(str(p))
    pd = pytest.importorskip("pandas")
    with pytest.raises(ValueError, match="(?i)layout"):
        kore.to_pandas(p)
    pytest.importorskip("pyarrow")
    with pytest.raises(ValueError, match="(?i)layout"):
        kore.to_arrow(p)
    import kore_mcp_server as mcp
    with pytest.raises(ValueError, match="(?i)layout"):
        mcp.kore_inspect(str(p))


def test_good_file_still_reads_all_columns(tmp_path):
    p, _ = _written(tmp_path)
    got = kore.read_file(p)
    assert [c.name for c in got.columns] == ["i", "f", "s", "flag"]
    assert list(got.columns[2].data) == ["a", None, "c"]
    assert "# Layout: kore-3" in kore.kore_header(p)


def test_legacy_envelope_without_layout_still_inspects():
    # Pre-Layout legacy files (version-2 payload) must not break.
    from pathlib import Path
    legacy = Path(__file__).parent / "fixtures" / "legacy_v3.kore"
    assert "# Schema:" in kore.kore_header(legacy)


def test_schema_payload_mismatch_is_loud(tmp_path):
    p, raw = _written(tmp_path)
    p.write_bytes(raw.replace(b"#   s STR", b"#   s I64"))
    with pytest.raises(ValueError, match="disagrees"):
        kore.read_file(p)
    with pytest.raises(ValueError, match="disagrees"):
        kore.kore_header(p)


# --------------------------------------------------------------------- pandas

def test_to_pandas_preserves_none(tmp_path):
    pd = pytest.importorskip("pandas")
    p, _ = _written(tmp_path)
    df = kore.to_pandas(p)
    assert list(df.columns) == ["i", "f", "s", "flag"]
    assert df["i"].tolist()[0] == 1 and pd.isna(df["i"].tolist()[1])
    assert df["f"].tolist()[0] == 1.5 and pd.isna(df["f"].tolist()[1])
    assert df["s"].tolist()[0] == "a" and pd.isna(df["s"].tolist()[1])
    assert bool(df["flag"].tolist()[0]) is True and pd.isna(df["flag"].tolist()[1])
    # nullable dtypes carry the missing values; nothing was invented
    assert str(df["i"].dtype) == "Int64"
    assert str(df["f"].dtype) == "Float64"
    assert str(df["flag"].dtype) == "boolean"


def test_to_pandas_no_nulls_keeps_plain_dtypes(tmp_path):
    pd = pytest.importorskip("pandas")
    b = kore.DataBlock()
    b.add_column("i", kore.DataType.I64, [1, 2])
    b.add_column("f", kore.DataType.F64, [1.5, 2.5])
    b.add_column("flag", kore.DataType.BOOL, [True, False])
    p = tmp_path / "t.kore"
    kore.write_file(p, b)
    df = kore.to_pandas(p)
    assert str(df["i"].dtype) == "int64"
    assert str(df["f"].dtype) == "float64"
    assert str(df["flag"].dtype) == "bool"


def test_from_pandas_missing_is_none_not_nan_string(tmp_path):
    pd = pytest.importorskip("pandas")
    np = pytest.importorskip("numpy")
    df = pd.DataFrame({
        "i": pd.array([1, None], dtype="Int64"),
        "f": pd.array([1.5, None], dtype="Float64"),
        "g": [1.5, np.nan],                      # plain float NaN stays NaN
        "s": ["a", None],
        "t": pd.array(["x", pd.NA], dtype="string"),
        "flag": pd.array([True, None], dtype="boolean"),
    })
    p = tmp_path / "t.kore"
    kore.from_pandas(p, df)
    got = {c.name: (c.dtype.name, list(c.data)) for c in kore.read_file(p).columns}
    assert got["i"] == ("I64", [1, None])
    assert got["f"] == ("F64", [1.5, None])
    assert got["g"][0] == "F64" and got["g"][1][0] == 1.5 and math.isnan(got["g"][1][1])
    assert got["s"] == ("STR", ["a", None])
    assert got["t"] == ("STR", ["x", None])
    assert got["flag"] == ("BOOL", [True, None])
    assert "nan" not in [v for _, vals in got.values() for v in vals if isinstance(v, str)]


def test_pandas_roundtrip_with_nulls(tmp_path):
    pd = pytest.importorskip("pandas")
    p, _ = _written(tmp_path)
    df = kore.to_pandas(p)
    q = tmp_path / "roundtrip.kore"
    kore.from_pandas(q, df)
    got = {c.name: list(c.data) for c in kore.read_file(q).columns}
    assert got == {"i": [1, None, 3], "f": [1.5, None, 3.5],
                   "s": ["a", None, "c"], "flag": [True, None, False]}
