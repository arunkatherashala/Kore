"""Count, with DuckDB, the violating rows of every brain rule code on a Parquet file (independent of KORE).

Semantics follow kore-self/src/live/forms.rs (origin/day6-w3) `Bound::eval`: a code is a VIOLATION predicate;
NULL never violates except in `notnull`. Stored units (kore-self/src/live/table.rs): integer columns as is,
DOUBLE columns as hundredths (round(x*100), the brain's Dec2), timestamps as whole seconds.

usage: python -I brain_rules_duckdb.py <file.parquet> <codes.txt>  ->  one line per code: violations<TAB>code
"""
import sys
import duckdb

path, codes_path = sys.argv[1], sys.argv[2]
con = duckdb.connect()
con.execute(f"CREATE VIEW t AS SELECT * FROM read_parquet('{path}')")
types = {r[0]: r[1] for r in con.execute("DESCRIBE t").fetchall()}


def q(c):
    return '"' + c + '"'


def num(c):
    """Stored units of a numeric / timestamp column."""
    ty = types[c]
    if ty == 'DOUBLE':
        return f"CAST(round({q(c)} * 100) AS BIGINT)"
    if ty.startswith('TIMESTAMP'):
        return f"CAST(floor(epoch_us({q(c)}) / 1000000) AS BIGINT)"
    return q(c)


def cat(c):
    return f"CAST({q(c)} AS VARCHAR)"


def lit(s):
    return "'" + s.replace("'", "''") + "'"


def inset(c, vals):
    return f"{cat(c)} IN ({', '.join(lit(v) for v in vals)})"


def body_viol(kind, args):
    if kind == 'thr':
        return f"{num(args[0])} > {int(args[1])}"
    if kind == 'neg':
        return f"{num(args[0])} < 0"
    if kind == 'sum':
        s = ' + '.join(f"coalesce({num(x)}, 0)" for x in args[1].split(';'))
        return f"({num(args[0])} IS NOT NULL AND abs({num(args[0])} - ({s})) > 1)"
    raise ValueError(kind)


def guard(g):
    p = g.split(':')
    k = p[0]
    if k == 'eq':
        return f"{cat(p[1])} = {lit(p[2])}"
    if k == 'ne':
        return f"({q(p[1])} IS NULL OR {cat(p[1])} <> {lit(p[2])})"
    if k == 'out':
        return f"({q(p[1])} IS NULL OR NOT {inset(p[1], p[2].split(';'))})"
    if k == 'nn':
        return f"({q(p[1])} IS NULL OR {num(p[1])} >= 0)"
    if k == 'ng':
        return f"{num(p[1])} < 0"
    raise ValueError(g)


def month_bounds(y, m):
    ny, nm = (y + 1, 1) if m == 12 else (y, m + 1)
    return f"epoch(TIMESTAMP '{y:04d}-{m:02d}-01')", f"epoch(TIMESTAMP '{ny:04d}-{nm:02d}-01')"


def viol(code):
    p = code.split('|')
    k = p[0]
    if k == 'notnull':
        return f"{q(p[1])} IS NULL"
    if k in ('neg', 'thr'):
        return body_viol(k, p[1:])
    if k == 'dom':
        return f"{q(p[1])} IS NOT NULL AND NOT {inset(p[1], p[2].split(';'))}"
    if k == 'imp':
        return f"{cat(p[1])} = {lit(p[2])} AND {num(p[3])} IS NOT NULL AND {num(p[3])} <> {int(p[4])}"
    if k == 'neg-with':
        return f"{num(p[1])} < 0 AND NOT coalesce({num(p[2])} < 0, false)"
    if k == 'order':
        return f"{num(p[2])} < {num(p[1])}"
    if k == 'dur':
        return f"{num(p[2])} - {num(p[1])} > {int(p[3]) * 3600}"
    if k == 'speed':
        a, b, d, m = num(p[1]), num(p[2]), num(p[3]), int(p[4])
        return f"{b} > {a} AND CAST({d} AS HUGEINT) * 36 > CAST({m} AS HUGEINT) * ({b} - {a})"
    if k == 'month':
        lo, hi = month_bounds(int(p[2]), int(p[3]))
        return f"({num(p[1])} < {lo} OR {num(p[1])} >= {hi})"
    if k == 'sum':
        return body_viol('sum', p[1:])
    if k == 'idea':
        bk, *ba = p[2].split('~')
        return f"{guard(p[1])} AND ({body_viol(bk, ba)})"
    raise ValueError(code)


codes = [l.strip() for l in open(codes_path, encoding='utf-8') if l.strip()]
held = 0
for c in codes:
    n = con.execute(f"SELECT count(*) FROM t WHERE {viol(c)}").fetchone()[0]
    held += n == 0
    print(f"{n}\t{c}")
print(f"# {held} of {len(codes)} hold exactly (0 violating rows) on {con.execute('SELECT count(*) FROM t').fetchone()[0]} rows")
# brain Dec2 precondition: DOUBLE columns with every value at most 2 decimals
for c, ty in types.items():
    if ty == 'DOUBLE':
        bad = con.execute(f"SELECT count(*) FROM t WHERE {q(c)} IS NOT NULL AND abs({q(c)} * 100 - round({q(c)} * 100)) >= 1e-6").fetchone()[0]
        nan = con.execute(f"SELECT count(*) FROM t WHERE isnan({q(c)})").fetchone()[0]
        print(f"# {c}: {bad} values with more than 2 decimals, {nan} NaN")
