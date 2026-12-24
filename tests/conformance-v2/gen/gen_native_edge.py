"""Writes fixtures/native_edge.kore with the Rust fast writer (kore_write_table, transforms 7-9 allowed) and prints
its digests.tsv line. Needs KORE_FFI_LIB (a build with kore_write_table). Deterministic: same bytes each run.

  KORE_FFI_LIB=<lib> python -I gen_native_edge.py <repo_root>
"""
import struct, sys
from pathlib import Path

repo = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(repo / 'kore-python'))
import kore_fileformat as kore  # noqa: E402

I, F, S, B = kore.DataType.I64, kore.DataType.F64, kore.DataType.STR, kore.DataType.BOOL
n = 4200  # more than one 4096-value packed block
ext = [-(1 << 63), (1 << 63) - 1, (1 << 53) + 1, -(1 << 53) - 1, 0, -1, 1]
nan_payload = struct.unpack('<d', struct.pack('<Q', 0x7ff8000000001234))[0]
b = kore.DataBlock()
b.add_column('i_ext', I, [ext[i % len(ext)] for i in range(n)])
b.add_column('i_null', I, [None if i % 7 == 0 else (i * 7919) % 1000003 - 500000 for i in range(n)])
b.add_column('i_sorted', I, [(1 << 60) + 3 * i for i in range(n)])
b.add_column('f', F, [None if i % 5 == 0 else nan_payload if i % 11 == 0 else -0.0 if i % 13 == 0 else i / 7 for i in range(n)])
b.add_column('s', S, [None if i % 9 == 0 else f'k{i % 40} \u00e9\u4e2d\U0001F33C' for i in range(n)])
b.add_column('s_id', S, [f'id-{i}' for i in range(n)])
b.add_column('b', B, [None if i % 6 == 0 else bool(i % 3) for i in range(n)])
data = kore._native_table_file(b)
assert data is not None, 'native library with kore_write_table not loaded'
out = repo / 'tests' / 'conformance-v2' / 'fixtures' / 'native_edge.kore'
out.write_bytes(data)
sys.path.insert(0, str(repo / 'tests' / 'conformance-v2' / 'runners' / 'python'))
exec(compile((repo / 'tests' / 'conformance-v2' / 'runners' / 'python' / 'attempt.py').read_text().split('try:\n    if param')[0]
             .replace('repo, param = Path(sys.argv[1]), sys.argv[3]', 'param = "-"')
             .replace("fixture, _, api = sys.argv[2].partition('#')", "fixture = ''")
             .replace('fixture = Path(fixture)', ''), 'attempt_digest', 'exec'))
print('E\t' + digest(b))
