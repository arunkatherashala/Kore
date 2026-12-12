"""Generate the synthetic SF_COVERAGE data, run every probe in DuckDB (the oracle) and write
kore-sql/tests/sf_coverage_data.rs (tables + probes + expected answers).

usage: python -I scripts/sf_coverage/oracle.py [--print]
"""
import os, sys, random, datetime, decimal, re
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import duckdb
from probes import P, M

ROOT = os.path.dirname(os.path.dirname(HERE))
OUT = os.path.join(ROOT, "kore-sql", "tests", "sf_coverage_data.rs")
D = datetime.date

def gen():
    r = random.Random(20261211)
    T = {}
    def pick(xs, null=0.0):
        return None if r.random() < null else r.choice(xs)
    def amt():
        v = r.randrange(1000, 999000)
        if v % 10 == 5: v += 1
        return v / 1000.0
    orders = []
    variants = [lambda s: s, lambda s: s.lower(), lambda s: " " + s, lambda s: s + " ", lambda s: " " + s.lower() + "  "]
    descrs = ["Item-123 blue", "x-y-z", "  padded  ", "ABC_def", None, "Blue-42-sky", "e", "none-9", "plain"]
    for i in range(1, 61):
        od = D(2023, 1, 1) + datetime.timedelta(days=r.randrange(0, 730))
        sd = None if r.random() < 0.2 else od + datetime.timedelta(days=r.randrange(0, 21))
        cc = None if r.random() < 0.06 else ("C99" if r.random() < 0.04 else r.choice(variants)("C0%d" % r.randrange(1, 9)))
        orders.append(dict(
            order_id=i, cust_code=cc, prod_id=pick(list(range(1, 12)), 0.05), store_id=r.randrange(1, 7),
            region_cd=pick(["N", "S", "E", "W"], 0.05), channel_cd=pick(["WEB", "STORE", "PHONE"], 0.05),
            status=pick(["OPEN", "SHIPPED", "CANCELLED"], 0.05), qty=pick(list(range(0, 13)), 0.1),
            amount=None if r.random() < 0.1 else amt(), order_dt=od, ship_dt=sd,
            num_txt=r.choice(["12.5", "7", "abc", "", None, "-4.25", "0042", "9.99", "100"]),
            ts_txt=r.choice(["2024-01-05 10:11:12", "bad", None, "2024-02-30 00:00:00", "2024-03-01", "2023-12-31 23:59:59"]),
            promo_cd=pick(["P1", "P2", "P3"], 0.3), cur_cd=pick(["USD", "EUR", "GBP"], 0.1),
            pay_cd=pick(["CC", "CASH", "WIRE"], 0.1), rep_id=r.randrange(1, 8), descr=r.choice(descrs)))
    T["orders"] = (["order_id:i", "cust_code:s", "prod_id:i", "store_id:i", "region_cd:s", "channel_cd:s", "status:s", "qty:i",
                    "amount:f", "order_dt:d", "ship_dt:d", "num_txt:s", "ts_txt:s", "promo_cd:s", "cur_cd:s", "pay_cd:s",
                    "rep_id:i", "descr:s"], orders)
    names = ["Alpha Corp", "beta llc", " Gamma Inc", "DELTA co", "Epsilon", "zeta Group", "Eta-Trade", "Theta"]
    cust = []
    for k in range(1, 9):
        ef = D(2023, 1, 1) + datetime.timedelta(days=r.randrange(0, 200))
        et = None if k % 3 else ef + datetime.timedelta(days=r.randrange(200, 500))
        cust.append(dict(cust_code="C0%d" % k, cust_name=names[k - 1], segment=[None, "RETAIL", "WHOLESALE"][k % 3],
                         eff_from=ef, eff_to=et, region_cd=["N", "S", "W"][k % 3]))
    T["cust"] = (["cust_code:s", "cust_name:s", "segment:s", "eff_from:d", "eff_to:d", "region_cd:s"], cust)
    T["prod"] = (["prod_id:i", "prod_name:s", "prod_code:s", "cat_id:i", "list_price:f"],
                 [dict(prod_id=k, prod_name="Prod %d" % k, prod_code="P%d" % k, cat_id=(k % 5) + 1, list_price=amt()) for k in range(1, 11)])
    T["cat"] = (["cat_id:i", "cat_name:s"], [dict(cat_id=k, cat_name="Cat %d" % k) for k in range(1, 5)])
    T["store"] = (["store_id:i", "store_name:s", "region_cd:s"],
                  [dict(store_id=k, store_name="Store %d" % k, region_cd=["N", "S", "W", "N", "E"][k - 1]) for k in range(1, 6)])
    T["region"] = (["region_cd:s", "region_name:s"], [dict(region_cd=c, region_name=n) for c, n in [("N", "North"), ("S", "South"), ("W", "West")]])
    T["channel"] = (["channel_cd:s", "channel_name:s"], [dict(channel_cd="WEB", channel_name="Online"), dict(channel_cd="STORE", channel_name="Retail")])
    T["status_map"] = (["status:s", "status_label:s", "is_final:s"],
                       [dict(status="OPEN", status_label="Open", is_final="N"), dict(status="SHIPPED", status_label="Shipped", is_final="Y"),
                        dict(status="CANCELLED", status_label="Cancelled", is_final="Y")])
    T["promo"] = (["promo_cd:s", "promo_name:s", "pct:f"], [dict(promo_cd="P1", promo_name="Spring", pct=0.1), dict(promo_cd="P2", promo_name="Fall", pct=0.25)])
    T["currency"] = (["cur_cd:s", "rate:f"], [dict(cur_cd="USD", rate=1.0), dict(cur_cd="EUR", rate=1.125), dict(cur_cd="GBP", rate=1.25)])
    T["paymeth"] = (["pay_cd:s", "pay_name:s"], [dict(pay_cd="CC", pay_name="Card"), dict(pay_cd="CASH", pay_name="Cash"), dict(pay_cd="WIRE", pay_name="Wire")])
    T["rep"] = (["rep_id:i", "rep_name:s", "mgr_id:i"], [dict(rep_id=k, rep_name="Rep %d" % k, mgr_id=[None, 1, 2, 3, 1, 4][k - 1]) for k in range(1, 7)])
    T["mgr"] = (["mgr_id:i", "mgr_name:s"], [dict(mgr_id=k, mgr_name="Mgr %d" % k) for k in range(1, 4)])
    cr = []
    for k in range(1, 9):
        for rc in ["N", "S", "E", "W"]:
            if r.random() < 0.4: cr.append(dict(cust_code="C0%d" % k, region_cd=rc, quota=r.randrange(10, 100) * 10))
    T["cust_region"] = (["cust_code:s", "region_cd:s", "quota:i"], cr)
    rcs = []
    for a in ["N", "S", "E", "W"]:
        for b in ["WEB", "STORE", "PHONE"]:
            if r.random() < 0.6: rcs.append(dict(rc_key=a + "-" + b, label=a.lower() + "/" + b.lower()))
    T["region_channel"] = (["rc_key:s", "label:s"], rcs)
    rets = []
    for k in range(15):
        o = orders[r.randrange(0, 60)]
        rets.append(dict(order_id=o["order_id"], ret_dt=o["order_dt"] + datetime.timedelta(days=r.randrange(1, 30)), ret_qty=r.randrange(1, 4)))
    T["returns"] = (["order_id:i", "ret_dt:d", "ret_qty:i"], rets)
    ph = []
    for k in range(1, 11):
        for j, y in enumerate([2022, 2023, 2024]):
            if j == 0 or r.random() < 0.7:
                ph.append(dict(prod_id=k, eff_dt=D(y, r.randrange(1, 13), r.randrange(1, 29)), price=amt()))
    T["price_hist"] = (["prod_id:i", "eff_dt:d", "price:f"], ph)
    T["tgt0"] = (["k1:i", "k2:s", "val:f", "flag:s"],
                 [dict(k1=1, k2="A", val=10.0, flag="OLD"), dict(k1=1, k2="B", val=20.0, flag="OLD"), dict(k1=2, k2="A", val=30.0, flag=None),
                  dict(k1=3, k2="C", val=5.0, flag="OLD"), dict(k1=4, k2="D", val=7.5, flag="OLD"), dict(k1=5, k2="E", val=1.0, flag="OLD")])
    T["src0"] = (["k1:i", "k2:s", "val:f"],
                 [dict(k1=1, k2="A", val=15.0), dict(k1=1, k2="B", val=12.0), dict(k1=3, k2="C", val=50.0),
                  dict(k1=6, k2="F", val=60.0), dict(k1=7, k2="g", val=70.0), dict(k1=2, k2="a", val=99.0)])
    return T

