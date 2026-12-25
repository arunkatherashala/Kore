"""DuckDB scoring of the coverage round (docs/COVERAGE_R4.md). Usage: python -I coverage_score.py <COV_OUT folder> [show]
Each <set>_<schema>.tsv: set, schema, question, gold SQL or REFUSE, answer before, answer after."""
import pathlib, random, sys
import duckdb

ROOT = pathlib.Path(sys.argv[1])

def norm(v):
    if v is None: return ("n",)
    if isinstance(v, (int, float)) or type(v).__name__ == "Decimal": return ("f", float(v))
    return ("s", str(v))

def eq(a, b):
    if a[0] != b[0]: return False
    if a[0] == "f": return abs(a[1] - b[1]) <= 1e-9 * max(1.0, abs(a[1]), abs(b[1]))
    return a == b

def rows(con, sql):
    return [tuple(norm(v) for v in r) for r in con.execute(sql).fetchall()]

def same(x, y, ordered):
    if len(x) != len(y): return False
    if not ordered: x, y = sorted(x), sorted(y)
    return all(len(p) == len(q) and all(eq(a, b) for a, b in zip(p, q)) for p, q in zip(x, y))

def judge(con, gold, ans):
    if ans == "UNANSWERABLE": return "refused"
    if gold == "REFUSE": return "wrong"
    g = rows(con, gold)
    try: a = rows(con, ans)
    except Exception: return "wrong"
    return "correct" if same(g, a, "ORDER BY" in gold) else "wrong"

def boot(d, seed=20261225, n=10000):
    r = random.Random(seed)
    m = sorted(sum(r.choices(d, k=len(d))) / len(d) * 100 for _ in range(n))
    return sum(d) / len(d) * 100, m[int(n * 0.025)], m[int(n * 0.975) - 1]

res = {}
for f in sorted(ROOT.glob("*.tsv")):
    lines = [l.split("\t") for l in f.read_text(encoding="utf-8").splitlines()]
    con = duckdb.connect()
    for c in (ROOT / "tables" / lines[0][1]).glob("*.csv"):
        head = c.open().readline().strip().split(",")
        types = {h: "VARCHAR" for h in head if "date" in h}
        con.execute(f"CREATE TABLE {c.stem} AS SELECT * FROM read_csv(?, header=true, types={types!r})" if types else f"CREATE TABLE {c.stem} AS SELECT * FROM read_csv(?, header=true)", [str(c)])
    for s, schema, q, gold, b, a in lines:
        o = (judge(con, gold, b), judge(con, gold, a))
        res.setdefault(s, []).append(o)
        for tag, v, sql in (("before", o[0], b), ("after", o[1], a)):
            if v == "wrong" and len(sys.argv) > 2: print("WRONG", tag, s, schema, "|", q, "|", sql)
for s, v in res.items():
    c = lambda k, w: sum(1 for o in v if o[k] == w)
    m, lo, hi = boot([(o[1] != "refused") - (o[0] != "refused") for o in v])
    print(f"{s} n={len(v)} before c/w/r={c(0,'correct')}/{c(0,'wrong')}/{c(0,'refused')} after={c(1,'correct')}/{c(1,'wrong')}/{c(1,'refused')} answered diff={m:+.1f} CI95=[{lo:.1f},{hi:.1f}]", end="")
    k, w = len(v) - c(1, "refused"), c(1, "wrong")
    print(f" | after: wrong among {k} answered, CI95 upper={(1 - 0.025 ** (1 / k)) * 100:.2f}%" if k and not w else f" | after: wrong {w} of {k} answered")
