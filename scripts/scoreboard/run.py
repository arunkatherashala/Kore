"""One-command KORE vs DuckDB scoreboard (docs/SCOREBOARD.md).

    python -I scripts/scoreboard/run.py --data DIR [--sf 1] [--threads 8] [--runs 5] [--write-doc]

What it does, every time, the same way:
  1. TPC-H-shaped data (benchmarks/tpch_honest/gen_data.py) in DIR/sf<SF>; generated if missing. Not in git.
  2. All 22 queries (benchmarks/tpch_honest/queries.py) in KORE (KoreSession over kore_ffi.dll) and DuckDB, each engine
     in its own process, both reading the same Parquet files into memory once. Per query: 1 warm-up, then --runs timed
     runs; min and median reported. Timed region = the query only:
       KORE   kore_session_query_num_rows (runs the query, result block built, nothing serialised)
       DuckDB CREATE OR REPLACE TEMP TABLE __r AS <query>   (result materialised, nothing sent to Python)
     Then --runs runs of the full fetch path (KORE execute() -> Python rows; DuckDB execute().fetchall()); its median is
     reported separately as "fetch".
     Same thread count: RAYON_NUM_THREADS=N for KORE, SET threads=N for DuckDB.
  3. Every answer compared: same column names, same row multiset (text exact, numbers to 1e-6 relative), and where the
     query has ORDER BY the sequence of ORDER BY key values must be the same (rows tied on the key may come in any order).
  4. The 9-query synthetic harness (kore-sql/examples/query_speed.rs vs scripts/query_speed/duck.py, compare.py) with
     the same thread count. Skip with --skip-synth.
  5. With --profile K, the K worst-ratio queries are run once more with KORE_PROF=1 and the engine's [prof] lines are
     saved to OUT/prof_<Q>.txt.
Output: a markdown block on stdout and OUT/scoreboard_<stamp>.md; with --write-doc the block replaces the part of
docs/SCOREBOARD.md between the `scoreboard:begin` / `scoreboard:end` markers. Raw per-query numbers are saved as a
KORE table OUT/scoreboard_<stamp>.kore (via KoreSession.save_kore).

Build first (per-worktree target dir):
    cargo build --offline --release -p kore-ffi
    cargo build --offline --release -p kore-sql --example query_speed
The library / example are looked up in $CARGO_TARGET_DIR/release, then <repo>/target/release (or pass --target-dir).
"""
import argparse
import math
import os
import pickle
import platform
import re
import statistics
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
TPCH = os.path.join(ROOT, "benchmarks", "tpch_honest")
TABLES = ["region", "nation", "supplier", "part", "partsupp", "customer", "orders", "lineitem"]
sys.path.insert(0, TPCH)
from queries import queries  # noqa: E402

BEGIN, END = "<!-- scoreboard:begin -->", "<!-- scoreboard:end -->"


def target_dir(a):
    return a.target_dir or os.environ.get("CARGO_TARGET_DIR") or os.path.join(ROOT, "target")


def kore_lib(a):
    return os.path.join(target_dir(a), "release", "kore_ffi.dll" if os.name == "nt" else "libkore_ffi.so")


