"""Same-machine format benchmark: KORE (native lib / pure Python) vs Parquet, ORC, Feather, CSV.

Usage: python -I scripts/bench_formats.py [--rows N] [--reps 5] [--out results.json]
Env:   KORE_FFI_LIB=<path to kore_ffi.dll/.so> enables the native-1 layout.
Dataset: deterministic (seed 20261224): id (sequential i64), views (i64), likes (i64),
title (string, 5000 distinct values). Median of --reps. Every row of every format is
verified to round-trip exactly (outside the timed regions). Formats whose library is
missing are skipped and reported as such; nothing is estimated.
"""
import argparse, json, os, platform, random, statistics, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'kore-python'))
import kore_fileformat as kf


def gen(n, seed=20261224):
    r = random.Random(seed)
    titles = [f"title-{r.getrandbits(40):010x}-{i}" for i in range(5000)]
    return {
        'id': list(range(n)),
        'views': [r.randrange(0, 10_000_000) for _ in range(n)],
        'likes': [r.randrange(0, 100_000) for _ in range(n)],
        'title': [titles[r.randrange(5000)] for _ in range(n)],
    }


def block(d):
    b = kf.DataBlock()
    for k, v in d.items():
        b.add_column(k, kf.DataType.STR if k == 'title' else kf.DataType.I64, v)
    return b


def med(fn, reps):
    ts = []
    for _ in range(reps):
        t = time.perf_counter(); fn(); ts.append((time.perf_counter() - t) * 1000)
    return statistics.median(ts)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--rows', type=int, default=1_000_000)
    ap.add_argument('--reps', type=int, default=5)
    ap.add_argument('--out', default=None)
    a = ap.parse_args()
    d = gen(a.rows)
    blk = block(d)
    tmp = Path(tempfile.mkdtemp(prefix='koreb_'))
    res, skipped = [], []
    native = kf.KoreFFI.is_available()

    def add(name, path, write, read_full, read_col, verify):
        w = med(write, a.reps)
        size = os.path.getsize(path) / 1024
        r = med(read_full, a.reps)
        c = med(read_col, a.reps)
        ok = verify()
        res.append(dict(format=name, size_kb=round(size), write_ms=round(w), read_ms=round(r),
                        col1_ms=round(c, 1), roundtrip_exact=ok))
        print(res[-1], flush=True)

    def kore_case(name, layout, stage='auto'):
        p = tmp / (name.replace(' ', '_') + '.kore')
        kw = dict(layout=layout)
        if layout == 'kore-3':
            kw['stage'] = stage
        def ver():
            got = kf.read_file(str(p))
            return all(list(got.get_column(k).data) == v for k, v in d.items()) and got.num_rows == a.rows
        add(name, p, lambda: kf.write_file(str(p), blk, **kw), lambda: kf.read_file(str(p)),
            lambda: kf.read_file(str(p), columns=['views']), ver)

    if native:
        kore_case('KORE native-1 (native lib)', 'native-1')
    else:
        skipped.append('native-1 (KORE_FFI_LIB not loadable)')
    kore_case('KORE kore-3 auto', 'kore-3', 'auto')
    kore_case('KORE kore-3 zstd', 'kore-3', 'zstd')
    kore_case('KORE python-1 (pure Python)', 'python-1')

    try:
        import pyarrow as pa, pyarrow.parquet as pq, pyarrow.feather as pf, pyarrow.csv as pc
        have_arrow = True
    except Exception:
        have_arrow = False
        skipped.append('parquet/orc/feather/csv (pyarrow not importable)')
    if have_arrow:
        schema = pa.schema([('id', pa.int64()), ('views', pa.int64()), ('likes', pa.int64()), ('title', pa.string())])
        tbl = pa.table(d, schema=schema)
        def arrow_case(name, ext, write, read, readcol):
            p = tmp / (name.replace(' ', '_') + ext)
            def ver():
                t = read(p)
                return t.num_rows == a.rows and all(t.column(k).to_pylist() == v for k, v in d.items())
            add(name, p, lambda: write(p), lambda: read(p), lambda: readcol(p), ver)
        arrow_case('Parquet snappy', '.parquet', lambda p: pq.write_table(tbl, p, compression='snappy'),
                   lambda p: pq.read_table(p), lambda p: pq.read_table(p, columns=['views']))
        arrow_case('Parquet zstd', '.parquet', lambda p: pq.write_table(tbl, p, compression='zstd'),
                   lambda p: pq.read_table(p), lambda p: pq.read_table(p, columns=['views']))
        try:
            import pyarrow.orc as po
            arrow_case('ORC zstd', '.orc', lambda p: po.write_table(tbl, str(p), compression='zstd'),
                       lambda p: po.read_table(str(p)), lambda p: po.read_table(str(p), columns=['views']))
        except Exception as e:
            skipped.append(f'orc ({type(e).__name__})')
        arrow_case('Feather zstd', '.feather', lambda p: pf.write_feather(tbl, str(p), compression='zstd'),
                   lambda p: pf.read_table(str(p)), lambda p: pf.read_table(str(p), columns=['views']))
        ropt = pc.ConvertOptions(column_types=schema)
        arrow_case('CSV (pyarrow.csv)', '.csv', lambda p: pc.write_csv(tbl, str(p)),
                   lambda p: pc.read_csv(str(p), convert_options=ropt),
                   lambda p: pc.read_csv(str(p), convert_options=pc.ConvertOptions(include_columns=['views'],
                                                                                    column_types=schema)))
    env = dict(python=sys.version.split()[0], platform=platform.platform(), machine=platform.machine(),
               cpu=platform.processor(), cpus=os.cpu_count(), rows=a.rows, reps=a.reps,
               native_lib=native, ffi_lib=os.environ.get('KORE_FFI_LIB'),
               pyarrow=(pa.__version__ if have_arrow else None))
    out = dict(env=env, results=res, skipped=skipped)
    if a.out:
        Path(a.out).write_text(json.dumps(out, indent=1))
    print('SKIPPED:', skipped)
    import shutil; shutil.rmtree(tmp, ignore_errors=True)


if __name__ == '__main__':
    main()
