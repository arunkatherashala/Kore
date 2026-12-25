"""Part A + C runner. Usage: rd_run.py dev|test EXE QUESTIONS.json OUT.json [TAU.json]
dev: ingest docs@T_DEV, measure, write refusal thresholds. test: ingest docs@T0, ask; ingest docs@T1 into the same home, ask again."""
import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import json, math, re, shutil, tempfile
import rd_common as c

TRUNC = 400


def trunc(s):
    return s[:TRUNC]


def parts_of(text):
    p = text.split(" :: ", 2)
    return (p + ["", "", ""])[:3]


def judge(q, text):
    """Mechanical correctness of a returned unit text against a question gold (gold passed via q['_g'])."""
    g = q["_g"]
    if g is None or not text:
        return False
    doc, head, rest = parts_of(text)
    if q["kind"] == "prose":
        return doc == q["doc"] and g in rest and re.search(q["line_re"], rest) is not None
    if doc != q["doc"] or head != q["heading"]:
        return False
    pairs = [x.split(": ", 1) for x in rest.split(" | ")]
    if not pairs or len(pairs[0]) < 2 or pairs[0][1] != q["key"]:
        return False
    return any(len(x) == 2 and x[0] == q["header"] and x[1] == g for x in pairs)


# ---- baselines --------------------------------------------------------------
def grep_first(units, q):
    ts = c.toks(q["q"])
    for u in units:
        low = u["text"].lower()
        if all(t in low for t in ts):
            return trunc(u["text"]), 1.0
    return None, 0.0


class BM25:
    def __init__(self, units):
        self.u = units
        self.docs = [c.toks(u["text"]) for u in units]
        self.N = len(units)
        self.avg = sum(len(d) for d in self.docs) / max(1, self.N)
        self.df = {}
        for d in self.docs:
            for t in set(d):
                self.df[t] = self.df.get(t, 0) + 1
        self.tf = []
        for d in self.docs:
            m = {}
            for t in d:
                m[t] = m.get(t, 0) + 1
            self.tf.append(m)

    def idf(self, t):
        n = self.df.get(t, 0)
        return math.log(1 + (self.N - n + 0.5) / (n + 0.5))

    def top(self, q):
        qt = c.toks(q["q"])
        best, bi = -1, None
        for i, m in enumerate(self.tf):
            L, s = len(self.docs[i]), 0.0
            for t in qt:
                f = m.get(t, 0)
                if f:
                    s += self.idf(t) * f * 2.5 / (f + 1.5 * (0.25 + 0.75 * L / self.avg))
            if s > best:
                best, bi = s, i
        norm = sum(self.idf(t) for t in qt) * 1.0 or 1.0
        return (trunc(self.u[bi]["text"]) if bi is not None and best > 0 else None), best / norm


# ---- brain ------------------------------------------------------------------
def brain_ask(b, q, mode):
    r = b.call("self_recall_v3", {"query": q["q"], "top_k": 5, "mode": mode})
    res = r.get("results", [])
    top = res[0] if res else None
    marker = any(w in json.dumps(r).lower() for w in ("supersed", "stale", "outdated", "replaced by", "newer version"))
    return top, res, (top["score"] if top else 0.0), marker


def stage(b, qs, units, taus, label):
    bm = BM25(units)
    rows = []
    for q in qs:
        rec = {"id": q["id"], "kind": q["kind"], "status": q.get("status")}
        for sysname in ("brain_hybrid", "brain_bm25"):
            top, res, feat, marker = brain_ask(b, q, "hybrid" if sysname == "brain_hybrid" else "bm25")
            rec[sysname] = {"text": top["text"] if top else None, "feat": feat, "date": top["recorded_at"] if top else None,
                            "prov": bool(top and top.get("event_id") and top.get("recorded_at")), "marker": marker,
                            "top5": [(x["text"], x["recorded_at"]) for x in res]}
        t, f = grep_first(units, q)
        rec["grep"] = {"text": t, "feat": f}
        t, f = bm.top(q)
        rec["bm25"] = {"text": t, "feat": f}
        rows.append(rec)
    return rows


