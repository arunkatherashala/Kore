"""Round 4: columns decoded in Rust straight into Arrow layout. Every path must agree exactly with round 3
(KORE_PY_R4=0): same bytes written, same values, same errors."""
import gc, struct, sys
from pathlib import Path
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import kore_fileformat as kf
from test_native_table_cross import _block
from test_r3_speed import _all_tables, I, F, S, B

pa = pytest.importorskip('pyarrow')
pytestmark = pytest.mark.skipif(kf._r4_lib() is None, reason='needs a kore-ffi build with the kore_arrow_* exports')

def _eq(a, b):
    """Same length, types and values; floats by their bits."""
    key = lambda v: struct.pack('<d', v) if type(v) is float else (type(v), v)
    return list(map(key, a)) == list(map(key, b))


N = 70_000  # above the 65,536 rows of one parallel task
EXTRA = {
    'nulls_big': lambda: _block([
        ('s', S, [None if i % 3 == 0 else ['', 'caf\u00e9', '\U0001F600', 'plain'][i % 4] for i in range(N)]),
        ('uniq', S, [None if i % 7 == 0 else f'\u4e2d{i}' for i in range(N)]),
        ('hex', S, [None if i % 5 == 0 else f'{i * 2654435761 % 2**64:016x}' for i in range(N)]),
        ('all_null', S, [None] * N),
        ('empties', S, [''] * N),
        ('f', F, [None if i % 4 == 0 else i / 7 for i in range(N)]),
        ('b', B, [None if i % 6 == 0 else i % 2 == 0 for i in range(N)]),
        ('i', I, [None if i % 9 == 0 else (1 << 53) + 1 + i for i in range(N)])]),
    'extremes': lambda: _block([
        ('i', I, [-(1 << 63), (1 << 63) - 1, 0, (1 << 53) + 1]), ('f', F, [float('nan'), -0.0, float('inf'), 5e-324]),
        ('s', S, ['', '\x00', 'a\x00b', '\U0001F600']), ('b', B, [True, False, True, True])]),
    'one_null_string': lambda: _block([('s', S, [None])]),
    'empty': lambda: _block([('s', S, []), ('i', I, []), ('f', F, []), ('b', B, [])]),
}
TABLES = {**dict(_all_tables()), **{k: f() for k, f in EXTRA.items()}}


@pytest.fixture
def r4(monkeypatch):
    class C:
        def off(self): monkeypatch.setenv('KORE_PY_R4', '0')
        def on(self): monkeypatch.delenv('KORE_PY_R4', raising=False)
    return C()


@pytest.mark.parametrize('name', list(TABLES))
def test_same_bytes_and_values_as_round3(name, tmp_path, r4):
    block = TABLES[name]
    p, q = tmp_path / 'r3.kore', tmp_path / 'r4.kore'
    r4.off(); kf.write_file(str(p), block)
    old, old_t = kf.read_file(str(p)), kf.to_arrow(str(p))
    r4.on(); kf.write_file(str(q), block)
    assert p.read_bytes() == q.read_bytes()
    new, new_t = kf.read_file(str(q)), kf.to_arrow(str(q))
    new_t.validate(full=True)
    assert new_t.schema == old_t.schema and new_t.num_rows == old_t.num_rows
    assert [c.name for c in new.columns] == [c.name for c in old.columns]
    for a, b in zip(old.columns, new.columns):
        assert a.dtype == b.dtype and type(a.data) is type(b.data)
        assert _eq(list(a.data), list(b.data)), a.name
        assert _eq(new_t.column(a.name).to_pylist(), list(a.data)), a.name
        assert new_t.column(a.name).null_count == sum(v is None for v in a.data)


def test_the_new_reader_is_used(tmp_path, r4, monkeypatch):
    p = str(tmp_path / 'a.kore')
    kf.write_file(p, TABLES['nulls_big'])

    def boom(*a, **k):
        raise AssertionError('round 3 reader used')
    monkeypatch.setattr(kf, '_r3_arrow', boom)
    monkeypatch.setattr(kf, '_table_read_cols', boom)
    kf.to_arrow(p); kf.read_file(p); kf.read_arrays(p, ['i'])


def test_projection_and_errors(tmp_path, r4):
    p = tmp_path / 'a.kore'
    kf.write_file(str(p), TABLES['nulls_big'])
    assert kf.to_arrow(str(p), columns=['b', 's']).column_names == ['b', 's']
    assert [c.name for c in kf.read_file(str(p), columns=['b', 's']).columns] == ['b', 's']
    raw = p.read_bytes()
    for label, data, cols in (('missing', raw, ['nope']), ('flip', raw[:-1] + bytes([raw[-1] ^ 1]), None), ('cut', raw[:-9], None)):
        p.write_bytes(data)
        for fn in (kf.read_file, kf.to_arrow):
            seen = []
            for m in (r4.off, r4.on):
                m()
                with pytest.raises(Exception) as e:
                    fn(str(p), columns=cols)
                seen.append((type(e.value), str(e.value)))
            assert seen[0] == seen[1], (label, seen)


def test_columns_outlive_table_and_file(tmp_path):
    p = tmp_path / 'a.kore'
    kf.write_file(str(p), TABLES['nulls_big'])
    want = [c.data for c in TABLES['nulls_big'].columns if c.name == 'uniq'][0]
    t = kf.to_arrow(str(p))
    part = t.column('uniq').chunk(0).slice(100, 5000)
    del t
    p.unlink()  # no mapping of the file may be left
    gc.collect()
    junk = [bytearray(1 << 20) for _ in range(20)]
    assert part.to_pylist() == list(want[100:5100])
    del junk


def test_native_memory_is_freed(tmp_path, monkeypatch):
    p = str(tmp_path / 'a.kore')
    kf.write_file(p, TABLES['nulls_big'])
    lib, live = kf._r4_lib(), []
    init, dele = kf._NativeColumn.__init__, kf._NativeColumn.__del__
    monkeypatch.setattr(kf._NativeColumn, '__init__', lambda self, l, h: (live.append(1), init(self, l, h))[1])
    monkeypatch.setattr(kf._NativeColumn, '__del__', lambda self: (live.pop(), dele(self))[1])
    t = kf.to_arrow(p)
    assert len(live) == t.num_columns
    keep = t.column('s')
    del t
    gc.collect()
    assert len(live) == 1
    del keep
    kf.read_file(p)
    gc.collect()
    assert not live


def test_null_string_lists_with_other_types_are_unchanged(tmp_path, r4):
    for vals in ([None, 'a', 5], [None, b'x', 'y'], [None, 1.5, True], ['a\x00b', None]):
        out = []
        for i, m in enumerate((r4.off, r4.on)):
            m()
            p = tmp_path / f'{i}.kore'
            kf.write_file(str(p), _block([('s', S, vals * 3)]))
            out.append(p.read_bytes())
        assert out[0] == out[1], vals
