"""Orchestrator: generate data, run every engine in rotated rounds, validate, write CSVs and the report.

    python run.py --suite tpch --mode memory --out out/tpch-memory --kore-lib .../libkore_ffi.so
    python run.py --fast --suite groupby --mode file --engines duckdb,pandas --out out/fast
"""
import argparse
import csv
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import psutil  # noqa: E402

PY = [sys.executable] + (["-I"] if sys.flags.isolated else [])  # children run like the parent

ORDER = ["kore", "duckdb", "spark", "kore-old", "datafusion", "polars", "pandas"]
SUITE_ENGINES = {"tpch": ORDER[:-1], "groupby": ORDER}
TIMING_FIELDS = ["suite", "scale", "mode", "engine", "round", "query", "status", "run_ms", "export_ms", "peak_mb",
                 "rows", "detail"]


def rotation(engines, r):
    k = r % len(engines)
    return engines[k:] + engines[:k]


def append(path, fields, row):
    new = not os.path.exists(path)
    with open(path, "a", newline="", encoding="utf-8") as f:
        w = csv.DictWriter(f, fields, restval="")
        if new:
            w.writeheader()
        w.writerow(row)


def read_csv(path):
    csv.field_size_limit(10 ** 7)
    if not os.path.exists(path):
        return []
    with open(path, newline="", encoding="utf-8") as f:
        return list(csv.DictReader(f))


def cpu_model():
    try:
        with open("/proc/cpuinfo") as f:
            return next(l.split(":", 1)[1].strip() for l in f if l.startswith("model name"))
    except (OSError, StopIteration):
        return platform.processor()


def kill_tree(proc):
    try:
        for p in psutil.Process(proc.pid).children(recursive=True):
            p.kill()
    except psutil.Error:
        pass
    proc.kill()
    proc.wait()


def descendants(pid, seen):
    try:
        for p in psutil.Process(pid).children(recursive=True):
            seen[p.pid] = p
    except psutil.Error:
        pass


def reap(seen):
    """Nothing an engine started (Spark's JVM) may still run when the next engine starts."""
    _, alive = psutil.wait_procs(list(seen.values()), timeout=20)
    for p in alive:
        try:
            p.kill()
        except psutil.Error:
            pass
    psutil.wait_procs(alive, timeout=10)


def watch(proc, events, query_timeout, load_timeout, seen):
    """Wait for the worker; kill it when no event arrives in time. True if it was killed."""
    size, last = -1, time.time()
    while proc.poll() is None:
        time.sleep(0.2)
        descendants(proc.pid, seen)
        now = os.path.getsize(events) if os.path.exists(events) else 0
        if now != size:
            size, last = now, time.time()
            with open(events, encoding="utf-8", errors="replace") as f:
                ready = "ready," in f.read()
        elif time.time() - last > (query_timeout if size > 0 and ready else load_timeout):
            kill_tree(proc)
            return True
    return False


