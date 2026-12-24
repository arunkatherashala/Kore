"""python-1 fallback: byte identity with the pre-optimisation writer, and column pruning.

Digests were recorded from the code before the fast paths were added (seeded data); the
`# Created:` timestamp is normalised before hashing.
"""

import array
import hashlib
import random
import re
import warnings

import pytest

import kore_fileformat as kore
from kore_fileformat import DataBlock, DataType

PINNED = {
    "mixed": ("484ef1cb2005a9eb11a1a408b5c6835059c9a239378f410b118d4b7ff4054ec5",
              "9000b219794e06fb4899495a98107e15677d0491cc56d7934fca5214bb7cb42a"),
    "nulls": ("a854eabd3af8d5e43841f1cf98491cef38b3e6ec333342acf7b0f686176d1346",
              "014a2b439791e50b9cd449f288b5c3d0441d4bf9db086aa6d0bfceaf956c4088"),
    "empty": ("a0cb18194bb65a0641ea793967f5031133388df6b61147ff42c203d7ca4c0b48",
              "32e90c0d183edc8e77941dbd07da423e09c267abc69479edff54d6932d77ac5f"),
    "nonstr": ("ce2d7cb2bf3fb696d1a627f70387c1985f14311adc3a95fde036530c3f95c595",
               "91f1aaa8f12f94e374aa89567de7d606751b5bf5e7c10deaba88ffa78e4ceef7"),
    "one": ("16748913ec73d443fa60580b67f25502ddb45b4da5f0b04a5280544eee91a830",
            "efe9eaf48acbb9d048dc8dc84447abbe87e4babf761f436edb222e0c5f5f0241"),
    # >1 MB of column data: exercises the threaded compress/decompress path
    "mid": ("a8455029e02934c115d0ab35cfa413d2b99c7610ceef4e6c0f4fb60ed02a63d5",
            "9f76c06e7371e9b5815be02e8dbfc5ec86bd3b2b56e22c79b159b28a3fba0477"),
}


def small_blocks():
    r = random.Random(7)
    out = {}
    n = 500
    b = DataBlock()
    b.add_column('i', DataType.I64, [r.randrange(-10**12, 10**12) for _ in range(n)])
    b.add_column('f', DataType.F64, [r.random() * 1e6 for _ in range(n)])
    b.add_column('s', DataType.STR, [r.choice(['', 'a', 'h\u00e9llo', '\u65e5\u672c\u8a9e', 'x' * 300, 'line\nbreak']) for _ in range(n)])
    b.num_rows = n
    out['mixed'] = b
    b = DataBlock()
    b.add_column('i', DataType.I64, [None if r.random() < .2 else r.randrange(100) for _ in range(n)])
    b.add_column('f', DataType.F64, [None if r.random() < .2 else r.random() for _ in range(n)])
    b.add_column('s', DataType.STR, [None if r.random() < .2 else str(r.randrange(100)) for _ in range(n)])
    b.add_column('b', DataType.BOOL, [None if r.random() < .2 else r.random() < .5 for _ in range(n)])
    b.num_rows = n
    out['nulls'] = b
    b = DataBlock()
    b.add_column('i', DataType.I64, [])
    b.add_column('s', DataType.STR, [])
    b.num_rows = 0
    out['empty'] = b
    b = DataBlock()
    b.add_column('s', DataType.STR, [1, 2.5, 'x', True])
    b.num_rows = 4
    out['nonstr'] = b
    b = DataBlock()
    b.add_column('only', DataType.I64, [1, 2, 3])
    b.num_rows = 3
    out['one'] = b
    return out


def mid_block(n=150_000):
    r = random.Random(11)
    b = DataBlock()
    b.add_column('id', DataType.I64, array.array('q', range(n)))
    b.add_column('views', DataType.I64, [r.randrange(10**6) for _ in range(n)])
    b.add_column('score', DataType.F64, array.array('d', (r.random() for _ in range(n))))
    b.add_column('title', DataType.STR, [f"t{r.randrange(10**6)} \u00e9" if i % 5 == 0 else f"t{r.randrange(10**6)}" for i in range(n)])
    b.num_rows = n
    return b


def norm_sha(path):
    d = open(path, 'rb').read()
    d = re.sub(rb'# Created: [0-9: -]{19}', b'# Created: X00000000', d)
    return hashlib.sha256(d).hexdigest()


def content_sha(block):
    h = hashlib.sha256()
    h.update(str(block.num_rows).encode())
    for c in block.columns:
        h.update(c.name.encode())
        h.update(c.dtype.name.encode())
        h.update(repr(list(c.data)).encode())
    return h.hexdigest()


def _all():
    d = small_blocks()
    d['mid'] = mid_block()
    return d


@pytest.fixture(scope="module")
def blocks():
    return _all()


@pytest.mark.parametrize("name", sorted(PINNED))
def test_python1_bytes_and_content_unchanged(name, blocks, tmp_path):
    p = tmp_path / (name + ".kore")
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        kore.write_file(p, blocks[name], layout="python-1")
        back = kore.read_file(p)
    assert (norm_sha(p), content_sha(back)) == PINNED[name]


def test_write_kore_read_kore_roundtrip(blocks, tmp_path):
    p = tmp_path / "raw.kore"
    b = blocks["mixed"]
    kore.write_kore(p, b, compression="zlib")
    assert content_sha(kore.read_kore(p)) == content_sha(kore.read_kore(p, columns=None))
    sub = kore.read_kore(p, columns=["s"])
    assert [c.name for c in sub.columns] == ["s"]
    assert list(sub.columns[0].data) == list(b.columns[2].data)


def test_column_pruning_values_and_no_decode_of_skipped(blocks, tmp_path, monkeypatch):
    p = tmp_path / "m.kore"
    b = blocks["mid"]
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        kore.write_file(p, b, layout="python-1")
    full = kore.read_file(p)
    calls = {"str": 0, "inflate": 0}
    real_str = kore._decode_str_raw
    real_decompress = kore._zlib_mod.decompress

    def spy_str(raw, n):
        calls["str"] += 1
        return real_str(raw, n)

    def spy_dec(data, *a):
        calls["inflate"] += 1
        return real_decompress(data, *a)

    monkeypatch.setattr(kore, "_decode_str_raw", spy_str)
    monkeypatch.setattr(kore._zlib_mod, "decompress", spy_dec)
    one = kore.read_file(p, columns=["views"])
    assert calls == {"str": 0, "inflate": 1}
    assert [c.name for c in one.columns] == ["views"]
    assert list(one.columns[0].data) == list(full.columns[1].data)
    two = kore.read_file(p, columns=["title", "id"])
    assert [c.name for c in two.columns] == ["title", "id"]
    assert calls["str"] == 1 and calls["inflate"] == 3
    with pytest.raises(KeyError):
        kore.read_file(p, columns=["nope"])
    assert kore.read_file(p, columns=[]).num_columns == 0


@pytest.mark.parametrize("strs", [
    ["a"] * 40,
    ["", "x", ""] * 20,                      # empty strings (zero prefix runs)
    ["ab\x00cd", "\x00", "\x00\x00\x00", "q"] * 10,   # NULs inside strings
    ["x" * 300, "y"] * 20,                   # prefix >= 256
    ["h\u00e9llo", "\u65e5\u672c\u8a9e", "\U0001f33c"] * 15,
    [str(i) for i in range(1000)],
])
def test_string_decoder_roundtrip_edge_cases(strs):
    raw = kore._str_raw_bytes(strs)
    assert kore._decode_str_raw(raw, len(strs)) == strs
