"""Compare two query-speed dump dirs (KORE vs DuckDB).

usage: python -I compare.py KORE_DIR DUCK_DIR
Text, bool and int values must be equal; floats within 1e-6 relative (abs 1e-9 near 0).
Every file's ORDER BY is total (it ends in the full group key, no ties), so row
order is compared too. An int on one side and a float on the other is a type
difference and is reported.
"""
NUL = chr(92) + "N"
import math, os, sys

a_dir, b_dir = sys.argv[1], sys.argv[2]


def load(p):
    with open(p, encoding="utf-8") as f:
        lines = f.read().split("\n")
    head = lines[0].split("\t")
    return [h.rsplit(":", 1) for h in head], [l.split("\t") for l in lines[1:] if l != ""]


def eq(x, y, tx, ty):
    if x == NUL or y == NUL: return x == y
    if "float" in (tx, ty):
        fx, fy = float(x), float(y)
        return math.isclose(fx, fy, rel_tol=1e-6, abs_tol=1e-9)
    return x == y


bad = 0
for name in sorted(os.listdir(a_dir)):
    if not name.endswith(".tsv"): continue
    pb = os.path.join(b_dir, name)
    if not os.path.exists(pb): print(f"{name}: missing in {b_dir}"); bad += 1; continue
    (ha, ra), (hb, rb) = load(os.path.join(a_dir, name)), load(pb)
    msgs = []
    if len(ha) != len(hb): msgs.append(f"columns {len(ha)} vs {len(hb)}")
    types = [(x[1], y[1]) for x, y in zip(ha, hb)]
    tdiff = [f"{x[0]} {x[1]}/{y[1]}" for x, y in zip(ha, hb) if x[1] != y[1]]
    if name.startswith("dim_"):  # dimension tables have no ORDER BY: compare as sorted sets
        ra, rb = sorted(ra), sorted(rb)
    if len(ra) != len(rb): msgs.append(f"rows {len(ra)} vs {len(rb)}")
    nd = 0
    for i, (x, y) in enumerate(zip(ra, rb)):
        for j, (tx, ty) in enumerate(types):
            if not eq(x[j], y[j], tx, ty):
                nd += 1
                if nd <= 5: msgs.append(f"row {i} col {ha[j][0]}: {x[j]!r} vs {y[j]!r}")
    if nd: msgs.append(f"{nd} differing cells")
    status = "EQUAL" if not msgs else "DIFF"
    if msgs: bad += 1
    print(f"{name}: {status} rows={len(ra)}" + (f" type-diff[{', '.join(tdiff)}]" if tdiff else "") + ("".join("\n   " + m for m in msgs)))
print("ALL EQUAL" if bad == 0 else f"{bad} file(s) differ")
sys.exit(1 if bad else 0)
