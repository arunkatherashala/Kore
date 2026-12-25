"""T1/T2 of docs/reviews/PR_HKORE_VIEWER.md: .hkore size, uncompressed vs zlib vs zstd, on the
bench_formats.py dataset. Usage: python -I scripts/bench_hkore_size.py [--rows 1000000]"""
import argparse, os, sys, tempfile, time
from pathlib import Path
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE)); sys.path.insert(0, str(HERE.parent / 'kore-python'))
import bench_formats as bf, kore_fileformat as kf

ap = argparse.ArgumentParser(); ap.add_argument('--rows', type=int, default=1_000_000)
n = ap.parse_args().rows
blk = bf.block(bf.gen(n))
tmp = Path(tempfile.mkdtemp(prefix='hkb_'))
base = None
for codec in (None, 'zlib', 'zstd'):
    p = tmp / f'b_{codec}.hkore'
    try:
        t = time.perf_counter(); kf.write_hybrid(p, blk, compress=codec); w = time.perf_counter() - t
    except kf.KoreNativeUnavailable as e:
        print(f'{codec}: skipped ({e})'); continue
    t = time.perf_counter(); back = kf.read_hybrid(p); r = time.perf_counter() - t
    ok = all(list(a.data) == list(b.data) for a, b in zip(back.columns, blk.columns))
    sz = os.path.getsize(p); base = base or sz
    print(f'{codec or "none"}: {sz} bytes ({sz/1e6:.2f} MB) ratio {sz/base:.3f} write {w:.1f}s read {r:.1f}s roundtrip_ok={ok}')
    p.unlink()
