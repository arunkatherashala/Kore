"""Markdown report from the CSVs of one or more run directories.

    python report.py out/tpch-memory out/tpch-file ... > report.md
"""
import csv
import math
import os
import statistics
import sys

LABEL = {"kore": "kore", "kore-old": "kore-old", "duckdb": "DuckDB", "spark": "Spark",
         "datafusion": "DataFusion", "polars": "Polars", "pandas": "pandas"}
NOISE_FLOOR_MS = 1.0


def read(dirs, name):
    csv.field_size_limit(10 ** 7)
    out = []
    for d in dirs:
        p = os.path.join(d, name)
        if os.path.exists(p):
            with open(p, newline="", encoding="utf-8") as f:
                out.extend(csv.DictReader(f))
    return out


def stats(rows):
    """Timing rows of one (engine, query) -> status and numbers. Any non-ok run takes away the speed credit."""
    if not rows:
        return {"status": "not run"}
    bad = [r for r in rows if r["status"] != "ok"]
    if bad:
        return {"status": bad[0]["status"], "detail": bad[0]["detail"]}
    t = [float(r["run_ms"]) for r in rows]
    s = {"status": "ok", "median": statistics.median(t), "min": min(t), "max": max(t), "n": len(t),
         "peak": max(float(r["peak_mb"] or 0) for r in rows)}
    e = [float(r["export_ms"]) for r in rows if r.get("export_ms")]
    if e:
        s["export"] = {"status": "ok", "median": statistics.median(e), "min": min(e), "max": max(e), "n": len(e)}
    return s


def compare(a, b):
    """'win', 'tie' or 'loss' of a against b (both correct)."""
    overlap = a["min"] <= b["max"] and b["min"] <= a["max"]
    if overlap or abs(a["median"] - b["median"]) < NOISE_FLOOR_MS:
        return "tie"
    return "win" if a["median"] < b["median"] else "loss"


def geomean(values):
    return math.exp(sum(math.log(max(v, 1e-3)) for v in values) / len(values)) if values else None


def ms(v):
    if v is None:
        return "-"
    return f"{v:.0f}" if v >= 100 else f"{v:.1f}" if v >= 1 else f"{v:.2f}"


def table(head, rows):
    out = ["| " + " | ".join(head) + " |", "|" + "---|" * len(head)]
    out += ["| " + " | ".join(str(c).replace("|", "/") for c in r) + " |" for r in rows]
    return out + [""]


def qkey(q):
    return (q[0], int(q[1:]))


