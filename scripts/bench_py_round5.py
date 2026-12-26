"""Round 5 paired benchmark: a baseline build (its own kore_fileformat.py + library) vs this tree vs Parquet zstd,
interleaved in one process.

Usage: KORE_FFI_LIB=<new lib> python -I -X utf8 scripts/bench_py_round5.py --base <dir with kore_fileformat.py and the
           baseline library> [--datasets strings,nulls,finance,classic] [--rows N] [--reps 5] [--columns] [--out r.json]
Medians of --reps interleaved rounds after one warm-up, ms. Metrics:
  write            from Python lists (Parquet writes the Arrow table, which it needs built beforehand)
  write_r3         as write, baseline build with KORE_PY_R4=0
  write_arrow      from the same Arrow table on both sides (from_arrow / pq.write_table)
  to_arrow, read_1col_arrow, read_arrays_buffers   Arrow output on both sides
  read_1col, read_arrays, read_lists               Python lists / array.array against Arrow output of Parquet
--columns adds the decode time of every column alone, through kore_arrow_read and through Parquet.
"""
import argparse, hashlib, importlib.util, json, os, shutil, statistics, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / 'kore-python'))
import bench_formats as bf
import pyarrow as pa, pyarrow.parquet as pq


def load(name, py, lib):
    if lib:
        os.environ['KORE_FFI_LIB'] = str(lib)
    spec = importlib.util.spec_from_file_location(name, py)
    m = importlib.util.module_from_spec(spec)
    sys.modules[name] = m
    spec.loader.exec_module(m)
    assert m._table_lib() is not None, name + ': native library not loaded'
    return m


def make_block(kf, cols):
    dt = {'i64': kf.DataType.I64, 'f64': kf.DataType.F64, 'bool': kf.DataType.BOOL, 'str': kf.DataType.STR}
    b = kf.DataBlock(num_rows=len(next(iter(cols.values()))[1]))
    for name, (kind, v) in cols.items():
        b.add_column(name, dt[kind], v)
    return b


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--base', required=True)
    ap.add_argument('--datasets', default='strings,nulls,finance,classic')
    ap.add_argument('--rows', type=int, default=1_000_000)
    ap.add_argument('--reps', type=int, default=5)
    ap.add_argument('--columns', action='store_true')
    ap.add_argument('--out')
    a = ap.parse_args()
    newlib = os.environ.get('KORE_FFI_LIB')
    base = Path(a.base).resolve()
    baselib = next(p for p in base.iterdir() if p.suffix in ('.dll', '.so', '.dylib'))
    mods = {'base': load('kf_base', base / 'kore_fileformat.py', baselib),
            'new': load('kf_new', HERE.parent / 'kore-python' / 'kore_fileformat.py', newlib)}
    tmp = Path(tempfile.mkdtemp(prefix='r5_'))
    result = {}
    for ds in a.datasets.split(','):
        cols, probe = getattr(bf, 'gen_' + ds)(a.rows)
        typ = {'i64': pa.int64(), 'f64': pa.float64(), 'bool': pa.bool_(), 'str': pa.string()}
        tbl = pa.table({k: pa.array(v, typ[t]) for k, (t, v) in cols.items()})
        blocks = {m: make_block(kf, cols) for m, kf in mods.items()}
        nums = [k for k, (t, v) in cols.items() if t in ('i64', 'f64') and None not in v]
        paths = {m: str(tmp / f'{ds}_{m}.kore') for m in mods}
        pp = str(tmp / (ds + '.parquet'))
        res = {m: {} for m in ('base', 'new', 'parquet')}

        def add(m, k, fn):
            t = time.perf_counter()
            r = fn()
            res[m].setdefault(k, []).append((time.perf_counter() - t) * 1000)
            del r
        sha, sha_arrow = {}, {}
        for rep in range(a.reps + 1):
            for m, kf in mods.items():
                p = paths[m]
                add(m, 'write_arrow', lambda: kf.from_arrow(p, tbl))
                sha_arrow[m] = hashlib.sha256(Path(p).read_bytes()).hexdigest()
                add(m, 'write', lambda: kf.write_file(p, blocks[m]))
                sha[m] = hashlib.sha256(Path(p).read_bytes()).hexdigest()
            os.environ['KORE_PY_R4'] = '0'
            add('base', 'write_r3', lambda: mods['base'].write_file(paths['base'], blocks['base']))
            del os.environ['KORE_PY_R4']
            add('parquet', 'write_arrow', lambda: pq.write_table(tbl, pp, compression='zstd'))
            for m, kf in mods.items():
                p = paths[m]
                add(m, 'to_arrow', lambda: kf.to_arrow(p))
                add(m, 'read_1col_arrow', lambda: kf.to_arrow(p, columns=[probe]))
                add(m, 'read_1col', lambda: kf.read_file(p, columns=[probe]))
                add(m, 'read_arrays', lambda: kf.read_arrays(p, nums))
                add(m, 'read_arrays_buffers', lambda: kf.read_arrays(p, nums, buffers=True))
                add(m, 'read_lists', lambda: kf.read_file(p))
            add('parquet', 'to_arrow', lambda: pq.read_table(pp))
            add('parquet', 'read_1col_arrow', lambda: pq.read_table(pp, columns=[probe]))
            add('parquet', 'read_arrays', lambda: pq.read_table(pp, columns=nums))
        out = {m: {k: round(statistics.median(v[1:]), 1) for k, v in r.items()} for m, r in res.items()}
        t = mods['new'].to_arrow(paths['new'])
        t.validate(full=True)
        assert t.equals(tbl), ds + ': values differ'
        assert {c.name: list(c.data) for c in mods['new'].read_file(paths['new']).columns} == {k: v for k, (_, v) in cols.items()}
        out['size_kb'] = {'kore': round(os.path.getsize(paths['new']) / 1024), 'parquet': round(os.path.getsize(pp) / 1024)}
        out['sha256'] = sha['new']
        out['bytes_identical'] = len(set(sha.values()) | set(sha_arrow.values())) == 1
        if a.columns:
            kf = mods['new']
            out['columns'] = {}
            for c in cols:
                r = {'kore': [], 'parquet': [], 'write_kore': [], 'write_parquet': []}
                one = tbl.select([c])
                for _ in range(a.reps):
                    for k, fn in (('kore', lambda: kf.to_arrow(paths['new'], columns=[c])),
                                  ('parquet', lambda: pq.read_table(pp, columns=[c])),
                                  ('write_kore', lambda: kf.from_arrow(str(tmp / 'c.kore'), one)),
                                  ('write_parquet', lambda: pq.write_table(one, str(tmp / 'c.parquet'), compression='zstd'))):
                        t0 = time.perf_counter(); x = fn(); r[k].append((time.perf_counter() - t0) * 1000); del x
                raw = Path(paths['new']).read_bytes()
                out['columns'][c] = {k: round(statistics.median(v), 1) for k, v in r.items()}
                out['columns'][c]['enc'] = [list(e[2:4]) + [e[5]] for e in kf._k3_directory(raw[raw.find(b'KORE\x03\x00'):])[1]
                                            if e[0] == c] if hasattr(kf, '_k3_directory') else None
        result[ds] = out
        print(ds, json.dumps(out), flush=True)
        del cols, blocks, tbl
    shutil.rmtree(tmp, ignore_errors=True)
    if a.out:
        Path(a.out).write_text(json.dumps(result, indent=1))


if __name__ == '__main__':
    main()
