"""Recall r5 evaluation (docs/RECALL_R5.md). Units, judge and baselines are the proof's (rd_common, rd_gold, rd_run).
Usage: rd5_run.py questions held OUT.json | run dev|held EXE QUESTIONS.json OUT.json [DEV_OUT.json]"""
import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import json, random, shutil, tempfile, time, pickle
import rd_common as c, rd_gold as g, rd_run as R, rd_questions as Q

PAIRS = {"dev": ("bdb4dd35", "f12c4de2"), "held": ("bed68106", "b529eaca")}
DOCS_ONLY = c.md_files


def paths(pair, commit):
    if pair == "dev":
        return DOCS_ONLY(commit)
    return [p for p in c.git("ls-tree", "-r", "--name-only", commit).split("\n") if p.endswith(".md")]


def label(pair, path):
    return os.path.basename(path) if pair == "dev" else (path[5:] if path.startswith("docs/") else path)


def facts(pair, commit):
    out = {}
    for p in paths(pair, commit):
        c.md_files = lambda cm, p=p: [p]
        for k, v in g.table_facts(commit).items():
            out[(label(pair, p),) + k[1:]] = v
    return out


def units(pair, commit):
    f = os.path.join(c._CACHE, "r5_%s_%s.pkl" % (pair, commit))
    os.makedirs(c._CACHE, exist_ok=True)
    if not os.path.exists(f):
        c.md_files = lambda cm: paths(pair, cm)
        us = c.unitize(commit)
        for u in us:
            old, u["doc"] = u["doc"], label(pair, u["path"])
            u["text"] = u["doc"] + u["text"][len(old):]
        pickle.dump(us, open(f, "wb"))
    return pickle.load(open(f, "rb"))


def held_questions():
    a, b = PAIRS["held"]
    fa, fb, rnd = facts("held", a), facts("held", b), random.Random(5)
    num = lambda v: v is not None and bool(g.NUM.match(v.replace("`", "")))
    ok = sorted(k for k in fa if num(fa[k]) and k[2] and k[3] and len(k[2]) < 60)
    changed = [k for k in ok if num(fb.get(k)) and fb[k] != fa[k]]
    same = [k for k in ok if fb.get(k) == fa[k]]
    pool = sorted(changed + rnd.sample(same, min(120, len(same))))
    ask = lambda k, key: 'In %s, under "%s", what is the %s for %s?' % (k[0][:-3], k[1], k[3], key)
    qs = [{"kind": "table", "doc": k[0], "heading": k[1], "key": k[2], "header": k[3], "q": ask(k, k[2]), "gold": fa[k], "gold_later": fb[k],
           "status": "changed" if fb[k] != fa[k] else "same"} for k in pool]
    text = {}
    for cm in (a, b):
        for p in paths("held", cm):
            text[label("held", p)] = text.get(label("held", p), "") + c.blob(cm, p).lower()
    n = tries = 0
    while n < 40 and tries < 5000:
        tries += 1
        x, y = rnd.choice(pool), rnd.choice(pool)
        if x[0] != y[0] and y[2].lower() not in text[x[0]]:
            n += 1
            qs.append({"kind": "absent_key", "doc": x[0], "heading": x[1], "key": y[2], "header": x[3], "q": ask(x, y[2]), "gold": None})
    ub = units("held", b)
    for q, probe in Q.ABSENT_DEV:
        if not any(all(p in u["text"].lower() for p in probe) for u in ub):
            qs.append({"kind": "absent_topic", "q": q, "gold": None})
    for i, q in enumerate(qs):
        q["id"] = "h%03d" % i
    return qs


def brain(b, q, k=5, **kw):
    t = time.time()
    r = b.call("self_recall_v3", dict({"query": q["q"], "top_k": k}, **kw))
    if "results" not in r:
        raise RuntimeError(str(r)[:300])
    r["_ms"] = 1000 * (time.time() - t)
    return r


def ingest(b, home, us, tag):
    p = os.path.join(home, c.OWNER, "u_%s.csv" % tag)
    c.write_csv(us, p)
    s = open(p, encoding="utf-8", newline="").read().replace(",realdata\r\n", ",realdata;date_basis:git_blame\r\n")
    open(p, "w", encoding="utf-8", newline="").write(s)
    r = b.call("self_ingest_csv", {"path": p, "mapping": {k: k for k in ("occurred_at", "text", "source", "kind", "tags")}})
    return {k: r.get(k) for k in ("added", "duplicate", "errors", "_error")}


def ask_all(b, qs, us, k_new):
    bm, date, rows = R.BM25(us), {}, []
    for u in us:
        date.setdefault(u["text"][:400], set()).add(u["date"])
    for q in qs:
        new, old, obm = brain(b, q, k_new), brain(b, q, ranking="v3"), brain(b, q, ranking="v3", mode="bm25")
        gt, _ = R.grep_first(us, q)
        bt, bf = bm.top(q)
        rows.append({"id": q["id"], "new": new, "old": old, "old_bm25": obm, "grep": gt, "bm25": bt, "bm25_f": bf})
    return rows