def section(rows):
    engines = [e for e in LABEL if any(r["engine"] == e for r in rows)]
    queries = sorted({r["query"] for r in rows}, key=qkey)
    s = {(e, q): stats([r for r in rows if r["engine"] == e and r["query"] == q]) for e in engines for q in queries}
    ok = lambda e, q: s[(e, q)]["status"] == "ok"  # noqa: E731
    rivals = [e for e in engines if e != "kore-old"]  # kore-old is a before/after check, not a competitor
    out = []

    out += ["Median milliseconds, with [min-max]. Anything other than a number got no speed credit.", ""]
    out += table(["query"] + [LABEL[e] for e in engines], [
        [q] + [f"{ms(s[(e, q)]['median'])} [{ms(s[(e, q)]['min'])}-{ms(s[(e, q)]['max'])}]"
               + (f" (n={s[(e, q)]['n']})" if s[(e, q)]['n'] < 5 else "") if ok(e, q)
               else f"**{s[(e, q)]['status']}**" for e in engines] for q in queries])

    common = [q for q in queries if all(ok(e, q) for e in rivals)]
    counts = []
    for e in engines:
        st = [s[(e, q)]["status"] for q in queries]
        best = 0
        for q in queries:
            if e in rivals and ok(e, q):
                fastest = min((s[(x, q)] for x in rivals if ok(x, q)), key=lambda v: v["median"])
                best += compare(s[(e, q)], fastest) == "tie"
        counts.append([LABEL[e], f"{st.count('ok')}/{len(queries)}", st.count("wrong"), st.count("unsupported"),
                       st.count("error"), st.count("timeout"), best if e in rivals else "-",
                       ms(geomean([s[(e, q)]["median"] for q in common])) if all(ok(e, q) for q in common) else "-"])
        exp = [s[(e, q)]["export"]["median"] for q in common if ok(e, q) and "export" in s[(e, q)]]
        if e == "kore" and common and len(exp) == len(common):
            counts.append(["kore + JSON export", "", "", "", "", "", "", ms(geomean(exp))])
    out += [f"**Summary.** Geometric mean of medians over the **{len(common)} of {len(queries)}** queries that every "
            "engine here answered correctly.", ""]
    out += table(["engine", "correct", "wrong", "unsupported", "error", "timeout", "fastest or tied",
                  f"geomean ms ({len(common)} q)"], counts)

    if "kore" in engines:
        head_to_head = []
        for e in rivals:
            if e == "kore":
                continue
            both = [q for q in queries if ok("kore", q) and ok(e, q)]
            verdicts = [compare(s[("kore", q)], s[(e, q)]) for q in both]
            ratio = geomean([s[("kore", q)]["median"] / max(s[(e, q)]["median"], 1e-3) for q in both])
            head_to_head.append([
                LABEL[e], verdicts.count("win"), verdicts.count("tie"), verdicts.count("loss"),
                sum(ok("kore", q) and not ok(e, q) for q in queries),
                sum(ok(e, q) and not ok("kore", q) for q in queries),
                sum(not ok(e, q) and not ok("kore", q) for q in queries),
                f"{ratio:.2f}x (n={len(both)})" if ratio else "-"])
        out += ["**KORE against each engine.** Ratio is the geometric mean of KORE's time divided by the other's: "
                "above 1 means KORE was slower.", ""]
        out += table(["against", "KORE wins", "ties", "KORE losses", "only KORE correct", "only other correct",
                      "neither", "KORE / other"], head_to_head)

        gaps = []
        for q in queries:
            others = [(s[(e, q)]["median"], e) for e in rivals if e != "kore" and ok(e, q)]
            if ok("kore", q) and others:
                best, who = min(others)
                gaps.append((s[("kore", q)]["median"] / max(best, 1e-3), q, best, who))
        slow = sorted((q for q in queries if ok("kore", q)), key=lambda q: -s[("kore", q)]["median"])[:5]
        out += ["**KORE's slowest queries:** " + (", ".join(f"{q} {ms(s[('kore', q)]['median'])} ms" for q in slow) or "none"),
                "", "**KORE's largest gaps to the best other engine:** "
                + (", ".join(f"{q} {r:.1f}x ({ms(s[('kore', q)]['median'])} ms vs {LABEL[w]} {ms(b)} ms)"
                             for r, q, b, w in sorted(gaps, reverse=True)[:5]) or "none"),
                "", "**Queries KORE did not answer correctly:** "
                + (", ".join(f"{q} ({s[('kore', q)]['status']})" for q in queries if not ok("kore", q)) or "none"), ""]

    if "kore" in engines and "kore-old" in engines:
        changed, verdicts = [], []
        for q in queries:
            if ok("kore", q) and ok("kore-old", q):
                v = compare(s[("kore", q)], s[("kore-old", q)])
                verdicts.append(v)
                if v != "tie":
                    new, old = s[("kore", q)]["median"], s[("kore-old", q)]["median"]
                    changed.append([q, ms(old), ms(new), f"{new / max(old, 1e-3):.2f}x", "slower" if v == "loss" else "faster"])
        ratio = geomean([s[("kore", q)]["median"] / max(s[("kore-old", q)]["median"], 1e-3)
                         for q in queries if ok("kore", q) and ok("kore-old", q)])
        out += [f"**Correctness fixes: ab0964f4 to 0644589f.** Slower: {verdicts.count('loss')}, faster: "
                f"{verdicts.count('win')}, no measurable change: {verdicts.count('tie')}. Geometric mean new/old: "
                + (f"{ratio:.3f}x" if ratio else "-") + f" (n={len(verdicts)}).", ""]
        diff = [f"{q} (old {s[('kore-old', q)]['status']}, new {s[('kore', q)]['status']})"
                for q in queries if ok("kore", q) != ok("kore-old", q)]
        if diff:
            out += ["Correct on only one of the two: " + ", ".join(diff), ""]
        if changed:
            out += table(["query", "old ms", "new ms", "new/old", ""], changed)

    out += ["<details><summary>median / min / spread ms / peak MB, and runs</summary>", ""]
    out += table(["query"] + [LABEL[e] for e in engines], [
        [q] + [(f"{ms(v['median'])} / {ms(v['min'])} / {ms(v['max'] - v['min'])} / {v['peak']:.0f} (n={v['n']})"
                if ok(e, q) else v["status"]) for e in engines for v in [s[(e, q)]]] for q in queries])
    out += ["</details>", ""]

    fails = [[LABEL[e], q, s[(e, q)]["status"], s[(e, q)].get("detail", "")[:300]]
             for e in engines for q in queries if not ok(e, q)]
    if fails:
        out += [f"<details><summary>{len(fails)} failures and wrong answers, with messages</summary>", ""]
        out += table(["engine", "query", "status", "message"], fails)
        out += ["</details>", ""]
    return out


