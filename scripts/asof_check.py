"""T1 exit check (docs/DIRECTION.md): KORE ASOF JOIN vs DuckDB 1.4.3 on generated cases.

usage: python -I scripts/asof_check.py --target-dir <cargo target dir> [--cases 60] [--seed 1] [--work <dir>]

Synthetic data only. Each case writes two small parquet tables (left `l`, right `r`) and runs the same ASOF query in
both engines (DuckDB spelling `ASOF LEFT JOIN`; KORE gets the case's spelling, incl. `LEFT ASOF JOIN`), then compares
the sorted rows (NULL = NULL, floats within 1e-9). Right rows that tie on (key, ts) carry the same payload, so the
tie choice (left open by both engines) cannot change the answer.
"""
import argparse, os, random, sys, tempfile, datetime

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def gen_case(rng, n):
    kt = rng.choice(["int", "text", "none", "two"])
    tt = rng.choice(["int", "date", "float"])
    op = rng.choice([">=", ">", "<=", "<"])
    left = rng.random() < 0.5
    spell = rng.choice(["ASOF JOIN", "ASOF LEFT JOIN", "LEFT ASOF JOIN"]) if left else rng.choice(["ASOF JOIN", "ASOF INNER JOIN"])
    if left and spell == "ASOF JOIN":
        spell = "ASOF LEFT JOIN"
    nl, nr = rng.randint(0, 60), rng.choice([0, rng.randint(1, 80), rng.randint(1, 400)])
    nkeys = rng.randint(1, 6)
    pnull = rng.choice([0.0, 0.1, 0.3])
    span = rng.choice([5, 30, 200])

    def key():
        if rng.random() < pnull:
            return None
        k = rng.randint(0, nkeys)  # nkeys itself: a key only the left side has (empty partition)
        return k if kt != "text" else f"k{k}"

    def ts():
        if rng.random() < pnull:
            return None
        v = rng.randint(0, span)
        if tt == "date":
            return datetime.date(2026, 1, 1) + datetime.timedelta(days=v)
        if tt == "float":
            return v / 4.0
        return v

    def rows(m, right):
        out = []
        for i in range(m):
            k, k2, t = key(), (rng.randint(0, 1) if kt == "two" else None), ts()
            if right and k is not None and k == nkeys:
                k = 0
            tie = {"none": (), "two": (str(k), k2)}.get(kt, (str(k),))  # the columns the join condition sees
            pay = None if t is None else round(((hash(tie + (str(t),)) % 100000) / 7.0), 6)
            out.append((i, k, k2, t, pay))
        rng.shuffle(out)  # unsorted input
        return out

    # an empty input is written with rows and emptied in the query (`(SELECT * FROM r WHERE id < 0) r`): this
    # engine's parquet loader returns a 0-row file without its columns (a loader limitation, not the join's)
    return dict(kt=kt, tt=tt, op=op, left=left, spell=spell, l=rows(max(nl, 3), False), r=rows(max(nr, 3), True),
                empty_l=nl == 0, empty_r=nr == 0)


def write(case, d):
    import pyarrow as pa, pyarrow.parquet as pq
    kty = pa.string() if case["kt"] == "text" else pa.int64()
    tty = {"int": pa.int64(), "date": pa.date32(), "float": pa.float64()}[case["tt"]]
    for name in ("l", "r"):
        rs = case[name]
        cols = {"id": pa.array([x[0] for x in rs], pa.int64()), "k": pa.array([x[1] for x in rs], kty),
                "k2": pa.array([x[2] for x in rs], pa.int64()), "ts": pa.array([x[3] for x in rs], tty)}
        if name == "r":
            cols["v"] = pa.array([x[4] for x in rs], pa.float64())
        pq.write_table(pa.table(cols), os.path.join(d, f"{name}.parquet"))


def sql(case, engine, form):
    keys = {"none": "", "two": "l.k = r.k AND l.k2 = r.k2 AND "}.get(case["kt"], "l.k = r.k AND ")
    ineq = f"l.ts {case['op']} r.ts"
    if form == 1:  # inequality first, written the other way round
        flip = {">=": "<=", ">": "<", "<=": ">=", "<": ">"}[case["op"]]
        ineq = f"r.ts {flip} l.ts"
        on = ineq + ("" if not keys else " AND " + keys[:-5])
    else:
        on = keys + ineq
    lt = "(SELECT * FROM l WHERE id < 0) l" if case["empty_l"] else "l"
    rt = "(SELECT * FROM r WHERE id < 0) r" if case["empty_r"] else "r"
    j = case["spell"] if engine == "kore" else ("ASOF LEFT JOIN" if case["left"] else "ASOF JOIN")
    if form == 2:  # aggregate over the join
        return (f"SELECT l.k, COUNT(*) AS n, COUNT(r.v) AS nv, SUM(r.v) AS sv, MIN(r.ts) AS mt FROM {lt} {j} {rt} ON {on} "
                f"GROUP BY l.k")
    return f"SELECT l.id, l.k, l.ts, r.ts AS rts, r.v FROM {lt} {j} {rt} ON {on}"


def norm(rows):
    def f(x):
        if x is None:
            return (0, "")
        if isinstance(x, float):
            return (1, round(x, 6))
        if isinstance(x, (datetime.date, datetime.datetime)):
            return (2, x.isoformat()[:10])
        if isinstance(x, bool):
            return (1, float(x))
        if isinstance(x, int):
            return (1, float(x))
        return (2, str(x))
    return sorted(tuple(f(v) for v in r) for r in rows)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--target-dir", required=True)
    ap.add_argument("--cases", type=int, default=60)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--work", default="")
    a = ap.parse_args()
    os.environ["KORE_LIB"] = os.path.join(a.target_dir, "release", "kore_ffi.dll" if os.name == "nt" else "libkore_ffi.so")
    sys.path.insert(0, os.path.join(ROOT, "kore-ffi", "bindings", "python"))
    import kore, duckdb
    work = a.work or tempfile.mkdtemp(prefix="asof_check_")
    os.makedirs(work, exist_ok=True)
    rng = random.Random(a.seed)
    equal = total = 0
    fails = []
    for c in range(a.cases):
        case = gen_case(rng, c)
        d = os.path.join(work, f"c{c}")
        os.makedirs(d, exist_ok=True)
        write(case, d)
        for form in (0, 1, 2):
            total += 1
            con = duckdb.connect(":memory:")
            for t in ("l", "r"):
                con.execute(f"CREATE TABLE {t} AS SELECT * FROM read_parquet('{os.path.join(d, t + '.parquet').replace(chr(92), '/')}')")
            want = norm(con.execute(sql(case, "duckdb", form)).fetchall())
            s = kore.KoreSession()
            for t in ("l", "r"):
                s.load_parquet(t, os.path.join(d, t + ".parquet"))
            try:
                got = norm(s.query_rows(sql(case, "kore", form)))
            except Exception as e:  # noqa: BLE001
                got = f"error: {str(e).splitlines()[0][:200]}"
            if got == want:
                equal += 1
            else:
                fails.append((c, form, case["kt"], case["tt"], case["op"], case["spell"], sql(case, "kore", form),
                              len(want), got if isinstance(got, str) else len(got),
                              None if isinstance(got, str) else next(((x, y) for x, y in zip(want, got) if x != y), None)))
    print(f"asof_check: {equal}/{total} equal ({a.cases} generated cases x 3 query forms), seed {a.seed}")
    for f in fails[:5]:
        print("FAIL", f)
    return 0 if equal == total else 1


if __name__ == "__main__":
    sys.exit(main())
