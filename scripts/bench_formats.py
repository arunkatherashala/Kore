"""Same-machine format benchmark: KORE (native lib / pure Python) vs Parquet, ORC, Feather, CSV.

Usage: python -I scripts/bench_formats.py [--dataset classic|sensors|strings|wide|nulls|small|finance|all]
                                          [--rows N] [--reps 5] [--runs 1] [--out results.json]
Env:   KORE_FFI_LIB=<path to kore_ffi.dll/.so> enables the native lib (native-1 layout, native kore-3 paths).

Datasets are generated in code, deterministically (fixed seeds, no data files):
  classic  1M rows: id (sequential i64), views, likes (i64), title (string, 5000 distinct)   [seed 20261224]
  sensors  time series: monotone ms timestamps (i64) + 4 float64 channels, smooth signal + noise
  strings  high-cardinality (uuid, url-like) + low-cardinality (category, country, status) strings
  wide     200 numeric columns (100 i64, 100 f64), 100k rows
  nulls    70% nulls in i64, f64, string and bool columns (plus a non-null id)
  small    1,000 rows mixed types (per-file overhead)
  finance  timestamps, symbol, price (2-decimal random walk), quantity, monotone counter, 2 booleans
--rows overrides the row count of every selected dataset except wide/small. Median of --reps; --runs
repeats the whole measurement to show variance. Every row of every format is verified to round-trip
exactly (outside the timed regions). Formats whose library is missing are skipped and reported;
a format that raises is reported as an error; nothing is estimated.
"""
import argparse, json, math, os, platform, random, shutil, statistics, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'kore-python'))
import kore_fileformat as kf

# Each generator returns (ordered dict name -> (kind, list), probe column for the 1-column read).
# kind in i64 | f64 | bool | str


def gen_classic(n, seed=20261224):
    r = random.Random(seed)
    titles = [f"title-{r.getrandbits(40):010x}-{i}" for i in range(5000)]
    return {
        'id': ('i64', list(range(n))),
        'views': ('i64', [r.randrange(0, 10_000_000) for _ in range(n)]),
        'likes': ('i64', [r.randrange(0, 100_000) for _ in range(n)]),
        'title': ('str', [titles[r.randrange(5000)] for _ in range(n)]),
    }, 'views'


def gen_sensors(n, seed=20261225):
    r = random.Random(seed)
    ts, t = [], 1_700_000_000_000
    for _ in range(n):
        t += 1000 + r.randrange(0, 6)
        ts.append(t)

    def chan(base, amp, period, noise):
        return [base + amp * math.sin(i / period) + r.gauss(0, noise) for i in range(n)]
    return {
        'ts': ('i64', ts),
        'temp': ('f64', chan(20.0, 5.0, 5000.0, 0.05)),
        'pressure': ('f64', chan(1013.0, 8.0, 20000.0, 0.2)),
        'humidity': ('f64', chan(45.0, 15.0, 8000.0, 0.5)),
        'vibration': ('f64', chan(0.0, 1.0, 37.0, 0.3)),
    }, 'temp'


def gen_strings(n, seed=20261226):
    r = random.Random(seed)

    def uuid():
        h = f"{r.getrandbits(128):032x}"
        return f"{h[:8]}-{h[8:12]}-{h[12:16]}-{h[16:20]}-{h[20:]}"
    hosts = ['example.org', 'shop.example.com', 'api.example.net', 'cdn.example.io']
    cats = [f"category-{i:02d}" for i in range(12)]
    countries = [f"country-{i:02d}" for i in range(40)]
    status = ['active', 'pending', 'closed', 'failed', 'review']
    return {
        'uuid': ('str', [uuid() for _ in range(n)]),
        'url': ('str', [f"https://{hosts[r.randrange(4)]}/p/{r.getrandbits(32):08x}/item"
                        f"?id={r.randrange(10**9)}&ref={r.getrandbits(20):05x}" for _ in range(n)]),
        'category': ('str', [cats[r.randrange(12)] for _ in range(n)]),
        'country': ('str', [countries[r.randrange(40)] for _ in range(n)]),
        'status': ('str', [status[r.randrange(5)] for _ in range(n)]),
    }, 'category'


