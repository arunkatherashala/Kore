"""DuckDB reference for docs/TEXT_STORAGE.md X3.

usage: python -I duck_x3.py SYNTH_CSV KORE_OUT
Runs the 4 X3 queries in DuckDB over the CSV read as all-varchar (empty = NULL,
short rows padded with NULL, as the KORE reader does) and compares each result
with the KORE output written by `text_storage_bench` (one row per line, cells
joined by `|`, NULL as `\\N`). Prints PASS/FAIL per query.
"""
import sys
import duckdb

QUERIES = [
    "SELECT COUNT(*) FROM t",
    "SELECT city, COUNT(*) AS c FROM t WHERE city IN ('City0001', 'City0042', 'City0667', 'City1232', 'City1499', 'NoSuchCity') GROUP BY city ORDER BY city",
    "SELECT SUBSTR(code_zip, 1, 3) AS p, COUNT(*) AS c FROM t GROUP BY SUBSTR(code_zip, 1, 3) ORDER BY p NULLS FIRST",
    "SELECT COUNT(*) FROM t WHERE descr LIKE '%hotel%'",
]


def cell(v):
    return "\\N" if v is None else str(v)


def main():
    src, kout = sys.argv[1], sys.argv[2]
    con = duckdb.connect()
    con.execute(
        "CREATE TABLE t AS SELECT * FROM read_csv(?, all_varchar=true, null_padding=true, "
        "header=true, quote='\"', escape='\"')", [src])
    kore = {}
    cur = None
    with open(kout, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\n")
            if line.startswith("# q"):
                cur = int(line[3:])
                kore[cur] = []
            else:
                kore[cur].append(line)
    ok = True
    for i, q in enumerate(QUERIES, 1):
        rows = ["|".join(cell(v) for v in r) for r in con.execute(q).fetchall()]
        same = rows == kore.get(i)
        ok &= same
        print(f"q{i} {'PASS' if same else 'FAIL'} duckdb_rows={len(rows)} kore_rows={len(kore.get(i, []))}"
              + ("" if same else f" first_duck={rows[:3]} first_kore={kore.get(i, [])[:3]}"))
    print("X3", "PASS" if ok else "FAIL")


if __name__ == "__main__":
    main()