def score_rows(rows, qs, taus, goldkey):
    """goldkey 'gold' or 'gold_later'. Returns per-system dict of counts, using thresholds taus[system]."""
    byid = {q["id"]: q for q in qs}
    out = {}
    for s in ("brain_hybrid", "brain_bm25", "grep", "bm25"):
        tau = taus.get(s, 0.0)
        per = []
        for r in rows:
            q = byid[r["id"]]
            q["_g"] = q.get(goldkey)
            a = r[s]
            answered = a["text"] is not None and a["feat"] >= tau
            ans_q = q["kind"] in ("table", "prose") and q.get(goldkey) is not None
            correct = answered and ans_q and judge(q, a["text"])
            stale = False
            if answered and goldkey == "gold_later" and q.get("status") == "changed":
                q["_g"] = q["gold"]
                stale = judge(q, a["text"])
            per.append({"id": r["id"], "kind": q["kind"], "status": q.get("status"), "answerable": ans_q, "answered": answered, "correct": bool(correct), "stale": bool(stale),
                        "prov": (a.get("prov") if answered else None) if s.startswith("brain") else None,
                        "marker": a.get("marker") if answered else None})
        out[s] = per
    return out


def summarize(per_sys, sel=lambda p: True):
    res = {}
    for s, per in per_sys.items():
        ans = [p for p in per if p["answerable"] and sel(p)]
        dis = [p for p in per if not p["answerable"] and sel(p)]
        k = sum(p["correct"] for p in ans)
        wrong = sum(1 for p in ans if p["answered"] and not p["correct"])
        ref_ans = sum(1 for p in ans if not p["answered"])
        cr = sum(1 for p in dis if not p["answered"])
        st = sum(p["stale"] for p in ans)
        pv = [p["prov"] for p in ans if p["answered"] and p["prov"] is not None]
        mk = [p["marker"] for p in ans if p["answered"] and p["marker"] is not None]
        res[s] = {"n_answerable": len(ans), "correct": k, "correct_ci": c.wilson(k, len(ans)), "wrong": wrong, "refused_answerable": ref_ans, "n_distractor": len(dis),
                  "correct_refusals": cr, "cr_ci": c.wilson(cr, len(dis)), "stale_as_current": st, "prov": (sum(pv), len(pv)), "supersession_marker": (sum(mk), len(mk))}
    return res


def best_tau(rows, qs, system, goldkey="gold"):
    byid = {q["id"]: q for q in qs}
    feats = sorted(set(r[system]["feat"] for r in rows if r[system]["text"] is not None))
    cands = [0.0] + [(a + b) / 2 for a, b in zip(feats, feats[1:])] + ([feats[-1] + 1e-6] if feats else [])
    best = (-1, 0.0)
    na = sum(1 for r in rows if byid[r["id"]]["kind"] in ("table", "prose"))
    nd = len(rows) - na
    for t in cands:
        ca = cd = 0
        for r in rows:
            q = byid[r["id"]]
            q["_g"] = q.get(goldkey)
            a = r[system]
            answered = a["text"] is not None and a["feat"] >= t
            if q["kind"] in ("table", "prose"):
                ca += 1 if (answered and judge(q, a["text"])) else 0
            else:
                cd += 0 if answered else 1
        sc = 0.5 * ca / max(1, na) + 0.5 * cd / max(1, nd)   # balanced: correct rate and correct-refusal rate
        if sc > best[0] + 1e-12:
            best = (sc, t)
    return best[1], best[0]