def render(dirs):
    timings = read(dirs, "timings.csv")
    meta = read(dirs, "meta.csv")
    startup = read(dirs, "startup.csv")
    out = ["# Engine benchmark", "",
           "Method: `docs/BENCH_ENGINES.md` (pre-registered). **Suite A is TPC-H data and queries but not an official "
           "TPC result.** Polars in Suite A is its SQL interface; its DataFrame API may be faster. KORE's file mode "
           "loads every column of each table a query names.", ""]
    names = {"tpch": "Suite A: TPC-H", "groupby": "Suite B: group-by and join"}
    for key in sorted({(r["suite"], r["scale"], r["mode"]) for r in timings}, key=str):
        suite, scale, mode = key
        rows = [r for r in timings if (r["suite"], r["scale"], r["mode"]) == key]
        out += [f"## {names.get(suite, suite)}, {scale}, {mode} mode", ""]
        info = {r["key"]: r["value"] for r in meta if r["suite"] == suite and r["mode"] == mode}
        out += ["; ".join(f"{k}: {v}" for k, v in info.items()), ""]
        st = [r for r in startup if (r["suite"], r["scale"], r["mode"]) == key]
        if st:
            out += table(["engine", "version", "start-up ms (median)", "load or register ms (median)"], [
                [LABEL[e], v[-1]["version"], ms(statistics.median(float(r["startup_ms"]) for r in v)),
                 ms(statistics.median(float(r["load_ms"]) for r in v))]
                for e in LABEL for v in [[r for r in st if r["engine"] == e]] if v])
        checks = [r for r in read(dirs, "checks.csv") if (r["suite"], r["scale"], r["mode"]) == key]
        if checks:
            good = sum(c["result"] == "ok" for c in checks)
            rest = [f"{c['qid']}: {c['result']} {c['detail'][:150]}" for c in checks if c["result"] != "ok"]
            out += [f"DuckDB reference against the extension's shipped answers: {good}/{len(checks)} ok."
                    + (" " + "; ".join(rest) if rest else ""), ""]
        elif suite == "tpch":
            out += ["DuckDB reference was not checked against shipped answers.", ""]
        out += section(rows)
    rewrites = read(dirs, "rewrites.csv")
    if rewrites:
        out += ["## Dialect rewrites used", ""]
        out += table(["suite", "mode", "engine", "query", "rule and original error"],
                     [[r["suite"], r["mode"], r["engine"], r["query"], r["detail"][:300]] for r in rewrites])
    else:
        out += ["## Dialect rewrites used", "", "None.", ""]
    if not timings:
        out += ["**No timings were recorded.**", ""]
    return "\n".join(out) + "\n"


if __name__ == "__main__":
    sys.stdout.write(render(sys.argv[1:]))
