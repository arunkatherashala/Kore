"""The 12 workload queries (docs/WORKLOAD_BENCH.md). One SQL text per query for all three engines unless a per-engine
form is listed in DIALECT; every such rewrite is documented in the doc.

Q1 / Q2 read the Hive-partitioned Parquet directly (table name `dv_files`):
  DuckDB  `dv_files` is replaced by read_parquet('<dir>/*/*/*.parquet', hive_partitioning = true)
  Spark   `dv_files` is a temp view over spark.read.parquet(<dir>) (partition columns discovered once at view creation)
  KORE    the query's WHERE clause is passed to KoreSession.load_parquet_prefix(where=..., hive_partitions=True,
          columns=...) into a table `dv_files`, then the SQL runs on it; both steps are timed.
Q3..Q12 run on tables loaded into memory once per process (daily_values without the bucket / year columns).
"""
import random

import pyarrow.compute as pc
import pyarrow.parquet as pq

AS_OF = "2026-06-30"
HORIZONS = [("1m", "2026-05-31"), ("3m", "2026-03-31"), ("ytd", "2025-12-31"), ("1y", "2025-06-30"),
            ("3y", "2023-06-30"), ("5y", "2021-06-30")]


def params(data):
    """Q1: the smallest account_id among accounts opened before 2021-07-01. Q2: 1,000 account ids drawn with
    random.Random(7) from the sorted account ids, sorted."""
    t = pq.read_table(f"{data}/accounts", columns=["account_id", "open_date"])
    ids = sorted(t.column("account_id").to_pylist())
    old = t.filter(pc.less(t.column("open_date"), pc.cast(pc.scalar("2021-07-01"), t.schema.field("open_date").type)))
    q1 = min(old.column("account_id").to_pylist())
    q2 = sorted(random.Random(7).sample(ids, 1000))
    return q1, q2


def q1_where(acct):
    return (f"bucket = {acct % 256} AND year = 2025 AND account_id = {acct} "
            f"AND value_date BETWEEN DATE '2025-01-01' AND DATE '2025-12-31'")


def q2_where(accts):
    buckets = sorted({a % 256 for a in accts})
    return (f"bucket IN ({', '.join(map(str, buckets))}) AND year = 2026 "
            f"AND account_id IN ({', '.join(map(str, accts))}) "
            f"AND value_date BETWEEN DATE '2026-01-01' AND DATE '2026-06-30'")


SCAN_COLS = ["account_id", "value_date", "market_value", "net_flow"]


