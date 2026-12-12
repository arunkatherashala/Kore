"""Synthetic data for docs/PAGE_INDEX.md: python -I scripts/pidx/gen_pidx.py --out DIR"""
import argparse, os
import numpy as np, pyarrow as pa, pyarrow.parquet as pq

ap = argparse.ArgumentParser(); ap.add_argument("--out", required=True); a = ap.parse_args()
rng = np.random.default_rng(20261212)
NK, ND = 120_000, 200
key = np.repeat(np.arange(NK, dtype=np.int64) + 1_000_000, ND)
d = np.tile(np.arange(ND, dtype=np.int32) + 20089, NK)  # 2025-01-01..
n = len(key)
v1 = np.round(rng.normal(100, 30, n), 4)
v2 = np.round(rng.normal(0, 1, n), 6); v2_mask = rng.random(n) < 0.01
qty = rng.integers(0, 10_000, n, dtype=np.int64)
tag = np.array([f"T{i:03d}" for i in range(1000)], dtype=object)[rng.integers(0, 1000, n)]
letters = np.frombuffer(b"abcdefghijklmnopqrstuvwxyz", dtype="S1")
note = rng.integers(0, 26, (n, 16)).astype(np.uint8)
note = (note + ord('a')).view("S16").ravel().astype(str)
def table(order):
    t = pa.table({"key": key[order], "d": pa.array(d[order], pa.date32()), "v1": v1[order],
                  "v2": pa.array(v2[order], mask=v2_mask[order]), "qty": qty[order],
                  "tag": tag[order], "note": note[order]})
    return t
kd = np.arange(n)
dk = np.lexsort((key, d))
for name, order, pi in [("kd_pi", kd, True), ("dk_pi", dk, True), ("kd_nopi", kd, False)]:
    out = os.path.join(a.out, name); os.makedirs(out, exist_ok=True)
    t = table(order)
    kw = dict(compression="snappy", row_group_size=1_000_000)
    if pi:
        kw.update(write_page_index=True, data_page_size=16384, max_rows_per_page=4096)
    per = n // 8
    for i in range(8):
        pq.write_table(t.slice(i * per, per), os.path.join(out, f"part-{i}.parquet"), **kw)
    print(name, "done", flush=True)
