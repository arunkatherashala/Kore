"""Tables for the old-vs-new kore-store comparison. Usage: python -I ff_vs_old_tables.py RESDIR
Reads res_{old,new}_{data,rdata}_{N}_r{R}.json. Each file already holds per-process medians (5 reps inside);
here we take the median and min-max ACROSS the process repetitions R, and the paired new/old ratio per R."""
import glob, json, os, re, statistics as st, sys

d = sys.argv[1]
runs = {}
for f in glob.glob(os.path.join(d, "res_*_r*.json")):
    m = re.match(r"res_(old|new)_(r?data)_(\d+)_r(\d+)\.json", os.path.basename(f))
    if m:
        v, ds, n, r = m.group(1), m.group(2), int(m.group(3)), int(m.group(4))
        runs[(ds, n, r, v)] = json.load(open(f))


def dig(o, path):
    for p in path.split("/"):
        o = o[p]
    return o


def med(o):
    return o["median"] if isinstance(o, dict) else o


METRICS = [  # (label, path, unit scale, unit, higher_is_better)
    ("on-disk size", "size_bytes", 1, "bytes", False),
    ("file count", "file_count", 1, "files", False),
    ("size: events dir", "size_by_table/events", 1, "bytes", False),
    ("size: revisions dir", "size_by_table/revisions", 1, "bytes", False),
    ("size: MANIFEST", "size_by_table/MANIFEST", 1, "bytes", False),
    ("bulk load, batch 1000", "build_b1000_events_per_s", 1, "events/s", True),
    ("open (verify all segments)", "open_s", 1e3, "ms", False),
    ("verify()", "verify_s", 1e3, "ms", False),
    ("has_event per op", "lookup/has_event_existence_only_per_op_s", 1e6, "us", False),
    ("id lookup, native scan per op", "lookup/native_scan_per_op_s", 1e6, "us", False),
    ("id lookup, SQL registered per op", "lookup/sql_registered_ctx_per_op_s", 1e6, "us", False),
    ("register_into (snapshot->SQL)", "register_into_s", 1e3, "ms", False),
    ("range agg, SQL registered", "range/sql_registered_ctx_s", 1e3, "ms", False),
    ("range agg, native loop", "range/native_rust_loop_s", 1e3, "ms", False),
    ("full agg, SQL registered", "fullagg/sql_registered_ctx_s", 1e3, "ms", False),
    ("single-event commit (b=1)", "append/b1_ms_per_commit", 1, "ms", False),
    ("1000-event commit", "append/b1000_ms_per_batch", 1, "ms", False),
]
CHECKS = ["lookup/check", "range/check", "fullagg/check", "range/native_rust_check", "fullagg/native_rust_check"]


def fmt(x):
    return f"{x:,.0f}" if abs(x) >= 1000 else (f"{x:.1f}" if abs(x) >= 10 else f"{x:.3f}")


def across(vals):
    return st.median(vals), min(vals), max(vals)


