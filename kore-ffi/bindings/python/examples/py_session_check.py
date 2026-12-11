"""PY_SESSION F1-F3 + numbers: KoreSession vs DuckDB in one Python process.

usage: python -I py_session_check.py REPO SYNTH_CSV WORKDIR [--runs N]
"""
import csv, ctypes, json, math, os, statistics, sys, time

repo, synth, work = sys.argv[1], sys.argv[2], sys.argv[3]
RUNS = int(sys.argv[sys.argv.index("--runs") + 1]) if "--runs" in sys.argv else 10
sys.path.insert(0, os.path.join(repo, "kore-ffi", "bindings", "python"))
import kore  # noqa: E402
import duckdb  # noqa: E402

os.makedirs(work, exist_ok=True)

# -- dimension tables built from the synthetic file's value sets (no real data) --
cats = ["Grocery", "Electronics", "Toys", "Garden", "Books", "Music", "Auto",
        "Health", "Beauty", "Sports", "Office", "Pets"]
dim_cat = os.path.join(work, "dim_cat.csv")
with open(dim_cat, "w", newline="", encoding="utf-8") as f:
    w = csv.writer(f); w.writerow(["category", "cat_group", "cat_id"])
    for i, c in enumerate(cats):
        w.writerow([c, ["food", "tech", "home", "leisure"][i % 4], i + 1])
dim_region = os.path.join(work, "dim_region.csv")
with open(dim_region, "w", newline="", encoding="utf-8") as f:
    w = csv.writer(f); w.writerow(["region", "mgr"])
    for r, m in [("North", "Nadia"), ("South", "Sam"), ("West", "Wen")]:  # East left out
        w.writerow([r, m])

TABLES = [("synth", synth), ("dim_cat", dim_cat), ("dim_region", dim_region)]

QUERIES = {
    "Q1_count": "SELECT COUNT(*) AS n FROM synth",
    "Q2_in_groupby": "SELECT category, COUNT(*) AS n, SUM(qty) AS sq, AVG(price) AS ap FROM synth "
                     "WHERE status IN ('open', 'closed', 'hold') GROUP BY category",
    "Q3_groupby_substr": "SELECT SUBSTR(sku, 1, 6) AS p, COUNT(*) AS n, SUM(units) AS su FROM synth "
                         "GROUP BY SUBSTR(sku, 1, 6)",
    "Q4_like": "SELECT COUNT(*) AS n, SUM(units) AS su, MIN(amount) AS mn FROM synth "
               "WHERE name LIKE 'Ann%' AND descr LIKE '%hotel%'",
    "Q5_leftjoin_case": "SELECT s.region AS region, CASE WHEN d.mgr IS NULL THEN 'none' ELSE d.mgr END AS mgr, "
                        "COUNT(*) AS n, SUM(s.amount) AS amt FROM synth s LEFT JOIN dim_region d "
                        "ON s.region = d.region GROUP BY s.region, d.mgr",
    "Q6_lag": "SELECT id, region, amount, LAG(amount) OVER (PARTITION BY region ORDER BY id) AS prev "
              "FROM synth WHERE id < 5000",
    "Q7_3join": "SELECT c.cat_group AS g, d.mgr AS mgr, COUNT(*) AS n, SUM(s.qty) AS sq, AVG(s.score) AS av "
                "FROM synth s JOIN dim_cat c ON s.category = c.category "
                "JOIN dim_region d ON s.region = d.region GROUP BY c.cat_group, d.mgr",
}
F2_SQL = "SELECT id, amount, rate, name, flag, qty FROM synth"


def skey(row):
    return tuple((0, "") if v is None else (1, repr(type(v)), v) for v in row)


def compare(k_rows, d_rows):
    if len(k_rows) != len(d_rows):
        return False, f"row count kore={len(k_rows)} duckdb={len(d_rows)}"
    a, b = sorted(k_rows, key=skey), sorted(d_rows, key=skey)
    for i, (x, y) in enumerate(zip(a, b)):
        if len(x) != len(y):
            return False, f"row {i}: width {len(x)} vs {len(y)}"
        for c, (p, q) in enumerate(zip(x, y)):
            if p is None or q is None:
                if p is not q:
                    return False, f"row {i} col {c}: {p!r} vs {q!r}"
            elif type(p) is not type(q):
                return False, f"row {i} col {c}: type {type(p).__name__} {p!r} vs {type(q).__name__} {q!r}"
            elif isinstance(p, float):
                if not math.isclose(p, q, rel_tol=1e-6, abs_tol=0.0) and not (p == q):
                    return False, f"row {i} col {c}: {p!r} vs {q!r}"
            elif p != q:
                return False, f"row {i} col {c}: {p!r} vs {q!r}"
    return True, ""


def ms(t):
    return round(t * 1000, 1)


out = {"runs": RUNS}
# -- load once --
t = time.perf_counter()
s = kore.KoreSession()
malformed = {}
for name, path in TABLES:
    malformed[name] = s.load_csv(name, path)
out["kore_load_ms"] = ms(time.perf_counter() - t)
out["kore_malformed_rows"] = malformed

