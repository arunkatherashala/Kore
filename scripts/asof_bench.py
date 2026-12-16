"""T1 speed check (docs/DIRECTION.md): workload Q5 written with ASOF LEFT JOIN and Q6 (interval join) in KORE and
DuckDB 1.4.3, back to back, same text in both engines, 8 threads, 1 warm-up + N timed runs, medians in ms.

usage: python -I scripts/asof_bench.py --target-dir <cargo target dir> --data <workload data dir> [--runs 5]
(run it once per engine: --engine kore / --engine duckdb, so each engine has the machine to itself;
 with ASOF_BENCH_DUMP=<dir> set both times, `--compare <dir>` checks the two answers are equal)
"""
import argparse, hashlib, os, statistics, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

Q = {
    "Q5": """SELECT p.pos_date, p.security_id, COUNT(*) AS n, COUNT(pr.close_price) AS n_priced,
  SUM(p.base_qty * pr.close_price) AS mv
FROM positions p ASOF LEFT JOIN prices pr ON p.security_id = pr.security_id AND p.pos_date >= pr.price_date
GROUP BY p.pos_date, p.security_id""",
    "Q6": """SELECT v.advisor_id, COUNT(*) AS n, SUM(d.market_value) AS mv
FROM daily_values d JOIN account_validity v
  ON d.account_id = v.account_id AND d.value_date BETWEEN v.valid_from AND v.valid_to
GROUP BY v.advisor_id""",
}
TABLES = {"Q5": ["positions", "prices"], "Q6": ["daily_values", "account_validity"]}


def compare(d):
    """Answers of both engines (ASOF_BENCH_DUMP=<d>) equal: same rows, numbers within relative 1e-9."""
    import pickle
    def key(r):
        return tuple((0, "") if x is None else (1, float(x)) if isinstance(x, (int, float)) else (2, str(x)) for x in r)
    for name in Q:
        k, dk = (sorted(map(key, pickle.load(open(os.path.join(d, f"{e}_{name}.pkl"), "rb")))) for e in ("kore", "duckdb"))
        ok = len(k) == len(dk) and all(len(x) == len(y) and all(a == b or (a[0] == b[0] == 1 and abs(a[1] - b[1]) <= 1e-9 * max(1.0, abs(b[1])))
                                                                 for a, b in zip(x, y)) for x, y in zip(k, dk))
        print(f"{name}: kore {len(k)} rows, duckdb {len(dk)} rows, equal: {'yes' if ok else 'NO'}")


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--compare":
        return compare(sys.argv[2])
    ap = argparse.ArgumentParser()
    ap.add_argument("--target-dir", required=True)
    ap.add_argument("--data", required=True)
    ap.add_argument("--engine", required=True, choices=["kore", "duckdb"])
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--threads", type=int, default=8)
    a = ap.parse_args()
    tabs = sorted({t for v in TABLES.values() for t in v})
    if a.engine == "kore":
        os.environ["KORE_LIB"] = os.path.join(a.target_dir, "release", "kore_ffi.dll" if os.name == "nt" else "libkore_ffi.so")
        sys.path.insert(0, os.path.join(ROOT, "kore-ffi", "bindings", "python"))
        import kore
        s = kore.KoreSession()
        for t in tabs:
            s.load_parquet_prefix(t, os.path.join(a.data, t))
        run = lambda q: s.query_num_rows(q)  # noqa: E731
        fetch = lambda q: sorted(tuple(format(x, '.9g') if isinstance(x, float) else str(x) for x in r) for r in s.query_rows(q))  # noqa: E731
    else:
        import duckdb
        con = duckdb.connect(":memory:")
        con.execute(f"SET threads={a.threads}")
        for t in tabs:
            glob = os.path.join(a.data, t, "*/*/*.parquet" if t == "daily_values" else "*.parquet").replace("\\", "/")
            con.execute(f"CREATE TABLE {t} AS SELECT * FROM read_parquet('{glob}', hive_partitioning = false)")
        # timed as in scripts/workload/run.py: the result is materialised inside DuckDB, not fetched to Python
        run = lambda q: con.execute(f"CREATE OR REPLACE TEMP TABLE __r AS {q}") and con.execute("SELECT COUNT(*) FROM __r").fetchone()[0]  # noqa: E731
        fetch = lambda q: sorted(tuple(format(x, '.9g') if isinstance(x, float) else str(x) for x in r) for r in con.execute(q).fetchall())  # noqa: E731
    for name, q in Q.items():
        n = run(q)
        ts = []
        for _ in range(a.runs):
            t0 = time.perf_counter()
            run(q)
            ts.append((time.perf_counter() - t0) * 1000)
        h = int(hashlib.md5(repr(fetch(q)).encode()).hexdigest()[:8], 16)
        if os.environ.get("ASOF_BENCH_DUMP"):
            import pickle  # full answer, for --compare
            rows = s.query_rows(q) if a.engine == "kore" else con.execute(q).fetchall()
            with open(os.path.join(os.environ["ASOF_BENCH_DUMP"], f"{a.engine}_{name}.pkl"), "wb") as f:
                pickle.dump([tuple(str(x) if hasattr(x, "isoformat") else x for x in r) for r in rows], f)
        print(f"{a.engine} {name}: rows {n}, median {statistics.median(ts):.0f} ms (runs {', '.join(f'{x:.0f}' for x in ts)}), answer hash {h & 0xffffffff:08x}")


if __name__ == "__main__":
    sys.exit(main())
