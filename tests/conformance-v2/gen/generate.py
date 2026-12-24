"""Regenerates the v2 conformance fixtures and manifest digests. Run with python -I (stdlib only).

  KORE_FFI_LIB=<built kore_ffi lib> python -I generate.py <repo_root> [standalone_writer_exe]

Inputs are the existing digest-pinned fixtures in <repo>/conformance. Outputs go to
tests/conformance-v2/fixtures. Only small files are committed. Regenerate only when a fixture is
meant to change; the manifest (manifest.tsv) is hand-maintained and pre-registered.
"""
import os, subprocess, sys, struct, zlib
from pathlib import Path

repo = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(repo / 'kore-python'))
import kore_fileformat as kore  # noqa: E402

out = repo / 'tests' / 'conformance-v2' / 'fixtures'
out.mkdir(parents=True, exist_ok=True)
src = (repo / 'conformance' / 'default.kore').read_bytes()
block = kore.read_file(repo / 'conformance' / 'default.kore')

# --- accept fixtures (envelope family written by the current Python writers) ---
kore.write_file(out / 'py_native1.kore', block)
os.environ['KORE_LEGACY_LAYOUT'] = '1'
kore.write_file(out / 'py_legacy.kore', block)
del os.environ['KORE_LEGACY_LAYOUT']
_avail = kore.KoreFFI.is_available
kore.KoreFFI.is_available = classmethod(lambda c: False)   # force the pure-Python python-1 layout
kore.write_file(out / 'py_python1.kore', block)
kore.KoreFFI.is_available = _avail
q = kore.DataBlock()
q.add_column('q', kore.DataType.I64, list(block.columns[4].data))
kore.write_hybrid(out / 'hybrid_q.hkore', q)

# --- refusal fixtures ---
(out / 'r_truncated.kore').write_bytes(src[:len(src) // 2])
(out / 'r_empty.kore').write_bytes(b'')
(out / 'r_bad_magic.kore').write_bytes(b'XORE' + src[4:])
bad = bytearray(src); bad[len(src) // 2] ^= 0xFF           # inside column data: CRC must catch it
(out / 'r_bad_crc.kore').write_bytes(bytes(bad))
(out / 'r_trailing_garbage.kore').write_bytes(src + b'GARBAGE-AFTER-THE-FILE')
env = (out / 'py_native1.kore').read_bytes()
m = b'# Layout: native-1\n'
assert m in env
(out / 'r_future_layout.kore').write_bytes(env.replace(m, b'# Layout: native-9\n', 1))
(out / 'r_truncated_envelope.kore').write_bytes(env[:len(env) * 2 // 3])
hk = (out / 'hybrid_q.hkore').read_bytes()
i = hk.index(b'K2RW')
(out / 'r_k2rw_wrong_magic.hkore').write_bytes(hk[:i] + b'K2RX' + hk[i + 4:])
# write_kore variant: looks like KORE, version 2, but a different layout and codec numbering
w = kore.DataBlock()
w.add_column('i', kore.DataType.I64, [k * 7919 - 1000 for k in range(100)])
w.add_column('s', kore.DataType.STR, [f'row-{k}' for k in range(100)])
kore.write_kore(out / 'r_write_kore_variant.kore', w, compression='zlib')
if len(sys.argv) > 2:
    subprocess.run([sys.argv[2], str(out / 'r_standalone_crate.kore')], check=True)
for p in sorted(out.iterdir()):
    print(p.name, p.stat().st_size)
