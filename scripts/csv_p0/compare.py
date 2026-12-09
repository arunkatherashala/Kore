"""Compare the KORE dump of a CSV load against DuckDB (first) and pandas (second).

usage: python -I compare.py SOURCE.csv DUMP.csv
"""
import sys, math, warnings, io
import pandas as pd
import duckdb

src, dump = sys.argv[1], sys.argv[2]

# KORE dump: line 1 names, line 2 types, then rows (NULL = empty unquoted).
with open(dump, encoding="utf-8", newline="") as f:
    f.readline(); kinds = f.readline().strip().split(",")
k = pd.read_csv(dump, dtype=str, keep_default_na=False, na_values=[""], skiprows=[1])
print(f"kore rows={len(k)} cols={len(k.columns)}")

# DuckDB: malformed rows via reject_errors; values via null_padding (pads short rows like KORE).
con = duckdb.connect()
con.execute(f"create table rej as select * from read_csv('{src}', header=true, all_varchar=true, store_rejects=true)")
duck_kept = con.execute("select count(*) from rej").fetchone()[0]
duck_rejects = con.execute("select count(*) from reject_errors").fetchone()[0]
duck_err_kinds = con.execute("select error_type, count(*) from reject_errors group by 1").fetchall()
print(f"duckdb default: kept={duck_kept} reject_errors={duck_rejects} kinds={duck_err_kinds}")
d = con.execute(f"select * from read_csv('{src}', header=true, all_varchar=true, null_padding=true, parallel=false)").df()
print(f"duckdb null_padding: rows={len(d)}")

# pandas: short rows are padded with NaN by the C parser (not reported); long rows go to on_bad_lines.
with warnings.catch_warnings(record=True) as w:
    warnings.simplefilter("always")
    p = pd.read_csv(src, dtype=str, keep_default_na=False, na_values=[""], on_bad_lines="warn")
    pandas_bad = sum(1 for x in w if "Skipping line" in str(x.message) or "Expected" in str(x.message))
print(f"pandas rows={len(p)} on_bad_lines warnings (long rows skipped)={pandas_bad}")


def compare(ref, name):
    bad_total = 0
    for ci, col in enumerate(k.columns):
        kind = kinds[ci]
        r = ref[col] if col in ref.columns else ref.iloc[:, ci]
        kv = k[col]
        if len(r) != len(kv):
            print(f"  {name} {col}: row count {len(r)} vs {len(kv)}"); bad_total += 1; continue
        rn, kn = r.isna().to_numpy(), kv.isna().to_numpy()
        null_mis = int((rn != kn).sum())
        rr, kk = r[~rn].tolist(), kv[~kn].tolist()
        val_mis = 0
        extra = ""
        if null_mis == 0:
            if kind == "Int64":
                val_mis = sum(int(a) != int(b) for a, b in zip(rr, kk))
            elif kind == "Float64":
                val_mis = sum(float(a) != float(b) for a, b in zip(rr, kk))
                sr, sk = math.fsum(float(a) for a in rr), math.fsum(float(b) for b in kk)
                rel = abs(sr - sk) / max(abs(sr), 1e-300)
                extra = f" sum_rel_diff={rel:.2e}" + (" OK" if rel <= 1e-6 else " FAIL")
                if rel > 1e-6: val_mis += 1
            elif kind == "Bool":
                m = {"true": True, "t": True, "yes": True, "1": True, "false": False, "f": False, "no": False, "0": False}
                val_mis = sum(m[a.lower()] != (b == "true") for a, b in zip(rr, kk))
            else:
                val_mis = sum(a != b for a, b in zip(rr, kk))
        ok = null_mis == 0 and val_mis == 0
        bad_total += 0 if ok else 1
        print(f"  {name} {col:12s} {kind:8s} nulls={int(kn.sum()):6d} null_mismatch={null_mis} value_mismatch={val_mis}{extra} {'OK' if ok else 'DIFF'}")
    print(f"{name}: {len(k.columns) - bad_total}/{len(k.columns)} columns identical")
    return bad_total


b1 = compare(d, "duckdb")
b2 = compare(p, "pandas")
# Spot checks: quoted names with commas and multi-line values.
qn = int(k["name"].fillna("").str.contains(",").sum())
ml = int(k["note"].fillna("").str.contains("\n").sum())
print(f"kore: names with commas={qn} notes with line breaks={ml} notes with quotes={int(k['note'].fillna('').str.contains(chr(34)).sum())}")
sys.exit(1 if (b1 or b2) else 0)
