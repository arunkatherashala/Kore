"""EXPERTS_V3 corpus verification (docs/EXPERTS_V3.md).

Reads DIR/pairs.tsv (split, schema, qid, dialect, prompt, sql, kore_rows) written by the kore-self runner
`experts_build_corpus`, runs every SQL variant in DuckDB on DIR/tables/<schema>/*.csv and keeps a pair only when
the DuckDB result equals the KORE result. kore/duckdb/postgres/snowflake run as written (label exec); spark/tsql run
after a mechanical normalization (label norm). Writes DIR/verified.tsv, DIR/train.txt, DIR/dev.txt, DIR/stats.txt.
Usage: python -I verify_duckdb.py DIR
"""
import collections, datetime, decimal, os, random, re, sys

import duckdb

DIR = sys.argv[1]


def norm(sql, d):
    if d == "spark":
        sql = sql.replace("`", '"')
        sql = re.sub(r"to_date\('([^']*)'\)", r"DATE '\1'", sql)
        return sql, "norm"
    if d == "tsql":
        sql = re.sub(r"\[(\w+)\]", r'"\1"', sql)
        m = re.match(r"SELECT TOP (\d+) (.*)$", sql)
        if m:
            sql = "SELECT " + m.group(2) + " LIMIT " + m.group(1)
        return sql, "norm"
    return sql, "exec"


def cell(x):
    if x is None:
        return "NULL"
    if isinstance(x, bool):
        return str(x).lower()
    if isinstance(x, (int, float, decimal.Decimal)):
        return "%.3f" % float(x)
    if isinstance(x, (datetime.date, datetime.datetime)):
        return x.isoformat()
    s = str(x)
    try:
        return "%.3f" % float(s)
    except ValueError:
        return s


def canon(rows):
    return ";".join(sorted("|".join(cell(c) for c in r) for r in rows))


cons = {}


def con(sid):
    if sid not in cons:
        for old in list(cons):  # pairs come grouped by schema: keep one connection open
            cons.pop(old).close()
        c = duckdb.connect()
        td = os.path.join(DIR, "tables", sid)
        for f in sorted(os.listdir(td)):
            c.execute("CREATE TABLE %s AS SELECT * FROM read_csv_auto(?, header=true)" % f[:-4], [os.path.join(td, f)])
        cons[sid] = c
    return cons[sid]


stats = collections.Counter()
fails = collections.Counter()
ok_by_q = collections.defaultdict(dict)
out = open(os.path.join(DIR, "verified.tsv"), "w", encoding="utf-8", newline="\n")
with open(os.path.join(DIR, "pairs.tsv"), encoding="utf-8") as f:
    for line in f:
        split, sid, qid, d, prompt, sql, krows = line.rstrip("\n").split("\t")
        q, label = norm(sql, d)
        try:
            got = canon(con(sid).execute(q).fetchall())
        except Exception as e:  # noqa: BLE001
            fails[(d, "error")] += 1
            continue
        if got != krows:
            fails[(d, "mismatch")] += 1
            continue
        stats[(split, d)] += 1
        out.write("\t".join([split, sid, qid, d, label, prompt, sql]) + "\n")
        ok_by_q[(split, sid, qid)][d] = prompt + " " + sql
out.close()

rnd = random.Random(1234)
others = ["duckdb", "postgres", "spark", "snowflake", "tsql"]
mix = collections.Counter()
with open(os.path.join(DIR, "train.txt"), "w", encoding="utf-8", newline="\n") as tr, open(os.path.join(DIR, "dev.txt"), "w", encoding="utf-8", newline="\n") as dv:
    keys = sorted(ok_by_q)
    rnd.shuffle(keys)
    for k in keys:
        v = ok_by_q[k]
        if k[0] == "train":
            if "kore" in v:
                tr.write(v["kore"] + "\n")
                mix["kore"] += 1
            o = [d for d in others if d in v]
            if o:
                d = rnd.choice(o)
                tr.write(v[d] + "\n")
                mix[d] += 1
        elif k[0] == "dev" and "kore" in v:
            dv.write(v["kore"] + "\n")

with open(os.path.join(DIR, "stats.txt"), "w", encoding="utf-8") as s:
    for k in sorted(stats):
        s.write("verified %s %s %d\n" % (k[0], k[1], stats[k]))
    for k in sorted(fails):
        s.write("dropped %s %s %d\n" % (k[0], k[1], fails[k]))
    for k in sorted(mix):
        s.write("train_mix %s %d\n" % (k, mix[k]))
print(open(os.path.join(DIR, "stats.txt"), encoding="utf-8").read())
