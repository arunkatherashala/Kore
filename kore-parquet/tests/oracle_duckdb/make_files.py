r"""DuckDB side of the `read_batches` oracle (docs/BRAIN_NEEDS.md): writes Parquet files with DuckDB and, next to
each, DuckDB's own values as TSV, for `kore-parquet/tests/read_batches.rs::duckdb_files_match_duckdb_values`
(an ignored test: set KORE_PARQUET_DUCKDB_DIR to OUT_DIR and run it with --ignored).

Usage (DuckDB from an existing env, nothing installed; script outside the data dir, path as an argument):
    python -I make_files.py OUT_DIR        (OUT_DIR must not exist)

Files: `<name>.parquet` and `<name>.tsv`: a header `col:kind` (kind i = integer, f = double, s = text,
t = timestamp given as epoch nanoseconds), then one line per row. Cells: `\N` NULL; text `=` + the value with
`\\`, `\t`, `\n`, `\r` escaped; doubles as Python repr (nan, inf, -0.0); `<name>.rg` holds DuckDB's row group
count of the file.
"""
import os
import sys

import duckdb

COLS = [  # (name, DuckDB expression over i = 0..n-1, kind)
    ("i64", "CASE WHEN i % 11 = 3 THEN NULL ELSE (i * 7919) % 100003 - 50000 END::BIGINT", "i"),
    ("i32", "CASE WHEN i % 13 = 5 THEN NULL ELSE (i * 31) % 70001 - 35000 END::INTEGER", "i"),
    ("f64", "CASE i % 17 WHEN 1 THEN NULL WHEN 2 THEN 'nan'::DOUBLE WHEN 3 THEN '-0.0'::DOUBLE WHEN 4 THEN 'inf'::DOUBLE"
            " WHEN 5 THEN '-inf'::DOUBLE WHEN 6 THEN 0.0::DOUBLE ELSE (i * 0.37 - 1000.125)::DOUBLE END", "f"),
    ("f32", "CASE WHEN i % 19 = 7 THEN NULL ELSE (i * 0.5 - 3.25)::FLOAT END", "f"),
    ("s", "CASE i % 9 WHEN 0 THEN NULL WHEN 1 THEN '' WHEN 2 THEN 'Y' WHEN 3 THEN 'N' WHEN 4 THEN 'caf\u00e9 ' || (i % 50)::VARCHAR"
          " WHEN 5 THEN '\u65e5\u672c' ELSE 'v' || (i % 1000)::VARCHAR END", "s"),
    ("ts_us", "CASE WHEN i % 7 = 2 THEN NULL ELSE TIMESTAMP '2024-01-01 00:00:00' + to_microseconds((i * 1234567)::BIGINT) END", "t"),
    ("ts_ms", "CASE WHEN i % 8 = 1 THEN NULL ELSE (TIMESTAMP '1969-12-31 23:00:00' + to_milliseconds((i * 999)::BIGINT))::TIMESTAMP_MS END", "t"),
    ("ts_ns", "CASE WHEN i % 10 = 4 THEN NULL ELSE (TIMESTAMP '2023-06-30 12:00:00' + to_microseconds(i::BIGINT))::TIMESTAMP_NS END", "t"),
    ("ts_s", "CASE WHEN i % 12 = 6 THEN NULL ELSE (TIMESTAMP '2000-02-29 00:00:00' + to_seconds((i * 61)::BIGINT))::TIMESTAMP_S END", "t"),
    ("ts_tz", "CASE WHEN i % 14 = 9 THEN NULL ELSE (TIMESTAMP '2022-03-27 01:00:00' + to_microseconds((i * 1000003)::BIGINT))::TIMESTAMPTZ END", "t"),
]


def esc(s):
    return "=" + s.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n").replace("\r", "\\r")


def cell(v, kind):
    if v is None:
        return "\\N"
    if kind == "s":
        return esc(v)
    if kind == "f":
        return repr(float(v))
    return str(int(v))


def write(con, out, name, n, rg, cols):
    path = os.path.join(out, name + ".parquet").replace("\\", "/")
    sel = ", ".join(f"{e} AS {c}" for c, e, _ in cols)
    con.execute(f"COPY (SELECT {sel} FROM range({n}) r(i) ORDER BY i) TO '{path}' (FORMAT parquet, ROW_GROUP_SIZE {rg})")
    # DuckDB's own values, read back from the file it wrote (timestamps as epoch nanoseconds)
    proj = ", ".join(f"epoch_ns({c}::TIMESTAMP)" if k == "t" and c != "ts_tz" else
                     (f"epoch_ns({c})" if k == "t" else c) for c, _, k in cols)
    rows = con.execute(f"SELECT {proj} FROM read_parquet('{path}')").fetchall()
    with open(os.path.join(out, name + ".tsv"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write("\t".join(f"{c}:{k}" for c, _, k in cols) + "\n")
        for r in rows:
            fh.write("\t".join(cell(v, k) for v, (_, _, k) in zip(r, cols)) + "\n")
    groups = con.execute(f"SELECT count(DISTINCT row_group_id) FROM parquet_metadata('{path}')").fetchone()[0]
    with open(os.path.join(out, name + ".rg"), "w", encoding="utf-8") as fh:
        fh.write(f"{groups}\n")
    print(f"{name}: {len(rows)} rows, {groups} row groups")


def main():
    out = sys.argv[1]
    assert not os.path.exists(out), out + " exists"
    os.makedirs(out)
    con = duckdb.connect()
    con.execute("SET TimeZone = 'UTC'")
    print("duckdb", duckdb.__version__)
    write(con, out, "types", 10_000, 2048, COLS)
    write(con, out, "empty", 0, 2048, COLS)
    write(con, out, "one_group", 300, 100_000, COLS)
    # 150,000 rows of a 2-value flag column: master's `read` makes it a dictionary column, `read_batches` must not
    write(con, out, "flags", 150_000, 122_880, [("flag", "CASE WHEN i % 5 = 0 THEN 'Y' WHEN i % 97 = 0 THEN NULL ELSE 'N' END", "s"),
                                                 ("id", "i::BIGINT", "i")])


main()
