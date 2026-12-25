"""Compressed .hkore profile (T3-T6 of docs/reviews/PR_HKORE_VIEWER.md)."""
import hashlib
import struct
import sys
from pathlib import Path

import pytest
import kore_fileformat as kf

REPO = Path(__file__).resolve().parent.parent
FIX = REPO / "tests" / "fixtures" / "hkore"
sys.path.insert(0, str(REPO / "scripts"))
import gen_hkore_fixtures as gen  # noqa: E402

try:
    import zstandard  # noqa: F401
    HAVE_ZSTD = True
except ImportError:
    HAVE_ZSTD = False


def _vals(b):
    return [(c.name, list(c.data)) for c in b.columns]


def _tbl():
    b = kf.DataBlock()
    b.add_column('a', kf.DataType.I64, list(range(500)))
    b.add_column('f', kf.DataType.F64, [i / 3 for i in range(500)])
    b.add_column('s', kf.DataType.STR, ['', 'caf\u00e9', 'x'] * 166 + ['a', 'b'])
    return b


CODECS = ['zlib'] + (['zstd'] if HAVE_ZSTD else [])


@pytest.mark.parametrize('codec', CODECS + [True])
def test_t3_round_trip_and_projection(tmp_path, codec):
    b = _tbl()
    p = tmp_path / 'x.hkore'
    kf.write_hybrid(p, b, compress=codec)
    assert _vals(kf.read_hybrid(p)) == _vals(b)
    assert _vals(kf.read_hybrid(p, columns=['s'])) == [('s', list(b.columns[2].data))]


def test_t3_empty_table(tmp_path):
    b = kf.DataBlock()
    b.add_column('a', kf.DataType.I64, [])
    p = tmp_path / 'e.hkore'
    kf.write_hybrid(p, b, compress='zlib')
    assert kf.read_hybrid(p).num_rows == 0


def test_t4_default_is_uncompressed_and_header_differs_by_one_line(tmp_path):
    b = _tbl()
    u, z = tmp_path / 'u.hkore', tmp_path / 'z.hkore'
    kf.write_hybrid(u, b, preview_rows=2)
    kf.write_hybrid(z, b, preview_rows=2, compress='zlib')
    ub = u.read_bytes()
    assert ub[int(ub[13:23]):][:4] == b'K2RW'
    hu = [l for l in kf.read_hybrid_header(u).split('\n') if not l.startswith(('# Created', 'KORE2 offset'))]
    hz = [l for l in kf.read_hybrid_header(z).split('\n') if not l.startswith(('# Created', 'KORE2 offset'))]
    assert [l for l in hz if l not in hu] == ['# Payload: K2RZ zlib']
    assert [l for l in hu if l not in hz] == []
    assert z.stat().st_size < u.stat().st_size


def test_t5_magic_is_not_k2rw_so_released_readers_refuse(tmp_path):
    p = tmp_path / 'z.hkore'
    kf.write_hybrid(p, _tbl(), compress='zlib')
    d = p.read_bytes()
    assert d[int(d[13:23]):][:4] == b'K2RZ' != b'K2RW'


def test_t5_bad_arguments(tmp_path):
    with pytest.raises(ValueError, match='unknown compress'):
        kf.write_hybrid(tmp_path / 'x.hkore', _tbl(), compress='lz77')


@pytest.mark.parametrize('name,msg', [
    ('unknown_codec.hkore', 'unknown .hkore payload codec'),
    ('bad_crc.hkore', 'CRC-32 mismatch'),
    ('truncated_zlib.hkore', 'corrupt|truncated'),
    ('unknown_magic.hkore', 'not an .hkore'),
])
def test_t5_refusal_fixtures(name, msg):
    with pytest.raises(ValueError, match=msg):
        kf.read_hybrid(FIX / 'refusals' / name)


def test_t5_zstd_without_package_is_a_clear_error(monkeypatch):
    if not HAVE_ZSTD:
        pytest.skip('no zstandard: the missing-package path is the default here')
    monkeypatch.setitem(sys.modules, 'zstandard', None)  # import raises ImportError
    with pytest.raises(kf.KoreNativeUnavailable, match='zstd extra'):
        kf.read_hybrid(FIX / 'small_zstd.hkore')


def _manifest():
    out, cur = {}, None
    for line in (FIX / 'expected.txt').read_text(encoding='utf-8').splitlines():
        if line.startswith('== '):
            _, name, _, sha = line.split()
            cur = name
            out[cur] = {'sha': sha}
        elif line.startswith('values-sha256 '):
            out[cur]['values'] = line.split()[1]
    return out


@pytest.mark.parametrize('name', ['small.hkore', 'small_zlib.hkore', 'small_zstd.hkore'])
def test_t6_fixtures_match_manifest(name):
    m = _manifest()[name]
    assert hashlib.sha256((FIX / name).read_bytes()).hexdigest() == m['sha']
    if name.endswith('zstd.hkore') and not HAVE_ZSTD:
        pytest.skip('needs zstandard')
    assert gen.values_digest(kf.read_hybrid(FIX / name)) == m['values']
    assert gen.values_digest(gen.table()) == m['values']
