"""POST-HOC diagnostics on a finished test run (labelled as such in the report; not part of the registered exit tests).
Usage: rd_posthoc.py test_out.json questions.json"""
import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import json
import rd_common as c, rd_run as R

res = json.load(open(sys.argv[1]))
qs = {q["id"]: q for q in json.load(open(sys.argv[2]))}


def judged(q, text, key):
    q["_g"] = q.get(key)
    return R.judge(q, text)


out = {}
for stage, key, raw in (("T0", "gold", res["raw_T0"]), ("T1", "gold_later", res["raw_T1"])):
    for s in ("brain_hybrid", "brain_bm25"):
        # (1) no refusal wrapper (tau = 0): answer always
        sel = [r for r in raw if qs[r["id"]]["kind"] in ("table", "prose") and (stage == "T0" or qs[r["id"]].get("status") in ("same", "changed"))]
        k = sum(judged(qs[r["id"]], r[s]["text"], key) for r in sel)
        out["%s/%s/no_refusal_correct" % (stage, s)] = [k, len(sel), c.wilson(k, len(sel))]
        # (2) separability of the refusal feature on test: best threshold fitted ON TEST (optimistic, diagnostic only)
        feats = sorted(set(r[s]["feat"] for r in raw))
        best = (0, 0)
        for t in [0.0] + [(a + b) / 2 for a, b in zip(feats, feats[1:])]:
            ca = cd = 0
            na = nd = 0
            for r in raw:
                q = qs[r["id"]]
                if q["kind"] in ("table", "prose"):
                    if stage == "T1" and q.get("status") not in ("same", "changed"):
                        continue
                    na += 1
                    ca += 1 if (r[s]["feat"] >= t and judged(q, r[s]["text"], key)) else 0
                elif stage == "T0":
                    nd += 1
                    cd += 1 if r[s]["feat"] < t else 0
            sc = 0.5 * ca / max(1, na) + (0.5 * cd / max(1, nd) if nd else 0.5 * ca / max(1, na))
            if sc > best[0]:
                best = (sc, t, ca, na, cd, nd)
        out["%s/%s/test_fitted_tau(optimistic)" % (stage, s)] = best
    if stage == "T1":
        for s in ("brain_hybrid", "brain_bm25"):
            # (3) harness-side versioning rule: among top-5, same row as top-1, take the newest recorded_at
            tot = ok = stale = 0
            for r in raw:
                q = qs[r["id"]]
                if q.get("status") != "changed":
                    continue
                t5 = r[s]["top5"]
                if not t5:
                    continue
                rowid = lambda t: t.split(" | ")[0]
                same = [x for x in t5 if rowid(x[0]) == rowid(t5[0][0])]
                newest = max(same, key=lambda x: x[1])
                tot += 1
                ok += 1 if judged(q, newest[0], "gold_later") else 0
                stale += 1 if judged(q, newest[0], "gold") else 0
            out["T1/%s/newest_of_same_row_in_top5" % s] = {"n": tot, "correct": ok, "stale": stale}
print(json.dumps(out, indent=1, default=str))
