"""Build the question sets (deterministic, seeded). Usage: rd_questions.py dev|test OUT.json"""
import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import json, os, random, re, sys
import rd_common as c, rd_gold as g

# Hand-written absent-topic distractors; each has a probe: tokens that must NOT co-occur in any single unit of docs@T1.
ABSENT_TEST = [
    ("In SCOREBOARD, what is the KORE median for Q23 of TPC-DS?", ["tpc-ds"]),
    ("What is the p99 latency of KORE on the ClickHouse benchmark?", ["clickhouse", "p99"]),
    ("In SCOREBOARD, what is the DuckDB median on an A100 GPU?", ["a100"]),
    ("What was the Snowflake credit cost of the TPC-H run?", ["snowflake", "credit"]),
    ("How many GitHub stars does the KORE repository have?", ["stars"]),
    ("What is the Postgres 16 geometric mean ratio against KORE?", ["postgres"]),
    ("Which release version of the KORE python wheel was uploaded to PyPI on 2027-01-05?", ["pypi", "2027"]),
    ("What is the SF 100 load time for KORE?", ["sf 100"]),
    ("What is the Polars median for Q9?", ["polars"]),
    ("What GPU model does KORE use in the scoreboard?", ["gpu model"]),
    ("What was the memory peak in GB for Q21 on the TPC-H run?", ["peak rss"]),
    ("What is the SQLite benchmark ratio for Q1?", ["sqlite"]),
    ("Who approved the pull request for the scoreboard change?", ["approved by"]),
    ("What is the Spark 4.0 geometric mean for the synthetic harness?", ["spark 4"]),
    ("How many Kubernetes pods does the live brain use?", ["kubernetes"]),
    ("What is the Oracle 19c ratio for Q5?", ["oracle"]),
    ("What is the cost in dollars per query for the TPC-H run?", ["dollars"]),
    ("What was the CPU temperature during the scoreboard run?", ["temperature"]),
    ("What is the Redshift median for Q3?", ["redshift"]),
    ("What is the BigQuery slot count used for the scoreboard?", ["bigquery"]),
]
ABSENT_DEV = [
    ("What is the Teradata ratio for Q4?", ["teradata"]),
    ("How many GitHub issues are open for KORE?", ["issues open"]),
    ("What is the MongoDB median for Q2?", ["mongodb"]),
    ("What was the fan speed during the run?", ["fan speed"]),
    ("What is the Vertica geometric mean ratio?", ["vertica"]),
    ("What is the Flink checkpoint interval used by KORE?", ["flink"]),
    ("Who is the on-call engineer for the live brain?", ["on-call"]),
    ("What is the Hive median for Q7?", ["hive"]),
    ("What is the ARM Graviton ratio for Q6?", ["graviton"]),
    ("What is the GPU memory used by KORE for Q9?", ["gpu memory"]),
]


def build(split, commit_gold, commit_later, seed, n_table, n_absent_key, absent):
    rnd = random.Random(seed)
    tf = g.table_facts(commit_gold)
    tl = g.table_facts(commit_later)
    def numeric(v):
        return bool(g.NUM.match(v.replace("`", "")))
    sb_keys = [k for k in tf if k[0] == "SCOREBOARD.md" and numeric(tf[k]) and k[3] in ("KORE med", "ratio", "KORE p50", "ratio p50")]
    other = sorted(k for k in tf if k[0] != "SCOREBOARD.md" and numeric(tf[k]) and k[2] and k[3] and len(k[2]) < 60)
    sample = rnd.sample(other, min(n_table, len(other)))
    qs = []
    for k in sorted(set(sb_keys)) + sorted(sample):
        doc, heading, key, header = k
        later = tl.get(k)
        status = "gone" if later is None else ("same" if later == tf[k] else "changed")
        qs.append({"id": "t%03d" % len(qs), "kind": "table", "doc": doc, "heading": heading, "key": key, "header": header,
                   "q": 'In %s, under "%s", what is the %s for %s?' % (doc[:-3], heading, header, key),
                   "gold": tf[k], "gold_later": later, "status": status})
    # absent-key distractors: key borrowed from another doc's table, verified absent from the target doc at both commits
    alltext = {}
    for cm in (commit_gold, commit_later):
        for p in c.md_files(cm):
            alltext.setdefault(os.path.basename(p), "")
            alltext[os.path.basename(p)] += c.blob(cm, p).lower()
    pool = sorted(sample)
    tries = 0
    while sum(1 for q in qs if q["kind"] == "absent_key") < n_absent_key and tries < 2000:
        tries += 1
        a, b = rnd.choice(pool), rnd.choice(pool)
        if a[0] == b[0] or b[2].lower() in alltext.get(a[0], ""):
            continue
        qs.append({"id": "t%03d" % len(qs), "kind": "absent_key", "doc": a[0], "heading": a[1], "key": b[2], "header": a[3],
                   "q": 'In %s, under "%s", what is the %s for %s?' % (a[0][:-3], a[1], a[3], b[2]), "gold": None})
    # absent-topic distractors (hand-written, mechanically verified absent)
    units = c.unitize_cached(commit_later)
    for q, probe in absent:
        if any(all(p in u["text"].lower() for p in probe) for u in units):
            continue
        qs.append({"id": "t%03d" % len(qs), "kind": "absent_topic", "q": q, "gold": None})
    # prose facts
    pg, pl = g.prose_facts(commit_gold), g.prose_facts(commit_later)
    for pid, doc, q, lre, vre in g.PROSE:
        if pid in pg:
            later = pl.get(pid)
            qs.append({"id": "t%03d" % len(qs), "kind": "prose", "pid": pid, "doc": doc, "q": q, "line_re": lre, "gold": pg[pid], "gold_later": later,
                       "status": "gone" if later is None else ("same" if later == pg[pid] else "changed")})
    return qs


if __name__ == "__main__":
    split, out = sys.argv[1], sys.argv[2]
    if split == "dev":
        qs = build("dev", c.T_DEV, c.T0, 11, 60, 30, ABSENT_DEV)
    else:
        qs = build("test", c.T0, c.T1, 1, 120, 40, ABSENT_TEST)
    json.dump(qs, open(out, "w"), indent=1)
    from collections import Counter
    print(split, len(qs), Counter(q["kind"] for q in qs), Counter(q.get("status") for q in qs))
