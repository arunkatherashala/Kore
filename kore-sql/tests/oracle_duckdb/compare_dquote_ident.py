"""Double-quoted identifier oracle, DuckDB side (docs/DQUOTE_IDENT.md).

Reads the CASES table of `kore-sql/tests/dquote_ident.rs` (the DuckDB answers written into the Rust test),
builds the same tables in DuckDB, reruns every query and checks that DuckDB still gives exactly the written
answer ("ERR" = DuckDB raises an error). The Rust test checks KORE against the same answers, so both passing
means KORE == DuckDB on every case.

Usage (DuckDB from an existing env, nothing installed; path as an argument):
    python -I compare_dquote_ident.py kore-sql/tests/dquote_ident.rs

Prints one line per case and a summary; exit 1 on any disagreement. Nothing is written.
"""
import re
import sys

import duckdb

SETUP = [
    'CREATE TABLE t(id BIGINT, d BIGINT, g VARCHAR, CamelCol BIGINT, "a""b" BIGINT, "my col" BIGINT)',
    "INSERT INTO t VALUES (1, 10, 'x', 100, 7, 70), (2, 20, 'y', 200, 8, 80), (3, 30, 'x', 300, 9, 90),"
    " (4, NULL, 'z', 400, NULL, NULL)",
    "CREATE TABLE u(id BIGINT, w VARCHAR)",
    "INSERT INTO u VALUES (1, 'p'), (3, 'q'), (5, 'r')",
    'CREATE TABLE "my t"(k BIGINT)',
    'INSERT INTO "my t" VALUES (1), (2)',
]

CASE_RE = re.compile(r'\(r#"(.*?)"#,\s*&\[(.*?)\]\)', re.S)


def cell(v):
    if v is None:
        return "NULL"
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, float) and v.is_integer() and abs(v) < 1e15:
        return str(int(v))
    return str(v)


def main():
    src = open(sys.argv[1], encoding="utf-8").read()
    body = src[src.index("pub const CASES"):]
    body = body[:body.index("];")]
    cases = [(sql, re.findall(r'"((?:[^"\\]|\\.)*)"', want)) for sql, want in CASE_RE.findall(body)]
    cases = [(sql, [w.replace('\\"', '"') for w in want]) for sql, want in cases]
    assert cases, "no cases found"
    con = duckdb.connect()
    for s in SETUP:
        con.execute(s)
    bad = 0
    for sql, want in cases:
        try:
            got = [",".join(cell(v) for v in r) for r in con.execute(sql).fetchall()]
        except duckdb.Error:
            got = ["ERR"]
        ok = got == want
        bad += not ok
        print(("ok   " if ok else "DIFF ") + sql + ("" if ok else f"\n     duckdb {got}\n     test   {want}"))
    print(f"duckdb {duckdb.__version__}: {len(cases) - bad} of {len(cases)} cases agree with the written answers")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