def main():
    split, exe, qf, outf = sys.argv[1:5]
    qs = json.load(open(qf))
    home = tempfile.mkdtemp(prefix="rd_home_")
    fake = tempfile.mkdtemp(prefix="rd_fake_")
    os.makedirs(os.path.join(home, c.OWNER), exist_ok=True)
    b = c.Brain(exe, home, fake)
    res = {"split": split, "n_questions": len(qs)}
    try:
        c0 = c.T_DEV if split == "dev" else c.T0
        u0 = c.unitize_cached(c0)
        csv0 = os.path.join(home, c.OWNER, "units_%s.csv" % c0)
        c.write_csv(u0, csv0)
        ing = b.call("self_ingest_csv", {"path": csv0, "mapping": {"occurred_at": "occurred_at", "text": "text", "source": "source", "kind": "kind", "tags": "tags"}})
        res["ingest0"] = ing
        rows0 = stage(b, qs, u0, {}, "T0")
        if split == "dev":
            taus = {s: best_tau(rows0, qs, s)[0] for s in ("brain_hybrid", "brain_bm25", "bm25")}
            taus["grep"] = 0.0
            res["taus"] = taus
            res["dev_score_at_tau"] = {s: best_tau(rows0, qs, s)[1] for s in ("brain_hybrid", "brain_bm25", "bm25")}
            json.dump(taus, open(outf + ".tau.json", "w"))
        else:
            taus = json.load(open(sys.argv[5]))
            res["taus"] = taus
            per0 = score_rows(rows0, qs, taus, "gold")
            res["T0"] = summarize(per0)
            res["T0_by_kind"] = {k: summarize(per0, lambda p, k=k: p["kind"] == k or not p["answerable"] and False) for k in ("table", "prose")}
            res["T0_changed_only"] = summarize(per0, lambda p: p["status"] == "changed" or not p["answerable"])
            res["raw_T0"] = rows0
            res["per_T0"] = per0
            # ---- T1: ingest later docs into the same home (versioned memory) ----
            u1 = c.unitize_cached(c.T1)
            csv1 = os.path.join(home, c.OWNER, "units_%s.csv" % c.T1)
            c.write_csv(u1, csv1)
            res["ingest1"] = b.call("self_ingest_csv", {"path": csv1, "mapping": {"occurred_at": "occurred_at", "text": "text", "source": "source", "kind": "kind", "tags": "tags"}})
            rows1 = stage(b, qs, u1, taus, "T1")
            per1 = score_rows(rows1, qs, taus, "gold_later")
            res["T1_all"] = summarize(per1, lambda p: p["status"] in ("same", "changed") or not p["answerable"])
            res["T1_changed"] = summarize(per1, lambda p: p["status"] == "changed")
            res["T1_same"] = summarize(per1, lambda p: p["status"] == "same")
            res["raw_T1"] = rows1
            res["per_T1"] = per1
            # old value still reachable with its date (history exposure), changed facts, brain only
            byid = {q["id"]: q for q in qs}
            hist = []
            for r in rows1:
                q = byid[r["id"]]
                if q.get("status") != "changed":
                    continue
                for s in ("brain_hybrid", "brain_bm25"):
                    q["_g"] = q["gold"]
                    old = [d for (t, d) in r[s]["top5"] if judge(q, t)]
                    q["_g"] = q["gold_later"]
                    new = [d for (t, d) in r[s]["top5"] if judge(q, t)]
                    hist.append({"id": q["id"], "sys": s, "old_in_top5": bool(old), "new_in_top5": bool(new), "both": bool(old and new)})
            res["history_exposure"] = hist
    finally:
        b.close()
        shutil.rmtree(home, ignore_errors=True)
        shutil.rmtree(fake, ignore_errors=True)
    json.dump(res, open(outf, "w"), indent=1, default=str)
    keys = [k for k in ("taus", "dev_score_at_tau", "T0", "T1_all", "T1_changed", "T1_same") if k in res]
    print(json.dumps({k: res[k] for k in keys}, default=str)[:6000])


if __name__ == "__main__":
    main()
