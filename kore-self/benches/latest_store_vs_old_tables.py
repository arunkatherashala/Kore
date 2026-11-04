"""Tables for docs/latest_store_vs_old.md.

Usage: python -I latest_store_vs_old_tables.py RESDIR PREFIX N [N ...]

Variants (see run_latest_store_vs_old.sh): o1, o3 = OLD kore-store with log format 1 / 3;
l1, l3 = LATEST kore-store (fileformat) with log format 1 / 3.
Cell of the first table: median over rounds of the per-process median, [min-max] over rounds.
Paired table: per round, ratio of two variants that ran back to back in that round; median [min-max].
Ratios < 1 mean the numerator is faster / smaller, except rows marked "(rate)" where > 1 is faster.
"""
import glob
import json
import statistics
import sys

res, prefix, sizes = sys.argv[1], sys.argv[2], [int(x) for x in sys.argv[3:]]
VARS = ["o1", "o3", "l1", "l3"]
NAMES = {"o1": "OLD store, fmt 1", "o3": "OLD store, fmt 3", "l1": "LATEST store, fmt 1", "l3": "LATEST store, fmt 3"}

MB = ("MB", lambda x: f"{x / 1e6:.3f} MB")
BPE = ("B/ev", lambda x: f"{x:.1f}")
RATE = ("/s", lambda x: f"{x:,.0f}/s")


def t_fmt(x):
    if x >= 1:
        return f"{x:.2f} s"
    if x >= 1e-3:
        return f"{x * 1e3:.2f} ms"
    return f"{x * 1e6:.1f} us"


TIME = ("s", t_fmt)
MS = ("ms", lambda x: f"{x:.2f} ms")


def get(d, path):
    for p in path:
        if not isinstance(d, dict) or p not in d:
            return None
        d = d[p]
    return d


