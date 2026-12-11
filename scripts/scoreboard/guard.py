"""No-regression guard: a candidate KORE build against a baseline build, query by query (docs/SCOREBOARD.md).

    python -I scripts/scoreboard/guard.py --base BASE_TARGET_DIR --new NEW_TARGET_DIR --data DIR [--threads 8]
        [--pairs 7] [--threshold 0.10] [--only Q1,Q5] [--skip-tpch] [--skip-synth]
        [--extra-table NAME=PATH ...] [--extra-sql FILE]

How it measures (a shared, busy machine makes runs at different times incomparable):
  * Both kore_ffi libraries are loaded into ONE process (copies under distinct names), the same tables are loaded into
    a session of each, and every query runs alternately on the two builds (A B, B A, A B, ...): both see the same load.
    Per query: one warm-up on each build, then --pairs timed pairs of `query_num_rows` (the query only, result block
    built, nothing sent to Python).
  * The second session of a process runs about 10 % slower than the first on some queries (measured with the same build
    in both: an A/A run), so every workload is measured twice, in two processes, once with the baseline loaded first
    and once with the candidate first. The candidate/baseline ratio of the two runs are combined by their geometric
    mean, which cancels that bias.
  * The answers of the two builds must be equal (same columns, same rows in the same order, floats to 1e-9 relative).

Workloads:
  * TPC-H-shaped data in DIR/sf1 (made by scripts/scoreboard/run.py; all 22 queries),
  * the synthetic harness: DIR/synth.csv (made by scripts/scoreboard/run.py) with the dimension tables and the queries
    of kore-sql/examples/query_speed.rs (the same SQL, run through both libraries like the other workloads),
  * optional extra tables (`NAME=PATH`, PATH a Parquet file, a directory of Parquet objects, or a .kore file) and an
    extra query file (`name<TAB>sql` per line) for your own workload.

Verdict per query: "slower" when the combined ratio is above 1 + --threshold AND the candidate is slower by more than
--floor-ms. Every "slower" query is measured again (both orders, twice the pairs); only a second "slower" counts.
Exit code 1 on any confirmed slower query or any different answer, else 0.
"""
import argparse
import json
import math
import os
import re
import shutil
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "benchmarks", "tpch_honest"))
sys.path.insert(0, os.path.join(ROOT, "kore-ffi", "bindings", "python"))
TABLES = ["region", "nation", "supplier", "part", "partsupp", "customer", "orders", "lineitem"]
EXT = ".dll" if os.name == "nt" else ".so"


def lib_of(target):
    return os.path.join(target, "release", "kore_ffi" + EXT if os.name == "nt" else "libkore_ffi" + EXT)


def norm(v):
    if isinstance(v, float):
        return "nan" if math.isnan(v) else float(f"{v:.9g}")
    return v


def load(s, name, path, sql=None):
    if sql is not None:
        cols = s.execute(sql).to_dict()
        names = [c.rsplit(".", 1)[-1] for c in cols]
        s.load_table(name, [dict(zip(names, row)) for row in zip(*cols.values())])
    elif path.endswith(".kore"):
        s.load_kore(name, path)
    elif path.endswith(".csv"):
        s.load_csv(name, path)
    elif os.path.isdir(path):
        s.load_parquet_prefix(name, path)
    else:
        s.load_parquet(name, path)


def workload(args):
    """(tables, queries) of the workload named by --workload. A table is (name, path) or (name, None, sql) for a table
    built from the others with SQL (its column names stripped of qualifiers, as query_speed.rs does)."""
    only = set(filter(None, args.only.split(",")))
    if args.workload == "tpch":
        from queries import queries  # noqa: E402
        tables = [(t, os.path.join(args.data, "sf1", t + ".parquet")) for t in TABLES]
        qs = list(queries(1.0).items())
    elif args.workload == "synth":
        with open(os.path.join(ROOT, "kore-sql", "examples", "query_speed.rs"), encoding="utf-8") as f:
            pairs = re.findall(r'\("(\w+)",\s*"([^"]*)"\)', f.read())  # as scripts/query_speed/duck.py
        tables = [("t", os.path.join(args.data, "synth.csv"))] + [(n, None, q) for n, q in pairs if n.startswith("dim_")]
        qs = [(n, q) for n, q in pairs if re.fullmatch(r"q\d+\w?", n)]
    else:
        tables = [tuple(s.split("=", 1)) for s in args.extra_table]
        with open(args.extra_sql, encoding="utf-8") as f:
            qs = [tuple(l.rstrip("\n").split("\t", 1)) for l in f if "\t" in l and not l.startswith("#")]
    return tables, [q for q in qs if not only or q[0] in only]


def measure(args):
    """Worker: one process, both builds, slot order --order (ab: baseline session first). Writes --json."""
    os.environ["RAYON_NUM_THREADS"] = str(args.threads)
    import kore  # noqa: E402
    libs = {k: os.path.join(args.out, f"kore_ffi_{k}{EXT}") for k in ("base", "new")}
    order = ("base", "new") if args.order == "ab" else ("new", "base")
    tables, qs = workload(args)
    sess = {}
    for k in order:
        sess[k] = kore.KoreSession(lib_path=libs[k])
        for tb in tables:
            load(sess[k], *tb)
    out = {}
    for name, sql in qs:
        ra, rb = sess["base"].query_rows(sql), sess["new"].query_rows(sql)
        diff = "" if len(ra) == len(rb) else f"rows {len(ra)} vs {len(rb)}"
        for i, (x, y) in enumerate(zip(ra, rb)):
            if not diff and tuple(map(norm, x)) != tuple(map(norm, y)):
                diff = f"row {i}: {x!r} vs {y!r}"
        t = {"base": [], "new": []}
        for k in order:
            sess[k].query_num_rows(sql)
        for i in range(args.pairs):
            for k in (order if i % 2 == 0 else order[::-1]):
                t0 = time.perf_counter()
                sess[k].query_num_rows(sql)
                t[k].append((time.perf_counter() - t0) * 1e3)
        out[name] = {"base": statistics.median(t["base"]), "new": statistics.median(t["new"]), "diff": diff[:160]}
    with open(args.json, "w") as f:
        json.dump(out, f)


