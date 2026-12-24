"""Speed-path equivalence tests: the optimised kore-3 encoder/decoder, the Rust payload writer and the
Arrow reader against frozen copies of the previous behaviour and against each other."""
import array, itertools, os, sys, tempfile
from pathlib import Path
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import kore_fileformat as kf

pa = pytest.importorskip('pyarrow')
zstd = pytest.importorskip('zstandard')
NATIVE = kf.KoreFFI.is_available() and hasattr(kf.KoreFFI.get_library(), 'kore_write_kore3_payload')


# ---- frozen copy of the previous encoder (before the speed work) --------------------------------
def _old_nulls(data, n):
    if isinstance(data, array.array) or None not in data:
        return b'\x00', data
    bm = bytearray((n + 7) >> 3)
    for i, v in enumerate(data):
        if v is None:
            bm[i >> 3] |= 1 << (i & 7)
    return b'\x01' + bytes(bm), [v for v in data if v is not None]


def _old_transforms(name, dn, data, n):
    if dn in ('I64', 'F64'):
        nulls, vals = _old_nulls(data, n)
        return [(0, nulls + kf._k3_arr('q' if dn == 'I64' else 'd', vals))]
    if dn == 'BOOL':
        nulls, _ = _old_nulls(data, n)
        bits = bytearray((n + 7) >> 3)
        for i, v in enumerate(data):
            if v is not None and v:
                bits[i >> 3] |= 1 << (i & 7)
        return [(0, nulls + bytes(bits))]
    nulls, vals = _old_nulls(data, n)
    enc = [(v if type(v) is str else str(v)).encode('utf-8') for v in vals]
    out = [(0, nulls + kf._k3_varints(map(len, enc)) + b''.join(enc))]
    if n >= 2:
        ids = {}
        for e in enc:
            if e not in ids:
                ids[e] = len(ids) + 1
                if len(ids) > n // 2:
                    break
        if len(ids) <= n // 2:
            words = list(ids)
            width, tc = (1, 'B') if len(words) < 256 else (2, 'H') if len(words) < 65536 else (4, 'I')
            it = iter(enc)
            codes = [0 if v is None else ids[next(it)] for v in data]
            out.append((3, kf._k3_varints([len(words)]) + kf._k3_varints(map(len, words)) + b''.join(words)
                        + bytes([width]) + kf._k3_arr(tc, codes)))
    return out


def _old_payload(block, stage):
    cols = kf._k3_columns(block)
    n = block.num_rows
    stages = [0] + kf._k3_available_stages() if stage == 'auto' else [kf._K3_STAGE_IDS[stage]]
    entries = []
    for name, dn, data in cols:
        best = None
        for t, raw in _old_transforms(name, dn, data, n):
            for s in stages:
                p = kf._k3_stage(raw, s)
                if best is None or len(p) < len(best[2]):
                    best = (t, s, p)
        entries.append((name.encode('utf-8'), kf._K3_DTYPE_CODE[dn]) + best)
    import struct, zlib
    out = bytearray(b'KORE' + struct.pack('<HIQ', 3, len(entries), n))
    for nb, code, t, s, p in entries:
        out += struct.pack('<H', len(nb)) + nb + bytes([code, t, s]) + struct.pack('<QI', len(p), zlib.crc32(p))
    out += struct.pack('<I', zlib.crc32(out))
    for e in entries:
        out += e[4]
    return bytes(out)


def _fixtures():
    r = __import__('random').Random(7)
    words = [f'w{r.getrandbits(30):x}' for i in range(300)]
    uni = ['caf\u00e9', '\u65e5\u672c\u8a9e', 'x', '', 'emoji \U0001F600']
    n = 3000
    out = {}
    cols = {
        'i': ([r.randrange(-10**12, 10**12) for _ in range(n)], 'I64'),
        'i_n': ([None if r.random() < .2 else r.randrange(100) for _ in range(n)], 'I64'),
        'f': ([r.random() * 1e6 for _ in range(n)], 'F64'),
        'f_n': ([None if r.random() < .3 else r.random() for _ in range(n)], 'F64'),
        'b': ([r.random() < .5 for _ in range(n)], 'BOOL'),
        'b_n': ([None if r.random() < .3 else r.random() < .5 for _ in range(n)], 'BOOL'),
        's_low': ([r.choice(words) for _ in range(n)], 'STR'),
        's_low_n': ([None if r.random() < .2 else r.choice(words) for _ in range(n)], 'STR'),
        's_hi': ([f'u{r.getrandbits(60)}' for _ in range(n)], 'STR'),
        's_uni': ([r.choice(uni + words) for _ in range(n)], 'STR'),
        's_uni_n': ([None if r.random() < .2 else r.choice(uni) for _ in range(n)], 'STR'),
        's_long': (['y' * r.randrange(0, 300) for _ in range(n)], 'STR'),
        's_mixed': ([r.choice([1, 'a', 2.5, None]) for _ in range(n)], 'STR'),
    }
    for sizes in (n, 1, 0, 2):
        b = kf.DataBlock()
        for name, (vals, dt) in cols.items():
            v = vals[:sizes]
            b.add_column(name, getattr(kf.DataType, dt), v)
        out[sizes] = b
    return out