def answers(row, taus):
    """system -> returned text or None (refused)"""
    top = lambda r: r["results"][0] if r["results"] else None
    n, o, m = top(row["new"]), top(row["old"]), top(row["old_bm25"])
    return {"new": n["text"] if n and not row["new"]["abstention"]["abstain"] else None,
            "new_no_refusal": n["text"] if n else None,
            "old": o["text"] if o and o["score"] >= taus["brain_hybrid"] else None,
            "old_no_refusal": o["text"] if o else None,
            "old_bm25": m["text"] if m else None,
            "grep": row["grep"],
            "bm25": row["bm25"] if row["bm25_f"] >= taus["bm25"] else None,
            "bm25_refit": row["bm25"] if row["bm25_f"] >= taus["bm25_refit"] else None}


def measure(rows, qs, taus, key, sel):
    byid, out = {q["id"]: q for q in qs}, {}
    for r in rows:
        q = byid[r["id"]]
        if not sel(q):
            continue
        for s, t in answers(r, taus).items():
            o = out.setdefault(s, dict.fromkeys(("n", "correct", "wrong", "refused", "stale", "n_absent", "correct_refusal"), 0))
            if q["gold"] is None:
                o["n_absent"] += 1; o["correct_refusal"] += t is None
                continue
            q["_g"] = q[key]; good = R.judge(q, t)
            o["n"] += 1; o["correct"] += good; o["refused"] += t is None; o["wrong"] += t is not None and not good
            if key == "gold_later" and q["status"] == "changed":
                q["_g"] = q["gold"]; o["stale"] += R.judge(q, t)
    return out


def refit_bm25(rows, qs):
    rr = [{"id": r["id"], "bm25": {"text": r["bm25"], "feat": r["bm25_f"]}} for r in rows]
    return R.best_tau(rr, qs, "bm25")[0]


def run(pair, exe, qf, outf, devf=None):
    qs, (a, b_) = json.load(open(qf)), PAIRS[pair]
    home, fake = tempfile.mkdtemp(prefix="rd5_home_"), tempfile.mkdtemp(prefix="rd5_fake_")
    os.makedirs(os.path.join(home, c.OWNER))
    b = c.Brain(exe, home, fake)
    k = 100 if pair == "dev" else 5
    try:
        ua, ub = units(pair, a), units(pair, b_)
        res = {"pair": pair, "units": [len(ua), len(ub)], "ingest": [ingest(b, home, ua, a)]}
        r0 = ask_all(b, qs, ua, k)
        res["ingest"].append(ingest(b, home, ub, b_))
        q1 = [q for q in qs if q["gold"] is None or q["status"] in ("same", "changed")]
        r1 = ask_all(b, q1, ub, k)
    finally:
        b.close(); shutil.rmtree(home, ignore_errors=True); shutil.rmtree(fake, ignore_errors=True)
    taus = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "data", "tau_dev.json")))
    taus["bm25_refit"] = json.load(open(devf))["taus"]["bm25_refit"] if devf else refit_bm25(r0, qs)
    res["taus"] = taus
    report(res, qs, r0, r1, ua, ub, outf)
    pickle.dump((r0, r1), open(outf + ".raw.pkl", "wb"))


def report(res, qs, r0, r1, ua, ub, outf):
    t, byid = res["taus"], {q["id"]: q for q in qs}
    res["T0"] = measure(r0, qs, t, "gold", lambda q: True)
    res["T1_changed"] = measure(r1, qs, t, "gold_later", lambda q: q.get("status") == "changed")
    res["T1_same"] = measure(r1, qs, t, "gold_later", lambda q: q.get("status") == "same")
    res["T1_absent"] = {s: v["correct_refusal"] for s, v in measure(r1, qs, t, "gold_later", lambda q: q["gold"] is None).items()}
    hist = nch = dok = dn = 0
    for r in r1:
        q = byid[r["id"]]
        if q.get("status") == "changed":
            nch += 1; q["_g"] = q["gold"]
            hist += any(R.judge(q, s["text"]) and bool(s["fact_date"]) for x in r["new"]["results"][:5] for s in x.get("superseded", []))
    for rows, us in ((r0, ua), (r1, ua + ub)):
        dates = {}
        for u in us:
            dates.setdefault(" ".join(u["text"].split())[:300], set()).add(u["date"])
        for r in rows:
            if r["new"]["results"]:
                x = r["new"]["results"][0]; dn += 1
                dok += x["fact_date"] in dates.get(" ".join(x["text"].split())[:300], ()) and bool(x["ingested_at"])
    res["old_value_marked"], res["fact_date_ok"] = [hist, nch], [dok, dn]
    ms = sorted(r["new"]["_ms"] for r in r0); mo = sorted(r["old"]["_ms"] for r in r0)
    res["median_ms_new_old"] = [round(ms[len(ms) // 2]), round(mo[len(mo) // 2])]
    json.dump(res, open(outf, "w"), indent=1)
    for k, v in res.items():
        if k in ("T0", "T1_changed", "T1_same"):
            print(k)
            for s, o in v.items():
                print("  %-15s correct %d/%d (%.1f%%, CI %.1f-%.1f) wrong %d refused %d stale %d refusals %d/%d" % (s, o["correct"], o["n"], 100 * o["correct"] / max(1, o["n"]), *[100 * x for x in c.wilson(o["correct"], o["n"])], o["wrong"], o["refused"], o["stale"], o["correct_refusal"], o["n_absent"]))
        else:
            print(k, v)


if __name__ == "__main__":
    if sys.argv[1] == "questions":
        qs = held_questions(); json.dump(qs, open(sys.argv[3], "w"), indent=1)
        from collections import Counter
        print(len(qs), Counter((q["kind"], q.get("status")) for q in qs))
    else:
        run(*sys.argv[2:])
