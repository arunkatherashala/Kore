"""Writes oracle.tsv for sum_text_numeric.rs: the answers of SQLite with `amount` as REAL (docs/SUM_TEXT_NUMERIC.md E2)."""
import os
import sqlite3

ROWS = [("card", "10.5"), ("card", "3"), ("transfer", "4"), ("voucher", "2"), ("cash", "1"), ("card", "7"), ("voucher", "3.5"),
        ("wire", "100"), ("wire", "-3"), ("sci", "1e2"), ("sci", "20.5"), ("neg", "-3"), ("neg", None), ("none", None),
        ("none", None), ("big", "1000.25"), ("nine", "9.75"), ("nine", "0.1"), ("nine", "0.2")]


def queries():
    q = []
    for agg in ["SUM", "AVG"]:
        for d in ["ASC", "DESC"]:
            for lim in ["", " LIMIT 1", " LIMIT 3", " LIMIT 3 OFFSET 2"]:
                for wh in ["", " WHERE amount IS NOT NULL", " WHERE id > 1000"]:
                    for key in ["s", f"{agg}(amount)"]:
                        q.append(f"SELECT method, {agg}(amount) AS s FROM t{wh} GROUP BY method ORDER BY {key} {d}, method{lim}")
            sub = f"(SELECT method, {agg}(amount) AS s FROM t GROUP BY method) d"
            q += [f"SELECT method FROM t GROUP BY method ORDER BY {agg}(amount) {d}, method",
                  f"SELECT method, {agg}(amount) AS s, ROW_NUMBER() OVER (ORDER BY {agg}(amount) {d}, method) AS rn FROM t GROUP BY method ORDER BY method",
                  f"SELECT method, s, RANK() OVER (ORDER BY s {d}) AS rk FROM {sub} ORDER BY method",
                  f"SELECT * FROM {sub} ORDER BY s {d}, method LIMIT 4",
                  f"SELECT id, {agg}(amount) OVER (ORDER BY id) AS s FROM t ORDER BY s {d}, id",
                  f"SELECT id, {agg}(amount) OVER (PARTITION BY method) AS s FROM t ORDER BY s {d}, id",
                  f"SELECT id, {agg}(amount) OVER (ORDER BY id ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) AS s FROM t ORDER BY s {d}, id"]
        for cond in ["> 5", "< 5", ">= 20.5", "= 4", "<> 4", "BETWEEN 4 AND 21", "IN (4, 5.5)", "IS NULL"]:
            q.append(f"SELECT method, {agg}(amount) AS s FROM t GROUP BY method HAVING {agg}(amount) {cond} ORDER BY method")
            q.append(f"SELECT method, s FROM (SELECT method, {agg}(amount) AS s FROM t GROUP BY method) d WHERE s {cond} ORDER BY method")
        q += [f"SELECT {agg}(amount) AS s FROM t", f"SELECT {agg}(amount) AS s FROM t WHERE id > 1000"]
    for tail in ["SELECT MIN(s), MAX(s), SUM(s), AVG(s), COUNT(s) FROM g", "SELECT MIN(a), MAX(a) FROM g",
                 "SELECT method FROM g WHERE s = (SELECT MAX(s) FROM g)",
                 "SELECT method FROM g WHERE s > (SELECT AVG(s) FROM g) ORDER BY method",
                 "SELECT method, CASE WHEN s > 9 THEN 'hi' WHEN s <= 9 THEN 'lo' ELSE 'none' END AS c FROM g ORDER BY method",
                 "SELECT method, CASE WHEN s > 9 THEN s ELSE a END AS c FROM g ORDER BY c DESC, method",
                 "SELECT method, CAST(s AS INTEGER) AS c FROM g ORDER BY c, method",
                 "SELECT method, s * 2 + 1 AS c FROM g ORDER BY c DESC, method",
                 "SELECT method, COALESCE(s, 0) AS c FROM g ORDER BY c, method",
                 "SELECT method, s - a AS c FROM g ORDER BY c, method",
                 "SELECT s FROM g UNION ALL SELECT 6 ORDER BY s DESC", "SELECT s FROM g UNION SELECT a FROM g ORDER BY s",
                 "SELECT DISTINCT s FROM g ORDER BY s", "SELECT s, COUNT(*) AS n FROM g GROUP BY s ORDER BY s",
                 "SELECT x.method, y.method FROM g x JOIN g y ON x.s = y.a ORDER BY 1, 2",
                 "SELECT x.method, y.method FROM g x JOIN g y ON x.s < y.s ORDER BY 1, 2",
                 "SELECT method, LAG(s) OVER (ORDER BY s, method) AS p FROM g ORDER BY method",
                 "SELECT method, MAX(s) OVER () AS m FROM g ORDER BY method",
                 "SELECT method, SUM(s) OVER (ORDER BY s, method) AS m FROM g ORDER BY method"]:
        q.append(f"WITH g AS (SELECT method, SUM(amount) AS s, AVG(amount) AS a FROM t GROUP BY method) {tail}")
    # decimal arithmetic over the text column is numeric too
    for e in ["amount * 2", "amount + 0.5", "amount * 2 + 0.1", "amount - 1"]:
        q += [f"SELECT id, {e} AS x FROM t ORDER BY x DESC, id", f"SELECT MIN({e}), MAX({e}), SUM({e}), AVG({e}) FROM t",
              f"SELECT method, SUM({e}) AS s FROM t GROUP BY method ORDER BY s DESC, method LIMIT 4"]
    return q


db = sqlite3.connect(":memory:")
db.execute("CREATE TABLE t (id INTEGER, method TEXT, amount REAL)")
db.executemany("INSERT INTO t VALUES (?, ?, CAST(? AS REAL))", [(i, m, a) for i, (m, a) in enumerate(ROWS)])
cell = lambda v: "~" if v is None else "'" + v if isinstance(v, str) else "#" + repr(v)
with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "oracle.tsv"), "w", newline="\n") as f:
    for m, a in ROWS:
        f.write(f"T\t{m}\t{a or '~'}\n")
    for s in queries():
        f.write(f"Q\t{s}\n")
        for r in db.execute(s):
            f.write("R\t" + "\t".join(map(cell, r)) + "\n")
