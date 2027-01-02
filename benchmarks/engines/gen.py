"""Data, query list and DuckDB reference answers for one suite.

    python gen.py --suite tpch --sf 1 --out data/tpch-sf1
    python gen.py --suite groupby --rows 10000000 --out data/gb
    python gen.py --suite tpch --fast --out data/fast

Writes <out>/<table>.parquet, <out>/queries.csv, <out>/ref/<query>.arrow, <out>/info.csv, <out>/checks.csv.
"""
import argparse
import csv
import math
import os
import sys

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import suites  # noqa: E402
from validate import order_keys  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))


def sql_path(p):
    return p.replace("\\", "/").replace("'", "''")


def write_ipc(table, path):
    opts = pa.ipc.IpcWriteOptions(compression="zstd")
    with pa.OSFile(path, "wb") as f, pa.ipc.new_file(f, table.schema, options=opts) as w:
        w.write_table(table)


def read_ipc(path):
    with pa.OSFile(path, "rb") as f:
        return pa.ipc.open_file(f).read_all()


def to_arrow(cursor):
    return (getattr(cursor, "to_arrow_table", None) or cursor.fetch_arrow_table)()


def reference_table(con, sql):
    """DuckDB result with HUGEINT sums cast to BIGINT, so integer answers stay exact integers."""
    rel = con.sql(sql)
    names, types = rel.columns, [str(t) for t in rel.types]
    if "HUGEINT" in types:
        cols = []
        for i, (n, t) in enumerate(zip(names, types)):
            e = f"CAST(c{i} AS BIGINT)" if t == "HUGEINT" else f"c{i}"
            cols.append(e + ' AS "' + n.replace('"', '""') + '"')
        alias = ", ".join(f"c{i}" for i in range(len(names)))
        sql = f"SELECT {', '.join(cols)} FROM ({sql}) AS t({alias})"
    return to_arrow(con.execute(sql))


