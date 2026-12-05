"""D1 D3/D4: read-only check of accepted live rules on CSV files that were never fed to a run.
usage: python -I rules_eval.py <codes file> <csv dir> [inject <seed>]
Forms evaluated: notnull, neg, thr, dom and own ideas (eq/ne/nn/ng/out guards over thr/neg/sum bodies). Values are
stripped; a column is decimal (stored in cents) when a value has a '.', else integer (as the checker stores them).
Without `inject`: per rule applicable rows, breaks, share; FAKE above 1%.
With `inject <seed>`: 60 values are changed on a copy in memory (20 PRCP -> -5, 20 SNWD -> -5, 20 WDF2 -> 999, on
rows where the value is set); prints how many changed rows some rule flags, and the share of unchanged rows flagged."""
import csv
import glob
import os
import random
import sys


def load(d):
    rows = []
    for p in sorted(glob.glob(os.path.join(d, "*.csv"))):
        rows.extend({k: (v or "").strip() for k, v in r.items()} for r in csv.DictReader(open(p, newline="")))
    return rows


def units(v, dec):
    if v is None or v == "":
        return None
    try:
        return round(float(v) * 100) if dec else int(float(v))
    except ValueError:
        return None


def cat(v, dec):
    if v in (None, ""):
        return None
    return v if dec else str(units(v, False)) if units(v, False) is not None else v


def body(b, r, dec):
    k = b[0]
    if k == "notnull":
        return True, r.get(b[1], "") == ""
    if k == "neg":
        x = units(r.get(b[1]), dec[b[1]])
        return (False, False) if x is None else (True, x < 0)
    if k == "thr":
        x = units(r.get(b[1]), dec[b[1]])
        return (False, False) if x is None else (True, x > int(b[2]))
    if k == "dom":
        v = cat(r.get(b[1]), dec[b[1]])
        return (False, False) if v is None else (True, v not in b[2].split(";"))
    if k == "sum":
        y = units(r.get(b[1]), dec[b[1]])
        if y is None:
            return False, False
        s = sum(units(r.get(c), dec[c]) or 0 for c in b[2].split(";"))
        return True, abs(y - s) > 1
    raise ValueError(k)


def guard(g, r, dec):
    p = g.split(":")
    if p[0] in ("eq", "ne", "out"):
        v = cat(r.get(p[1]), dec[p[1]])
        if p[0] == "eq":
            return v == p[2]
        if p[0] == "ne":
            return v != p[2]
        return v is None or v not in p[2].split(";")
    x = units(r.get(p[1]), dec[p[1]])
    return (x is None or x >= 0) if p[0] == "nn" else (x is not None and x < 0)


def rule(code):
    if code.startswith("idea|"):
        _, g, b = code.split("|", 2)
        return g, b.split("~")
    return None, code.split("|")


def flags(code, r, dec):
    g, b = rule(code)
    if b[0] not in ("notnull", "neg", "thr", "dom", "sum"):
        return None
    if g is not None and not guard(g, r, dec):
        return False, False
    return body(b, r, dec)


def main():
    codes = [l.strip() for l in open(sys.argv[1]) if l.strip()]
    rows = load(sys.argv[2])
    cols = rows[0].keys()
    dec = {c: any("." in r.get(c, "") for r in rows) for c in cols}
    if len(sys.argv) > 3 and sys.argv[3] == "inject":
        rnd = random.Random(int(sys.argv[4]))
        changed = {}
        for col, val in (("PRCP", "-5"), ("SNWD", "-5"), ("WDF2", "999")):
            idx = [i for i, r in enumerate(rows) if r.get(col, "") != "" and i not in changed]
            for i in rnd.sample(idx, min(20, len(idx))):
                changed[i] = col
                rows[i] = dict(rows[i])
                rows[i][col] = val
        hit = {"PRCP": 0, "SNWD": 0, "WDF2": 0}
        n = {"PRCP": 0, "SNWD": 0, "WDF2": 0}
        other = other_flag = 0
        for i, r in enumerate(rows):
            f = any((flags(c, r, dec) or (False, False))[1] for c in codes)
            if i in changed:
                n[changed[i]] += 1
                hit[changed[i]] += f
            else:
                other += 1
                other_flag += f
        tot = sum(hit.values())
        print(f"held-out rows {len(rows)}; changed {len(changed)}: flagged {tot} ({tot / len(changed):.0%}); " + ", ".join(f"{k} {hit[k]}/{n[k]}" for k in hit))
        print(f"unchanged rows flagged by some rule: {other_flag} of {other} ({other_flag / other:.2%})")
        return
    print(f"held-out rows {len(rows)}")
    fakes = skipped = 0
    for code in codes:
        n = v = 0
        known = True
        for r in rows:
            x = flags(code, r, dec)
            if x is None:
                known = False
                break
            n += x[0]
            v += x[1]
        if not known:
            skipped += 1
            print(f"skip {code}: form not evaluated by this script")
            continue
        share = v / n if n else 0.0
        fake = n > 0 and share > 0.01
        fakes += fake
        print(f"{'FAKE' if fake else 'ok  '} {code}: applicable {n}, breaks {v} ({share:.2%})")
    print(f"rules {len(codes)}, evaluated {len(codes) - skipped}, fake {fakes}")


main()
