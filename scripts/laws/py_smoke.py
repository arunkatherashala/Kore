"""Python KoreSession laws smoke test: python -I py_smoke.py PATH/TO/kore_ffi.dll BINDINGS_DIR"""
import os
import sys
import tempfile

sys.path.insert(0, sys.argv[2])
os.environ["KORE_LIB"] = sys.argv[1]
import kore  # noqa: E402

rows = [{"k": i % 3 + 1, "fee": 0.0 if i % 3 == 1 else 1.5} for i in range(3000)]
with kore.KoreSession() as s:
    s.load_table("t", rows)
    r = s.register_laws("t", ["dom|k|1;2;3", "imp|k|2|fee|0", "imp|k|1|fee|0", "order|a|b"])
    assert r["accepted"] == ["dom|k|1;2;3", "imp|k|2|fee|0"], r
    assert r["rejected"][0][:2] == ["imp|k|1|fee|0", 1000], r
    assert len(r["unsupported"]) == 1, r
    assert s.query_rows("SELECT COUNT(*) AS n, SUM(fee) AS s FROM t WHERE k = 2 AND fee > 0") == [(0, None)]
    used = s.laws_used()
    assert any(u.startswith("law imp|k|2|fee|0") for u in used), used
    s.set_laws_enabled(False)
    assert s.query_rows("SELECT COUNT(*) AS n, SUM(fee) AS s FROM t WHERE k = 2 AND fee > 0") == [(0, None)]
    assert s.laws_used() == []
print("py laws smoke: ok", r["rows"], "rows,", r["verify_ms"], "ms")
