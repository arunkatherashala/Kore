"""Round 5: columns encoded and decoded on their own threads. Every path must agree exactly with round 4
(KORE_PY_R5=0): same bytes written, same values and types read."""
import array, sys
from pathlib import Path
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import kore_fileformat as kf
from test_native_table_cross import _block
from test_r3_speed import I, F, S, B
from test_r4_speed import TABLES as R4_TABLES, _eq

pa = pytest.importorskip('pyarrow')
pytestmark = pytest.mark.skipif(kf._r5_lib() is None, reason='needs a kore-ffi build with the kore_encode* exports')


def _limits(n):
    return _block([('half', S, [f'v{i // 2}' for i in range(n)]), ('below', S, [f'v{i % (n // 2 - 1)}' for i in range(n)]),
                   ('above', S, [f'v{i % (n // 2 + 1)}' for i in range(n)]), ('uniq', S, [f'\u00e9{i}' for i in range(n)])])


TABLES = {**R4_TABLES, **{f'dict_limit_{n}': _limits(n) for n in (65_535, 65_536, 65_537, 131_072, 131_073)},
          'nul_inside': _block([('s', S, ['a\x00b', '', 'c'] * 100), ('i', I, list(range(300)))]),
          'odd_bools': _block([('b', B, [True, False, None, True]), ('c', B, [1, 0, 1, 1])])}


@pytest.fixture(autouse=True)
def always(monkeypatch):
    monkeypatch.setattr(kf, '_R5_MIN', 0)


@pytest.mark.parametrize('name', list(TABLES))
def test_same_bytes_and_values_as_round4(name, tmp_path, monkeypatch):
    block, p, q = TABLES[name], str(tmp_path / 'r4.kore'), str(tmp_path / 'r5.kore')
    monkeypatch.setenv('KORE_PY_R5', '0')
    kf.write_file(p, block)
    old = kf.read_file(p)
    monkeypatch.delenv('KORE_PY_R5')
    kf.write_file(q, block)
    assert Path(p).read_bytes() == Path(q).read_bytes()
    for columns in (None, [c.name for c in old.columns][::-1]):
        new = kf.read_file(q, columns)
        assert new.num_rows == old.num_rows and [c.name for c in new.columns] == (columns or [c.name for c in old.columns])
        for b in new.columns:
            a = old.get_column(b.name)
            assert a.dtype == b.dtype and type(a.data) is type(b.data) and _eq(list(a.data), list(b.data)), a.name
    t = kf.to_arrow(q)
    t.validate(full=True)
    r = str(tmp_path / 'arrow.kore')
    if old.num_rows:  # Arrow input, also sliced (validity bitmaps that start inside a byte)
        kf.from_arrow(r, t)
        assert Path(r).read_bytes() == Path(q).read_bytes()
        if old.num_rows > 11:
            kf.from_arrow(r, t.slice(5))
            assert kf.to_arrow(r).equals(t.slice(5)) or any(v != v for c in old.columns for v in c.data)


def test_the_new_paths_are_used(tmp_path, monkeypatch):
    p, q = tmp_path / 'a.kore', tmp_path / 'b.kore'
    kf.write_file(str(q), TABLES['nulls_big'])

    def boom(*a, **k):
        raise AssertionError('older path used')
    monkeypatch.setattr(kf, '_native_table_file', boom)
    monkeypatch.setattr(kf, '_r4_table_cols', boom)
    kf.write_file(str(p), TABLES['nulls_big'])
    assert p.read_bytes() == q.read_bytes()
    assert len(kf.read_file(str(p)).columns) == 8


def test_small_tables_keep_the_serial_path(tmp_path, monkeypatch):
    monkeypatch.setattr(kf, '_R5_MIN', 200_000)
    assert kf._r5_write(tmp_path / 'x.kore', TABLES['odd_bools']) is False and not (tmp_path / 'x.kore').exists()


@pytest.mark.parametrize('bad', [['a', 'b\ud800'] * 50, ['a', 5] * 50])
def test_unusual_values_behave_as_before(bad, tmp_path, monkeypatch):
    def run(p):
        try:
            kf.write_file(str(p), _block([('i', I, list(range(100))), ('s', S, bad)]))
            return p.read_bytes()
        except Exception as e:
            return type(e), str(e)
    monkeypatch.setenv('KORE_PY_R5', '0')
    old = run(tmp_path / 'a')
    monkeypatch.delenv('KORE_PY_R5')
    assert run(tmp_path / 'b') == old


def test_corrupt_files_are_refused_as_before(tmp_path, monkeypatch):
    p = tmp_path / 'a.kore'
    kf.write_file(str(p), TABLES['nul_inside'])
    good = p.read_bytes()

    def run():
        try:
            return [list(c.data) for c in kf.read_file(str(p)).columns]
        except Exception as e:
            return type(e), str(e)
    for at in range(0, len(good), max(1, len(good) // 150)):
        p.write_bytes(good[:at] + bytes([good[at] ^ 1]) + good[at + 1:])
        monkeypatch.setenv('KORE_PY_R5', '0')
        old = run()
        monkeypatch.delenv('KORE_PY_R5')
        assert run() == old, at
    p.write_bytes(good[:-1])
    with pytest.raises(Exception):
        kf.read_file(str(p))


def test_columns_outlive_the_file_and_arrays_are_writable(tmp_path):
    p = tmp_path / 'a.kore'
    kf.write_file(str(p), _block([('i', I, list(range(1000))), ('f', F, [i / 3 for i in range(1000)])]))
    r = kf.read_arrays(str(p))
    p.unlink()
    assert isinstance(r['i'], array.array) and r['i'][999] == 999
    r['f'].append(1.0)
    assert r['f'][998] == 998 / 3