DT = {"i": "BIGINT", "f": "DOUBLE", "s": "VARCHAR", "d": "DATE"}

def load(con, T):
    # Snowflake orders NULLs last for ASC and first for DESC (DuckDB's default is NULLS LAST for both)
    con.execute("set default_null_order = 'nulls_last_on_asc_first_on_desc'")
    for name, (cols, rows) in T.items():
        defs = [c.split(":") for c in cols]
        con.execute("create table %s (%s)" % (name, ", ".join("%s %s" % (n, DT[t]) for n, t in defs)))
        if rows:
            con.executemany("insert into %s values (%s)" % (name, ",".join("?" * len(defs))), [[row[n] for n, _ in defs] for row in rows])

def cell(v):
    """Expected-cell encoding: numbers get a leading '#', NULL is NULL, everything else is its text."""
    if v is None: return "NULL"
    if isinstance(v, bool): return "true" if v else "false"
    if isinstance(v, (int, float, decimal.Decimal)): return "#" + repr(float(v)) if not isinstance(v, int) else "#%d" % v
    if isinstance(v, datetime.datetime):
        s = v.strftime("%Y-%m-%d %H:%M:%S")
        if v.microsecond: s += (".%06d" % v.microsecond).rstrip("0")
        return s
    if isinstance(v, datetime.date): return v.isoformat()
    return str(v)

