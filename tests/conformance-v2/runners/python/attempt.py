"""Child process: read one fixture with the Python reader, print one outcome line.

usage: python -I attempt.py <repo_root> <fixture_path[#api]> <param>
stdout: "ok\t<digest>" or "refuse\t<message>". A crash shows as a non-zero exit with no outcome line.
"""
import struct, sys
from pathlib import Path

repo, param = Path(sys.argv[1]), sys.argv[3]
fixture, _, api = sys.argv[2].partition('#')   # optional '#api': read_hybrid or read_kore
fixture = Path(fixture)
sys.path.insert(0, str(repo / 'kore-python'))
import kore_fileformat as kore  # noqa: E402

FNV_OFFSET, FNV_PRIME, MASK = 0xcbf29ce484222325, 0x100000001b3, 0xFFFFFFFFFFFFFFFF
CANON_NAN = 0x7FF8_0000_0000_0001


def fnv(h, data):
    for b in data:
        h = ((h ^ b) * FNV_PRIME) & MASK
    return h


def digest(block):
    out = [f"rows {block.num_rows}"]
    for col in block.columns:
        name = col.dtype.name
        h, nulls = FNV_OFFSET, 0
        for v in col.data:
            if v is None:
                nulls += 1
                h = fnv(h, b'\x00')
                continue
            h = fnv(h, b'\x01')
            if name == 'I64':
                h = fnv(h, struct.pack('<q', v))
            elif name == 'F64':
                bits = CANON_NAN if v != v else struct.unpack('<Q', struct.pack('<d', v))[0]
                h = fnv(h, struct.pack('<Q', bits))
            elif name == 'BOOL':
                h = fnv(h, bytes([int(v)]))
            else:
                raw = v.encode('utf-8')
                h = fnv(h, struct.pack('<I', len(raw)) + raw)
        ty = {'I64': 'i64', 'F64': 'f64', 'BOOL': 'bool'}.get(name, 'str')
        out.append(f"{col.name} {ty} {nulls} {h:016x}")
    return ';'.join(out)


try:
    if param != '-':
        blob = fixture.read_bytes()
        block = kore._block_from_native(kore.decrypt_aes256(param, blob))
    elif api == 'read_kore':
        block = kore.read_kore(fixture)
    elif api == 'read_hybrid' or fixture.suffix == '.hkore':
        block = kore.read_hybrid(fixture)
    else:
        block = kore.read_file(fixture)
    result = "ok\t" + digest(block)
except Exception as e:  # any exception is a loud refusal
    result = "refuse\t" + (str(e).replace('\n', ' ')[:120] or type(e).__name__)
print(result)