out = []
for ds in ("data", "rdata"):
    for n in sorted({k[1] for k in runs if k[0] == ds}):
        rs = sorted({k[2] for k in runs if k[0] == ds and k[1] == n and (ds, n, k[2], "old") in runs and (ds, n, k[2], "new") in runs})
        if not rs:
            continue
        out.append(f"\n### {'uniform' if ds=='data' else 'realistic'} text, N={n:,}, {len(rs)} paired process runs\n")
        out.append("| metric | unit | old median [min-max] | new median [min-max] | new/old median of paired ratios [min-max] |")
        out.append("|---|---|---|---|---|")
        for label, path, sc, unit, hib in METRICS:
            try:
                o = [med(dig(runs[(ds, n, r, "old")], path)) * sc for r in rs]
                nw = [med(dig(runs[(ds, n, r, "new")], path)) * sc for r in rs]
            except KeyError:
                continue
            ra = [b / a for a, b in zip(o, nw) if a]
            om, olo, ohi = across(o)
            nm, nlo, nhi = across(nw)
            rm, rlo, rhi = across(ra)
            out.append(f"| {label} | {unit} | {fmt(om)} [{fmt(olo)}-{fmt(ohi)}] | {fmt(nm)} [{fmt(nlo)}-{fmt(nhi)}] | {rm:.2f} [{rlo:.2f}-{rhi:.2f}] |")
        # as-of
        r0 = runs[(ds, n, rs[0], "old")]
        for v in r0["asof"]:
            for part, lab in (("open_at_s", "open_at"), ("total_s", "open_at+register+queries")):
                o = [med(runs[(ds, n, r, "old")]["asof"][v][part]) * 1e3 for r in rs]
                nw = [med(runs[(ds, n, r, "new")]["asof"][v][part]) * 1e3 for r in rs]
                ra = [b / a for a, b in zip(o, nw)]
                om, olo, ohi = across(o); nm, nlo, nhi = across(nw); rm, rlo, rhi = across(ra)
                out.append(f"| as-of v{v}: {lab} | ms | {fmt(om)} [{fmt(olo)}-{fmt(ohi)}] | {fmt(nm)} [{fmt(nlo)}-{fmt(nhi)}] | {rm:.2f} [{rlo:.2f}-{rhi:.2f}] |")
        out.append("")
        # equality of result hashes
        eq = []
        for p in CHECKS:
            vals = {str(dig(runs[(ds, n, r, v)], p)) for r in rs for v in ("old", "new")}
            eq.append(f"{p}: {'EQUAL' if len(vals)==1 else 'DIFFER '+str(vals)}")
        for v in r0["asof"]:
            vals = {runs[(ds, n, r, x)]["asof"][v]["check"] for r in rs for x in ("old", "new")}
            evs = {runs[(ds, n, r, x)]["asof"][v]["events_in_snapshot"] for r in rs for x in ("old", "new")}
            eq.append(f"asof v{v}: check {'EQUAL' if len(vals)==1 else 'DIFFER'}, events_in_snapshot {sorted(evs)}")
            sh = {x: {runs[(ds, n, r, x)]["asof"][v]["snapshot_hash"] for r in rs} for x in ("old", "new")}
            eq.append(f"asof v{v}: snapshot_hash (manifest-level) old={'/'.join(sorted(sh['old']))[:40]} new={'/'.join(sorted(sh['new']))[:40]} (differs by construction: segment bytes differ)")
        out.append("Result-hash equality, all runs old and new: " + "; ".join(eq[:5]))
        out.extend("- " + e for e in eq[5:])
        # tamper
        for v in ("old", "new"):
            t = [runs[(ds, n, r, v)].get("tamper") for r in rs]
            if t[0]:
                tot = sum(x["trials"] for x in t)
                out.append(f"- tamper {v}: trials={tot}, detected by verify={sum(x['detected_by_check'] for x in t)}, detected only by open={sum(x['detected_only_by_open'] for x in t)}, SILENT data change={sum(x['silent_data_change'] for x in t)}, harmless no change={sum(x['harmless_no_change'] for x in t)}")
                agg = {}
                for x in t:
                    for k, c in x["by_dir_and_outcome"].items():
                        agg[k] = agg.get(k, 0) + c
                out.append(f"  - by dir:outcome {dict(sorted(agg.items()))}")
        # reingest
        for v in ("old", "new"):
            ri = [runs[(ds, n, r, v)]["reingest_events"] for r in rs]
            rr = [runs[(ds, n, r, v)]["reingest_revisions_replay"] for r in rs]
            out.append(f"- re-ingest {v}: new versions created={sorted({x['new_versions_created'] for x in ri})}, event rows before/after={ri[0]['events_rows_before']}/{ri[0]['events_rows_after']}, size delta={sorted({x['size_delta_bytes'] for x in ri})}, verify_ok={all(x['verify_ok'] for x in ri)}, seconds median={fmt(st.median(x['seconds'] for x in ri))}; revisions replay new versions={sorted({x['new_versions'] for x in rr})}")
        out.append(f"- append verify_after: old={all(runs[(ds,n,r,'old')]['append']['verify_after'] for r in rs)} new={all(runs[(ds,n,r,'new')]['append']['verify_after'] for r in rs)}")
        sz_o = med(across([runs[(ds, n, r, 'old')]['size_bytes'] for r in rs])[:1][0]) if False else None
        so = st.median(runs[(ds, n, r, "old")]["size_bytes"] for r in rs)
        sn = st.median(runs[(ds, n, r, "new")]["size_bytes"] for r in rs)
        out.append(f"- bytes per event (size_bytes / N, includes revisions + MANIFEST): old {so/n:.1f}, new {sn/n:.1f}")
print("\n".join(out))
