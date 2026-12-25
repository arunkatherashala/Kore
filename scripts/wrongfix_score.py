"""DuckDB scoring of docs/WRONGFIX_R6.md and docs/TIES_R7.md. Usage: python -I wrongfix_score.py <WF_OUT folder> [show]
Each line: source folder, set, schema, question, gold SQL or REFUSE, rules before, rules after, models before, models after."""
import csv, pathlib, sys
import duckdb

MODES = ("rules before", "rules after", "models before", "models after")

def qi(name): return '"' + name.replace('"', '""') + '"'

def norm(v):
    if v is None: return ("n", "")
    if isinstance(v, (int, float)) or type(v).__name__ == "Decimal": return ("f", float(v))
    return ("s", str(v))

def eq(a, b):
    if a[0] != b[0]:  # a year as text and as a number is the same year
        return any(x[0] == "s" and x[1].isdigit() and len(x[1]) == 4 and y[0] == "f" and float(x[1]) == y[1] for x, y in ((a, b), (b, a)))
    return abs(a[1] - b[1]) <= 1e-9 * max(1.0, abs(a[1]), abs(b[1])) if a[0] == "f" else a == b

def rows(con, sql): return sorted(tuple(norm(v) for v in r) for r in con.execute(sql).fetchall())

def gold_rows(dated, con, gold):
    """gold SQL is written for DATE columns; the oldest sets use text functions on dates"""
    try: return rows(dated, gold)
    except duckdb.Error: return rows(con, gold)

def judge(dated, con, gold, ans):
    if ans == "UNANSWERABLE": return "refused"
    if gold == "REFUSE": return "wrong"
    g = gold_rows(dated, con, gold)
    try: a = rows(con, ans)
    except Exception: return "wrong"
    ok = len(g) == len(a) and all(len(p) == len(q) and all(eq(x, y) for x, y in zip(p, q)) for p, q in zip(g, a))
    return "correct" if ok else "wrong"

def upper(w, n):
    """exact two-sided 95% upper bound (Clopper-Pearson) of the wrong share"""
    if n == 0: return 1.0
    from math import comb
    lo, hi = w / n, 1.0
    for _ in range(60):
        p = (lo + hi) / 2
        if sum(comb(n, i) * p**i * (1 - p) ** (n - i) for i in range(w + 1)) > 0.025: lo = p
        else: hi = p
    return hi

res, changed = {}, {}
for f in sorted(pathlib.Path(sys.argv[1]).glob("*.tsv")):
    lines = [l.split("\t") for l in f.read_text(encoding="utf-8").splitlines()]
    con, dated = duckdb.connect(), duckdb.connect()
    for c in (pathlib.Path(lines[0][0]) / "tables" / lines[0][2]).glob("*.csv"):
        head = next(csv.reader(c.open(encoding="utf-8", newline="")))
        for x in (con, dated): x.execute(f"CREATE TABLE {qi(c.stem)} AS SELECT * FROM read_csv(?, header=true)", [str(c)])
        for h in head:  # dates as text, the way the reasoner's engine holds them
            if con.execute(f"SELECT typeof({qi(h)}) FROM {qi(c.stem)} LIMIT 1").fetchone()[0] in ("DATE", "TIMESTAMP"):
                con.execute(f"ALTER TABLE {qi(c.stem)} ALTER {qi(h)} TYPE VARCHAR")
    for _, s, schema, q, gold, *ans in lines:
        v = [judge(dated, con, gold, a) for a in ans]
        res.setdefault(s, []).append(v)
        changed[s] = changed.get(s, 0) + sum(ans[i + 1] not in ("UNANSWERABLE", ans[i]) for i in (0, 2))
        if len(sys.argv) > 2:
            for m, x, a in zip(MODES, v, ans):
                if x == "wrong": print("WRONG", m, s, schema, "|", q, "|", a)
for s, v in list(res.items()):
    for i, m in enumerate(MODES):
        c = [sum(r[i] == k for r in v) for k in ("correct", "wrong", "refused")]
        print(f"{s} n={len(v)} {m}: correct/wrong/refused={c[0]}/{c[1]}/{c[2]}" + (f" upper95={upper(c[1], c[0] + c[1]) * 100:.2f}%" if "after" in m else ""))
    print(f"{s} answers that are not the answer before: {changed[s]}")
