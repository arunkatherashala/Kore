"""Round 3: Arrow-layout buffers, memory-mapped reads, zero-copy writes. Every new path must agree exactly with
the round 2 path (KORE_PY_R3=0): same bytes written, same values read, same errors."""
import math, os, random, struct, sys
from pathlib import Path
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import kore_fileformat as kf
from test_native_table_cross import _tables, _same, _block, _bits

pytest.importorskip('zstandard')
R3 = kf._r3_lib() is not None
need_r3 = pytest.mark.skipif(not R3, reason='needs a kore-ffi build with the round 3 exports')
pa = pytest.importorskip('pyarrow')
I, F, S, B = kf.DataType.I64, kf.DataType.F64, kf.DataType.STR, kf.DataType.BOOL


@pytest.fixture
def r2(monkeypatch):
    """context: switch round 3 off"""
    class C:
        def off(self): monkeypatch.setenv('KORE_PY_R3', '0')
        def on(self): monkeypatch.delenv('KORE_PY_R3', raising=False)
    return C()


def _write(path, block, mode, r2):
    (r2.off if mode == 'r2' else r2.on)()
    kf.write_file(str(path), block)
    r2.on()
    return Path(path).read_bytes()


def _big():
    rnd = random.Random(11)
    n = 70_000  # above the 65,536-row threshold of the parallel paths
    words = [f'w{rnd.getrandbits(30):x}' for i in range(900)] + ['', 'caf\u00e9', '\u4e2d\u6587', '\U0001F600']
    return _block([
        ('i', I, [rnd.randint(-(1 << 62), 1 << 62) for _ in range(n)]),
        ('i_null', I, [None if i % 5 == 0 else i * 3 for i in range(n)]),
        ('f', F, [rnd.random() for _ in range(n)]),
        ('f_null', F, [None if i % 9 == 0 else float(i) for i in range(n)]),
        ('b', B, [i % 3 == 0 for i in range(n)]),
        ('b_null', B, [None if i % 4 == 0 else i % 2 == 0 for i in range(n)]),
        ('s', S, [words[rnd.randrange(len(words))] for _ in range(n)]),
        ('s_null', S, [None if i % 6 == 0 else words[i % len(words)] for i in range(n)]),
        ('s_uniq', S, [f'u{i}' for i in range(n)]),
    ])


def _all_tables():
    t = dict(_tables())
    t['big'] = _big()
    t['nul_in_string'] = _block([('s', S, ['a\x00b', 'c', '', '\x00'])])
    t['unicode_only'] = _block([('s', S, ['\u00e9', '\u4e2d', 'a', ''] * 5)])
    t['non_str_values'] = _block([('s', S, ['a', 5, 2.5, 'z'])])
    return t


@need_r3
@pytest.mark.parametrize('name', list(_all_tables().keys()))
def test_written_bytes_identical_to_round2(name, tmp_path, r2):
    block = _all_tables()[name]
    a = _write(tmp_path / 'a.kore', block, 'r2', r2)
    b = _write(tmp_path / 'b.kore', block, 'r3', r2)
    assert a == b


@need_r3
@pytest.mark.parametrize('name', list(_all_tables().keys()))
def test_read_paths_identical(name, tmp_path, r2):
    block = _all_tables()[name]
    p = tmp_path / 'x.kore'
    _write(p, block, 'r2', r2)
    r2.off(); old = kf.read_file(str(p)); old_arrow = kf.to_arrow(str(p)); r2.on()
    new = kf.read_file(str(p))
    _same(old, new, name)
    t = kf.to_arrow(str(p))
    assert t.schema == old_arrow.schema, name
    assert t.num_rows == old_arrow.num_rows
    for c in t.column_names:
        assert [_bits(v) if isinstance(v, float) else v for v in t.column(c).to_pylist()] == \
               [_bits(v) if isinstance(v, float) else v for v in old_arrow.column(c).to_pylist()], (name, c)
    if block.num_rows:
        cols = [c.name for c in block.columns][::-1][:2]
        _same(kf.read_file(str(p), columns=cols), old_sel(old, cols), name)
        assert kf.to_arrow(str(p), columns=cols).column_names == cols