def asof_mid(d, key="open_at_s"):
    a = d.get("asof") or {}
    if not a:
        return None
    keys = sorted(a, key=int)
    return a[keys[len(keys) // 2]][key]["median"]


METRICS = [
    ("total size on disk", lambda d: d.get("size_bytes"), MB),
    ("bytes / event (total)", lambda d: d["size_bytes"] / d["n"], BPE),
    ("  events dir", lambda d: get(d, ["size_by_table", "events"]), MB),
    ("  revisions dir", lambda d: get(d, ["size_by_table", "revisions"]), MB),
    ("  revision_causes dir", lambda d: get(d, ["size_by_table", "revision_causes"]), MB),
    ("  MANIFEST", lambda d: get(d, ["size_by_table", "MANIFEST"]), MB),
    ("bulk build (rate), batches of 1000", lambda d: get(d, ["build_b1000_events_per_s", "median"]), RATE),
    ("re-ingest same events (no-op)", lambda d: get(d, ["reingest_events", "seconds"]), TIME),
    ("commit: append 1 event/commit, per commit", lambda d: get(d, ["append", "b1_ms_per_commit", "median"]), MS),
    ("commit: append 1000-event batch", lambda d: get(d, ["append", "b1000_ms_per_batch", "median"]), MS),
    ("open()", lambda d: get(d, ["open_s", "median"]), TIME),
    ("open() + decode latest snapshot", lambda d: get(d, ["open_plus_latest_snapshot_s", "median"]), TIME),
    ("verify()", lambda d: get(d, ["verify_s", "median"]), TIME),
    ("open_at(mid version)", lambda d: asof_mid(d), TIME),
    ("get_event(id), per op", lambda d: get(d, ["get_event_per_op_s", "median"]), TIME),
    ("lookup: SQL registered ctx, per op", lambda d: get(d, ["lookup", "sql_registered_ctx_per_op_s", "median"]), TIME),
    ("range query, SQL registered ctx", lambda d: get(d, ["range", "sql_registered_ctx_s", "median"]), TIME),
]

PAIRS = [("l1", "o1"), ("l3", "o3"), ("o3", "o1"), ("l3", "l1")]


def load(n, v, k):
    try:
        return json.load(open(f"{res}/{prefix}_{n}_{v}_r{k}.json"))
    except (OSError, ValueError):
        return None


def mm(xs, f):
    return f"{f(statistics.median(xs))} [{f(min(xs))}-{f(max(xs))}]"


def hashes(d):
    h = {}
    for k in ("fullagg", "range", "lookup"):
        h[k] = get(d, [k, "check"])
    h["range_native"] = get(d, ["range", "native_rust_check"])
    for v, a in sorted((d.get("asof") or {}).items(), key=lambda x: int(x[0])):
        h[f"asof{v}.check"] = a.get("check")
        h[f"asof{v}.snapshot_hash"] = a.get("snapshot_hash")
    return h


def main():
    for n in sizes:
        rounds = sorted({int(f.rsplit("_r", 1)[1].split(".")[0]) for f in glob.glob(f"{res}/{prefix}_{n}_o1_r*.json")})
        data = {v: {k: load(n, v, k) for k in rounds} for v in VARS}
        ok = {v: sum(1 for k in rounds if data[v][k]) for v in VARS}
        print(f"#### N={n:,}: median [min-max] over rounds of per-process medians (runs: " + ", ".join(f"{v}={ok[v]}" for v in VARS) + ")\n")
        print("| metric | " + " | ".join(NAMES[v] for v in VARS) + " |")
        print("|---|" + "---|" * len(VARS))
        for name, fn, (_, f) in METRICS:
            cells = []
            for v in VARS:
                xs = [fn(data[v][k]) for k in rounds if data[v][k]]
                xs = [x for x in xs if x is not None]
                cells.append(mm(xs, f) if xs else "n/a")
            print(f"| {name} | " + " | ".join(cells) + " |")
        print()
        print(f"#### N={n:,}: paired ratios, same round (median [min-max])\n")
        print("| metric | " + " | ".join(f"{a}/{b}" for a, b in PAIRS) + " |")
        print("|---|" + "---|" * len(PAIRS))
        for name, fn, _ in METRICS:
            cells = []
            for a, b in PAIRS:
                rs = []
                for k in rounds:
                    da, db = data[a][k], data[b][k]
                    if not da or not db:
                        continue
                    x, y = fn(db), fn(da)
                    if x and y:
                        rs.append(y / x)
                cells.append(f"{statistics.median(rs):.2f} [{min(rs):.2f}-{max(rs):.2f}]" if rs else "n/a")
            print(f"| {name} | " + " | ".join(cells) + " |")
        print()
        # correctness facts
        # Query results (checks) must be equal across all four variants. The as-of snapshot_hash is a
        # log-structure hash that differs between log formats by design, so it is compared only
        # between the two stores with the same log format.
        def compare(group, keep):
            ref, mism = None, []
            for v in group:
                for k in rounds:
                    d = data[v][k]
                    if not d:
                        continue
                    h = {x: y for x, y in hashes(d).items() if keep(x)}
                    if ref is None:
                        ref = h
                    elif h != ref:
                        mism.append((v, k, sorted(x for x in h if h[x] != ref.get(x))))
            return ref, mism
        ref, mism = compare(VARS, lambda x: not x.endswith("snapshot_hash"))
        if ref is not None:
            print(f"Query result hashes ({len(ref)} values: fullagg, range, range native, lookup, as-of query check per as-of version), all 4 variants x all rounds: "
                  + ("MATCH." if not mism else f"DIFFER: {mism}") + f" Values: {ref}\n")
        # snapshot_hash = MANIFEST entry chain hash; it covers recorded_at (wall clock of the commit),
        # so it is run-dependent. Report how many distinct values each variant had over its rounds.
        for v in VARS:
            seen = {hashes(data[v][k]).get(f"asof{x}.snapshot_hash") for k in rounds if data[v][k] for x in (data[v][k].get("asof") or {})}
            nrun = sum(1 for k in rounds if data[v][k])
            print(f"- {v}: {len(seen)} distinct as-of snapshot_hash values over {nrun} runs x {len((data[v][rounds[0]] or {}).get('asof') or {})} versions")
        print()
        print("| fact | " + " | ".join(VARS) + " |")
        print("|---|" + "---|" * len(VARS))
        facts = [
            ("re-ingest: new versions created", lambda d: get(d, ["reingest_events", "new_versions_created"])),
            ("re-ingest: size delta bytes", lambda d: get(d, ["reingest_events", "size_delta_bytes"])),
            ("re-ingest: verify ok", lambda d: get(d, ["reingest_events", "verify_ok"])),
            ("revision replay: new versions", lambda d: get(d, ["reingest_revisions_replay", "new_versions"])),
            ("file count", lambda d: d.get("file_count")),
            ("append: verify after", lambda d: get(d, ["append", "verify_after"])),
            ("tamper trials", lambda d: get(d, ["tamper", "trials"])),
            ("tamper detected by verify()", lambda d: get(d, ["tamper", "detected_by_check"])),
            ("tamper detected only by open()", lambda d: get(d, ["tamper", "detected_only_by_open"])),
            ("tamper silent data change", lambda d: get(d, ["tamper", "silent_data_change"])),
            ("tamper harmless", lambda d: get(d, ["tamper", "harmless_no_change"])),
            ("size_bytes distinct values", None),
        ]
        for name, fn in facts:
            cells = []
            for v in VARS:
                ds = [data[v][k] for k in rounds if data[v][k]]
                if fn is None:
                    vals = sorted({d["size_bytes"] for d in ds})
                    cells.append(", ".join(f"{x:,}" for x in vals))
                else:
                    vals = [fn(d) for d in ds]
                    cells.append(" / ".join(str(x) for x in vals) if len(set(map(str, vals))) > 1 else str(vals[0]) if vals else "n/a")
            print(f"| {name} | " + " | ".join(cells) + " |")
        print()


main()