# ───────────────────────────── workers (one engine per process) ─────────────────────────────
def worker(a):
    """Runs the queries named in --only on one engine; rewrites --result (pickle) after every query and prints
    `BEGIN Qn` before each one, so the parent can tell which query a crash or timeout belongs to."""
    qs = queries(a.sf)
    names = a.only.split(",")
    data = a.data_sf
    out = {"_meta": {}}
    if os.path.exists(a.result):
        with open(a.result, "rb") as f:
            out = pickle.load(f)
    t0 = time.perf_counter()
    if a.worker == "kore":
        os.environ["KORE_LIB"] = kore_lib(a)
        sys.path.insert(0, os.path.join(ROOT, "kore-ffi", "bindings", "python"))
        import kore  # noqa: E402
        s = kore.KoreSession()
        for tb in TABLES:
            s.load_parquet(tb, os.path.join(data, tb + ".parquet"))
        run_q = lambda q: s.query_num_rows(q)  # noqa: E731

        def fetch(q):
            r = s.execute(q)
            return list(r.names), r.rows()
        out["_meta"].update(version="kore (this commit)", threads=os.environ.get("RAYON_NUM_THREADS", "default"))
    else:
        import duckdb
        con = duckdb.connect(":memory:")
        con.execute(f"SET threads={a.threads}")
        for tb in TABLES:
            p = os.path.join(data, tb + ".parquet").replace("\\", "/")
            con.execute(f"CREATE TABLE {tb} AS SELECT * FROM read_parquet('{p}')")
        run_q = lambda q: con.execute(f"CREATE OR REPLACE TEMP TABLE __r AS {q}")  # noqa: E731

        def fetch(q):
            cur = con.execute(q)
            return [d[0] for d in cur.description], cur.fetchall()
        out["_meta"].update(version="duckdb " + duckdb.__version__,
                            threads=con.execute("SELECT current_setting('threads')").fetchone()[0])
    out["_meta"]["load_s"] = round(time.perf_counter() - t0, 2)
    for q in names:
        print(f"BEGIN {q}", flush=True)
        sys.stderr.write(f"=== {q}\n")
        sys.stderr.flush()
        guard = threading.Timer(a.timeout, lambda: os._exit(124))  # the worker ends itself; nothing is killed
        guard.daemon = True
        guard.start()
        try:
            run_q(qs[q])  # warm-up
            qt = []
            for _ in range(a.runs):
                t = time.perf_counter()
                run_q(qs[q])
                qt.append((time.perf_counter() - t) * 1e3)
            ft, res = [], None
            for _ in range(a.runs):
                t = time.perf_counter()
                res = fetch(qs[q])
                ft.append((time.perf_counter() - t) * 1e3)
            out[q] = {"status": "ok", "min": min(qt), "med": statistics.median(qt), "fetch_med": statistics.median(ft),
                      "names": res[0], "rows": res[1]}
        except Exception as e:  # noqa: BLE001 - an engine error is a result
            out[q] = {"status": "error", "error": f"{type(e).__name__}: {e}".replace("\n", " ")[:300]}
        guard.cancel()
        with open(a.result, "wb") as f:
            pickle.dump(out, f)
        r = out[q]
        print(f"  {a.worker:5} {q:4} " + (f"min {r['min']:8.1f}  med {r['med']:8.1f}  fetch {r['fetch_med']:8.1f} ms"
                                           if r["status"] == "ok" else r["error"][:120]), flush=True)
    print("DONE", flush=True)


def run_engine(a, engine, names, extra_env=None):
    """Runs the worker until every query has a result; a query whose run ended the process is marked crash/timeout."""
    res_path = os.path.join(a.out, f"_{engine}_{os.getpid()}.pkl")
    if os.path.exists(res_path):
        os.remove(res_path)
    env = dict(os.environ, RAYON_NUM_THREADS=str(a.threads), **(extra_env or {}))
    todo = list(names)
    stderr_text = ""
    while todo:
        cmd = [sys.executable, "-I", os.path.abspath(__file__), "--worker", engine, "--only", ",".join(todo),
               "--result", res_path, "--data", a.data, "--sf", str(a.sf), "--threads", str(a.threads),
               "--runs", str(a.runs), "--timeout", str(a.timeout), "--out", a.out]
        if a.target_dir:
            cmd += ["--target-dir", a.target_dir]
        p = subprocess.run(cmd, capture_output=True, text=True, env=env)
        sys.stdout.write("".join(l + "\n" for l in p.stdout.splitlines() if l.startswith("  ")))
        stderr_text += p.stderr
        done = pickle.load(open(res_path, "rb")) if os.path.exists(res_path) else {"_meta": {}}
        begun = [l.split()[1] for l in p.stdout.splitlines() if l.startswith("BEGIN ")]
        if "DONE" in p.stdout.splitlines():
            break
        last = begun[-1] if begun else todo[0]
        if last not in done:
            done[last] = {"status": "timeout" if p.returncode == 124 else "crash",
                          "error": f"exit {p.returncode}: {p.stderr[-200:].strip()}"}
            print(f"  {engine:5} {last:4} {done[last]['status']}", flush=True)
            with open(res_path, "wb") as f:
                pickle.dump(done, f)
        todo = [q for q in todo if q not in done]
    with open(res_path, "rb") as f:
        out = pickle.load(f)
    os.remove(res_path)
    out["_stderr"] = stderr_text
    return out


