"""Compare kore COUNT(*) lines (DUCK|table|where|n|rgs=..) with DuckDB.

usage: python -I duck_compare.py <data_dir> <kore_output_file> [taxi_parquet]
"""
import sys
import duckdb

data_dir, kore_out = sys.argv[1], sys.argv[2]
con = duckdb.connect()
con.execute("SET TimeZone='UTC'")
paths = {"ids": f"{data_dir}/ids.parquet", "ev": f"{data_dir}/ev.parquet"}
ok = bad = 0
for line in open(kore_out, encoding="utf-8", errors="replace"):
    line = line.strip()
    if not line.startswith("DUCK|"):
        continue
    _, t, where, n, _rgs = line.split("|")
    duck = con.execute(f"SELECT COUNT(*) FROM read_parquet('{paths[t]}') WHERE {where}").fetchone()[0]
    same = duck == int(n)
    ok += same
    bad += not same
    print(f"{'OK ' if same else 'BAD'} kore={n} duckdb={duck} : {t} WHERE {where}")
if len(sys.argv) > 3:
    taxi = sys.argv[3]
    for where in [
        "tpep_pickup_datetime >= '2024-01-15' AND tpep_pickup_datetime < '2024-01-16'",
        "tpep_pickup_datetime < '2024-01-02'",
        "tpep_pickup_datetime < '2023-01-01'",
        "store_and_fwd_flag = 'Y'",
        "fare_amount < -500",
        "Airport_fee IS NULL",
        "VendorID IN (6) AND passenger_count BETWEEN 1 AND 2",
    ]:
        print(f"TAXI duckdb={con.execute(f'SELECT COUNT(*) FROM read_parquet(?) WHERE {where}', [taxi]).fetchone()[0]} : {where}")
print(f"DUCK compare ok={ok} bad={bad}")
