"""Self-test of the validator and the report rules, including answers that are wrong on purpose.

    python selftest.py
"""
import json
import os
import sys
from datetime import date
from decimal import Decimal as D

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import pyarrow as pa  # noqa: E402

import report  # noqa: E402
import run  # noqa: E402
import suites  # noqa: E402
from engines import parse_columns  # noqa: E402
from validate import compare, order_keys  # noqa: E402

FAILED = []


def expect(name, got, want):
    if got != want:
        FAILED.append(f"{name}: got {got!r}, want {want!r}")


def t(**cols):
    return pa.table({k: pa.array(*v) if isinstance(v, tuple) else pa.array(v) for k, v in cols.items()})


def same(name, ref, got, want, **kw):
    ok, why = compare(ref, got, **kw)
    if ok != want:
        FAILED.append(f"{name}: correct={ok} ({why}), want {want}")


ref = t(k=["a", "b", "c"], n=[1, 2, 3], x=[1.5, 2.5, 3.5])
same("identical", ref, ref, True)
same("rows in another order", ref, ref.take([2, 0, 1]), True)
same("float noise", ref, t(k=["a", "b", "c"], n=[1, 2, 3], x=[1.5 + 1e-12, 2.5, 3.5]), True)
same("WRONG float", ref, t(k=["a", "b", "c"], n=[1, 2, 3], x=[1.5001, 2.5, 3.5]), False)
same("WRONG integer", ref, t(k=["a", "b", "c"], n=[1, 2, 4], x=[1.5, 2.5, 3.5]), False)
same("WRONG string", ref, t(k=["a", "b", "C"], n=[1, 2, 3], x=[1.5, 2.5, 3.5]), False)
same("WRONG values moved between rows", ref, t(k=["a", "b", "c"], n=[2, 1, 3], x=[1.5, 2.5, 3.5]), False)
same("missing row", ref, ref.slice(0, 2), False)
same("missing column", ref, ref.select([0, 1]), False)
same("integer returned as float", ref, t(k=["a", "b", "c"], n=[1.0, 2.0, 3.0], x=[1.5, 2.5, 3.5]), True)
same("WRONG integer returned as float", ref, t(k=["a", "b", "c"], n=[1.0, 2.0000001, 3.0], x=[1.5, 2.5, 3.5]), False)
same("large integers exact", t(n=[10 ** 12]), t(n=[10 ** 12 + 1]), False)
same("names are positional", ref, ref.rename_columns(["p", "q", "r"]), True)
same("NULL", t(n=[1, None]), t(n=[None, 1]), True)
same("WRONG NULL for zero", t(n=[0, 1]), t(n=[None, 1]), False)
same("WRONG NaN for NULL", t(x=[None, 1.0]), t(x=[float("nan"), 1.0]), False)
same("pandas NaN is NULL", t(x=[float("nan"), 1.0]), t(x=[None, 1.0]), True, pandas_nulls=True)
same("WRONG number for NULL", t(x=[None, 1.0]), t(x=[0.0, 1.0]), False)

money = pa.decimal128(38, 2)
dref = t(s=([D("123456789.01"), D("2.50")], money))
same("decimal exact", dref, dref, True)
same("WRONG decimal by a cent", dref, t(s=([D("123456789.02"), D("2.50")], money)), False)
same("decimal as text (KORE)", dref, t(s=["2.5", "123456789.01"]), True)
same("WRONG decimal as text", dref, t(s=["2.51", "123456789.01"]), False)
same("WRONG text that is not a number", dref, t(s=["x", "y"]), False)
same("decimal as double", dref, t(s=[123456789.01, 2.5]), True)
six = pa.decimal128(19, 6)
same("avg truncated to scale 6", t(a=[0.0499852959]), t(a=([D("0.049985")], six)), True)
same("WRONG avg beyond scale 6", t(a=[0.0499852959]), t(a=([D("0.049983")], six)), False)
same("date as ISO text", t(d=[date(1995, 3, 5)]), t(d=["1995-03-05"]), True)
same("WRONG date", t(d=[date(1995, 3, 5)]), t(d=["1995-03-06"]), False)
same("text types", t(k=["a"]), t(k=(["a"], pa.large_string())), True)

oref = t(g=["x", "y", "z"], v=[3, 2, 2])
sql = "select g, v from t order by v desc limit 3"
keys = order_keys(sql, oref.column_names)
expect("order keys", keys, [1])
expect("nested order by ignored", order_keys("select g from (select g from t order by g) s", ["g"]), [])
expect("order by two", order_keys("select a, b from t order by b, a desc;", ["a", "b"]), [1, 0])
same("ties in any order", oref, oref.take([0, 2, 1]), True, keys=keys)
same("WRONG order", oref, oref.take([1, 2, 0]), False, keys=keys)
same("same rows without ORDER BY", oref, oref.take([1, 2, 0]), True)

parsed = parse_columns(json.dumps({"names": ["a", "s"], "types": ["float64", "str"], "num_rows": 2,
                                   "columns": [[1.5, None], ["]x[", None]]}, separators=(",", ":")))
expect("KORE JSON", parsed.to_pydict(), {"a": [1.5, None], "s": ["]x[", None]})

expect("rewrite substring", suites.rewrite("select substring(c_phone FROM 1 FOR 2) from c")[0],
       "select substring(c_phone, 1, 2) from c")
expect("rewrite q13", suites.rewrite("SELECT c_count FROM ( SELECT c_custkey, count(o_orderkey) FROM c GROUP BY "
                                     "c_custkey) AS c_orders (c_custkey, c_count) GROUP BY c_count")[0],
       "SELECT c_count FROM ( SELECT c_custkey, count(o_orderkey) AS c_count FROM c GROUP BY c_custkey) AS c_orders "
       "GROUP BY c_count")
expect("no rewrite", suites.rewrite("select 1")[1], [])

expect("rotation", run.rotation(["a", "b", "c"], 4), ["b", "c", "a"])


def timing(engine, times, status="ok"):
    return [{"engine": engine, "query": "q1", "status": status, "run_ms": str(v), "peak_mb": "1", "detail": "d"}
            for v in times]


fast, slow, near = (report.stats(timing("x", v)) for v in ([10, 11], [20, 22], [10.5, 12]))
expect("win", report.compare(fast, slow), "win")
expect("loss", report.compare(slow, fast), "loss")
expect("tie by overlap", report.compare(fast, near), "tie")
wrong = report.stats(timing("x", [1]) + timing("x", [1], "wrong"))
expect("one wrong run removes credit", wrong["status"], "wrong")

if FAILED:
    print("SELF-TEST FAILED")
    print("\n".join(FAILED))
    sys.exit(1)
print("self-test passed: validator (wrong answers caught), ordering, rewrites, tie rule, KORE parser")
