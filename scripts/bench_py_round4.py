"""Round 4 paired benchmark: round 3 path (KORE_PY_R4=0) vs round 4 path (default) vs Parquet zstd, interleaved.

Usage: KORE_FFI_LIB=<lib> python -I -X utf8 scripts/bench_py_round4.py [--datasets classic,strings,nulls,finance]
           [--rows N] [--reps 5] [--profile] [--out r.json]
Medians of --reps interleaved rounds, ms. Values of both KORE paths and of Parquet are compared outside the timing.
--profile adds the parts of the round 3 path (Rust table read incl. free, export, write fill, Rust encode).
"""
import argparse, ctypes as ct, json, os, shutil, statistics, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'kore-python'))
sys.path.insert(0, str(HERE))
import kore_fileformat as kf
import bench_formats as bf
import pyarrow as pa, pyarrow.parquet as pq


def timed(fn):
    t = time.perf_counter()
    r = fn()
    ms = (time.perf_counter() - t) * 1000
    del r
    return ms


def med(fn, reps):
    return round(statistics.median(timed(fn) for _ in range(reps)), 1)


def mode(m):
    os.environ.pop('KORE_PY_R4', None)
    if m == 'r3':
        os.environ['KORE_PY_R4'] = '0'


def make_block(cols):
    dt = {'i64': kf.DataType.I64, 'f64': kf.DataType.F64, 'bool': kf.DataType.BOOL, 'str': kf.DataType.STR}
    b = kf.DataBlock(num_rows=len(next(iter(cols.values()))[1]))
    for name, (kind, v) in cols.items():
        b.add_column(name, dt[kind], v)
    return b


def profile(path, blk, reps):
    lib = kf._table_lib()
    data = Path(path).read_bytes()
    out = {'rust_read_table+free': med(lambda: lib.kore_block_free(lib.kore_read_table(data, len(data), None, 0)), reps)}
    h = lib.kore_read_table(data, len(data), None, 0)
    out['free_only'] = 0
    t = time.perf_counter(); lib.kore_block_free(h); out['free_only'] = round((time.perf_counter() - t) * 1000, 1)
    cols = kf._k3_columns(blk, buffers=True)

    def fill(cs):
        h = lib.kore_block_new(); kf._native_fill(lib, h, cs); lib.kore_block_free(h)
    out['write_fill_all'] = med(lambda: fill(cols), reps)
    for c in cols:
        out['write_fill_' + c[0]] = med(lambda: fill([c]), reps)
    h = lib.kore_block_new(); kf._native_fill(lib, h, cols)

    def enc():
        n = ct.c_size_t(0); p = lib.kore_write_table(h, 0, ct.byref(n)); lib.kore_free_bytes(p, n.value)
    out['write_rust_encode'] = med(enc, reps)
    lib.kore_block_free(h)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--datasets', default='classic,strings,nulls,finance')
    ap.add_argument('--rows', type=int)
    ap.add_argument('--reps', type=int, default=5)
    ap.add_argument('--profile', action='store_true')
    ap.add_argument('--out')
    a = ap.parse_args()
    assert kf._table_lib() is not None, 'native library not loaded'
    tmp = Path(tempfile.mkdtemp(prefix='r4_'))
    result = {}
    for ds in a.datasets.split(','):
        cols, probe = getattr(bf, 'gen_' + ds)(a.rows or 1_000_000)
        blk = make_block(cols)
        typ = {'i64': pa.int64(), 'f64': pa.float64(), 'bool': pa.bool_(), 'str': pa.string()}
        tbl = pa.table({k: pa.array(v, typ[t]) for k, (t, v) in cols.items()})
        kp, pp = str(tmp / (ds + '.kore')), str(tmp / (ds + '.parquet'))
        nums = [k for k, (t, v) in cols.items() if t in ('i64', 'f64') and None not in v]
        res = {m: {} for m in ('r3', 'r4', 'parquet')}

        def add(m, k, fn):
            res[m].setdefault(k, []).append(timed(fn))
        bytes_ = {}
        for rep in range(a.reps + 1):  # the first round warms up and is dropped
            for m in ('r3', 'r4'):
                mode(m)
                add(m, 'write', lambda: kf.write_file(kp, blk))
                bytes_[m] = Path(kp).read_bytes()
            add('parquet', 'write', lambda: pq.write_table(tbl, pp, compression='zstd'))
            for m in ('r3', 'r4'):
                mode(m)
                add(m, 'to_arrow', lambda: kf.to_arrow(kp))
                add(m, 'read_1col', lambda: kf.read_file(kp, columns=[probe]))
                add(m, 'read_arrays', lambda: kf.read_arrays(kp, nums))
                add(m, 'read_arrays_buffers', lambda: kf.read_arrays(kp, nums, buffers=True))
                add(m, 'read_lists', lambda: kf.read_file(kp))
            add('parquet', 'to_arrow', lambda: pq.read_table(pp))
            add('parquet', 'read_1col', lambda: pq.read_table(pp, columns=[probe]))
            add('parquet', 'read_arrays', lambda: pq.read_table(pp, columns=nums))
        out = {m: {k: round(statistics.median(v[1:]), 1) for k, v in r.items()} for m, r in res.items()}
        for m in ('r3', 'r4'):
            mode(m)
            t = kf.to_arrow(kp)
            t.validate(full=True)
            out[m]['exact'] = t.equals(tbl)
        out['size_kb'] = {'kore': round(os.path.getsize(kp) / 1024), 'parquet': round(os.path.getsize(pp) / 1024)}
        out['bytes_identical'] = bytes_['r3'] == bytes_['r4']
        if a.profile:
            out['profile'] = profile(kp, blk, a.reps)
        mode('r4')
        result[ds] = out
        print(ds, json.dumps(out), flush=True)
        del cols, blk, tbl
    shutil.rmtree(tmp, ignore_errors=True)
    if a.out:
        Path(a.out).write_text(json.dumps(result, indent=1))


if __name__ == '__main__':
    main()
