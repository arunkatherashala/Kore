"""Round 2: kore-3 files written by the Rust fast writer (transforms 7-9 allowed) are read back exactly by
the native table reader, by the pure-Python decoder (no library) and by the Arrow path; the pure-Python
packed-block decoder agrees with the spec on hand-built blocks."""
import array, math, os, random, struct, sys
from pathlib import Path
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import kore_fileformat as kf

pytest.importorskip('zstandard')
TABLE = kf._table_lib() is not None
need_native = pytest.mark.skipif(not TABLE, reason='needs a kore-ffi build with kore_write_table')
HERE = Path(__file__).resolve().parent
PACKED = HERE.parent / 'tests' / 'fixtures' / 'canonical' / 'packed'


def _bits(x):
    return struct.pack('<d', x)


def _norm(col):
    d = list(col.data)
    if col.dtype == kf.DataType.F64:
        return [None if v is None else _bits(v) for v in d]
    return d


def _arrow_bits(col):
    return [_bits(v) if isinstance(v, float) else v for v in col.to_pylist()]


def _same(a, b, why=''):
    assert a.num_rows == b.num_rows, why
    assert [c.name for c in a.columns] == [c.name for c in b.columns], why
    for x, y in zip(a.columns, b.columns):
        assert x.dtype == y.dtype, (why, x.name)
        assert _norm(x) == _norm(y), (why, x.name)


def _block(cols):
    b = kf.DataBlock()
    for name, dt, data in cols:
        b.add_column(name, dt, data)
    return b


def _tables():
    I, F, S, B = kf.DataType.I64, kf.DataType.F64, kf.DataType.STR, kf.DataType.BOOL
    rnd = random.Random(7)
    extremes = [-(1 << 63), (1 << 63) - 1, (1 << 53) + 1, -(1 << 53) - 1, 0, -1, 1]
    nan_payload = struct.unpack('<d', struct.pack('<Q', 0x7ff8000000001234))[0]
    out = {}
    out['empty'] = _block([('a', I, []), ('b', F, []), ('c', S, []), ('d', B, [])])
    out['one_row'] = _block([('a', I, [(1 << 63) - 1]), ('b', F, [-0.0]), ('c', S, ['x']), ('d', B, [True])])
    out['all_null_row'] = _block([('a', I, [None]), ('b', F, [None]), ('c', S, [None]), ('d', B, [None])])
    n = 9000  # more than two 4096-value packed blocks
    out['mixed'] = _block([
        ('i_ext', I, [extremes[i % len(extremes)] for i in range(n)]),
        ('i_null', I, [None if i % 7 == 0 else rnd.randint(-10**12, 10**12) for i in range(n)]),
        ('i_sorted', I, [i * 3 + (1 << 60) for i in range(n)]),
        ('i_const', I, [42] * n),
        ('i_big_steps', I, [(i * 0x4000000000000001 + 5) % (1 << 63) - (1 << 62) for i in range(n)]),
        ('f', F, [None if i % 5 == 0 else (nan_payload if i % 11 == 0 else (-0.0 if i % 13 == 0 else i / 7)) for i in range(n)]),
        ('s_dict', S, [None if i % 9 == 0 else f'k{i % 40} \u00e9\u4e2d\U0001F33C' for i in range(n)]),
        ('s_wide_dict', S, [f'w{i % 700}' for i in range(n)]),
        ('s_unique', S, [f'u{i}-{rnd.random()}' for i in range(n)]),
        ('s_empty_null', S, ['' if i % 2 else None for i in range(n)]),
        ('b', B, [None if i % 6 == 0 else bool(i % 3) for i in range(n)]),
    ])
    out['nonascii_only'] = _block([('s', S, ['\u00fc\u00f1\u00ee', '\U0001F600', '', None, '\u4e2d' * 50] * 400)])
    return out


@need_native
@pytest.mark.parametrize('compat', [False, True])
def test_native_written_file_reads_exactly_everywhere(tmp_path, monkeypatch, compat):
    pa = pytest.importorskip('pyarrow')
    for name, blk in _tables().items():
        data = kf._native_table_file(blk, compat=compat)
        assert data is not None and data[:5] == b'KORE2', name
        p = tmp_path / f'{name}.kore'
        p.write_bytes(data)
        payload = kf._k3_split(data)[1]
        native = kf.read_file(str(p))
        _same(native, blk, f'native read {name}')
        _same(kf.kore3_decode(payload), blk, f'pure python decode {name}')
        monkeypatch.setenv('KORE_K3_READER', 'python')
        _same(kf.read_file(str(p)), blk, f'python reader {name}')
        monkeypatch.delenv('KORE_K3_READER')
        t = kf.to_arrow(str(p))
        assert t.num_rows == blk.num_rows
        ref = kf.to_arrow(native)
        assert t.schema == ref.schema, name
        for c in t.column_names:
            assert _arrow_bits(t.column(c)) == _arrow_bits(ref.column(c)), (name, c)
        if blk.num_columns > 1:
            cols = [blk.columns[-1].name, blk.columns[0].name]
            _same(kf.read_file(str(p), columns=cols), kf._select_columns(blk, cols), f'projection {name}')
            assert kf.to_arrow(str(p), columns=cols).column_names == cols


