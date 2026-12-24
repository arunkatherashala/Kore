"""Python SDK speed of the default kore-3 path (1M rows, 4 cols: id, views, likes int64 + title str).

Usage: python -I scripts/bench_py_native.py [--rows N] [--reps 5] [--out r.json]
Env:   KORE_FFI_LIB=<kore_ffi.dll/.so> (optional; kore-3 read uses it when it is loadable).
Reports median ms of: write, read to lists (read_file), read to arrow (to_arrow), 1-column read,
and the SHA-256 of the written file (must not change between code versions).
"""
import argparse, hashlib, json, os, statistics, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'kore-python'))
sys.path.insert(0, str(HERE))
import kore_fileformat as kf
from bench_formats import gen, block


def med(fn, reps):
    ts = []
    for _ in range(reps):
        t = time.perf_counter(); fn(); ts.append((time.perf_counter() - t) * 1000)
    return round(statistics.median(ts), 1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--rows', type=int, default=1_000_000)
    ap.add_argument('--reps', type=int, default=5)
    ap.add_argument('--out')
    a = ap.parse_args()
    d = gen(a.rows)
    blk = block(d)
    p = str(Path(tempfile.mkdtemp(prefix='pynat_')) / 'b.kore')
    res = {'rows': a.rows, 'native': kf.KoreFFI.is_available()}
    res['write_ms'] = med(lambda: kf.write_file(p, blk), a.reps)
    res['sha256'] = hashlib.sha256(open(p, 'rb').read()).hexdigest()
    res['size_bytes'] = os.path.getsize(p)
    res['read_list_ms'] = med(lambda: kf.read_file(p), a.reps)
    try:
        import pyarrow  # noqa: F401
        res['read_arrow_ms'] = med(lambda: kf.to_arrow(p), a.reps)
    except ImportError:
        res['read_arrow_ms'] = None
    res['read_1col_ms'] = med(lambda: kf.read_file(p, columns=['views']), a.reps)
    if hasattr(kf, 'read_arrays'):
        res['read_arrays3_ms'] = med(lambda: kf.read_arrays(p, ['id', 'views', 'likes']), a.reps)
    got = kf.read_file(p)
    res['roundtrip_exact'] = all(list(got.get_column(k).data) == v for k, v in d.items())
    print(json.dumps(res))
    if a.out:
        Path(a.out).write_text(json.dumps(res, indent=1))


main()