def old_sel(block, cols):
    out = kf.DataBlock(num_rows=block.num_rows)
    for c in cols:
        col = block.get_column(c)
        out.add_column(c, col.dtype, col.data)
    return out


@need_r3
def test_dictionary_arrow_and_buffers(tmp_path, r2):
    block = _big()
    p = tmp_path / 'd.kore'
    _write(p, block, 'r3', r2)
    plain = kf.to_arrow(str(p))
    d = kf.to_arrow(str(p), dictionary=True)
    assert pa.types.is_dictionary(d.column('s').type) and pa.types.is_string(plain.column('s').type)
    for c in ('s', 's_null', 's_uniq'):
        assert d.column(c).to_pylist() == plain.column(c).to_pylist(), c
        assert d.column(c).null_count == plain.column(c).null_count
    arrs = kf.read_arrays(str(p), buffers=True)
    assert set(arrs) == set(block.get_column(c.name).name for c in block.columns)
    assert arrs['i'].to_pylist() == block.get_column('i').data
    assert arrs['i'].to_numpy(zero_copy_only=True).dtype.kind == 'i'


@need_r3
def test_numpy_and_pyarrow_inputs_zero_copy(tmp_path, r2):
    np = pytest.importorskip('numpy')
    n = 100_000
    rnd = random.Random(3)
    ints = [rnd.randint(-(1 << 63), (1 << 63) - 1) for _ in range(n)]
    floats = [rnd.random() for _ in range(n)]
    strs = [f's{i % 997}\u00e9' for i in range(n)]
    ref = _block([('i', I, ints), ('f', F, floats), ('s', S, strs)])
    base = _write(tmp_path / 'ref.kore', ref, 'r2', r2)
    np_block = _block([('i', I, np.array(ints, dtype=np.int64)), ('f', F, np.array(floats)), ('s', S, strs)])
    assert _write(tmp_path / 'np.kore', np_block, 'r3', r2) == base
    pa_block = _block([('i', I, pa.array(ints)), ('f', F, pa.array(floats)),
                       ('s', S, pa.chunked_array([pa.array(strs[:40000]), pa.array(strs[40000:])]))])
    assert _write(tmp_path / 'pa.kore', pa_block, 'r3', r2) == base
    # nulls and a sliced array
    with_null = [None if i % 7 == 0 else v for i, v in enumerate(ints)]
    nb = _block([('i', I, pa.array(with_null)[5:]), ('f', F, pa.array(floats)[5:]), ('s', S, pa.array(strs)[5:])])
    expect = _block([('i', I, with_null[5:]), ('f', F, floats[5:]), ('s', S, strs[5:])])
    assert _write(tmp_path / 'sl.kore', nb, 'r3', r2) == _write(tmp_path / 'sl2.kore', expect, 'r2', r2)
    # int32 / float32 / large_string arrow arrays are cast exactly
    small = _block([('i', I, pa.array([1, 2, None], pa.int32())), ('f', F, pa.array([1.5, None, 2.0], pa.float32())),
                    ('s', S, pa.array(['a', None, 'c'], pa.large_string()))])
    p = tmp_path / 'small.kore'
    kf.write_file(str(p), small)
    got = kf.read_file(str(p))
    assert list(got.get_column('i').data) == [1, 2, None]
    assert list(got.get_column('f').data) == [1.5, None, 2.0]
    assert list(got.get_column('s').data) == ['a', None, 'c']


