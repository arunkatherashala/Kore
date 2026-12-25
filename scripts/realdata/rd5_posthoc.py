"""POST-HOC checks on finished r5 runs (not registered). Usage: rd5_posthoc.py RAW.pkl QUESTIONS.json"""
import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import json, pickle, math
import rd_run as R
r0, r1 = pickle.load(open(sys.argv[1], "rb")); qs = {q["id"]: q for q in json.load(open(sys.argv[2]))}
def ok(q, t, k): q["_g"] = q[k]; return bool(R.judge(q, t))
def new(r): return None if r["new"]["abstention"]["abstain"] else r["new"]["results"][0]["text"]
for name, rows, k, sel in (("T0", r0, "gold", lambda q: q["gold"] is not None), ("T1 changed", r1, "gold_later", lambda q: q.get("status") == "changed")):
    p = [(ok(qs[r["id"]], new(r), k), ok(qs[r["id"]], r["grep"], k), ok(qs[r["id"]], r["bm25"], k)) for r in rows if sel(qs[r["id"]])]
    a, b = sum(x and not y for x, y, _ in p), sum(y and not x for x, y, _ in p)
    n = a + b; pv = min(1, 2 * sum(math.comb(n, i) for i in range(min(a, b) + 1)) / 2 ** n) if n else 1
    print("%s n=%d: new only %d, grep only %d, exact McNemar p=%.3f; BM25 without refusal %d correct" % (name, len(p), a, b, pv, sum(z for *_, z in p)))
