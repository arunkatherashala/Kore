"""Round-3 profile: where the time of write / to_arrow / 1-col read goes (Rust vs ctypes vs Python)."""
import os, sys, time, statistics, ctypes as ct, tempfile
from pathlib import Path
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'kore-python')); sys.path.insert(0, str(HERE))
import kore_fileformat as kf
from bench_formats import gen, block

def med(fn, reps=5):
    ts = []
    for _ in range(reps):
        t = time.perf_counter(); fn(); ts.append((time.perf_counter() - t) * 1000)
    return round(statistics.median(ts), 1)

n = int(os.environ.get('ROWS', 1_000_000))
d = gen(n); blk = block(d)
lib = kf._table_lib(); assert lib is not None
tmp = Path(tempfile.mkdtemp(prefix='r3prof_')); p = tmp / 'a.kore'
R = {}
R['write_file total'] = med(lambda: kf.write_file(str(p), blk))
cols = kf._k3_columns(blk)
R['W1 _k3_columns'] = med(lambda: kf._k3_columns(blk))
def fill():
    h = lib.kore_block_new(); kf._native_fill(lib, h, cols); lib.kore_block_free(h)
R['W2 python+ctypes fill (incl. Rust Strings build)'] = med(fill)
h = lib.kore_block_new(); kf._native_fill(lib, h, cols)
def wt():
    ol = ct.c_size_t(0); ptr = lib.kore_write_table(h, 0, ct.byref(ol)); b = ct.string_at(ptr, ol.value); lib.kore_free_bytes(ptr, ol.value)
R['W3 Rust write_table + string_at'] = med(wt)
for name, c in zip(['id','views','likes','title'], cols):
    def one(c=c):
        h2 = lib.kore_block_new(); kf._native_fill(lib, h2, [c]); lib.kore_block_free(h2)
    R[f'W2 fill col {name}'] = med(one)
def wr():
    with open(str(p), 'wb') as f: f.write(b'x' * 6_800_000)
R['W4 disk write 6.8MB'] = med(wr)
kf.write_file(str(p), blk)
data = p.read_bytes()
R['R0 read file bytes'] = med(lambda: p.read_bytes())
def rt(cols_=None):
    hh = lib.kore_read_table(data, len(data), None, 0); lib.kore_block_free(hh)
R['R1 Rust read_table (all cols, no export)'] = med(rt)
enc = [b'views']
R['R1b Rust read_table 1 col'] = med(lambda: lib.kore_block_free(lib.kore_read_table(data, len(data), (ct.c_char_p*1)(*enc), 1)))
R['R2 _table_read_cols (Rust+export to buffers)'] = med(lambda: kf._table_read_cols(lib, data, None, False))
r = kf._table_read_cols(lib, data, None, False)
R['R3 _arrow_from_cols (pyarrow wrap)'] = med(lambda: kf._arrow_from_cols(*r))
R['R4 total to_arrow path'] = med(lambda: kf._k3_table_arrow(data))
R['R5 1-col read_file'] = med(lambda: kf.read_file(str(p), columns=['views']))
R['R5b 1-col _table_read_cols'] = med(lambda: kf._table_read_cols(lib, data, ['views'], False))
R['R6 read_file all (lists)'] = med(lambda: kf.read_file(str(p)))
R['R7 read_arrays all'] = med(lambda: kf.read_arrays(str(p)))
R['R8 python _k3_open (read whole)'] = med(lambda: kf._k3_open(str(p)))
for k, v in R.items(): print(f'{v:9.1f} ms  {k}')
import shutil; shutil.rmtree(tmp, ignore_errors=True)
