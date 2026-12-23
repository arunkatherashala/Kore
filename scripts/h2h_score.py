"""Blind head-to-head scorer (docs/H2H.md). Usage:
  python -I h2h_score.py <system> [--root DIR]          score out/<system>_answers.tsv
  python -I h2h_score.py --compare A B [--root DIR]     paired bootstrap on wrong count rate
  python -I h2h_score.py --vsbrain S [--root DIR]       unpaired bootstrap vs recorded brain counts
  python -I h2h_score.py --selftest [--root DIR]        gold-as-answers, degraded copy, garbage
"""
import sys, os, re, random, threading, datetime, decimal
import duckdb

DEFAULT_ROOT = "C:/Users/skathera/kw/h2h"
SETS = [("S7", ["S7"]), ("S8", ["S8"]), ("S7-8", ["S7", "S8"]), ("SIXTY", ["SIXTY"]), ("ALL", ["S7", "S8", "SIXTY"])]
BRAIN = {"S7-8": (97, 0, 143), "SIXTY": (55, 0, 5)}  # correct, wrong, refused (recorded)
TOL = 1e-9


def read_tsv(p, ncols):
    with open(p, encoding="utf-8") as f:
        lines = f.read().split("\n")
    if lines and lines[0].startswith("id\t"):
        lines = lines[1:]
    return [ln.rstrip("\r").split("\t", ncols - 1) for ln in lines if ln.strip() != ""]


class Dbs:
    def __init__(self, root):
        self.root, self.c = root, {}

    def get(self, schema):
        if schema not in self.c:
            con = duckdb.connect(":memory:")
            d = f"{self.root}/gold/tables/{schema}"
            con.execute(open(f"{d}/_ddl.sql", encoding="utf-8").read())
            for fn in sorted(os.listdir(d)):
                if fn.endswith(".csv"):
                    con.execute(f"COPY {fn[:-4]} FROM '{d}/{fn}' (HEADER true)")
            self.c[schema] = con
        return self.c[schema]


def norm(v):
    if v is None:
        return None
    if isinstance(v, (bool, int, float, decimal.Decimal)):
        return float(v)
    if isinstance(v, (datetime.date, datetime.datetime)):
        return v.isoformat()
    return str(v)


def run(con, sql, timeout=30):
    s = re.sub(r";\s*$", "", sql.strip())
    if not re.match(r"(?is)^\s*(select|with)\b", s) or ";" in re.sub(r"'[^']*'", "''", s):
        raise ValueError("not a single SELECT")
    t = threading.Timer(timeout, con.interrupt)
    t.start()
    try:
        rows = con.execute(s).fetchall()
    finally:
        t.cancel()
    return [tuple(norm(x) for x in r) for r in rows]


def cell_eq(a, b):
    if a is None or b is None:
        return a is b
    if isinstance(a, float) and isinstance(b, float):
        return abs(a - b) <= TOL * max(1.0, abs(a), abs(b))
    return a == b


def row_eq(r1, r2):
    return len(r1) == len(r2) and all(cell_eq(x, y) for x, y in zip(r1, r2))


def key(r):
    return tuple((0, "") if x is None else ((1, round(x, 6)) if isinstance(x, float) else (2, x)) for x in r)


def same(a, b, ordered):
    if len(a) != len(b):
        return False
    if ordered:
        return all(row_eq(x, y) for x, y in zip(a, b))
    if all(row_eq(x, y) for x, y in zip(sorted(a, key=key), sorted(b, key=key))):
        return True
    if len(a) > 3000:
        return False
    rest = list(b)  # tolerant multiset fallback
    for x in a:
        for i, y in enumerate(rest):
            if row_eq(x, y):
                del rest[i]
                break
        else:
            return False
    return True


def has_order_by(sql):
    s = re.sub(r"'[^']*'", "''", sql)
    up, depth = s.upper(), 0
    for i, ch in enumerate(s):
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        elif depth == 0 and up.startswith("ORDER BY", i):
            return True
    return False


def load_gold(root):
    qs = {r[0]: (r[1], r[3]) for r in read_tsv(f"{root}/in/questions.tsv", 4)}
    gold = {r[0]: r[1] for r in read_tsv(f"{root}/gold/gold.tsv", 2)}
    assert set(qs) == set(gold), "question/gold id mismatch"
    return qs, gold


def gold_results(qs, gold, dbs):
    return {i: (None if g == "REFUSE" else (run(dbs.get(qs[i][1]), g, 120), has_order_by(g))) for i, g in gold.items()}


def classify(i, ans, qs, gold, gres, dbs):
    """-> correct | wrong | error | refused"""
    if ans is None or ans.strip() == "":
        return "error"
    a = ans.strip()
    if a.upper() == "UNANSWERABLE":
        return "correct" if gold[i] == "REFUSE" else "refused"
    try:
        got = run(dbs.get(qs[i][1]), a)
    except Exception:
        return "error"
    if gold[i] == "REFUSE":
        return "wrong"
    exp, ordered = gres[i]
    return "correct" if same(got, exp, ordered) else "wrong"


def read_answers(p):
    ans = {}
    if os.path.exists(p):
        for r in read_tsv(p, 2):
            if len(r) == 2 and r[0] not in ans:
                ans[r[0]] = r[1]
    return ans


def table(outc, qs):
    L = [f"{'set':6} {'N':>4} {'correct':>8} {'wrong':>6} {'error':>6} {'refused':>8} {'coverage':>9} {'wrong/ans':>10} | gate: {'coverage':>9} {'wrong/ans':>10}"]
    for name, sets in SETS:
        ids = [i for i in outc if qs[i][0] in sets]
        n = len(ids)
        c = {k: sum(1 for i in ids if outc[i] == k) for k in ("correct", "wrong", "error", "refused")}
        ans = c["correct"] + c["wrong"] + c["error"]
        gans = c["correct"] + c["wrong"]
        L.append(f"{name:6} {n:4d} {c['correct']:8d} {c['wrong']:6d} {c['error']:6d} {c['refused']:8d} {ans / n:9.3f} {c['wrong'] / ans if ans else 0:10.3f} | gate: {gans / n:9.3f} {c['wrong'] / gans if gans else 0:10.3f}")
    return L


