"""One engine, one round, in its own process. Appends events to a CSV that run.py watches."""
import argparse
import csv
import gc
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

FIELDS = ["kind", "qid", "status", "run_ms", "export_ms", "peak_mb", "rows", "result", "detail"]
EXPORT_EVERY_ROUND_MAX_ROWS = 1_000_000
# failures after which the process is not trustworthy: record them and start a fresh one
FATAL = ("outofmemory", "memoryerror", "panicexception", "py4jnetworkerror", "connection refused", "cannot allocate")


def pids():
    import psutil
    me = psutil.Process()
    return [me] + me.children(recursive=True)


def reset_peak():
    for p in pids():
        try:
            with open(f"/proc/{p.pid}/clear_refs", "w") as f:
                f.write("5")
        except OSError:
            pass


def peak_mb():
    """Sum of the peak resident sizes of the process tree since reset_peak (current size where not on Linux)."""
    total = 0.0
    for p in pids():
        try:
            with open(f"/proc/{p.pid}/status") as f:
                total += next(int(l.split()[1]) for l in f if l.startswith("VmHWM:")) / 1024
        except (OSError, StopIteration):
            try:
                total += p.memory_info().rss / 1048576
            except Exception:  # noqa: BLE001 - the process ended
                pass
    return total


def message(e):
    return " ".join(f"{type(e).__name__}: {e}".split())[:400]


def main():
    ap = argparse.ArgumentParser()
    for name in ("engine", "data", "mode", "suite", "events", "results", "queries"):
        ap.add_argument("--" + name, required=True)
    ap.add_argument("--validate", default="", help="queries whose full result is written for validation")
    ap.add_argument("--threads", type=int, required=True)
    ap.add_argument("--memory-gb", type=int, required=True)
    a = ap.parse_args()

    log = open(a.events, "a", newline="", encoding="utf-8")
    writer = csv.DictWriter(log, FIELDS, restval="")

    def emit(**kw):
        writer.writerow(kw)
        log.flush()

    t0 = time.perf_counter()
    import engines
    import suites
    from gen import write_ipc
    csv.field_size_limit(10 ** 7)
    with open(os.path.join(a.data, "queries.csv"), newline="", encoding="utf-8") as f:
        queries = {r["qid"]: r for r in csv.DictReader(f)}
    tables = sorted(f[:-8] for f in os.listdir(a.data) if f.endswith(".parquet"))
    try:
        eng = engines.ENGINES[a.engine](a.data, tables, a.mode, a.threads, a.suite, a.memory_gb)
        t1 = time.perf_counter()
        eng.load()
        t2 = time.perf_counter()
    except BaseException as e:  # noqa: BLE001 - a Rust panic is not an Exception
        emit(kind="failed", status="error", detail=message(e))
        sys.exit(2)
    emit(kind="ready", run_ms=f"{(t1 - t0) * 1000:.1f}", export_ms=f"{(t2 - t1) * 1000:.1f}", detail=eng.version)

    validate = set(a.validate.split(",")) - {""}
    for qid in a.queries.split(","):
        sql = queries[qid]["sql"]
        emit(kind="begin", qid=qid)
        try:
            try:
                warm = eng.run(qid, sql)
            except Exception as first:
                new, used = suites.rewrite(sql)
                if not used or any(k in message(first).lower() for k in FATAL):
                    raise
                try:
                    warm = eng.run(qid, new)
                except Exception as second:
                    raise RuntimeError(f"{message(first)} | after rewrite {'+'.join(used)}: {message(second)}") from None
                sql = new
                emit(kind="rewrite", qid=qid, detail=f"{'+'.join(used)} | original error: {message(first)}")
            del warm
            eng.cleanup()
            gc.collect()
            reset_peak()
            t = time.perf_counter()
            result = eng.run(qid, sql)
            ms = (time.perf_counter() - t) * 1000
            peak = peak_mb()
            rows = eng.rows(result)
            eng.cleanup()
            export_ms, out, table = "", "", None
            is_kore = hasattr(eng, "export")
            if is_kore and (qid in validate or rows <= EXPORT_EVERY_ROUND_MAX_ROWS):
                del result
                t = time.perf_counter()
                table = eng.export(qid, sql)
                export_ms = f"{(time.perf_counter() - t) * 1000:.3f}"
                eng.cleanup()
            if qid in validate:
                table = table if is_kore else eng.arrow(result)
                out = os.path.join(a.results, f"{qid}.arrow")
                write_ipc(table, out)
            result = table = None
            gc.collect()
            emit(kind="done", qid=qid, status="ok", run_ms=f"{ms:.3f}", export_ms=export_ms, peak_mb=f"{peak:.0f}",
                 rows=rows, result=out)
        except BaseException as e:  # noqa: BLE001
            if isinstance(e, (KeyboardInterrupt, SystemExit)):
                raise
            text = message(e)
            fatal = any(k in text.lower().replace(" ", "") or k in text.lower() for k in FATAL)
            emit(kind="done", qid=qid, status="error" if fatal else "unsupported", detail=text)
            eng.cleanup()
            if fatal:
                sys.exit(3)
    eng.close()


if __name__ == "__main__":
    main()
