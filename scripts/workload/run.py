"""Financial-reporting workload: KORE vs DuckDB vs Spark (local mode) on the same synthetic Parquet (docs/WORKLOAD_BENCH.md).

    python -I scripts/workload/run.py --data DIR [--threads 8] [--rounds 2] [--runs 3] [--only Q1,Q5]
        [--tag before] [--write-doc]

Method (pre-registered in docs/WORKLOAD_BENCH.md; do not change after seeing results):
  * Data: scripts/workload/gen_data.py --out DIR (generated if DIR/accounts is missing). Not in git.
  * Each engine runs in its own process. Per process: load the tables once (not timed; Spark: JVM start not timed),
    then per query 1 warm-up and --runs timed runs. --rounds rounds; round r runs the engines in the order
    KORE, DuckDB, Spark (r even) or Spark, DuckDB, KORE (r odd) and the queries forward (r even) or reversed (r odd).
    Reported: median of all rounds x runs timed runs.
  * Timed region: KORE kore_session_query_num_rows (result block built, nothing serialised; Q1/Q2 also the
    load_parquet_prefix call); DuckDB CREATE OR REPLACE TEMP TABLE __r AS <query>; Spark
    df.write.format("noop").mode("overwrite").save() (the full plan runs, nothing collected).
  * Threads: RAYON_NUM_THREADS=N (KORE), SET threads=N (DuckDB), master local[N] (Spark).
  * Answers: the full result of every query from every engine (round 0, after the timed runs), compared as a row
    multiset: same column count and row count, text/ints/dates exact, floats |a-b| <= 1e-9 * max(|a|, |b|, 1).
Output: markdown table on stdout and DIR/results/workload_<tag>_<stamp>.md; raw numbers as a KORE table
DIR/results/workload_<tag>_<stamp>.kore; with --write-doc the block between `workload:<tag>:begin/end` in the doc.
"""
import argparse
import datetime
import decimal
import math
import os
import pickle
import platform
import statistics
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE)
from queries import SCAN_COLS, dialect, params, q1_where, q2_where, queries  # noqa: E402

ENGINES = ["kore", "duckdb", "spark"]
TABLES = ["holidays", "calendar", "account_type", "branch", "advisor", "region", "currency", "risk_level", "product",
          "status", "security_type", "sector", "exchange", "country", "accounts", "securities", "account_validity",
          "daily_values", "positions", "prices", "transactions", "src_custodian", "src_ledger", "src_manual"]
DOC = os.path.join(ROOT, "docs", "WORKLOAD_BENCH.md")


def target_dir(a):
    return a.target_dir or os.environ.get("CARGO_TARGET_DIR") or os.path.join(ROOT, "target")


def pyval(v):
    if isinstance(v, (datetime.date, datetime.datetime)):
        return v.isoformat()
    if isinstance(v, decimal.Decimal):
        return float(v)
    return v


def arrow_cols(t):
    return [t.schema.names, [[pyval(v) for v in t.column(i).to_pylist()] for i in range(t.num_columns)]]