# ───────────────────────────── answer comparison ─────────────────────────────
def norm(v):
    if v is None:
        return None
    if isinstance(v, bool):
        return float(v)
    if isinstance(v, (int, float)):
        return float(v)
    if type(v).__name__ == "Decimal":
        return float(v)
    return str(v)


def same(x, y):
    if x is None or y is None:
        return x is None and y is None
    if isinstance(x, float) and isinstance(y, float):
        return math.isclose(x, y, rel_tol=1e-6, abs_tol=1e-9) or (math.isnan(x) and math.isnan(y))
    return x == y


def sort_key(row):
    return tuple((0, 0.0, "") if v is None else ((1, round(v, 2), "") if isinstance(v, float) else (2, 0.0, v)) for v in row)


def order_cols(sql):
    m = re.findall(r"order\s+by\s+(.+?)(?:\s+limit\s+\d+)?\s*$", sql.strip(), flags=re.I | re.S)
    if not m:
        return []
    return [re.sub(r"\s+(asc|desc)$", "", c.strip(), flags=re.I).split(".")[-1].lower() for c in m[-1].split(",")]


def compare(sql, k, d):
    """(verdict, reason): ok | MISMATCH."""
    kn = [n.split(".")[-1].lower() for n in k["names"]]
    dn = [n.lower() for n in d["names"]]
    if kn != dn:
        return "MISMATCH", f"columns {kn} vs {dn}"
    kr = [tuple(norm(v) for v in r) for r in k["rows"]]
    dr = [tuple(norm(v) for v in r) for r in d["rows"]]
    if len(kr) != len(dr):
        return "MISMATCH", f"rows {len(kr)} vs {len(dr)}"
    oc = order_cols(sql)
    idx = [kn.index(c) for c in oc if c in kn]
    if oc and len(idx) != len(oc):
        return "MISMATCH", f"ORDER BY columns {oc} not all in the output"
    for i, (x, y) in enumerate(zip(kr, dr)):  # ORDER BY key sequence (ties may permute)
        if not all(same(x[j], y[j]) for j in idx):
            return "MISMATCH", f"order: row {i} key {[x[j] for j in idx]} vs {[y[j] for j in idx]}"
    ks, ds = sorted(kr, key=sort_key), sorted(dr, key=sort_key)
    for i, (x, y) in enumerate(zip(ks, ds)):
        for j, (p, q) in enumerate(zip(x, y)):
            if not same(p, q):
                # a float rounding at the sort key boundary can misalign the sorted lists; retry with a greedy match
                return greedy(kr, dr, kn, f"row {i} col {kn[j]}: {p!r} vs {q!r}")
    return "ok", ""


def greedy(kr, dr, names, first_diff):
    left = list(dr)
    for x in kr:
        hit = next((i for i, y in enumerate(left) if all(same(p, q) for p, q in zip(x, y))), None)
        if hit is None:
            return "MISMATCH", first_diff
        left.pop(hit)
    return "ok", ""


# ───────────────────────────── synthetic harness ─────────────────────────────
SYN_RE = re.compile(r"^(q\w+) first=\s*([\d.]+)ms p50=\s*([\d.]+)ms p95=\s*([\d.]+)ms max=\s*([\d.]+)ms")


