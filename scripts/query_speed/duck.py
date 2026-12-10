"""DuckDB side of the query-speed harness (docs/QUERY_SPEED.md).

usage: python -I duck.py SYNTH.csv QUERY_SPEED_RS [RUNS] [DUMP_DIR|-] [THREADS]
Timing: each run is `CREATE OR REPLACE TEMP TABLE __r AS <query>`, so only the query
runs inside the timer (no conversion of the result to Python). `first=` is the first run.
The SQL is read from kore-sql/examples/query_speed.rs (DIMS and QUERIES), so both
engines run the same text. The CSV is read with all_varchar=true and cast to the
types the KORE reader gives the columns (printed by the Rust harness as `types:`).
Writes DUMP_DIR/qN.tsv in the same format as the Rust harness.
"""
NUL = chr(92) + "N"
import re, sys, time
import duckdb

src, rs = sys.argv[1], sys.argv[2]
runs = int(sys.argv[3]) if len(sys.argv) > 3 else 30
dump_dir = sys.argv[4] if len(sys.argv) > 4 and sys.argv[4] != "-" else None
threads = int(sys.argv[5]) if len(sys.argv) > 5 else None

text = open(rs, encoding="utf-8").read()
pairs = re.findall(r'\("(\w+)",\s*"([^"]*)"\)', text)  # the SQL strings contain no double quotes
dims = [(n, q) for n, q in pairs if n.startswith("dim_")]
queries = [(n, q) for n, q in pairs if re.fullmatch(r"q\d+\w?", n)]
# q2n compares the text column code_x with numbers. KORE compares numerically (rows whose text is not a
# number never match); DuckDB would try to cast every code_x to INTEGER and fail on 'XO', so it gets TRY_CAST.
queries = [(n, q.replace("WHERE code_x IN", "WHERE TRY_CAST(code_x AS DOUBLE) IN") if n == "q2n" else q) for n, q in queries]

# KORE reader types on synth.csv (StrDict and Str are both text).
INT = ["id", "qty", "units", "big"]
FLOAT = ["amount", "price", "rate", "balance", "score"]
BOOL = ["flag"]

con = duckdb.connect()
if threads: con.execute(f"SET threads={threads}")
con.execute(f"""CREATE TABLE raw AS SELECT * FROM read_csv('{src}', all_varchar=true, header=true,
    null_padding=true, strict_mode=false)""")
cols = [r[0] for r in con.execute("DESCRIBE raw").fetchall()]
sel = []
for c in cols:
    if c in INT: sel.append(f"CAST({c} AS BIGINT) AS {c}")
    elif c in FLOAT: sel.append(f"CAST({c} AS DOUBLE) AS {c}")
    elif c in BOOL: sel.append(f"CAST({c} AS BOOLEAN) AS {c}")
    else: sel.append(c)
con.execute("CREATE TABLE t AS SELECT " + ", ".join(sel) + " FROM raw")
con.execute("DROP TABLE raw")
print("rows", con.execute("SELECT COUNT(*) FROM t").fetchone()[0], "duckdb", duckdb.__version__,
      "threads", con.execute("SELECT current_setting('threads')").fetchone()[0])


def tag(v):
    if isinstance(v, bool): return "bool"
    if isinstance(v, int): return "int"
    if isinstance(v, float): return "float"
    return "text"


def dump(name, sql):
    cur = con.execute(sql)
    names = [d[0] for d in cur.description]
    rows = cur.fetchall()
    tags = []
    for j in range(len(names)):
        t = next((tag(r[j]) for r in rows if r[j] is not None), "text")
        tags.append(t)
    with open(f"{dump_dir}/{name}.tsv", "w", encoding="utf-8", newline="\n") as f:
        f.write("\t".join(f"{n}:{t}" for n, t in zip(names, tags)) + "\n")
        for r in rows:
            out = []
            for v in r:
                if v is None: out.append(NUL)
                elif isinstance(v, bool): out.append("true" if v else "false")
                elif isinstance(v, float): out.append(repr(v))
                else: out.append(str(v))
            f.write("\t".join(out) + "\n")


import os
if dump_dir: os.makedirs(dump_dir, exist_ok=True)
for n, q in dims:
    con.execute(f"CREATE TABLE {n} AS {q}")
    print(n, con.execute(f"SELECT COUNT(*) FROM {n}").fetchone()[0], "rows")
    if dump_dir: dump(n, f"SELECT * FROM {n}")
def timed(q):
    t = time.perf_counter()
    con.execute(f"CREATE OR REPLACE TEMP TABLE __r AS {q}")
    return (time.perf_counter() - t) * 1e3


for n, q in queries:
    first = timed(q)
    if dump_dir: dump(n, q)
    v = sorted(timed(q) for _ in range(runs))
    p = lambda x: v[round((len(v) - 1) * x)]
    print(f"{n} first={first:9.1f}ms p50={p(0.5):9.1f}ms p95={p(0.95):9.1f}ms max={v[-1]:9.1f}ms min={v[0]:.1f}ms")