def gen_wide(n=100_000, seed=20261227):
    r = random.Random(seed)
    d = {}
    for c in range(200):
        if c % 2 == 0:
            d[f'c{c:03d}'] = ('i64', [r.randrange(0, 100_000) for _ in range(n)])
        else:
            d[f'c{c:03d}'] = ('f64', [r.gauss(100.0, 15.0) for _ in range(n)])
    return d, 'c100'


def gen_nulls(n, seed=20261228):
    r = random.Random(seed)
    words = [f"w{r.getrandbits(30):08x}" for _ in range(2000)]

    def nl(f):
        return [f() if r.random() >= 0.7 else None for _ in range(n)]
    return {
        'id': ('i64', list(range(n))),
        'i': ('i64', nl(lambda: r.randrange(0, 1_000_000))),
        'f': ('f64', nl(lambda: r.gauss(0, 1000))),
        's': ('str', nl(lambda: words[r.randrange(2000)])),
        'b': ('bool', nl(lambda: r.random() < 0.5)),
    }, 'i'


def gen_small(n=1000, seed=20261229):
    r = random.Random(seed)
    return {
        'id': ('i64', list(range(n))),
        'qty': ('i64', [r.randrange(0, 1000) for _ in range(n)]),
        'score': ('f64', [r.gauss(50, 10) for _ in range(n)]),
        'name': ('str', [f"name-{r.randrange(300)}" for _ in range(n)]),
        'note': ('str', [f"{r.getrandbits(48):012x}" for _ in range(n)]),
        'flag': ('bool', [r.random() < 0.3 for _ in range(n)]),
    }, 'score'


def gen_finance(n, seed=20261230):
    r = random.Random(seed)
    syms = [f"SYM{i:03d}" for i in range(100)]
    ts, t, price, ctr = [], 1_700_000_000_000, 100.0, 0
    prices, counters = [], []
    for _ in range(n):
        t += r.randrange(1, 50)
        price = max(1.0, price + r.gauss(0, 0.05))
        ctr += r.randrange(1, 4)
        ts.append(t)
        prices.append(round(price, 2))
        counters.append(ctr)
    return {
        'ts': ('i64', ts),
        'symbol': ('str', [syms[r.randrange(100)] for _ in range(n)]),
        'price': ('f64', prices),
        'qty': ('i64', [r.randrange(1, 5000) for _ in range(n)]),
        'trade_no': ('i64', counters),
        'is_buy': ('bool', [r.random() < 0.5 for _ in range(n)]),
        'halted': ('bool', [r.random() < 0.01 for _ in range(n)]),
    }, 'price'


DATASETS = {
    'classic': (gen_classic, 1_000_000), 'sensors': (gen_sensors, 500_000),
    'strings': (gen_strings, 500_000), 'wide': (gen_wide, None), 'nulls': (gen_nulls, 500_000),
    'small': (gen_small, None), 'finance': (gen_finance, 500_000),
}
KDT = {'i64': kf.DataType.I64, 'f64': kf.DataType.F64, 'bool': kf.DataType.BOOL, 'str': kf.DataType.STR}


def block(d):
    b = kf.DataBlock()
    for k, (kind, v) in d.items():
        b.add_column(k, KDT[kind], v)
    return b


def med(fn, reps):
    ts = []
    for _ in range(reps):
        t = time.perf_counter()
        fn()
        ts.append((time.perf_counter() - t) * 1000)
    return statistics.median(ts)