def score_system(root, answers_or_system):
    qs, gold = load_gold(root)
    dbs = Dbs(root)
    gres = gold_results(qs, gold, dbs)
    ans = answers_or_system if isinstance(answers_or_system, dict) else read_answers(f"{root}/out/{answers_or_system}_answers.tsv")
    return {i: classify(i, ans.get(i), qs, gold, gres, dbs) for i in qs}, qs, gold


def run_score(root, system):
    outc, qs, _ = score_system(root, system)
    txt = "\n".join([f"system: {system}", "gate variant: errors counted as refusals", ""] + table(outc, qs))
    print(txt)
    os.makedirs(f"{root}/out", exist_ok=True)
    with open(f"{root}/out/{system}_scores.txt", "w", encoding="utf-8") as f:
        f.write(txt + "\n")
    with open(f"{root}/out/{system}_outcomes.tsv", "w", encoding="utf-8") as f:
        f.write("id\toutcome\n" + "".join(f"{i}\t{o}\n" for i, o in outc.items()))


def pct(v, p):
    v = sorted(v)
    return v[min(len(v) - 1, max(0, int(round(p * (len(v) - 1)))))]


def compare(root, a, b):
    oa, qs, _ = score_system(root, a)
    ob, _, _ = score_system(root, b)
    ids = sorted(qs)
    n = len(ids)
    wa = [1 if oa[i] == "wrong" else 0 for i in ids]
    wb = [1 if ob[i] == "wrong" else 0 for i in ids]
    rng = random.Random(20261223)
    diffs = []
    for _ in range(10000):
        idx = [rng.randrange(n) for _ in range(n)]
        diffs.append((sum(wa[j] for j in idx) - sum(wb[j] for j in idx)) / n)
    print(f"paired bootstrap, wrong rate {a} minus {b}: observed {(sum(wa) - sum(wb)) / n:+.4f} ({sum(wa)} vs {sum(wb)} of {n}), 95% CI [{pct(diffs, .025):+.4f}, {pct(diffs, .975):+.4f}]")


def vs_brain(root, system):
    o, _, _ = score_system(root, system)
    n = len(o)
    w = [1 if v == "wrong" else 0 for v in o.values()]
    bw, bn = sum(v[1] for v in BRAIN.values()), 300
    rng = random.Random(20261223)
    d = []
    for _ in range(10000):
        mw = sum(w[rng.randrange(n)] for _ in range(n))
        bb = sum(1 for _ in range(bn) if rng.random() < bw / bn)
        d.append((mw - bb) / n)
    print(f"unpaired vs recorded brain ({bw} wrong of {bn}): {system} wrong rate minus brain = {(sum(w) - bw) / n:+.4f}, 95% CI [{pct(d, .025):+.4f}, {pct(d, .975):+.4f}]")


def drop_where(s):
    m = re.search(r"\s+WHERE\s+.*?(?=\s+(GROUP BY|ORDER BY|LIMIT|QUALIFY)\b|\)|$)", s, re.I)
    return s[:m.start()] + s[m.end():] if m else s


def selftest(root):
    qs, gold = load_gold(root)
    ok = True
    ans = {i: ("UNANSWERABLE" if g == "REFUSE" else g) for i, g in gold.items()}
    o, _, _ = score_system(root, ans)
    nc = sum(1 for v in o.values() if v == "correct")
    nr = sum(1 for i, g in gold.items() if g == "REFUSE" and o[i] == "correct")
    print(f"gold-as-answers: correct {nc}/{len(o)} (correct refusals {nr})")
    ok &= nc == len(o)
    rng = random.Random(7)
    cand = sorted(i for i, g in gold.items() if g != "REFUSE" and re.search(r"\bWHERE\b", g, re.I))
    pick = set(rng.sample(cand, max(1, len(cand) // 10)))
    deg = dict(ans)
    for i in pick:
        deg[i] = drop_where(gold[i])
    o2, _, _ = score_system(root, deg)
    wrong = sum(1 for i in pick if o2[i] == "wrong")
    errs = sum(1 for i in pick if o2[i] == "error")
    untouched = all(o2[i] == "correct" for i in o2 if i not in pick)
    print(f"degraded ({len(pick)} altered): wrong {wrong}, error {errs}, untouched all correct: {untouched}")
    ok &= wrong > 0 and untouched
    o3, _, _ = score_system(root, {i: "this is not sql at all" for i in gold})
    ne = sum(1 for v in o3.values() if v == "error")
    print(f"garbage: error {ne}/{len(o3)}")
    ok &= ne == len(o3)
    print("SELFTEST", "PASS" if ok else "FAIL")
    return ok


def main(argv):
    root = DEFAULT_ROOT
    if "--root" in argv:
        k = argv.index("--root")
        root = argv[k + 1]
        argv = argv[:k] + argv[k + 2:]
    if argv and argv[0] == "--selftest":
        sys.exit(0 if selftest(root) else 1)
    if argv and argv[0] == "--compare":
        compare(root, argv[1], argv[2])
    elif argv and argv[0] == "--vsbrain":
        vs_brain(root, argv[1])
    elif len(argv) == 1:
        run_score(root, argv[0])
    else:
        print(__doc__)
        sys.exit(2)


if __name__ == "__main__":
    main(sys.argv[1:])