con = duckdb.connect()
t = time.perf_counter()
for name, path in TABLES:
    con.execute(f"CREATE TABLE {name} AS SELECT * FROM read_csv('{path}', header=true, null_padding=true)")
out["duck_load_ms"] = ms(time.perf_counter() - t)
out["kore_synth_rows"] = s.row_count("synth")
out["duck_synth_rows"] = con.execute("SELECT COUNT(*) FROM synth").fetchone()[0]

# -- F1 --
f1 = {}
for q, sql in QUERIES.items():
    try:
        k = s.query_rows(sql)
    except kore.KoreError as e:
        f1[q] = {"ok": False, "why": f"KoreError: {e.engine_message}"}
        continue
    d = con.execute(sql).fetchall()
    ok, why = compare(k, d)
    f1[q] = {"ok": ok, "rows": len(k), "why": why}
out["F1"] = f1
out["F1_pass"] = all(v["ok"] for v in f1.values())

# -- F2 --
k2 = s.query_rows(F2_SQL)
d2 = con.execute(F2_SQL).fetchall()
ok2, why2 = compare(k2, d2)
out["F2"] = {"ok": ok2 and len(k2) > 100_000, "kore_rows": len(k2), "duck_rows": len(d2), "why": why2}
del k2, d2

# -- F3 --
f3 = {}
n = s.query("SELECT COUNT(*) AS n FROM synth")[0]["n"]
f3["count_is_int"] = type(n) is int and n == out["duck_synth_rows"]
lag = s.query("SELECT id, LAG(amount) OVER (ORDER BY id) AS prev FROM synth WHERE id < 3")
first = [r for r in lag if r["id"] == 0][0]
f3["null_is_None"] = first["prev"] is None
nulls = s.query_columns("SELECT id, name FROM synth WHERE name IS NULL")
f3["is_null_column_all_None"] = len(nulls["name"]) > 0 and all(v is None for v in nulls["name"])
f3["bool_is_bool"] = all(type(v) is bool for v in s.query_columns("SELECT flag FROM synth WHERE flag IS NOT NULL AND id < 50")["flag"])
f3["float_full_precision"] = (lambda v: v == con.execute("SELECT rate FROM synth WHERE id = 0").fetchone()[0])(
    s.query("SELECT rate FROM synth WHERE id = 0")[0]["rate"])
errs = {}
for bad in ["SELECT x FROM no_such_table", "SELEC 1 FROM synth", "SELECT no_such_col FROM synth"]:
    try:
        s.query(bad)
        errs[bad] = {"raised": False}
    except kore.KoreError as e:
        errs[bad] = {"raised": True, "is_RuntimeError": isinstance(e, RuntimeError), "engine_message": e.engine_message}
f3["errors"] = errs
f3["errors_ok"] = all(v["raised"] and v["engine_message"] for v in errs.values())
out["F3"] = f3
out["F3_pass"] = all(f3[k] for k in ["count_is_int", "null_is_None", "is_null_column_all_None", "bool_is_bool",
                                      "float_full_precision", "errors_ok"])

# -- numbers: per-query time, load once, warm-up + RUNS runs --
lib = s._lib


def kore_split(sql):
    t0 = time.perf_counter()
    p = lib.kore_session_query_columns(s._ptr, sql.encode())
    t1 = time.perf_counter()
    data = ctypes.string_at(p)
    lib.kore_free_string(p)
    obj = json.loads(data)
    rows = kore.KoreResult(obj["names"], obj["types"], obj["columns"], obj["num_rows"]).rows()
    t2 = time.perf_counter()
    return t1 - t0, t2 - t1, len(data)


timing = {}
for q, sql in list(QUERIES.items()) + [("F2_550k_rows", F2_SQL)]:
    if not f1.get(q, {"ok": True})["ok"] and q in f1 and "KoreError" in f1[q].get("why", ""):
        continue
    kq, keng, kffi, kpy, duck = [], [], [], [], []
    for i in range(RUNS + 1):
        t = time.perf_counter(); s.query_rows(sql); a = time.perf_counter() - t
        t = time.perf_counter(); s.query_num_rows(sql); e = time.perf_counter() - t
        f, py, nbytes = kore_split(sql)
        t = time.perf_counter(); con.execute(sql).fetchall(); d = time.perf_counter() - t
        if i > 0:
            kq.append(a); keng.append(e); kffi.append(f); kpy.append(py); duck.append(d)
    timing[q] = {
        "kore_query_rows_ms_min": ms(min(kq)), "kore_query_rows_ms_med": ms(statistics.median(kq)),
        "kore_engine_only_ms_med": ms(statistics.median(keng)),
        "kore_engine_plus_json_build_ms_med": ms(statistics.median(kffi)),
        "kore_python_json_parse_ms_med": ms(statistics.median(kpy)),
        "json_bytes": nbytes,
        "duck_fetchall_ms_min": ms(min(duck)), "duck_fetchall_ms_med": ms(statistics.median(duck)),
    }
out["timing"] = timing
s.close()
print(json.dumps(out, indent=1))