@need_native
def test_native_files_use_packed_transforms_and_pure_python_reads_them(tmp_path):
    blk = _tables()['mixed']
    data = kf._native_table_file(blk)
    payload = kf._k3_split(data)[1]
    transforms = {e[2] for e in kf._k3_directory(payload)[1]}
    assert transforms & {7, 8, 9}, transforms
    compat = kf._k3_directory(kf._k3_split(kf._native_table_file(blk, compat=True))[1])[1]
    assert not ({e[2] for e in compat} & {7, 8, 9})
    _same(kf.kore3_decode(payload), blk)


def test_pure_python_decodes_the_packed_fixtures():
    files = sorted(PACKED.glob('*.kore'))
    assert len(files) == 7
    ref = None
    for f in files:
        b = kf.read_file(str(f))
        ref = ref or b
        _same(b, ref, f.name)


def _pack_block(vals, width, mn):
    out = bytearray(struct.pack('<q', mn) + bytes([width]))
    acc = nb = 0
    for v in vals:
        acc |= ((v - mn) & ((1 << 64) - 1)) << nb
        nb += width
        while nb >= 8:
            out.append(acc & 0xff)
            acc >>= 8
            nb -= 8
    if nb:
        out.append(acc & 0xff)
    return bytes(out)


@pytest.mark.parametrize('width', list(range(0, 65)))
def test_unpack_blocks_every_width(width):
    rnd = random.Random(width)
    mn = rnd.choice([0, -5, -(1 << 63), (1 << 63) - 1 - ((1 << width) - 1 if width < 64 else 0) if width < 64 else -(1 << 63)])
    top = (1 << width) - 1
    vals = [mn + rnd.randint(0, top) for _ in range(rnd.choice([1, 63, 64, 65, 4096]))]
    vals = [((v + (1 << 63)) & ((1 << 64) - 1)) - (1 << 63) for v in vals]
    mn_actual = min(vals) if width < 64 else mn
    # use the smallest as min the way a writer does, so the width stays honest
    if width < 64:
        w = max(((v - mn_actual) & ((1 << 64) - 1)).bit_length() for v in vals)
        data = _pack_block(vals, w, mn_actual)
    else:
        data = _pack_block(vals, 64, mn)
        vals = vals
    got, pos = kf._k3_unpack_blocks(data, 0, len(vals))
    assert pos == len(data)
    assert list(got) == vals


def test_unpack_blocks_refusals():
    good = _pack_block([1, 2, 3], 2, 1)
    assert list(kf._k3_unpack_blocks(good, 0, 3)[0]) == [1, 2, 3]
    with pytest.raises(ValueError):
        kf._k3_unpack_blocks(good[:-1], 0, 3)  # truncated
    with pytest.raises(ValueError):
        kf._k3_unpack_blocks(struct.pack('<q', 0) + bytes([65]) + b'\0' * 9, 0, 1)  # width 65
    with pytest.raises(ValueError):
        kf._k3_unpack_blocks(struct.pack('<q', 0) + bytes([3, 0xff]), 0, 2)  # stray bits (6 used of 8)
    # trailing bytes are the caller's check (the column decoders refuse them)
    payload = b'\x00' + good + b'\x00'
    with pytest.raises(ValueError):
        kf._k3_decode_transform(payload, 1, 7, 3)


@need_native
def test_native_write_matches_python_when_forced(tmp_path, monkeypatch):
    blk = _tables()['mixed']
    monkeypatch.setenv('KORE_K3_WRITER', 'python')
    a = tmp_path / 'a.kore'
    kf.write_file(str(a), blk)
    assert a.read_bytes() == kf.kore3_bytes(blk)
    monkeypatch.delenv('KORE_K3_WRITER')
    b = tmp_path / 'b.kore'
    kf.write_file(str(b), blk)
    assert b.read_bytes() == kf._native_table_file(blk)
    _same(kf.read_file(str(a)), kf.read_file(str(b)))


@need_native
def test_preview_and_stage_requests_keep_the_python_writer(tmp_path):
    blk = _tables()['one_row']
    p = tmp_path / 'p.kore'
    kf.write_file(str(p), blk, preview_rows=1)
    assert p.read_bytes() == kf.kore3_bytes(blk, 1)
    kf.write_file(str(p), blk, stage='none')
    assert p.read_bytes() == kf.kore3_bytes(blk, 0, 'none')


@need_native
def test_install_without_native_reads_native_written_files(tmp_path, monkeypatch):
    blk = _tables()['mixed']
    p = tmp_path / 'n.kore'
    p.write_bytes(kf._native_table_file(blk))
    monkeypatch.setattr(kf.KoreFFI, 'is_available', classmethod(lambda cls: False))
    _same(kf.read_file(str(p)), blk)
    sub = kf.read_file(str(p), columns=['s_dict', 'i_ext'])
    assert [c.name for c in sub.columns] == ['s_dict', 'i_ext']
    assert kf._native_table_file(blk) is None  # the writer falls back to Python
    q = tmp_path / 'w.kore'
    kf.write_file(str(q), blk)
    assert q.read_bytes() == kf.kore3_bytes(blk)