def run_synth(a):
    synth = a.synth or os.path.join(a.data, "synth.csv")
    if not os.path.exists(synth):
        print(f"generating {synth} (scripts/csv_p0/gen.py)", flush=True)
        subprocess.run([sys.executable, "-I", os.path.join(ROOT, "scripts", "csv_p0", "gen.py"), synth], check=True)
    exe = os.path.join(target_dir(a), "release", "examples", "query_speed" + (".exe" if os.name == "nt" else ""))
    kd, dd = os.path.join(a.out, "synth_kore"), os.path.join(a.out, "synth_duck")
    env = dict(os.environ, RAYON_NUM_THREADS=str(a.threads))
    rs = os.path.join(ROOT, "kore-sql", "examples", "query_speed.rs")
    pk = subprocess.run([exe, synth, str(a.synth_runs), kd], capture_output=True, text=True, env=env)
    pd = subprocess.run([sys.executable, "-I", os.path.join(ROOT, "scripts", "query_speed", "duck.py"), synth, rs,
                         str(a.synth_runs), dd, str(a.threads)], capture_output=True, text=True)
    pc = subprocess.run([sys.executable, "-I", os.path.join(ROOT, "scripts", "query_speed", "compare.py"), kd, dd],
                        capture_output=True, text=True)

    def parse(text):
        return {m.group(1): [float(m.group(i)) for i in range(2, 6)] for m in map(SYN_RE.match, text.splitlines()) if m}
    verdict = {}
    for line in pc.stdout.splitlines():
        m = re.match(r"^(q\w+)\.tsv: (\w+)", line)
        if m:
            verdict[m.group(1)] = "ok" if m.group(2) == "EQUAL" else "MISMATCH"
    kthreads = re.search(r"threads=(\d+)", pk.stdout)
    return {"kore": parse(pk.stdout), "duck": parse(pd.stdout), "verdict": verdict, "compare": pc.stdout.strip(),
            "kore_threads": kthreads.group(1) if kthreads else "?", "kore_err": pk.stderr[-300:] if pk.returncode else "",
            "duck_err": pd.stderr[-300:] if pd.returncode else "", "runs": a.synth_runs}


# ───────────────────────────── report ─────────────────────────────
def geomean(xs):
    xs = [x for x in xs if x and x > 0]
    return math.exp(sum(map(math.log, xs)) / len(xs)) if xs else float("nan")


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


def fmt(x):
    return "-" if x is None else (f"{x:.1f}" if x < 100 else f"{x:.0f}")