def both_orders(args, workload_name, only, pairs, tag):
    """Run the worker in both slot orders; per query (base ms, new ms, ratio ab, ratio ba, combined, answer diff)."""
    res = {}
    for order in ("ab", "ba"):
        js = os.path.join(args.out, f"{workload_name}_{tag}_{order}.json")
        cmd = [sys.executable, "-I", os.path.abspath(__file__), "--worker", "--order", order, "--json", js,
               "--workload", workload_name, "--only", ",".join(only), "--pairs", str(pairs),
               "--base", args.base, "--new", args.new, "--data", args.data, "--out", args.out,
               "--threads", str(args.threads), "--extra-sql", args.extra_sql]
        for t in args.extra_table:
            cmd += ["--extra-table", t]
        p = subprocess.run(cmd, capture_output=True, text=True)
        if p.returncode:
            raise SystemExit(f"worker ({workload_name}, {order}) failed:\n{p.stderr[-2000:]}")
        with open(js) as f:
            res[order] = json.load(f)
    out = {}
    for q in res["ab"]:
        a, b = res["ab"][q], res["ba"][q]
        rab, rba = a["new"] / a["base"], b["new"] / b["base"]
        out[q] = (math.sqrt(a["base"] * b["base"]), math.sqrt(a["new"] * b["new"]), rab, rba, math.sqrt(rab * rba),
                  a["diff"] or b["diff"])
    return out


def run_workload(args, name, title, report):
    _, qs = workload(argparse.Namespace(**{**vars(args), "workload": name}))
    names = [q[0] for q in qs]
    first = both_orders(args, name, names, args.pairs, "1")
    slow = lambda r: r[4] > 1 + args.threshold and r[1] - r[0] > args.floor_ms  # noqa: E731
    flagged = [q for q in names if slow(first[q])]
    second = both_orders(args, name, flagged, args.pairs * 2, "2") if flagged else {}
    print(f"\n## {title}\n\n| query | base ms | new ms | new/base (base first) | new/base (new first) | combined | verdict |\n"
          "|---|---:|---:|---:|---:|---:|---|", flush=True)
    for q in names:
        r = first[q]
        verdict = "ok"
        if q in second:
            r2 = second[q]
            verdict = f"SLOWER (recheck {r2[4]:.2f}x)" if slow(r2) else f"ok (recheck {r2[4]:.2f}x)"
        if r[5]:
            verdict = f"DIFFERENT ANSWER: {r[5]}"
        report.append((title, q, r[0], r[1], verdict))
        print(f"| {q} | {r[0]:.1f} | {r[1]:.1f} | {r[2]:.2f} | {r[3]:.2f} | {r[4]:.2f} | {verdict} |", flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True, help="baseline cargo target dir (with release/kore_ffi and the example)")
    ap.add_argument("--new", required=True, help="candidate cargo target dir")
    ap.add_argument("--data", required=True, help="scoreboard data dir (sf1/, synth.csv)")
    ap.add_argument("--out", default="")
    ap.add_argument("--threads", type=int, default=os.cpu_count())
    ap.add_argument("--pairs", type=int, default=7)
    ap.add_argument("--threshold", type=float, default=0.10)
    ap.add_argument("--floor-ms", type=float, default=2.0, help="ignore differences below this many ms")
    ap.add_argument("--only", default="")
    ap.add_argument("--skip-tpch", action="store_true")
    ap.add_argument("--skip-synth", action="store_true")
    ap.add_argument("--extra-table", action="append", default=[], help="NAME=PATH (Parquet file / directory / .kore)")
    ap.add_argument("--extra-sql", default="", help="file of `name<TAB>sql` lines run over the extra tables")
    ap.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--order", default="ab", help=argparse.SUPPRESS)
    ap.add_argument("--json", default="", help=argparse.SUPPRESS)
    ap.add_argument("--workload", default="tpch", help=argparse.SUPPRESS)
    args = ap.parse_args()
    if args.worker:
        return measure(args)
    args.out = args.out or os.path.join(args.data, "guard_" + time.strftime("%Y%m%d_%H%M%S"))
    os.makedirs(args.out, exist_ok=True)
    for k, t in (("base", args.base), ("new", args.new)):
        shutil.copyfile(lib_of(t), os.path.join(args.out, f"kore_ffi_{k}{EXT}"))
    report = []
    if not args.skip_tpch:
        run_workload(args, "tpch", "TPC-H SF1", report)
    if args.extra_table:
        run_workload(args, "extra", "extra workload", report)
    if not args.skip_synth:
        run_workload(args, "synth", "synthetic harness (550,000 x 25 synth.csv, query_speed.rs queries)", report)
    bad = [r for r in report if r[4].startswith(("SLOWER", "DIFFERENT"))]
    gm = lambda xs: math.exp(statistics.fmean(math.log(max(x, 1e-3)) for x in xs)) if xs else float("nan")  # noqa: E731
    print(f"\ngeomean base {gm([r[2] for r in report]):.1f} ms, new {gm([r[3] for r in report]):.1f} ms over {len(report)} queries")
    print("GUARD: FAIL" if bad else "GUARD: PASS", *(f"\n  {r[0]} {r[1]}: {r[4]}" for r in bad))
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
