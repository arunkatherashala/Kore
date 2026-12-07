"""B0 SQLite side (docs/live_design.md): import the CSV written by bench_b0 into one table (no index), then time the
same 3 queries. usage: python -I bench_b0_sqlite.py <t.csv> <work dir> [runs=5]
Column types follow the KORE schema line given as the 4th argument (name:Type,...)."""
import csv
import os
import sqlite3
import statistics
import sys
import time

QUERIES = [
    "SELECT COUNT(*) AS n, SUM(l_quantity) AS q FROM lineitem",
    "SELECT l_tax, SUM(l_extendedprice) AS s, COUNT(*) AS n FROM lineitem GROUP BY l_tax ORDER BY l_tax",
    "SELECT COUNT(*) AS n FROM lineitem WHERE l_discount > 0.05 AND l_quantity < 24",
]


def main():
    src, work = sys.argv[1], sys.argv[2]
    runs = int(sys.argv[3]) if len(sys.argv) > 3 else 5
    schema = [x.split(":") for x in sys.argv[4].split(",")]
    sqlt = {"Int64": "INTEGER", "Float64": "REAL", "Bool": "INTEGER"}
    conv = {"Int64": int, "Float64": float, "Bool": lambda s: 1 if s == "true" else 0}
    db = os.path.join(work, "t.sqlite")
    writes = []
    for _ in range(runs):
        if os.path.exists(db):
            os.remove(db)
        t = time.perf_counter()
        con = sqlite3.connect(db)
        con.execute("CREATE TABLE lineitem (%s)" % ", ".join(f"{n} {sqlt.get(ty, 'TEXT')}" for n, ty in schema))
        with open(src, newline="") as f:
            r = csv.reader(f)
            next(r)
            fs = [conv.get(ty, str) for _, ty in schema]
            rows = ([None if v == "" else fn(v) for fn, v in zip(fs, row)] for row in r)
            con.executemany("INSERT INTO lineitem VALUES (%s)" % ",".join("?" * len(schema)), rows)
        con.commit()
        con.close()
        writes.append((time.perf_counter() - t) * 1000)
    print(f"format\tsqlite\tbytes={os.path.getsize(db)}\twrite_ms={statistics.median(writes):.1f}\tread_ms=-")
    con = sqlite3.connect(db)
    for k, q in enumerate(QUERIES, 1):
        ts, out = [], None
        for _ in range(runs):
            t = time.perf_counter()
            out = con.execute(q).fetchall()
            ts.append((time.perf_counter() - t) * 1000)
        ans = " ; ".join("|".join(str(v) for v in row) for row in out)
        print(f"sql\tq{k}\tsqlite\tfile_ms={statistics.median(ts):.1f}\tanswer={ans}")


if __name__ == "__main__":
    main()
