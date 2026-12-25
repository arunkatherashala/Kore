"""Part B runner: rolling next-docs-commit prediction of 'file F is touched' with the brain's own predict_make/resolve/score.
Usage: rd_run_b.py EXE OUT.json [STEPS]"""
import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import json, shutil, tempfile, csv
import rd_common as c


def commits():
    out = c.git("log", "--reverse", "--name-only", "--no-merges", "--format=@@%h %at", REF_ARG, "--", "docs")
    res, cur = [], None
    for ln in out.split("\n"):
        if ln.startswith("@@"):
            h, t = ln[2:].split()
            cur = {"h": h, "t": int(t), "files": set()}
            res.append(cur)
        elif ln.strip().endswith(".md") and cur is not None:
            cur["files"].add(os.path.basename(ln.strip()))
    prev = 0
    for r in res:
        r["t"] = max(prev, r["t"])
        prev = r["t"]
        r["iso"] = c.iso(r["t"])
    return res


REF_ARG = c.REF


def main():
    exe, outf = sys.argv[1:3]
    steps = int(sys.argv[3]) if len(sys.argv) > 3 else 40
    cs = commits()
    # T0 is a merge commit: idx0 = last non-merge docs commit with time <= the time of T0
    t0 = int(c.git("log", "-1", "--format=%ct", c.T0).strip())
    idx0 = max(i for i, x in enumerate(cs) if x["t"] <= t0)
    files0 = sorted(os.path.basename(p) for p in c.md_files(c.T0))
    first = {}
    for i, x in enumerate(cs):
        for f in x["files"]:
            first.setdefault(f, i)
    home, fake = tempfile.mkdtemp(prefix="rdb_home_"), tempfile.mkdtemp(prefix="rdb_fake_")
    od = os.path.join(home, c.OWNER)
    os.makedirs(od, exist_ok=True)
    b = c.Brain(exe, home, fake)
    M = {"occurred_at": "occurred_at", "text": "text", "source": "source", "kind": "kind", "tags": "tags"}

    def ingest(rows, name):
        p = os.path.join(od, name)
        with open(p, "w", newline="", encoding="utf-8") as f:
            w = csv.writer(f)
            w.writerow(["occurred_at", "text", "source", "kind", "tags"])
            w.writerows(rows)
        r = b.call("self_ingest_csv", {"path": p, "mapping": M})
        assert "_error" not in r and r.get("errors") == 0, r
        return r

    def obs_rows(i, files):
        x = cs[i]
        return [[x["iso"], "docs commit %s: %s %s" % (x["h"], f, "touched" if f in x["files"] else "untouched"), "git:%s:%s" % (x["h"], f), "action",
                 "ctx:touch:%s,act:%s" % (f, "touched" if f in x["files"] else "untouched")] for f in files if first.get(f, 10**9) <= i]

    recs, refusals, pre = [], 0, []
    try:
        hist = []
        for i in range(idx0 + 1):
            hist += obs_rows(i, files0)
        res0 = ingest(hist, "hist.csv")
        for s in range(1, steps + 1):
            i = idx0 + s
            if i >= len(cs):
                break
            made_at = cs[i - 1]["iso"]
            made = []
            for f in files0:
                qid = "touch:%s:next@%s" % (f, cs[i - 1]["h"])
                r = b.call("predict_make", {"context": "touch:" + f, "made_at": made_at, "question_id": qid})
                assert "_error" not in r, r
                made.append((f, qid, r))
            # outcome becomes known only now: ingest then resolve
            ingest(obs_rows(i, files0), "step_%03d.csv" % s)
            for f, qid, r in made:
                y = "touched" if f in cs[i]["files"] else "untouched"
                rr = b.call("predict_resolve", {"question_id": qid, "actual": y, "resolved_at": cs[i]["iso"]})
                if "_error" in rr:
                    print("RESOLVE FAIL", f, qid, json.dumps(r)[:600]); raise SystemExit(1)
                recs.append({"step": s, "file": f, "y": 1 if y == "touched" else 0, "made_at": made_at, "resolved_at": cs[i]["iso"],
                             "written": r.get("written", []), "refused": r.get("refused_insufficient_data"), "cutoff_version": r.get("cutoff_version")})
        score = b.call("predict_score", {})
    finally:
        b.close()
        shutil.rmtree(home, ignore_errors=True)
        shutil.rmtree(fake, ignore_errors=True)
    # scoring by us from the probabilities the brain wrote
    preds = {}
    allp = {"always_0.5": [], "always_base_rate": [], "y": []}
    ys_hist = sum(1 for r in hist if r[4].endswith("act:touched")), len(hist)
    base_num, base_den = ys_hist
    for r in recs:
        base = base_num / base_den
        allp["always_0.5"].append(0.5)
        allp["always_base_rate"].append(base)
        allp["y"].append(r["y"])
        got = {}
        for w in r["written"]:
            o = w["options"]
            if "touched" in o and "untouched" in o:
                pt, pu = w["probs"][o.index("touched")], w["probs"][o.index("untouched")]
                got[w["predictor"]] = pt / (pt + pu) if pt + pu > 0 else 0.5
        for k in ("uniform", "frequency", "last-choice", "recency", "context-count"):
            preds.setdefault(k, []).append(got.get(k))
        base_num += r["y"]
        base_den += 1
    y = allp["y"]

    def brier(p):
        return [(a - b_) ** 2 for a, b_ in zip(p, y)]
    summ = {"n": len(y), "positives": sum(y), "positive_rate": sum(y) / max(1, len(y)), "initial_history_n": ys_hist[1],
            "refused_by_predictor": {k: sum(1 for v in p if v is None) for k, p in preds.items()}}
    base_b = brier(allp["always_base_rate"])
    summ["always_0.5"] = sum(brier(allp["always_0.5"])) / max(1, len(y))
    summ["always_base_rate"] = sum(base_b) / max(1, len(y))
    for k, p in preds.items():
        idx = [j for j, v in enumerate(p) if v is not None]
        bb = [(p[j] - y[j]) ** 2 for j in idx]
        diff = c.boot_diff(bb, [base_b[j] for j in idx])
        summ[k] = {"n": len(idx), "brier": sum(bb) / max(1, len(idx)), "diff_vs_base_rate_mean_lo_hi": diff}
        # calibration: 5 equal-count-ish bins by predicted prob
        pairs = sorted((p[j], y[j]) for j in idx)
        nb = 5
        cal = []
        for q in range(nb):
            seg = pairs[q * len(pairs) // nb:(q + 1) * len(pairs) // nb]
            if seg:
                cal.append({"mean_pred": sum(a for a, _ in seg) / len(seg), "obs_rate": sum(b_ for _, b_ in seg) / len(seg), "n": len(seg)})
        summ[k]["calibration"] = cal
    json.dump({"summary": summ, "predict_score": score, "ingest_hist": res0, "records": recs}, open(outf, "w"), indent=1, default=str)
    print(json.dumps(summ, default=str)[:5000])


if __name__ == "__main__":
    main()
