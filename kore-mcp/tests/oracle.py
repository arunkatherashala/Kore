# Generates synthetic fixtures and DuckDB expected results.
# Run: C:/Users/skathera/AppData/Local/miniconda3/python.exe -I tests/oracle.py
import json, os, duckdb
here = os.path.dirname(os.path.abspath(__file__)); fx = os.path.join(here, "fixtures")
N = 200
grps = ["a", "b", "c", "d", "e"]
t = []
for i in range(1, N + 1):
    qty = None if i % 17 == 0 else (i * 7) % 100
    t.append((i, grps[i % 5], round(i * 0.5, 1), qty))
with open(os.path.join(fx, "t.csv"), "w", newline="") as f:
    f.write("id,grp,val,qty\n")
    for r in t:
        f.write(f"{r[0]},{r[1]},{r[2]},{'' if r[3] is None else r[3]}\n")
with open(os.path.join(fx, "n.ndjson"), "w") as f:
    for i in range(1, N + 1):
        f.write(json.dumps({"id": i, "score": (i * 3) % 41, "flag": i % 3 == 0}) + "\n")
con = duckdb.connect()
con.execute("create table t as select * from read_csv('%s', header=true, columns={'id':'BIGINT','grp':'VARCHAR','val':'DOUBLE','qty':'BIGINT'})" % os.path.join(fx, "t.csv").replace("\\", "/"))
con.execute("create table n as select * from read_json('%s', format='newline_delimited', columns={'id':'BIGINT','score':'BIGINT','flag':'BOOLEAN'})" % os.path.join(fx, "n.ndjson").replace("\\", "/"))
queries = [
 "SELECT COUNT(*) FROM t",
 "SELECT grp, SUM(qty) FROM t GROUP BY grp",
 "SELECT grp, AVG(val) FROM t GROUP BY grp",
 "SELECT MIN(val), MAX(val) FROM t",
 "SELECT id FROM t WHERE qty > 50 ORDER BY id LIMIT 20",
 "SELECT grp, COUNT(*) FROM t WHERE val > 10 GROUP BY grp",
 "SELECT t.grp, SUM(n.score) FROM t JOIN n ON t.id = n.id GROUP BY t.grp",
 "SELECT id, val FROM t ORDER BY val DESC, id LIMIT 5",
 "SELECT COUNT(*) FROM n WHERE flag = true",
 "SELECT grp, MAX(qty) FROM t GROUP BY grp HAVING MAX(qty) > 10",
 "SELECT COUNT(DISTINCT grp) FROM t",
 "SELECT id FROM t WHERE grp = 'a' AND qty IS NULL",
]
out = []
for q in queries:
    rows = [[(float(x) if isinstance(x, __import__("decimal").Decimal) else x) for x in r] for r in con.execute(q).fetchall()]
    out.append({"sql": q, "rows": rows})
json.dump(out, open(os.path.join(fx, "expected.json"), "w"))
print(len(out), "queries")