class Run:
    def __init__(self, a, data, scale, engines):
        self.a, self.data, self.scale = a, data, scale
        self.engines = engines
        rows = read_csv(os.path.join(data, "queries.csv"))
        self.queries = {r["qid"]: r for r in rows}
        self.failed = {}  # (engine, query) -> status
        self.validated = set()
        self.timings = os.path.join(a.out, "timings.csv")

    def record(self, engine, rnd, qid, status, **kw):
        if status != "ok":
            self.failed[(engine, qid)] = status
            print(f"    {engine} {qid}: {status} {kw.get('detail', '')[:160]}", flush=True)
        append(self.timings, TIMING_FIELDS, dict(suite=self.a.suite, scale=self.scale, mode=self.a.mode, engine=engine,
                                                 round=rnd, query=qid, status=status, **kw))

    def check(self, engine, qid, ev):
        """Full comparison the first time, row count afterwards."""
        from gen import read_ipc
        from validate import compare
        q = self.queries[qid]
        if int(ev["rows"]) != int(q["ref_rows"]):
            return False, f"row count {ev['rows']}, expected {q['ref_rows']}"
        if not ev["result"]:
            return True, ""
        try:
            got = read_ipc(ev["result"])
            if self.a.inject_wrong == f"{engine}:{qid}":
                got = got.slice(0, max(got.num_rows - 1, 0))
            ref = read_ipc(os.path.join(self.data, "ref", qid + ".arrow"))
            ok, why = compare(ref, got, [int(k) for k in q["order_keys"].split()], pandas_nulls=engine == "pandas")
        except Exception as e:  # noqa: BLE001 - a result that cannot be read or compared is not a correct answer
            ok, why = False, f"validator failed: {type(e).__name__}: {e}"[:300]
        finally:
            if os.path.exists(ev["result"]):
                os.remove(ev["result"])
        if ok:
            self.validated.add((engine, qid))
        return ok, why

    def engine_round(self, engine, rnd):
        remaining = [q for q in self.queries if (engine, q) not in self.failed]
        while remaining:
            with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
                events = os.path.join(tmp, "events.csv")
                with open(events, "w", encoding="utf-8") as f:
                    f.write("")
                env = dict(os.environ, RAYON_NUM_THREADS=str(self.a.threads), POLARS_MAX_THREADS=str(self.a.threads),
                           PYTHONUNBUFFERED="1")
                if engine in ("kore", "kore-old"):
                    old = engine == "kore-old"
                    env["KORE_LIB"] = self.a.kore_old_lib if old else self.a.kore_lib
                    env["KORE_COMMIT"] = self.a.kore_old_commit if old else self.a.kore_commit
                cmd = PY + [os.path.join(HERE, "worker.py"), "--engine", engine, "--data", self.data,
                       "--mode", self.a.mode, "--suite", self.a.suite, "--events", events, "--results", tmp,
                       "--queries", ",".join(remaining), "--threads", str(self.a.threads),
                       "--memory-gb", str(self.a.memory_gb),
                       "--validate", ",".join(q for q in remaining if (engine, q) not in self.validated)]
                errlog = os.path.join(tmp, "stderr.txt")
                with open(errlog, "w") as err:
                    proc = subprocess.Popen(cmd, env=env, cwd=tmp, stdout=err, stderr=err)
                    seen = {}
                    killed = watch(proc, events, self.a.query_timeout, self.a.load_timeout, seen)
                    reap(seen)
                from worker import FIELDS
                with open(events, newline="", encoding="utf-8") as f:
                    evs = list(csv.DictReader(f, FIELDS))
                with open(errlog, encoding="utf-8", errors="replace") as f:
                    tail = " ".join(f.read()[-600:].split())
                how = "timeout" if killed else "error"
                why = "no progress within the limit" if killed else f"process exited with code {proc.returncode}: {tail}"
                begun, done, ready = None, set(), False
                for ev in evs:
                    kind, qid = ev["kind"], ev["qid"]
                    if kind == "ready":
                        ready = True
                        append(os.path.join(self.a.out, "startup.csv"),
                               ["suite", "scale", "mode", "engine", "round", "startup_ms", "load_ms", "version"],
                               dict(suite=self.a.suite, scale=self.scale, mode=self.a.mode, engine=engine, round=rnd,
                                    startup_ms=ev["run_ms"], load_ms=ev["export_ms"], version=ev["detail"]))
                    elif kind == "failed":
                        why = ev["detail"]
                    elif kind == "begin":
                        begun = qid
                    elif kind == "rewrite":
                        if rnd == 0:
                            append(os.path.join(self.a.out, "rewrites.csv"), ["suite", "mode", "engine", "query", "detail"],
                                   dict(suite=self.a.suite, mode=self.a.mode, engine=engine, query=qid,
                                        detail=ev["detail"]))
                    elif kind == "done":
                        done.add(qid)
                        status, detail = ev["status"], ev["detail"]
                        if status == "ok":
                            ok, reason = self.check(engine, qid, ev)
                            if not ok:
                                status, detail = "wrong", reason
                        self.record(engine, rnd, qid, status, run_ms=ev["run_ms"], export_ms=ev["export_ms"],
                                    peak_mb=ev["peak_mb"], rows=ev["rows"], detail=detail)
                if not ready:  # could not start or load: nothing of this engine can run
                    for qid in remaining:
                        self.record(engine, rnd, qid, how, detail="during start-up or load: " + why)
                    return
                if begun and begun not in done:
                    self.record(engine, rnd, begun, how, detail=why)
                    done.add(begun)
                left = [q for q in remaining if q not in done]
                if len(left) == len(remaining):
                    for qid in left:
                        self.record(engine, rnd, qid, "error", detail=why)
                    return
                remaining = left

    def go(self):
        rounds = 1 if self.a.fast else max(5, len(self.engines))
        start, last = time.time(), 0.0
        for rnd in range(rounds):
            if rnd >= 5 and time.time() - start + last > self.a.budget_min * 60:
                print(f"time budget reached after {rnd} rounds", flush=True)
                break
            t = time.time()
            for engine in rotation(self.engines, rnd):
                print(f"[{self.a.suite} {self.a.mode} {self.scale}] round {rnd + 1}/{rounds}: {engine}", flush=True)
                self.engine_round(engine, rnd)
            last = time.time() - t


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--suite", required=True, choices=sorted(SUITE_ENGINES))
    ap.add_argument("--mode", required=True, choices=["memory", "file"])
    ap.add_argument("--out", required=True)
    ap.add_argument("--data", default="", help="data directory (default: <out>/../data)")
    ap.add_argument("--engines", default="")
    ap.add_argument("--kore-lib", default="")
    ap.add_argument("--kore-old-lib", default="")
    ap.add_argument("--kore-commit", default="25d0a870")
    ap.add_argument("--kore-old-commit", default="ab0964f4")
    ap.add_argument("--fast", action="store_true")
    ap.add_argument("--query-timeout", type=int, default=300)
    ap.add_argument("--load-timeout", type=int, default=1800)
    ap.add_argument("--budget-min", type=int, default=300)
    ap.add_argument("--inject-wrong", default="", help="self-test: drop a row of engine:query before validating")
    ap.add_argument("--require-ok", action="store_true",
                    help="self-test: fail if an engine other than KORE answers no query correctly")
    a = ap.parse_args()
    a.out = os.path.abspath(a.out)
    os.makedirs(a.out, exist_ok=True)
    data_root = os.path.abspath(a.data or os.path.join(a.out, "..", "data"))
    a.threads = len(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else os.cpu_count()
    ram = psutil.virtual_memory().total / 2 ** 30
    disk = shutil.disk_usage(a.out).free / 1e9
    a.memory_gb = max(1, int(ram * 0.6))

    engines = a.engines.split(",") if a.engines else list(SUITE_ENGINES[a.suite])
    for name, attr in (("kore", "kore_lib"), ("kore-old", "kore_old_lib")):
        path = getattr(a, attr)
        setattr(a, attr, os.path.abspath(path) if path else "")
        if name in engines and not os.path.exists(getattr(a, attr)):
            if name == "kore" and a.engines:
                ap.error("--kore-lib is required to run kore")
            if name == "kore" and not a.fast:
                ap.error("--kore-lib is required (KORE must not be silently left out)")
            engines.remove(name)
            print(f"{name} not run: no library", flush=True)

    meta = os.path.join(a.out, "meta.csv")

    def note(key, value):
        append(meta, ["suite", "mode", "key", "value"], dict(suite=a.suite, mode=a.mode, key=key, value=value))
        print(f"{key}: {value}", flush=True)

    note("cpu", cpu_model())
    note("threads", a.threads)
    note("ram_gib", f"{ram:.1f}")
    note("free_disk_gb", f"{disk:.0f}")
    note("platform", platform.platform())
    note("python", platform.python_version())
    note("engines", " ".join(engines))
    if "kore-old" not in engines:
        note("kore-old", "not run (library not built or not given)")

    if a.suite == "tpch":
        scales = [0.01] if a.fast else [1]
        if not a.fast:
            if ram >= 60 and disk >= 40:
                scales.append(10)
            else:
                note("SF 10", f"not run: needs 60 GiB RAM and 40 GB free disk, this machine has {ram:.0f} GiB and {disk:.0f} GB")
    else:
        scales = [10_000 if a.fast else (10_000_000 if ram >= 14 else 1_000_000)]
        note("rows", f"{scales[0]:,}" + ("" if scales[0] == 10_000_000 else " (10 million needs 14 GiB RAM)"))

    for scale in scales:
        label = f"SF {scale}" if a.suite == "tpch" else f"{scale:,} rows"
        data = os.path.join(data_root, f"{a.suite}-{scale}")
        if not os.path.exists(os.path.join(data, "info.csv")):  # info.csv is written last
            cmd = PY + [os.path.join(HERE, "gen.py"), "--suite", a.suite, "--out", data]
            cmd += ["--fast"] if a.fast else (["--sf", str(scale)] if a.suite == "tpch" else ["--rows", str(scale)])
            subprocess.run(cmd, check=True)
        for r in read_csv(os.path.join(data, "info.csv")):
            note(f"data ({label})", r["value"])
        for r in read_csv(os.path.join(data, "checks.csv")):
            append(os.path.join(a.out, "checks.csv"), ["suite", "scale", "mode", "qid", "result", "detail"],
                   dict(suite=a.suite, scale=label, mode=a.mode, **r))
        Run(a, data, label, engines).go()

    import report
    text = report.render([a.out])
    with open(os.path.join(a.out, "report.md"), "w", encoding="utf-8") as f:
        f.write(text)
    if a.require_ok:
        ok = {r["engine"] for r in read_csv(os.path.join(a.out, "timings.csv")) if r["status"] == "ok"}
        for row in read_csv(os.path.join(a.out, "timings.csv")):  # KORE never gates the benchmark: it may lose
            if row["engine"].startswith("kore") and row["status"] != "ok":
                print(f"{row['engine']} {row['query']} {row['status']}: {row['detail'][:300]}")
        missing = [e for e in engines if e not in ok and not e.startswith("kore")]
        if missing:
            for r in read_csv(os.path.join(a.out, "timings.csv")):
                if r["engine"] in missing:
                    print(f"{r['engine']} {r['query']} {r['status']}: {r['detail'][:200]}")
            sys.exit(f"no correct answer at all from: {', '.join(missing)}")


if __name__ == "__main__":
    main()