def write_suite(con, out, queries, info, checks=()):
    os.makedirs(os.path.join(out, "ref"), exist_ok=True)
    with open(os.path.join(out, "queries.csv"), "w", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        w.writerow(["qid", "sql", "ref_rows", "order_keys"])
        for qid, sql in queries.items():
            ref = reference_table(con, sql)
            write_ipc(ref, os.path.join(out, "ref", qid + ".arrow"))
            w.writerow([qid, sql, ref.num_rows, " ".join(map(str, order_keys(sql, ref.column_names)))])
            print(f"  reference {qid}: {ref.num_rows} rows", flush=True)
    for name, rows in (("info.csv", [["key", "value"]] + [[k, v] for k, v in info.items()]),
                       ("checks.csv", [["qid", "result", "detail"]] + [list(c) for c in checks])):
        with open(os.path.join(out, name), "w", newline="", encoding="utf-8") as f:
            csv.writer(f).writerows(rows)


def official_check(con, sf, queries):
    """DuckDB's reference against the answers shipped with the tpch extension."""
    import duckdb
    try:
        rows = con.execute("SELECT query_nr, answer FROM tpch_answers() WHERE abs(scale_factor - ?) < 1e-9", [sf]).fetchall()
    except duckdb.Error as e:
        return [("all", "not checked", str(e)[:200])]
    if not rows:
        return [("all", "not checked", f"no shipped answers for SF {sf}")]
    out = []
    for nr, answer in sorted(rows):
        lines = [l.split("|") for l in answer.split("\n")]
        if lines[-1] == [""]:  # only the final newline: an empty line before it is a NULL answer
            lines.pop()
        want = lines[1:]
        got = con.execute(queries[f"q{nr}"]).fetchall()
        bad = f"row count {len(got)} vs {len(want)}" if len(got) != len(want) else ""
        for i, (g, w) in enumerate(zip(got, want)):
            if bad:
                break
            for j, (x, y) in enumerate(zip(g, w)):
                if not _same_text(x, y):
                    bad = f"row {i} column {j}: {x} vs {y}"
                    break
        out.append((f"q{nr}", "mismatch" if bad else "ok", bad))
    return out


def _same_text(x, y):
    if x is None:
        return y in ("", "NULL")
    try:
        return math.isclose(float(x), float(y), rel_tol=1e-9, abs_tol=0.01)
    except (TypeError, ValueError):
        return str(x).strip() == y.strip()


def gen_tpch(out, sf, fast):
    import duckdb
    os.makedirs(out, exist_ok=True)
    db = os.path.join(out, "gen.duckdb")  # on disk, so a large scale factor does not have to fit in memory
    if os.path.exists(db):
        os.remove(db)
    con = duckdb.connect(db)
    try:
        con.execute("INSTALL tpch; LOAD tpch")
    except duckdb.Error as e:
        con.close()
        os.remove(db)
        if not fast or os.environ.get("BENCH_REQUIRE_TPCH"):
            raise
        print(f"tpch extension unavailable ({str(e)[:100]}); using local self-test data, NOT TPC-H", flush=True)
        return gen_tpch_local(out, sf)
    con.execute(f"CALL dbgen(sf={sf})")
    for (t,) in con.execute("SHOW TABLES").fetchall():
        con.execute(f"COPY {t} TO '{sql_path(os.path.join(out, t + '.parquet'))}' (FORMAT parquet)")
    queries = {f"q{nr}": q.strip().rstrip(";").strip()
               for nr, q in con.execute("SELECT query_nr, query FROM tpch_queries() ORDER BY query_nr").fetchall()}
    checks = official_check(con, sf, queries)
    write_suite(con, out, queries, {"data": f"DuckDB tpch extension (dbgen), SF {sf}"}, checks)
    con.close()
    os.remove(db)


def gen_tpch_local(out, sf):
    """Self-test stand-in when the extension cannot be downloaded (no network): the repository's own generator."""
    import duckdb
    sys.path.append(os.path.join(HERE, "..", "tpch_honest"))
    from gen_data import generate
    from queries import queries as local_queries
    con = duckdb.connect()
    for name, tab in generate(sf).items():
        path = os.path.join(out, name + ".parquet")
        pq.write_table(tab, path)
        con.execute(f"CREATE TABLE {name} AS SELECT * FROM read_parquet('{sql_path(path)}')")
    queries = {k.lower(): v.strip() for k, v in local_queries(sf).items()}
    write_suite(con, out, queries, {"data": f"SELF-TEST DATA, NOT TPC-H (tpch_honest generator), SF {sf}"})


def _ids(prefix, nums):
    return np.char.add(prefix, nums.astype(str))


def _join_keys(rng, size):
    """(keys of the left side, unique keys of the right side): 90% shared, as in db-benchmark."""
    extra = max(size // 10, 1)
    perm = rng.permutation(size + extra) + 1
    return perm[:size], np.concatenate([perm[:size - extra], perm[size:]])


def gen_groupby(out, n, k=100, seed=108):
    import duckdb
    os.makedirs(out, exist_ok=True)
    rng = np.random.default_rng(seed)

    def write(name, cols):
        pq.write_table(pa.table(cols), os.path.join(out, name + ".parquet"))

    def val(m):
        return np.round(rng.uniform(0, 100, m), 6)
    nk = max(n // k, 1)
    small_ids = np.char.add("id", np.char.zfill(np.arange(1, k + 1).astype(str), 3))
    large_ids = np.char.add("id", np.char.zfill(np.arange(1, nk + 1).astype(str), 10))
    write("g", {"id1": small_ids[rng.integers(0, k, n)], "id2": small_ids[rng.integers(0, k, n)],
                "id3": large_ids[rng.integers(0, nk, n)], "id4": rng.integers(1, k + 1, n),
                "id5": rng.integers(1, k + 1, n), "id6": rng.integers(1, nk + 1, n),
                "v1": rng.integers(1, 6, n), "v2": rng.integers(1, 16, n), "v3": val(n)})

    sizes = [max(n // 1_000_000, 10), max(n // 1_000, 10), n]
    (l1, r1), (l2, r2), (l3, r3) = [_join_keys(rng, s) for s in sizes]
    a, b, c = (keys[rng.integers(0, len(keys), n)] for keys in (l1, l2, l3))
    write("x", {"id1": a, "id2": b, "id3": c, "id4": _ids("id", a), "id5": _ids("id", b), "id6": _ids("id", c),
                "v1": val(n)})
    write("small", {"id1": r1, "id4": _ids("id", r1), "v2": val(len(r1))})
    m1 = r1[rng.integers(0, len(r1), len(r2))]
    write("medium", {"id1": m1, "id2": r2, "id4": _ids("id", m1), "id5": _ids("id", r2), "v2": val(len(r2))})
    b1 = r1[rng.integers(0, len(r1), n)]
    b2 = r2[rng.integers(0, len(r2), n)]
    order = rng.permutation(len(r3))
    b3 = r3[order]
    write("big", {"id1": b1, "id2": b2, "id3": b3, "id4": _ids("id", b1), "id5": _ids("id", b2),
                  "id6": _ids("id", b3), "v2": val(n)})
    del a, b, c, b1, b2, b3, order, l1, l2, l3, r1, r2, r3, m1, large_ids  # memory for the reference queries

    con = duckdb.connect()
    for t in ("g", "x", "small", "medium", "big"):
        con.execute(f"CREATE TABLE {t} AS SELECT * FROM read_parquet('{sql_path(os.path.join(out, t + '.parquet'))}')")
    write_suite(con, out, suites.SQL, {"data": f"db-benchmark style, {n:,} rows, K={k}, seed {seed}"})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--suite", required=True, choices=["tpch", "groupby"])
    ap.add_argument("--out", required=True)
    ap.add_argument("--sf", type=float, default=1.0)
    ap.add_argument("--rows", type=int, default=10_000_000)
    ap.add_argument("--fast", action="store_true", help="SF 0.01 / 10,000 rows, for self-tests")
    a = ap.parse_args()
    out = os.path.abspath(a.out)
    if a.suite == "tpch":
        gen_tpch(out, 0.01 if a.fast else a.sf, a.fast)
    else:
        n = 10_000 if a.fast else a.rows
        gen_groupby(out, n, k=10 if n < 1_000_000 else 100)


if __name__ == "__main__":
    main()
