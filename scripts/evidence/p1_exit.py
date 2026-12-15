"""P1 exit test (docs/DIRECTION.md): record evidence for workload 12 + TPC-H 22, then replay every record in a fresh
process from the record alone and compare result hashes.

    python -I scripts/evidence/p1_exit.py --target TARGET_DIR --workload DIR --tpch DIR --out EVIDENCE_DIR

Records are written as .kore tables (one per query) under --out; nothing else is written.
"""
import argparse
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))


def session(target):
    os.environ["KORE_LIB"] = os.path.join(target, "release", "kore_ffi.dll" if os.name == "nt" else "libkore_ffi.so")
    sys.path.insert(0, os.path.join(ROOT, "kore-ffi", "bindings", "python"))
    import kore  # noqa: E402
    return kore.KoreSession()


def record(a):
    os.makedirs(a.out, exist_ok=True)
    errors = 0
    # workload 12 (same loading as scripts/workload/run.py, kore worker)
    sys.path.insert(0, os.path.join(ROOT, "scripts", "workload"))
    import run as wl  # noqa: E402
    from queries import SCAN_COLS, params, q1_where, q2_where, queries  # noqa: E402
    s = session(a.target)
    for tb in wl.TABLES:
        s.load_parquet_prefix(tb, os.path.join(a.workload, tb))
    qs = queries(a.workload)
    acct1, accts2 = params(a.workload)
    dv = os.path.join(a.workload, "daily_values")
    scans = {"Q1": q1_where(acct1), "Q2": q2_where(accts2)}
    s.query("SET evidence = on")
    for q in qs:
        sql = qs[q]
        if q in scans:
            s.load_parquet_prefix("dv_files", dv, columns=SCAN_COLS, where=scans[q], hive_partitions=True)
            sql = "SELECT account_id, value_date, market_value, net_flow FROM dv_files"
        try:
            s.query_num_rows(sql)
            s.save_evidence(os.path.join(a.out, f"workload_{q}.kore"))
        except Exception as e:  # noqa: BLE001
            errors += 1
            print(f"record error workload {q}: {str(e)[:200]}")
    # TPC-H 22 (CSV, as benchmarks/tpch_honest/run_engines.py)
    sys.path.insert(0, os.path.join(ROOT, "benchmarks", "tpch_honest"))
    del sys.modules["queries"]
    from queries import queries as tq  # noqa: E402
    t = session(a.target)
    for tb in ["region", "nation", "supplier", "part", "partsupp", "customer", "orders", "lineitem"]:
        t.load_csv(tb, os.path.join(a.tpch, f"{tb}.csv"))
    t.query("SET evidence = on")
    for q, sql in tq(a.sf).items():
        try:
            t.query_num_rows(sql)
            t.save_evidence(os.path.join(a.out, f"tpch_{q}.kore"))
        except Exception as e:  # noqa: BLE001
            errors += 1
            print(f"record error tpch {q}: {str(e)[:200]}")
    print(f"recorded {len(os.listdir(a.out))} records, {errors} errors")


def replay(a):
    s = session(a.target)
    same = diff = err = 0
    for f in sorted(os.listdir(a.out)):
        if not f.endswith(".kore"):
            continue
        try:
            r = s.replay_evidence(os.path.join(a.out, f))
            if r["same"]:
                same += 1
            else:
                diff += 1
                print(f"DIFF {f}: {r}")
        except Exception as e:  # noqa: BLE001
            err += 1
            print(f"REPLAY ERROR {f}: {str(e)[:200]}")
    print(f"replayed: same={same} diff={diff} error={err}")
    return 0 if diff == 0 and err == 0 else 1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--target", required=True)
    ap.add_argument("--workload", required=True)
    ap.add_argument("--tpch", required=True)
    ap.add_argument("--sf", type=float, default=0.01)
    ap.add_argument("--out", required=True)
    ap.add_argument("--phase", default="all", choices=["all", "record", "replay"])
    a = ap.parse_args()
    if a.phase == "record":
        return record(a)
    if a.phase == "replay":
        return replay(a)
    base = [sys.executable, "-I", os.path.abspath(__file__), "--target", a.target, "--workload", a.workload,
            "--tpch", a.tpch, "--sf", str(a.sf), "--out", a.out]
    subprocess.run(base + ["--phase", "record"], check=True)
    return subprocess.run(base + ["--phase", "replay"]).returncode  # a fresh process: the records alone


if __name__ == "__main__":
    sys.exit(main())