def queries(data):
    q1a, q2a = params(data)
    qs = {}
    qs["Q1"] = f"SELECT account_id, value_date, market_value, net_flow FROM dv_files WHERE {q1_where(q1a)}"
    qs["Q2"] = f"SELECT account_id, value_date, market_value, net_flow FROM dv_files WHERE {q2_where(q2a)}"
    qs["Q3"] = """SELECT txn_id, account_id, trade_date, load_date, txn_type, amount, quantity
FROM (SELECT * FROM transactions
      QUALIFY ROW_NUMBER() OVER (PARTITION BY txn_id ORDER BY load_date DESC) = 1) x
WHERE NOT is_deleted"""
    qs["Q4"] = """WITH u AS (
  SELECT account_id, security_id, as_of_date, quantity, market_value, 3 AS prio FROM src_custodian
  UNION ALL SELECT account_id, security_id, as_of_date, quantity, market_value, 2 AS prio FROM src_ledger
  UNION ALL SELECT account_id, security_id, as_of_date, quantity, market_value, 1 AS prio FROM src_manual)
SELECT account_id, security_id, as_of_date, quantity, market_value, prio
FROM (SELECT u.*, ROW_NUMBER() OVER (PARTITION BY account_id, security_id, as_of_date ORDER BY prio) AS rn FROM u) x
WHERE rn = 1"""
    q5_window = """WITH ev AS (
  SELECT security_id, pos_date AS d, 1 AS ord, base_qty AS qty, CAST(NULL AS DOUBLE) AS px FROM positions
  UNION ALL
  SELECT security_id, price_date AS d, 0 AS ord, CAST(NULL AS DOUBLE) AS qty, close_price AS px FROM prices),
f AS (
  SELECT security_id, d, ord, qty,
    LAST_VALUE(px) IGNORE NULLS OVER (PARTITION BY security_id ORDER BY d, ord
                                      ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS px
  FROM ev)
SELECT d AS pos_date, security_id, COUNT(*) AS n, COUNT(px) AS n_priced, SUM(qty * px) AS mv
FROM f WHERE ord = 1 GROUP BY d, security_id"""
    qs["Q5"] = q5_window
    qs["Q6"] = """SELECT v.advisor_id, COUNT(*) AS n, SUM(d.market_value) AS mv
FROM daily_values d JOIN account_validity v
  ON d.account_id = v.account_id AND d.value_date BETWEEN v.valid_from AND v.valid_to
GROUP BY v.advisor_id"""
    qs["Q7"] = f"""SELECT account_id, value_date, market_value, prev_mv, ffill_reported, running_flow FROM (
  SELECT account_id, value_date, market_value,
    LAG(market_value) OVER (PARTITION BY account_id ORDER BY value_date) AS prev_mv,
    LAST_VALUE(reported_value) IGNORE NULLS OVER (PARTITION BY account_id ORDER BY value_date
                                                  ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS ffill_reported,
    SUM(net_flow) OVER (PARTITION BY account_id ORDER BY value_date
                        ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS running_flow
  FROM daily_values) x
WHERE value_date = DATE '{AS_OF}'"""
    qs["Q8"] = f"""WITH sp AS (
  SELECT a.account_id, c.cal_date AS d, c.is_month_end, a.end_units
  FROM accounts a JOIN calendar c
    ON c.cal_date BETWEEN a.open_date AND COALESCE(a.close_date, DATE '{AS_OF}')
  WHERE a.branch_id <= 50),
fl AS (
  SELECT account_id, trade_date, SUM(quantity) AS q FROM transactions
  WHERE NOT is_deleted GROUP BY account_id, trade_date),
b AS (
  SELECT sp.account_id, sp.d, sp.is_month_end,
    sp.end_units - COALESCE(SUM(fl.q) OVER (PARTITION BY sp.account_id ORDER BY sp.d DESC
                                            ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING), 0) AS units
  FROM sp LEFT JOIN fl ON fl.account_id = sp.account_id AND fl.trade_date = sp.d)
SELECT account_id, d, units FROM b WHERE is_month_end OR d = DATE '{AS_OF}'"""
    cols = []
    for h, start in HORIZONS:
        cols.append(f"SUM(CASE WHEN value_date > DATE '{start}' THEN net_flow END) AS flow_{h}")
        cols.append(f"EXP(SUM(CASE WHEN value_date > DATE '{start}' THEN LN(1 + daily_return) END)) - 1 AS ret_{h}")
    cols += ["SUM(net_flow) AS flow_itd", "EXP(SUM(LN(1 + daily_return))) - 1 AS ret_itd"]
    qs["Q9"] = "SELECT account_id,\n  " + ",\n  ".join(cols) + "\nFROM daily_values GROUP BY account_id"
    qs["Q10"] = f"""SELECT p.account_id, p.security_id,
  COALESCE(aty.account_type_name, 'UNKNOWN') AS account_type,
  COALESCE(br.branch_name, 'UNKNOWN') AS branch,
  COALESCE(ad.advisor_name, 'UNASSIGNED') AS advisor,
  COALESCE(rg.region_name, 'UNKNOWN') AS region,
  COALESCE(cu.currency_name, 'USD') AS currency,
  CASE WHEN rl.risk_level_rank >= 50 THEN 'HIGH' WHEN rl.risk_level_rank >= 20 THEN 'MEDIUM' ELSE 'LOW' END AS risk,
  COALESCE(pr.product_name, 'UNKNOWN') AS product,
  COALESCE(st.security_type_name, 'OTHER') AS security_type,
  COALESCE(se.sector_name, 'OTHER') AS sector,
  COALESCE(ex.exchange_name, 'OTC') AS exchange,
  CAST(COALESCE(p.override_qty, p.base_qty) * COALESCE(cu.fx_rate, 1.0) AS DOUBLE) AS qty_base_ccy,
  CAST(s.country_id AS STRING) AS country_code
FROM positions p
LEFT JOIN accounts a ON a.account_id = p.account_id
LEFT JOIN securities s ON s.security_id = p.security_id
LEFT JOIN account_type aty ON aty.account_type_id = a.account_type_id
LEFT JOIN branch br ON br.branch_id = a.branch_id
LEFT JOIN advisor ad ON ad.advisor_id = a.advisor_id
LEFT JOIN region rg ON rg.region_id = a.region_id
LEFT JOIN currency cu ON cu.currency_id = a.currency_id
LEFT JOIN risk_level rl ON rl.risk_level_id = a.risk_level_id
LEFT JOIN product pr ON pr.product_id = a.product_id
LEFT JOIN security_type st ON st.security_type_id = s.security_type_id
LEFT JOIN sector se ON se.sector_id = s.sector_id
LEFT JOIN exchange ex ON ex.exchange_id = s.exchange_id
WHERE p.pos_date = DATE '{AS_OF}' AND p.feed_id = 1"""
    qs["Q11"] = """SELECT account_id, trade_date,
  SUM(CASE WHEN amount > 0 THEN amount ELSE 0 END) AS inflow,
  SUM(CASE WHEN amount < 0 THEN -amount ELSE 0 END) AS outflow,
  SUM(CASE WHEN txn_type IN ('DEP', 'WD') THEN amount ELSE 0 END) AS external_flow,
  SUM(CASE WHEN txn_type = 'BUY' THEN quantity WHEN txn_type = 'SELL' THEN quantity ELSE 0 END) AS units,
  COUNT(*) AS n
FROM transactions
WHERE NOT is_deleted AND trade_date >= DATE '2026-04-01'
GROUP BY account_id, trade_date"""
    qs["Q12"] = f"""SELECT account_id, security_id, MAX(COALESCE(override_qty, base_qty)) AS qty, COUNT(*) AS n_feeds
FROM positions WHERE pos_date = DATE '{AS_OF}'
GROUP BY account_id, security_id"""
    return qs


def dialect(name, sql, engine):
    """The per-engine rewrites (documented in docs/WORKLOAD_BENCH.md, 'Dialect')."""
    if engine == "duckdb":
        # DuckDB writes IGNORE NULLS inside the call; it supports ASOF JOIN, so Q5 uses it
        sql = sql.replace("LAST_VALUE(px) IGNORE NULLS", "LAST_VALUE(px IGNORE NULLS)")
        sql = sql.replace("LAST_VALUE(reported_value) IGNORE NULLS", "LAST_VALUE(reported_value IGNORE NULLS)")
        if name == "Q5":
            sql = """SELECT p.pos_date, p.security_id, COUNT(*) AS n, COUNT(pr.close_price) AS n_priced,
  SUM(p.base_qty * pr.close_price) AS mv
FROM positions p ASOF LEFT JOIN prices pr ON p.security_id = pr.security_id AND p.pos_date >= pr.price_date
GROUP BY p.pos_date, p.security_id"""
    return sql