def report(a, names, k, d, verdicts, syn):
    mi = machine()
    commit = git("rev-parse", "--short=8", "HEAD")
    dirty = " (+ uncommitted changes)" if git("status", "--porcelain", "--untracked-files=no") else ""
    L = [BEGIN, "",
         f"Run {time.strftime('%Y-%m-%d %H:%M')} | commit `{commit}`{dirty} (branch `{git('rev-parse', '--abbrev-ref', 'HEAD')}`) | "
         f"{mi['cores']} logical CPUs ({mi['cpu']}), RAM {mi.get('ram_gb', '?')} GB ({mi.get('avail_gb', '?')} GB free at start) | {mi['os']}",
         "",
         f"TPC-H-shaped data (gen_data.py, not dbgen), SF {a.sf}, Parquet into memory in both engines. Threads: {a.threads} "
         f"(KORE rayon {k['_meta'].get('threads')}, DuckDB {d['_meta'].get('threads')}). {k['_meta'].get('version')} vs "
         f"{d['_meta'].get('version')}. Load: KORE {k['_meta'].get('load_s')} s, DuckDB {d['_meta'].get('load_s')} s. "
         f"Per query 1 warm-up + {a.runs} timed runs; query-only time (no transfer to Python); `fetch` = median of the "
         f"full path including rows into Python. ratio = KORE median / DuckDB median (> 1: KORE slower).",
         "",
         "| query | KORE min | KORE med | DuckDB min | DuckDB med | ratio | KORE fetch | DuckDB fetch | answer |",
         "|---|---:|---:|---:|---:|---:|---:|---:|---|"]
    ratios = {}
    for q in names:
        kq, dq = k.get(q, {}), d.get(q, {})
        v, why = verdicts[q]
        ok = kq.get("status") == "ok" and dq.get("status") == "ok"
        r = kq["med"] / dq["med"] if ok else None
        if ok and v == "ok":
            ratios[q] = r
        L.append(f"| {q} | {fmt(kq.get('min'))} | {fmt(kq.get('med'))} | {fmt(dq.get('min'))} | {fmt(dq.get('med'))} | "
                 f"{'-' if r is None else f'{r:.2f}'} | {fmt(kq.get('fetch_med'))} | {fmt(dq.get('fetch_med'))} | "
                 f"{v}{(' (' + why[:80] + ')') if why else ''} |")
    good = list(ratios)
    gk, gd = geomean([k[q]["med"] for q in good]), geomean([d[q]["med"] for q in good])
    nok = sum(1 for q in names if verdicts[q][0] == "ok")
    L += ["", f"Answers equal: {nok}/{len(names)}. Geometric mean of medians over the {len(good)} queries with equal answers: "
              f"KORE {gk:.1f} ms, DuckDB {gd:.1f} ms, ratio {gk / gd:.2f}. KORE faster on "
              f"{sum(1 for r in ratios.values() if r < 1)} of {len(good)}.", ""]
    worst = sorted(ratios, key=lambda q: -ratios[q])[:5]
    L.append("Worst ratios: " + ", ".join(f"{q} {ratios[q]:.2f}x" for q in worst) + ".")
    if syn:
        L += ["", f"Synthetic harness (query_speed.rs vs duck.py, 550,000 x 25 synth.csv, first run + {syn['runs']} timed runs, "
                  f"query-only; threads KORE {syn['kore_threads']} / DuckDB {a.threads}; ms):", "",
              "| query | KORE first | KORE p50 | KORE p95 | DuckDB first | DuckDB p50 | DuckDB p95 | ratio p50 | answer |",
              "|---|---:|---:|---:|---:|---:|---:|---:|---|"]
        sr = []
        for q in sorted(set(syn["kore"]) | set(syn["duck"]), key=lambda s: (int(re.sub(r"\D", "", s)), s)):
            kk, dd = syn["kore"].get(q), syn["duck"].get(q)
            r = kk[1] / dd[1] if kk and dd and dd[1] > 0 else None
            if r:
                sr.append((kk[1], dd[1]))
            L.append(f"| {q} | {fmt(kk and kk[0])} | {fmt(kk and kk[1])} | {fmt(kk and kk[2])} | {fmt(dd and dd[0])} | "
                     f"{fmt(dd and dd[1])} | {fmt(dd and dd[2])} | {'-' if r is None else f'{r:.2f}'} | {syn['verdict'].get(q, '?')} |")
        if sr:
            L += ["", f"Synthetic geometric mean of p50: KORE {geomean([x for x, _ in sr]):.1f} ms, DuckDB "
                      f"{geomean([y for _, y in sr]):.1f} ms. compare.py: {syn['compare'].splitlines()[-1] if syn['compare'] else '?'}"]
        for e in ("kore_err", "duck_err"):
            if syn[e]:
                L.append(f"{e}: `{syn[e].strip()[:200]}`")
    L += ["", END]
    return "\n".join(L), ratios, worst


