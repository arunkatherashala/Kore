"""Synthetic Parquet fixtures for regress_r8.rs (docs/ENGINE_REGRESS_R8.md, X4), written by pyarrow.
usage: python -I gen.py OUT_DIR"""
import datetime as D, sys
import pyarrow as pa, pyarrow.parquet as pq

def write(name, n, nulls):
    days = [None if nulls and i % 3 == 1 else D.date(2026, 1, 1) + D.timedelta(days=i % 400) for i in range(n)]
    ts = [None if d is None else D.datetime(d.year, d.month, d.day, 1, 2, 3) for d in days]
    cols = {"id": pa.array(range(n), pa.int64()), "d": pa.array(days, pa.date32())}
    for u in ("s", "ms", "us", "ns"):
        cols["ts_" + u] = pa.array(ts, pa.timestamp(u))
    pq.write_table(pa.table(cols), f"{sys.argv[1]}/{name}.parquet", row_group_size=2000)

for n in (3, 5000):
    write(f"dates_{n}", n, False)
    write(f"dates_{n}_null", n, True)