def ordered(sql):
    s = sql.lower()
    i = s.rfind(" order by ")
    return i >= 0 and ")" not in s[i:]

def run_one(con, setup, final):
    try:
        for st in setup: con.execute(st)
        rows = con.execute(final).fetchall()
        return "\n".join("\t".join(cell(v) for v in row) for row in rows) if rows else "<EMPTY>"
    except Exception as e:
        return "ERR"

def rs_str(s):
    n = 1
    while ('"' + "#" * n) in s: n += 1
    return "r" + "#" * n + '"' + s + '"' + "#" * n

def main():
    T = gen()
    out = []
    con = duckdb.connect()
    load(con, T)
    for (i, g, sql, duck) in P:
        exp = run_one(con, [], duck or sql)
        out.append((i, g, [], sql, ordered(sql), exp))
    for (i, g, setup, final, dsetup, dfinal) in M:
        c2 = duckdb.connect(); load(c2, T)
        exp = run_one(c2, dsetup or setup, dfinal or final)
        out.append((i, g, setup, final, ordered(final), exp))
    if "--print" in sys.argv:
        for o in out: print(o[0], "ERR" if o[5] == "ERR" else o[5][:300].replace("\n", " | "))
    # ---- emit Rust ----
    L = ["// @generated by scripts/sf_coverage/oracle.py from scripts/sf_coverage/probes.py (DuckDB %s). Do not edit." % duckdb.__version__,
         "", "fn sf_tables() -> Vec<(&'static str, DataBlock)> {", "    vec!["]
    for name, (cols, rows) in T.items():
        cs = []
        for c in cols:
            n, t = c.split(":")
            vals = [row[n] for row in rows]
            if t == "i": body = ", ".join("None" if v is None else "Some(%d)" % v for v in vals); cs.append('Column::int64("%s", vec![%s])' % (n, body))
            elif t == "f": body = ", ".join("None" if v is None else "Some(%r_f64)" % float(v) for v in vals); cs.append('Column::float64("%s", vec![%s])' % (n, body))
            else:
                body = ", ".join("None" if v is None else "Some(%s.to_string())" % rs_str(v.isoformat() if isinstance(v, datetime.date) else v) for v in vals)
                cs.append('Column::str_col("%s", vec![%s])' % (n, body))
        L.append('        ("%s", DataBlock::new(vec![\n            %s,\n        ]).unwrap()),' % (name, ",\n            ".join(cs)))
    L += ["    ]", "}", "", "const PROBES: &[Probe] = &["]
    for (i, g, setup, sql, ordd, exp) in out:
        L.append('    Probe { id: "%s", group: "%s", setup: &[%s], sql: %s, ordered: %s, expected: %s },' % (
            i, g, ", ".join(rs_str(s) for s in setup), rs_str(sql), "true" if ordd else "false", rs_str(exp)))
    L += ["];", ""]
    with open(OUT, "w", encoding="utf-8", newline="\n") as f: f.write("\n".join(L))
    errs = [o[0] for o in out if o[5] == "ERR"]
    print("probes:", len(out), "oracle refusals:", errs)

if __name__ == "__main__":
    main()
