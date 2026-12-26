"""SDK cross check (docs/reviews/PR_SDK_CANONICAL.md, S3).

usage: python -I tests/sdk_crosscheck.py write <out.kore>   write the standard 7-row table with the Python SDK
       python -I tests/sdk_crosscheck.py check <file.kore>...  read each file with the Python SDK and compare
                                                                 it exactly with the standard table (exit 1 if not)
"""
import math, struct, sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'kore-python'))
import kore_fileformat as kore  # noqa: E402

BIG = 2**53 + 1
TABLE = [
    ('i', 'I64', [0, 1, None, -1, BIG, 2**63 - 1, -(2**63)]),
    ('f', 'F64', [1.5, None, -0.0, 3.141592653589793, 1e300, -2.5e-300, None]),
    ('b', 'BOOL', [True, False, None, True, False, True, None]),
    ('s', 'STR', ['', 'a', None, 'h\u00e9llo \u20ac', '\u65e5\u672c\u8a9e', 'line\nbreak', 'x']),
]


def block():
    b = kore.DataBlock()
    for name, dt, data in TABLE:
        b.add_column(name, getattr(kore.DataType, dt), list(data))
    return b


def same(a, b):
    if a is None or b is None:
        return a is b
    if isinstance(a, float):
        return isinstance(b, float) and struct.pack('<d', a) == struct.pack('<d', b)
    return type(a) is type(b) and a == b


def check(path):
    got = kore.read_file(path)
    assert got.num_rows == 7, f'{path}: {got.num_rows} rows'
    assert [c.name for c in got.columns] == [t[0] for t in TABLE], f'{path}: column order'
    for col, (name, dt, data) in zip(got.columns, TABLE):
        assert col.dtype.name == dt, f'{path}: {name} dtype {col.dtype.name}'
        for i, (g, w) in enumerate(zip(col.data, data)):
            assert same(g, w), f'{path}: {name}[{i}] {g!r} != {w!r}'


if __name__ == '__main__':
    mode = sys.argv[1]
    if mode == 'write':
        kore.write_file(sys.argv[2], block())
    else:
        for p in sys.argv[2:]:
            check(p)
            print('ok', p)
