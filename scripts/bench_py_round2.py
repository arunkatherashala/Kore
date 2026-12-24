"""Round 2 paired benchmark: Python default path (Rust write_table/read_table) vs the Round 1 path
(KORE_K3_WRITER=python, KORE_K3_READER=python) vs Parquet (zstd), interleaved so machine noise hits all alike.

Usage: KORE_FFI_LIB=<lib> python -I scripts/bench_py_round2.py [--rows N] [--reps 5] [--out r.json]
Medians of --reps interleaved rounds; sizes in bytes.
"""
import argparse, json, os, statistics, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'kore-python'))
sys.path.insert(0, str(HERE))
import kore_fileformat as kf
from bench_formats import gen, block
import pyarrow as pa, pyarrow.parquet as pq


def timed(fn):
    t = time.perf_counter(); fn(); return (time.perf_counter() - t) * 1000


def setenv(mode):
    for k in ('KORE_K3_WRITER', 'KORE_K3_READER'):
        os.environ.pop(k, None)
    if mode == 'r1':
        os.environ['KORE_K3_WRITER'] = 'python'
        os.environ['KORE_K3_READER'] = 'python'


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--rows', type=int, default=1_000_000)
    ap.add_argument('--reps', type=int, default=5)
    ap.add_argument('--out')
    a = ap.parse_args()
    d = gen(a.rows)
    blk = block(d)
    tbl = pa.table(d)
    tmp = Path(tempfile.mkdtemp(prefix='r2_'))
    paths = {'r1': str(tmp / 'r1.kore'), 'r2': str(tmp / 'r2.kore'), 'pq': str(tmp / 'p.parquet')}
    names = ['id', 'views', 'likes']
    res = {m: {k: [] for k in ('write', 'read_lists', 'to_arrow', 'read_1col', 'read_arrays3')} for m in ('r1', 'r2', 'pq')}
    for _ in range(a.reps):
        for m in ('r1', 'r2'):
            setenv(m)
            res[m]['write'].append(timed(lambda: kf.write_file(paths[m], blk)))
        res['pq']['write'].append(timed(lambda: pq.write_table(tbl, paths['pq'], compression='zstd')))
        for m in ('r1', 'r2'):
            setenv(m)
            p = paths[m]
            res[m]['read_lists'].append(timed(lambda: kf.read_file(p)))
            res[m]['to_arrow'].append(timed(lambda: kf.to_arrow(p)))
            res[m]['read_1col'].append(timed(lambda: kf.read_file(p, columns=['views'])))
            res[m]['read_arrays3'].append(timed(lambda: kf.read_arrays(p, names)))
        res['pq']['read_lists'].append(timed(lambda: pq.read_table(paths['pq']).to_pydict()))
        res['pq']['to_arrow'].append(timed(lambda: pq.read_table(paths['pq'])))
        res['pq']['read_1col'].append(timed(lambda: pq.read_table(paths['pq'], columns=['views'])))
        res['pq']['read_arrays3'].append(timed(lambda: pq.read_table(paths['pq'], columns=names)))
    setenv('r2')
    out = {'rows': a.rows, 'reps': a.reps, 'native': kf._table_lib() is not None}
    for m in res:
        out[m] = {k: round(statistics.median(v), 1) for k, v in res[m].items()}
        out[m]['size_kb'] = round(os.path.getsize(paths[m]) / 1024)
    setenv('r2')
    got = kf.read_file(paths['r2'])
    out['r2_roundtrip_exact'] = all(list(got.get_column(k).data) == v for k, v in d.items())
    setenv('r1')
    got = kf.read_file(paths['r1'])
    out['r1_roundtrip_exact'] = all(list(got.get_column(k).data) == v for k, v in d.items())
    print(json.dumps(out))
    if a.out:
        Path(a.out).write_text(json.dumps(out, indent=1))


main()