def run_dataset(name, d, probe, reps, native, tmp):
    nrows = len(next(iter(d.values()))[1])
    blk = block(d)
    res, skipped = [], []

    def add(label, path, write, read_full, read_col, verify):
        row = dict(format=label)
        try:
            row['write_ms'] = round(med(write, reps), 1)
            row['size_kb'] = round(os.path.getsize(path) / 1024)
            row['read_ms'] = round(med(read_full, reps), 1)
            row['col1_ms'] = round(med(read_col, reps), 1)
            row['roundtrip_exact'] = bool(verify())
        except Exception as e:
            row['error'] = f"{type(e).__name__}: {str(e)[:120]}"
        res.append(row)
        print(name, row, flush=True)

    def kore_case(label, **kw):
        p = tmp / (''.join(ch if ch.isalnum() else '_' for ch in label) + '.kore')

        def ver():
            got = kf.read_file(str(p))
            return got.num_rows == nrows and all(
                list(got.get_column(k).data) == v for k, (_, v) in d.items())
        add(label, p, lambda: kf.write_file(str(p), blk, **kw), lambda: kf.read_file(str(p)),
            lambda: kf.read_file(str(p), columns=[probe]), ver)

    kore_case('KORE default (write_file)' + (' native lib' if native else ' no native lib'))
    if native:
        kore_case('KORE native-1', layout='native-1')
    else:
        skipped.append('native-1 (KORE_FFI_LIB not loadable)')
    kore_case('KORE python-1 (pure Python)', layout='python-1')

    try:
        import pyarrow as pa, pyarrow.parquet as pq, pyarrow.feather as pf, pyarrow.csv as pc
    except Exception:
        skipped.append('parquet/orc/feather/csv (pyarrow not importable)')
        return res, skipped
    pat = dict(i64=pa.int64(), f64=pa.float64(), bool=pa.bool_(), str=pa.string())
    schema = pa.schema([(k, pat[kind]) for k, (kind, _) in d.items()])
    tbl = pa.table({k: v for k, (_, v) in d.items()}, schema=schema)

    def arrow_case(label, ext, write, read, readcol):
        p = tmp / (label.replace(' ', '_').replace('(', '').replace(')', '') + ext)

        def ver():
            t = read(p)
            return t.num_rows == nrows and all(
                t.column(k).to_pylist() == v for k, (_, v) in d.items())
        add(label, p, lambda: write(p), lambda: read(p), lambda: readcol(p), ver)

    arrow_case('Parquet snappy', '.parquet', lambda p: pq.write_table(tbl, p, compression='snappy'),
               lambda p: pq.read_table(p), lambda p: pq.read_table(p, columns=[probe]))
    arrow_case('Parquet zstd', '.parquet', lambda p: pq.write_table(tbl, p, compression='zstd'),
               lambda p: pq.read_table(p), lambda p: pq.read_table(p, columns=[probe]))
    try:
        import pyarrow.orc as po
        arrow_case('ORC zstd', '.orc', lambda p: po.write_table(tbl, str(p), compression='zstd'),
                   lambda p: po.read_table(str(p)), lambda p: po.read_table(str(p), columns=[probe]))
    except ImportError as e:
        skipped.append(f'orc ({type(e).__name__})')
    arrow_case('Feather zstd', '.feather', lambda p: pf.write_feather(tbl, str(p), compression='zstd'),
               lambda p: pf.read_table(str(p)), lambda p: pf.read_table(str(p), columns=[probe]))
    arrow_case('CSV (pyarrow.csv)', '.csv', lambda p: pc.write_csv(tbl, str(p)),
               lambda p: pc.read_csv(str(p), convert_options=pc.ConvertOptions(column_types=schema)),
               lambda p: pc.read_csv(str(p), convert_options=pc.ConvertOptions(
                   include_columns=[probe], column_types=schema)))
    return res, skipped


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--dataset', default='classic')
    ap.add_argument('--rows', type=int, default=None)
    ap.add_argument('--reps', type=int, default=5)
    ap.add_argument('--runs', type=int, default=1)
    ap.add_argument('--out', default=None)
    a = ap.parse_args()
    names = list(DATASETS) if a.dataset == 'all' else a.dataset.split(',')
    native = kf.KoreFFI.is_available()
    try:
        import pyarrow as pa
        pav = pa.__version__
    except Exception:
        pav = None
    out = dict(env=dict(python=sys.version.split()[0], platform=platform.platform(),
                        machine=platform.machine(), cpu=platform.processor(), cpus=os.cpu_count(),
                        reps=a.reps, runs=a.runs, native_lib=native,
                        ffi_lib=os.environ.get('KORE_FFI_LIB'), pyarrow=pav), datasets={})
    for name in names:
        fn, default_rows = DATASETS[name]
        d, probe = fn(a.rows or default_rows) if default_rows else fn()
        nrows = len(next(iter(d.values()))[1])
        entry = dict(rows=nrows, cols=len(d), probe=probe, runs=[], skipped=[])
        for _ in range(a.runs):
            tmp = Path(tempfile.mkdtemp(prefix='koreb_'))
            res, skipped = run_dataset(name, d, probe, a.reps, native, tmp)
            entry['runs'].append(res)
            entry['skipped'] = skipped
            shutil.rmtree(tmp, ignore_errors=True)
        out['datasets'][name] = entry
        del d
        if a.out:
            Path(a.out).write_text(json.dumps(out, indent=1))


if __name__ == '__main__':
    main()