def test_without_round3_and_without_pyarrow_inputs(tmp_path, monkeypatch):
    """KORE_PY_R3=0 is the old behaviour, numpy / arrow inputs still write (as lists)."""
    monkeypatch.setenv('KORE_PY_R3', '0')
    np = pytest.importorskip('numpy')
    b = _block([('i', I, np.array([1, 2, 3], dtype=np.int64)), ('s', S, pa.array(['x', None, 'z']))])
    p = tmp_path / 'o.kore'
    kf.write_file(str(p), b)
    got = kf.read_file(str(p))
    assert list(got.get_column('i').data) == [1, 2, 3] and list(got.get_column('s').data) == ['x', None, 'z']


@need_r3
def test_r3_written_file_decodes_in_pure_python(tmp_path, r2, monkeypatch):
    block = _big()
    p = tmp_path / 'p.kore'
    _write(p, block, 'r3', r2)
    monkeypatch.setenv('KORE_K3_READER', 'python')
    got = kf.read_file(str(p))
    for c in block.columns:
        assert list(got.get_column(c.name).data) == list(c.data), c.name


@need_r3
def test_errors_unchanged(tmp_path, r2):
    p = tmp_path / 'e.kore'
    _write(p, _block([('a', I, [1, 2, 3])]), 'r3', r2)
    with pytest.raises(KeyError):
        kf.read_file(str(p), columns=['nope'])
    with pytest.raises(FileNotFoundError):
        kf.read_file(str(tmp_path / 'missing.kore'))
    bad = tmp_path / 'bad.kore'
    raw = bytearray(p.read_bytes())
    raw[-3] ^= 0xFF
    bad.write_bytes(bytes(raw))
    errs = []
    for mode in ('0', None):
        if mode: os.environ['KORE_PY_R3'] = mode
        else: os.environ.pop('KORE_PY_R3', None)
        try:
            kf.read_file(str(bad))
            errs.append(None)
        except Exception as e:
            errs.append((type(e), str(e)))
    os.environ.pop('KORE_PY_R3', None)
    assert errs[0] == errs[1] and errs[0] is not None
    with pytest.raises(ValueError):
        kf.write_file(str(tmp_path / 'o.kore'), _block([('a', I, [1 << 70])]))


@need_r3
def test_from_arrow_zero_copy_matches_lists(tmp_path, r2):
    n = 50_000
    t = pa.table({'i': pa.array([None if i % 11 == 0 else i - 25_000 for i in range(n)], pa.int32()),
                  'u': pa.array(list(range(n)), pa.uint8() if False else pa.int64()),
                  'f': pa.array([None if i % 13 == 0 else i / 7 for i in range(n)], pa.float32()),
                  's': pa.array([None if i % 17 == 0 else f's{i}\u00e9' for i in range(n)]),
                  'b': pa.array([i % 2 == 0 for i in range(n)])})
    r2.off(); kf.from_arrow(str(tmp_path / 'a.kore'), t); r2.on()
    kf.from_arrow(str(tmp_path / 'b.kore'), t)
    assert (tmp_path / 'a.kore').read_bytes() == (tmp_path / 'b.kore').read_bytes()


@pytest.mark.parametrize('r3', ['0', None])
def test_from_arrow_null_strings_stay_null(tmp_path, monkeypatch, r3):
    """Was silent corruption on origin/fileformat: null strings were written as the text 'None'."""
    if r3: monkeypatch.setenv('KORE_PY_R3', r3)
    else: monkeypatch.delenv('KORE_PY_R3', raising=False)
    t = pa.table({'s': pa.array(['a', None, 'c', None, '\u00e9']), 'i': pa.array([1, None, 3, 4, 5])})
    p = tmp_path / 'n.kore'
    kf.from_arrow(str(p), t)
    got = kf.read_file(str(p))
    assert list(got.get_column('s').data) == ['a', None, 'c', None, '\u00e9']
    assert list(got.get_column('i').data) == [1, None, 3, 4, 5]
    assert kf.to_arrow(str(p)).column('s').to_pylist() == ['a', None, 'c', None, '\u00e9']