@pytest.mark.parametrize('stage', ['none', 'auto', 'zstd'])
def test_python_encoder_bytes_unchanged(stage):
    for size, blk in _fixtures().items():
        assert kf.kore3_payload(blk, stage) == _old_payload(blk, stage), (size, stage)


def _same(a, b):
    assert a.num_rows == b.num_rows
    assert [c.name for c in a.columns] == [c.name for c in b.columns]
    for x, y in zip(a.columns, b.columns):
        assert x.dtype == y.dtype, x.name
        assert list(x.data) == list(y.data), x.name


@pytest.mark.parametrize('stage', ['none', 'auto', 'zstd'])
def test_hybrid_and_python_decoders_agree(stage):
    for size, blk in _fixtures().items():
        payload = kf.kore3_payload(blk, stage)
        ref = kf.kore3_decode(payload)
        got = kf._k3_read_hybrid(payload)
        _same(ref, got)
        # values equal the input (strings of other types are stored as str)
        for c in ref.columns:
            src = [v for v in blk.get_column(c.name).data]
            if c.name == 's_mixed':
                src = [None if v is None else str(v) for v in src]
            assert list(c.data) == src, c.name
        if size:
            _same(kf.kore3_decode(payload, ['s_low', 'i']), kf._k3_read_hybrid(payload, ['s_low', 'i']))


@pytest.mark.skipif(not NATIVE, reason='needs a kore-ffi build with kore_write_kore3_payload')
@pytest.mark.parametrize('rust_stage', [0, 1, 3])
def test_rust_payload_reads_back_through_every_reader(rust_stage, monkeypatch):
    monkeypatch.setenv('KORE_K3_WRITER', 'rust')
    for size, blk in _fixtures().items():
        payload = kf._native_kore3_payload(blk, rust_stage)
        assert payload is not None
        ref = kf.kore3_decode(payload) if rust_stage != 1 or kf._k3_lz4() else None
        hyb = kf._k3_read_hybrid(payload)
        nat = kf._block_from_native(payload)
        for other in (nat,) + ((ref,) if ref is not None else ()):
            _same(hyb, other)
        for c in hyb.columns:  # equals the input
            src = list(blk.get_column(c.name).data)
            if c.name == 's_mixed':
                src = [None if v is None else str(v) for v in src]
            assert list(c.data) == src, (size, c.name)


@pytest.mark.skipif(not NATIVE, reason='needs a kore-ffi build with kore_write_kore3_payload')
def test_python_payload_reads_back_through_native():
    for size, blk in _fixtures().items():
        payload = kf.kore3_payload(blk, 'auto')
        _same(kf._block_from_native(payload), kf.kore3_decode(payload))


def test_write_file_roundtrip_and_arrow(tmp_path):
    for size, blk in _fixtures().items():
        p = str(tmp_path / f'f{size}.kore')
        kf.write_file(p, blk)
        got = kf.read_file(p)
        _same(got, kf.kore3_decode(kf._k3_split(open(p, 'rb').read())[1]))
        t = kf.to_arrow(p)
        ref = kf.to_arrow(got)
        assert t.schema == ref.schema and t.equals(ref), size
        sub = kf.to_arrow(p, columns=['s_low', 'i'])
        assert sub.column_names == ['s_low', 'i']
        arrs = kf.read_arrays(p, ['i', 'f'])
        assert list(arrs['i']) == list(blk.get_column('i').data)
        if size:
            assert isinstance(arrs['i'], array.array)


def test_writer_switch(tmp_path, monkeypatch):
    blk = _fixtures()[3000]
    py = tmp_path / 'py.kore'
    monkeypatch.setenv('KORE_K3_WRITER', 'python')  # forces the Python encoder, bytes unchanged
    kf.write_file(str(py), blk)
    assert open(py, 'rb').read() == kf.kore3_bytes(blk)
    monkeypatch.delenv('KORE_K3_WRITER')
    a = tmp_path / 'a.kore'
    kf.write_file(str(a), blk)  # default: the Rust fast writer when the native table exports exist
    if kf._table_lib() is not None:
        assert open(a, 'rb').read() == kf._native_table_file(blk)
        assert open(a, 'rb').read() != open(py, 'rb').read()
    else:
        assert open(a, 'rb').read() == open(py, 'rb').read()
    _same(kf.read_file(str(a)), kf.read_file(str(py)))
    if NATIVE:
        monkeypatch.setenv('KORE_K3_WRITER', 'rust')  # opt-in payload encoder under the Python header
        b = tmp_path / 'b.kore'
        kf.write_file(str(b), blk)
        assert open(b, 'rb').read() != open(py, 'rb').read()
        _same(kf.read_file(str(b)), kf.read_file(str(py)))