# ───────────────────────────── worker (one engine per process) ─────────────────────────────
def worker(a):
    qs = queries(a.data)
    acct1, accts2 = params(a.data)
    dv = os.path.join(a.data, "daily_values")
    names = a.only.split(",")
    out = {"_meta": {}}
    if os.path.exists(a.result):
        with open(a.result, "rb") as f:
            out = pickle.load(f)
    t0 = time.perf_counter()
    eng = a.worker
    cancel = lambda: os._exit(124)  # noqa: E731 - the worker ends itself on timeout (KORE / DuckDB)
    if eng == "kore":
        os.environ["KORE_LIB"] = os.path.join(target_dir(a), "release", "kore_ffi.dll" if os.name == "nt" else "libkore_ffi.so")
        sys.path.insert(0, os.path.join(ROOT, "kore-ffi", "bindings", "python"))
        import kore  # noqa: E402
        s = kore.KoreSession()
        load_err = {}
        for tb in TABLES:  # a table the reader cannot load is recorded; the queries using it then fail
            try:
                s.load_parquet_prefix(tb, os.path.join(a.data, tb))
            except kore.KoreError as e:
                load_err[tb] = str(e).splitlines()[0][:160]
        out["_meta"]["load_errors"] = load_err
        scans = {"Q1": q1_where(acct1), "Q2": q2_where(accts2)}

        def prep(q):
            if q in scans:
                s.load_parquet_prefix("dv_files", dv, columns=SCAN_COLS, where=scans[q], hive_partitions=True)
                return "SELECT account_id, value_date, market_value, net_flow FROM dv_files"
            return qs[q]

        def run_q(q):
            s.query_num_rows(prep(q))

        def fetch(q):
            r = s.execute(prep(q))
            return [list(r.names), [list(c) for c in r.to_dict().values()]]
        out["_meta"].update(version="kore (this commit)", threads=os.environ.get("RAYON_NUM_THREADS", "default"))
    elif eng == "duckdb":
        import duckdb
        con = duckdb.connect(":memory:")
        con.execute(f"SET threads={a.threads}")
        for tb in TABLES:
            glob = os.path.join(a.data, tb, "*/*/*.parquet" if tb == "daily_values" else "*.parquet").replace("\\", "/")
            con.execute(f"CREATE TABLE {tb} AS SELECT * FROM read_parquet('{glob}', hive_partitioning = false)")
        dvq = f"read_parquet('{dv.replace(chr(92), '/')}/*/*/*.parquet', hive_partitioning = true)"
        sql = lambda q: dialect(q, qs[q], "duckdb").replace("dv_files", dvq)  # noqa: E731
        run_q = lambda q: con.execute(f"CREATE OR REPLACE TEMP TABLE __r AS {sql(q)}")  # noqa: E731
        fetch = lambda q: arrow_cols(con.execute(sql(q)).fetch_arrow_table())  # noqa: E731
        cancel = con.interrupt
        out["_meta"].update(version="duckdb " + duckdb.__version__,
                            threads=con.execute("SELECT current_setting('threads')").fetchone()[0])
    else:
        from pyspark.sql import SparkSession
        t_jvm = time.perf_counter()
        spark = (SparkSession.builder.master(f"local[{a.threads}]").appName("workload")
                 .config("spark.driver.memory", a.spark_mem).config("spark.ui.enabled", "false")
                 .config("spark.sql.shuffle.partitions", str(a.spark_partitions))
                 .config("spark.sql.session.timeZone", "UTC")
                 .config("spark.sql.execution.arrow.pyspark.enabled", "true").getOrCreate())
        spark.sparkContext.setLogLevel("ERROR")
        out["_meta"]["jvm_start_s"] = round(time.perf_counter() - t_jvm, 2)
        t0 = time.perf_counter()
        for tb in TABLES:
            df = spark.read.parquet(os.path.join(a.data, tb))
            if tb == "daily_values":
                df = df.drop("bucket", "year")
            df.createOrReplaceTempView(tb)
            spark.sql(f"CACHE TABLE {tb}")
        spark.read.parquet(dv).createOrReplaceTempView("dv_files")
        sql = lambda q: dialect(q, qs[q], "spark")  # noqa: E731
        run_q = lambda q: spark.sql(sql(q)).write.format("noop").mode("overwrite").save()  # noqa: E731
        fetch = lambda q: arrow_cols(spark.sql(sql(q)).toArrow())  # noqa: E731
        cancel = spark.sparkContext.cancelAllJobs
        out["_meta"].update(version="spark " + spark.version, threads=f"local[{a.threads}]")
    out["_meta"]["load_s"] = round(time.perf_counter() - t0, 2)
    for q in names:
        print(f"BEGIN {q}", flush=True)
        timer = threading.Timer(a.timeout, cancel)
        timer.daemon = True
        timer.start()
        t_start = time.perf_counter()
        try:
            run_q(q)  # warm-up
            qt = []
            for _ in range(a.runs):
                t = time.perf_counter()
                run_q(q)
                qt.append((time.perf_counter() - t) * 1e3)
            r = {"status": "ok", "times": qt}
            if a.fetch:
                r["names"], r["cols"] = fetch(q)
        except Exception as e:  # noqa: BLE001 - an engine error is a result
            st = "timeout" if time.perf_counter() - t_start >= a.timeout else "error"
            r = {"status": st, "error": f"{type(e).__name__}: {e}".replace("\n", " ")[:300]}
        timer.cancel()
        out[q] = r
        with open(a.result, "wb") as f:
            pickle.dump(out, f)
        print(f"  {eng:6} {q:4} " + (f"med {statistics.median(r['times']):9.1f} ms" if r["status"] == "ok"
                                     else f"{r['status']}: {r['error'][:150]}"), flush=True)
    if eng == "spark":
        spark.stop()
    print("DONE", flush=True)


