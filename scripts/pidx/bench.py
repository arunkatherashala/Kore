"""docs/PAGE_INDEX.md measurement. python -I bench.py --data DIR --engine kore|duckdb [--lib DLL] [--full] --out FILE.pkl"""
import argparse, datetime, os, pickle, random, statistics, sys, time
ap = argparse.ArgumentParser()
ap.add_argument("--data", required=True); ap.add_argument("--engine", required=True)
ap.add_argument("--lib"); ap.add_argument("--out", required=True); ap.add_argument("--full", action="store_true")
a = ap.parse_args()
COLS = ["key", "d", "v1", "v2", "tag"]
r11 = random.Random(11)
keys = [1_000_000 + r11.randrange(120_000) for _ in range(20)]
starts = [r11.randrange(0, 171) for _ in range(20)]
day = lambda i: (datetime.date(2025, 1, 1) + datetime.timedelta(days=i)).isoformat()
r12 = random.Random(12)
lists = [sorted(r12.sample(range(1_000_000, 1_120_000), 1000)) for _ in range(3)]
Q = {"point": [f"key = {k}" for k in keys],
     "range": [f"key = {k} AND d BETWEEN DATE '{day(s)}' AND DATE '{day(s + 29)}'" for k, s in zip(keys, starts)],
     "in1k": [f"key IN ({', '.join(map(str, l))})" for l in lists]}
LAYOUTS = ["kd_pi", "dk_pi", "kd_nopi"]
def norm(rows):
    return sorted(tuple(round(x, 9) if isinstance(x, float) else (str(x) if x is not None else None) for x in r) for r in rows)
res = {}
if a.engine == "kore":
    os.environ["KORE_LIB"] = a.lib
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "..", "kore-ffi", "bindings", "python"))
    import kore
    s = kore.KoreSession()
    def run(path, w, full=False):
        t = time.perf_counter()
        rep = s.load_parquet_prefix("t", path, columns=COLS, where=w, threads=8, prune=not full, probe=not full)
        ms = (time.perf_counter() - t) * 1e3
        return rep, ms
    for lay in LAYOUTS:
        path = os.path.join(a.data, lay)
        for shape, qs in Q.items():
            if a.full and shape == "in1k": continue
            for qi, w in enumerate(qs[:3] if a.full else qs):
                run(path, w, a.full)
                times, rep = [], None
                for _ in range(1 if a.full else 5):
                    rep, ms = run(path, w, a.full); times.append(ms)
                r = s.execute("SELECT key, d, v1, v2, tag FROM t").to_dict()
                rows = norm(zip(*[r[c] for c in r]))
                res[(lay, shape, qi)] = dict(bytes=rep["bytes_fetched"], req=rep["requests"], ms=statistics.median(times), rows=rows)
            print(lay, shape, flush=True)
else:
    import duckdb
    con = duckdb.connect(); con.execute("SET threads=8")
    for lay in LAYOUTS:
        g = os.path.join(a.data, lay, "*.parquet").replace("\\", "/")
        for shape, qs in Q.items():
            for qi, w in enumerate(qs):
                sql = f"SELECT key, d, v1, v2, tag FROM read_parquet('{g}') WHERE {w}"
                con.execute(sql).fetchall(); times = []
                for _ in range(5):
                    t = time.perf_counter(); rows = con.execute(sql).fetchall(); times.append((time.perf_counter() - t) * 1e3)
                res[(lay, shape, qi)] = dict(ms=statistics.median(times), rows=norm(rows))
            print(lay, shape, flush=True)
pickle.dump(res, open(a.out, "wb"))
