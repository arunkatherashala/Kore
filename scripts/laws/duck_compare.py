"""DuckDB side of docs/LAWS.md: same queries, same data; compares answers with KORE's and times DuckDB.

usage: python -I duck_compare.py TAXI.parquet QUERIES.tsv OUT_DIR [RUNS] [BENCH_LOG BRAIN_COUNTS]
OUT_DIR holds laws_bench's syn.parquet and <id>.tsv results. With BENCH_LOG (laws_bench stdout) and
BRAIN_COUNTS (brain_rules_duckdb.py stdout) it also checks that KORE's verification counts per rule equal DuckDB's.
"""
import math
import os
import sys
import time

import duckdb

taxi, queries, out = sys.argv[1], sys.argv[2], sys.argv[3]
runs = int(sys.argv[4]) if len(sys.argv) > 4 else 5
con = duckdb.connect()
print("duckdb", duckdb.__version__, "threads", con.execute("SELECT current_setting('threads')").fetchone()[0])
con.execute(f"CREATE TABLE taxi AS SELECT * FROM read_parquet('{taxi}')")
con.execute(f"CREATE TABLE syn AS SELECT * FROM read_parquet('{os.path.join(out, 'syn.parquet')}')")


def norm(v):
    if v is None:
        return None
    if isinstance(v, float):
        return v
    if isinstance(v, (int,)):
        return v
    return str(v)


def parse_kore(path):
    rows = []
    for line in open(path, encoding='utf-8').read().splitlines():
        cells = []
        for c in line.split('\t'):
            if c == 'NULL':
                cells.append(None)
                continue
            try:
                cells.append(int(c))
            except ValueError:
                try:
                    cells.append(float(c))
                except ValueError:
                    cells.append(c)
        rows.append(cells)
    return rows


def same(a, b):
    if a is None or b is None:
        return a is None and b is None
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        return a == b or math.isclose(float(a), float(b), rel_tol=1e-9, abs_tol=1e-9)
    return str(a) == str(b)


bad = 0
print("id\tduck_min\tduck_med\trows\tequal")
for line in open(queries, encoding='utf-8'):
    if line.startswith('#') or not line.strip():
        continue
    qid, _tab, _exp, sql = line.rstrip('\n').split('\t', 3)
    res = con.execute(sql).fetchall()
    ts = []
    for _ in range(runs):
        t0 = time.perf_counter()
        con.execute(sql).fetchall()
        ts.append((time.perf_counter() - t0) * 1000)
    ts.sort()
    duck = [[norm(v) for v in r] for r in res]
    kore = parse_kore(os.path.join(out, f"{qid}.tsv"))
    ok = len(duck) == len(kore) and all(len(x) == len(y) and all(same(p, q) for p, q in zip(x, y)) for x, y in zip(duck, kore))
    # GROUP BY without ORDER BY: compare as multisets
    if not ok and 'ORDER BY' not in sql and len(duck) == len(kore):
        key = lambda r: tuple((v is None, str(v)) for v in r)
        ok = all(len(x) == len(y) and all(same(p, q) for p, q in zip(x, y)) for x, y in zip(sorted(duck, key=key), sorted(kore, key=key)))
    bad += not ok
    print(f"{qid}\t{ts[0]:.2f}\t{ts[len(ts) // 2]:.2f}\t{len(duck)}\t{ok}")
    if not ok:
        print("   duck", duck[:5], "\n   kore", kore[:5])
print(f"answer mismatches vs DuckDB: {bad}")

if len(sys.argv) > 6:
    kore_counts = {}
    for l in open(sys.argv[5], encoding='utf-8'):
        p = l.strip().split('\t')
        if len(p) >= 3 and p[0] in ('accepted', 'rejected'):
            kore_counts[p[2]] = int(p[1])
    duck_counts = {}
    for l in open(sys.argv[6], encoding='utf-8'):
        if l.startswith('#'):
            continue
        n, code = l.rstrip('\n').split('\t')
        duck_counts[code] = int(n)
    diff = [(c, n, duck_counts.get(c)) for c, n in kore_counts.items() if duck_counts.get(c) != n]
    print(f"verification counts: {len(kore_counts)} supported codes compared with DuckDB, {len(diff)} differ {diff}")
    bad += len(diff)
sys.exit(1 if bad else 0)