def run_engine(a, engine, names, rnd, fetch):
    res_path = os.path.join(a.out, f"_{engine}_{rnd}_{os.getpid()}.pkl")
    if os.path.exists(res_path):
        os.remove(res_path)
    env = dict(os.environ, RAYON_NUM_THREADS=str(a.threads))
    todo = list(names)
    while todo:
        cmd = [sys.executable, "-I", os.path.abspath(__file__), "--worker", engine, "--only", ",".join(todo),
               "--result", res_path, "--data", a.data, "--threads", str(a.threads), "--runs", str(a.runs),
               "--timeout", str(a.timeout), "--spark-mem", a.spark_mem, "--spark-partitions", str(a.spark_partitions)]
        if a.target_dir:
            cmd += ["--target-dir", a.target_dir]
        if fetch:
            cmd += ["--fetch"]
        p = subprocess.run(cmd, capture_output=True, text=True, env=env)
        sys.stdout.write("".join(l + "\n" for l in p.stdout.splitlines() if l.startswith("  ")))
        done = pickle.load(open(res_path, "rb")) if os.path.exists(res_path) else {"_meta": {}}
        begun = [l.split()[1] for l in p.stdout.splitlines() if l.startswith("BEGIN ")]
        if "DONE" in p.stdout.splitlines():
            break
        last = begun[-1] if begun else todo[0]
        if last not in done:
            done[last] = {"status": "timeout" if p.returncode == 124 else "crash",
                          "error": f"exit {p.returncode}: {p.stderr[-300:].strip()}"}
            print(f"  {engine:6} {last:4} {done[last]['status']} {done[last]['error'][:200]}", flush=True)
            with open(res_path, "wb") as f:
                pickle.dump(done, f)
        todo = [q for q in todo if q not in done]
    with open(res_path, "rb") as f:
        out = pickle.load(f)
    os.remove(res_path)
    return out


# ───────────────────────────── answer comparison ─────────────────────────────
def norm(v):
    if isinstance(v, bool):
        return int(v)
    if isinstance(v, float) and math.isnan(v):
        return "NaN"
    return v


def same(x, y):
    if x is None or y is None:
        return x is None and y is None
    if isinstance(x, (int, float)) and isinstance(y, (int, float)) and not isinstance(x, bool):
        return abs(x - y) <= 1e-9 * max(abs(x), abs(y), 1.0)
    return x == y


def sort_key(row):
    out = []
    for v in row:
        if v is None:
            out.append((0, 0.0, ""))
        elif isinstance(v, float):
            out.append((1, float(f"{v:.6g}"), ""))
        elif isinstance(v, int):
            out.append((1, float(v), ""))
        else:
            out.append((2, 0.0, str(v)))
    return tuple(out)


def compare(x, y):
    """'' when equal, else the first difference."""
    if len(x["names"]) != len(y["names"]):
        return f"columns {len(x['names'])} vs {len(y['names'])}"
    xr = sorted((tuple(map(norm, r)) for r in zip(*x["cols"])), key=sort_key)
    yr = sorted((tuple(map(norm, r)) for r in zip(*y["cols"])), key=sort_key)
    if len(xr) != len(yr):
        return f"rows {len(xr)} vs {len(yr)}"
    for i, (p, q) in enumerate(zip(xr, yr)):
        for j, (u, v) in enumerate(zip(p, q)):
            if not same(u, v):
                return f"row {i} col {x['names'][j]}: {u!r} vs {v!r}"
    return ""


# ───────────────────────────── report ─────────────────────────────
def geomean(xs):
    xs = [x for x in xs if x and x > 0]
    return math.exp(sum(map(math.log, xs)) / len(xs)) if xs else float("nan")


def fmt(x):
    return "-" if x is None else (f"{x:.1f}" if x < 100 else f"{x:.0f}")


def machine():
    info = {"cores": os.cpu_count(), "cpu": platform.processor(), "os": platform.platform()}
    if os.name == "nt":
        import ctypes

        class M(ctypes.Structure):
            _fields_ = [("l", ctypes.c_ulong), ("load", ctypes.c_ulong), ("total", ctypes.c_ulonglong),
                        ("avail", ctypes.c_ulonglong)] + [(f"x{i}", ctypes.c_ulonglong) for i in range(5)]
        m = M()
        m.l = ctypes.sizeof(M)
        ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(m))
        info["ram_gb"], info["avail_gb"] = round(m.total / 2**30, 1), round(m.avail / 2**30, 1)
    return info


