"""Regenerate tests/fixtures/hkore/*.hkore + expected.txt (deterministic: fixed Created line).
Usage: python -I scripts/gen_hkore_fixtures.py   (zstd fixture needs the optional `zstandard`)
Regenerate only when the .hkore profile changes on purpose."""
import datetime as _dt, hashlib, struct, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / 'kore-python'))
import kore_fileformat as kf

OUT = ROOT / 'tests' / 'fixtures' / 'hkore'


class _Fixed(_dt.datetime):
    @classmethod
    def now(cls, tz=None):
        return cls(2026, 12, 24, 0, 0, 0)


def table():
    b = kf.DataBlock()
    n = 200
    b.add_column('id', kf.DataType.I64, list(range(n)))
    b.add_column('score', kf.DataType.F64, [i * 0.5 - 7.25 for i in range(n)])
    b.add_column('label', kf.DataType.STR, [('', 'caf\u00e9', 'x<b>&"\'y', 'tab\there')[i % 4] for i in range(n)])
    return b


def values_digest(b):
    h = hashlib.sha256()
    h.update(f"rows {b.num_rows}\n".encode())
    for c in b.columns:
        dn = c.dtype.name if hasattr(c.dtype, 'name') else str(c.dtype)
        h.update(f"{c.name} {dn} {list(c.data)!r}\n".encode())
    return h.hexdigest()


def main():
    _dt.datetime = _Fixed  # write_hybrid does `import datetime` at call time
    import datetime
    datetime.datetime = _Fixed
    b = table()
    files = {'small.hkore': None, 'small_zlib.hkore': 'zlib'}
    try:
        import zstandard  # noqa: F401
        files['small_zstd.hkore'] = 'zstd'
    except ImportError:
        print('zstandard missing: small_zstd.hkore not regenerated', file=sys.stderr)
    for name, comp in files.items():
        kf.write_hybrid(OUT / name, b, preview_rows=2, compress=comp)
    # refusals derived from the zlib file
    z = (OUT / 'small_zlib.hkore').read_bytes()
    start = int(z[13:23])
    assert z[start:start + 4] == b'K2RZ'
    r = OUT / 'refusals'
    bad = bytearray(z); bad[start + 4] = 99
    (r / 'unknown_codec.hkore').write_bytes(bytes(bad))
    bad = bytearray(z); bad[start + 13:start + 17] = b'\0\0\0\0'
    (r / 'bad_crc.hkore').write_bytes(bytes(bad))
    (r / 'truncated_zlib.hkore').write_bytes(z[:start + 17 + 40])
    bad = bytearray(z); bad[start:start + 4] = b'K2RX'
    (r / 'unknown_magic.hkore').write_bytes(bytes(bad))
    lines = ['# hkore fixtures: "== <file> sha256 <hex>" then "values-sha256 <hex>" (sha256 over rows + per-column repr of the decoded table).',
             '# refusals/*.hkore must raise ValueError in a conformant reader.']
    for name in sorted(files):
        data = (OUT / name).read_bytes()
        lines.append(f"== {name} sha256 {hashlib.sha256(data).hexdigest()}")
        lines.append(f"values-sha256 {values_digest(b)}")
    (OUT / 'expected.txt').write_text('\n'.join(lines) + '\n', encoding='utf-8', newline='\n')
    print('ok', sorted(files))


if __name__ == '__main__':
    main()