def save_kore(a, names, k, d, verdicts, stamp):
    """Raw numbers as a KORE table (TSV staged in OUT, loaded, saved as .kore, staged file removed)."""
    tsv = os.path.join(a.out, f"_scoreboard_{stamp}.csv")
    with open(tsv, "w", encoding="utf-8", newline="\n") as f:
        f.write("query,kore_min_ms,kore_med_ms,kore_fetch_ms,duck_min_ms,duck_med_ms,duck_fetch_ms,answer\n")
        for q in names:
            kq, dq = k.get(q, {}), d.get(q, {})
            f.write(",".join([q] + [f"{x[c]:.3f}" if c in x else "" for x in (kq,) for c in ("min", "med", "fetch_med")]
                             + [f"{x[c]:.3f}" if c in x else "" for x in (dq,) for c in ("min", "med", "fetch_med")]
                             + [verdicts[q][0]]) + "\n")
    path = os.path.join(a.out, f"scoreboard_{stamp}.kore")
    try:
        os.environ["KORE_LIB"] = kore_lib(a)
        sys.path.insert(0, os.path.join(ROOT, "kore-ffi", "bindings", "python"))
        import kore  # noqa: E402
        with kore.KoreSession() as s:
            s.load_csv("scoreboard", tsv)
            s.save_kore("scoreboard", path)
        os.remove(tsv)
    except Exception as e:  # noqa: BLE001
        print(f"could not save .kore ({e}); raw numbers left in {tsv}")
        return tsv
    return path


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--data", required=True, help="data root (outside git); SF data goes to DATA/sf<SF>")
    ap.add_argument("--sf", type=float, default=1.0)
    ap.add_argument("--threads", type=int, default=os.cpu_count())
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--timeout", type=int, default=300, help="seconds per query (warm-up + all runs)")
    ap.add_argument("--only", default="")
    ap.add_argument("--out", default="", help="results dir (default DATA/results)")
    ap.add_argument("--target-dir", default="")
    ap.add_argument("--skip-synth", action="store_true")
    ap.add_argument("--synth", default="", help="synth.csv (default DATA/synth.csv, generated if missing)")
    ap.add_argument("--synth-runs", type=int, default=30)
    ap.add_argument("--profile", type=int, default=5, help="KORE_PROF capture for the K worst ratios (0 = off)")
    ap.add_argument("--write-doc", action="store_true", help="replace the marked block in docs/SCOREBOARD.md")
    ap.add_argument("--worker", default="")
    ap.add_argument("--result", default="")
    a = ap.parse_args()
    a.data = os.path.abspath(a.data)
    sfname = f"sf{a.sf:g}"
    a.data_sf = os.path.join(a.data, sfname)
    a.out = os.path.abspath(a.out or os.path.join(a.data, "results"))
    if a.worker:
        return worker(a)

    os.makedirs(a.out, exist_ok=True)
    if not os.path.exists(os.path.join(a.data_sf, "lineitem.parquet")):
        print(f"generating SF {a.sf} into {a.data_sf}", flush=True)
        subprocess.run([sys.executable, "-I", os.path.join(TPCH, "gen_data.py"), "--sf", str(a.sf), "--out", a.data_sf], check=True)
    if not os.path.exists(kore_lib(a)):
        sys.exit(f"missing {kore_lib(a)}: cargo build --offline --release -p kore-ffi (or pass --target-dir)")
    names = [q.strip() for q in a.only.split(",") if q.strip()] or list(queries(a.sf))
    qs = queries(a.sf)
    print(f"KORE ({a.threads} threads)", flush=True)
    k = run_engine(a, "kore", names)
    print(f"DuckDB ({a.threads} threads)", flush=True)
    d = run_engine(a, "duck", names)
    verdicts = {}
    for q in names:
        kq, dq = k.get(q, {}), d.get(q, {})
        if kq.get("status") != "ok":
            verdicts[q] = (f"KORE {kq.get('status', 'missing')}", kq.get("error", ""))
        elif dq.get("status") != "ok":
            verdicts[q] = (f"DuckDB {dq.get('status', 'missing')}", dq.get("error", ""))
        else:
            verdicts[q] = compare(qs[q], kq, dq)
    syn = None if a.skip_synth else run_synth(a)
    text, ratios, worst = report(a, names, k, d, verdicts, syn)
    print("\n" + text)
    stamp = time.strftime("%Y%m%d_%H%M%S")
    with open(os.path.join(a.out, f"scoreboard_{stamp}.md"), "w", encoding="utf-8") as f:
        f.write(text + "\n")
    print("raw numbers:", save_kore(a, names, k, d, verdicts, stamp))
    if a.profile and worst:
        print("\nKORE_PROF capture for", ", ".join(worst[:a.profile]), flush=True)
        saved_runs, a.runs = a.runs, 1
        p = run_engine(a, "kore", worst[:a.profile], extra_env={"KORE_PROF": "1"})
        a.runs = saved_runs
        # stderr holds "=== Qn" markers followed by that query's [prof] lines (warm-up, 1 timed run, 1 fetch)
        path = os.path.join(a.out, f"prof_{stamp}.txt")
        with open(path, "w", encoding="utf-8") as f:
            f.write(p["_stderr"])
        print("profile lines:", path)
    if a.write_doc:
        doc = os.path.join(ROOT, "docs", "SCOREBOARD.md")
        body = open(doc, encoding="utf-8").read() if os.path.exists(doc) else f"# Scoreboard\n\n{BEGIN}\n{END}\n"
        if BEGIN in body and END in body:
            body = body[:body.index(BEGIN)] + text + body[body.index(END) + len(END):]
        else:
            body += "\n" + text + "\n"
        with open(doc, "w", encoding="utf-8", newline="\n") as f:
            f.write(body)
        print("updated", doc)


if __name__ == "__main__":
    main()