def git(*args):
    try:
        return subprocess.run(["git", "-C", ROOT, *args], capture_output=True, text=True).stdout.strip()
    except OSError:
        return "?"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", required=True)
    ap.add_argument("--threads", type=int, default=8)
    ap.add_argument("--rounds", type=int, default=2)
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--timeout", type=float, default=600.0, help="seconds per query (warm-up + timed runs + fetch)")
    ap.add_argument("--only", default="")
    ap.add_argument("--engines", default=",".join(ENGINES))
    ap.add_argument("--tag", default="run")
    ap.add_argument("--target-dir", default="")
    ap.add_argument("--spark-mem", default="8g")
    ap.add_argument("--spark-partitions", type=int, default=16)
    ap.add_argument("--write-doc", action="store_true")
    ap.add_argument("--worker", default="")
    ap.add_argument("--result", default="")
    ap.add_argument("--fetch", action="store_true")
    a = ap.parse_args()
    a.data = os.path.abspath(a.data)
    if a.worker:
        return worker(a)
    if not os.path.isdir(os.path.join(a.data, "accounts")):
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "gen_data.py"), "--out", a.data], check=True)
    a.out = os.path.join(a.data, "results")
    os.makedirs(a.out, exist_ok=True)
    names = [q for q in queries(a.data) if not a.only or q in a.only.split(",")]
    engines = a.engines.split(",")
    info = machine()
    res = {e: {"_meta": {}} for e in engines}
    times = {e: {q: [] for q in names} for e in engines}
    for rnd in range(a.rounds):
        order = [e for e in (ENGINES if rnd % 2 == 0 else ENGINES[::-1]) if e in engines]
        qorder = names if rnd % 2 == 0 else names[::-1]
        for e in order:
            print(f"round {rnd} {e}", flush=True)
            r = run_engine(a, e, qorder, rnd, fetch=(rnd == 0))
            for q in names:
                if rnd == 0:
                    res[e][q] = r.get(q, {"status": "crash", "error": "no result"})
                if r.get(q, {}).get("status") == "ok":
                    times[e][q] += r[q]["times"]
                elif rnd > 0 and res[e][q].get("status") == "ok":
                    res[e][q] = r[q]  # a later failure is reported
            res[e]["_meta"].setdefault("load_s", []).append(r["_meta"].get("load_s"))
            res[e]["_meta"].update({k: v for k, v in r["_meta"].items() if k != "load_s"})
    # answers
    rows = []
    for q in names:
        ok = {e: res[e][q] for e in engines if res[e][q].get("status") == "ok"}
        diffs = {}
        es = list(ok)
        for i in range(len(es)):
            for j in range(i + 1, len(es)):
                d = compare(ok[es[i]], ok[es[j]])
                if d:
                    diffs[f"{es[i]}/{es[j]}"] = d
        med = {e: (statistics.median(times[e][q]) if e in ok and times[e][q] else None) for e in engines}
        # an engine's answer is "verified" when it equals at least one other engine's answer
        verified = [e for e in es if any(f"{min(e, o)}/{max(e, o)}" not in diffs and f"{e}/{o}" not in diffs
                                          and f"{o}/{e}" not in diffs for o in es if o != e)]
        equal = len(es) == len(engines) and not diffs
        cand = sorted((med[e], e) for e in verified if med[e] is not None)
        if not cand:
            win = "none"
        elif len(cand) > 1 and cand[1][0] <= cand[0][0] * 1.05:
            win = f"tie ({cand[0][1]}~{cand[1][1]})"
        else:
            win = cand[0][1]
        notes = "; ".join(f"{e}: {res[e][q]['status']}: {res[e][q].get('error', '')[:120]}"
                          for e in engines if e not in ok)
        notes += ("; " if notes and diffs else "") + "; ".join(f"{k}: {v[:120]}" for k, v in diffs.items())
        nrows = len(next(iter(ok.values()))["cols"][0]) if ok and next(iter(ok.values()))["cols"] else 0
        rows.append(dict(q=q, med=med, equal=equal, verified=verified, win=win, notes=notes, nrows=nrows))
    stamp = time.strftime("%Y%m%d_%H%M")
    meta = {e: res[e]["_meta"] for e in engines}
    lines = [f"Run {time.strftime('%Y-%m-%d %H:%M')} | commit `{git('rev-parse', '--short=8', 'HEAD')}` | "
             f"{info['cores']} logical CPUs, RAM {info.get('ram_gb', '?')} GB ({info.get('avail_gb', '?')} GB free at start)"
             f" | {info['os']}", "",
             "Versions / threads / load (s, per round): " + "; ".join(
                 f"{m.get('version', e)} threads {m.get('threads', '?')} load {m.get('load_s')}"
                 + (f" (JVM start {m['jvm_start_s']} s, not timed)" if 'jvm_start_s' in m else "")
                 + (f" (load errors: {m['load_errors']})" if m.get('load_errors') else "")
                 for e, m in meta.items()), "",
             f"Median of {a.rounds} rounds x {a.runs} timed runs (1 warm-up per round), ms. "
             "equal = all three answers equal. winner = fastest verified answer (tie: within 5 %).", "",
             "| query | rows | KORE | DuckDB | Spark | equal | winner | KORE / best other | notes |",
             "|---|---:|---:|---:|---:|---|---|---:|---|"]
    for r in rows:
        m = r["med"]
        others = [m[e] for e in engines if e != "kore" and m.get(e) is not None and e in r["verified"]]
        ratio = (m["kore"] / min(others)) if m.get("kore") and "kore" in r["verified"] and others else None
        lines.append(f"| {r['q']} | {r['nrows']:,} | {fmt(m.get('kore'))} | {fmt(m.get('duckdb'))} | {fmt(m.get('spark'))} "
                     f"| {'yes' if r['equal'] else 'NO'} | {r['win']} | {'-' if ratio is None else f'{ratio:.2f}'} "
                     f"| {r['notes'].replace('|', '/')} |")
    allok = [r for r in rows if r["equal"]]
    gm = {e: geomean([r["med"][e] for r in allok]) for e in engines}
    lines += ["", f"Geometric mean over the {len(allok)} queries where all three answers are equal: "
              + ", ".join(f"{e} {gm[e]:.1f} ms" for e in engines) + "."]
    kd = [r for r in rows if "kore" in r["verified"] and "duckdb" in r["verified"] and r["med"].get("kore") and r["med"].get("duckdb")]
    if kd:
        lines.append(f"KORE vs DuckDB over the {len(kd)} queries where both are verified: KORE "
                     f"{geomean([r['med']['kore'] for r in kd]):.1f} ms, DuckDB {geomean([r['med']['duckdb'] for r in kd]):.1f} ms.")
    wins = {}
    for r in rows:
        wins[r["win"]] = wins.get(r["win"], 0) + 1
    lines.append("Winners: " + ", ".join(f"{k} {v}" for k, v in sorted(wins.items())) + ".")
    block = "\n".join(lines)
    print("\n" + block)
    with open(os.path.join(a.out, f"workload_{a.tag}_{stamp}.md"), "w", encoding="utf-8") as f:
        f.write(block + "\n")
    try:  # raw numbers as a KORE table
        os.environ.setdefault("KORE_LIB", os.path.join(target_dir(a), "release", "kore_ffi.dll" if os.name == "nt" else "libkore_ffi.so"))
        sys.path.insert(0, os.path.join(ROOT, "kore-ffi", "bindings", "python"))
        import kore  # noqa: E402
        s = kore.KoreSession()
        s.load_table("workload", [{"tag": a.tag, "query": r["q"], "engine": e, "status": res[e][r["q"]].get("status"),
                                   "median_ms": float(r["med"][e] or -1.0), "runs": len(times[e][r["q"]]),
                                   "verified": e in r["verified"], "all_equal": r["equal"], "winner": r["win"]}
                                  for r in rows for e in engines])
        s.save_kore("workload", os.path.join(a.out, f"workload_{a.tag}_{stamp}.kore"))
    except Exception as ex:  # noqa: BLE001
        print(f"(could not save the KORE results table: {ex})")
    if a.write_doc:
        b, e_ = f"<!-- workload:{a.tag}:begin -->", f"<!-- workload:{a.tag}:end -->"
        with open(DOC, encoding="utf-8") as f:
            doc = f.read()
        if b in doc and e_ in doc:
            doc = doc[:doc.index(b) + len(b)] + "\n\n" + block + "\n\n" + doc[doc.index(e_):]
            with open(DOC, "w", encoding="utf-8") as f:
                f.write(doc)


if __name__ == "__main__":
    main()
