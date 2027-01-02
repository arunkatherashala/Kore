"""Suite B definitions (SQL, Polars, pandas) and the dialect rewrite rules of suite A."""
import re

# ── dialect rewrites: tried only after the original text raised an error, for any engine ──
REWRITES = [
    ("substring-from-for",
     lambda s: re.sub(r"(?i)\bsubstring\s*\(\s*([\w.]+)\s+from\s+(\d+)\s+for\s+(\d+)\s*\)", r"substring(\1, \2, \3)", s)),
    ("extract-year", lambda s: re.sub(r"(?i)\bextract\s*\(\s*year\s+from\s+([\w.]+)\s*\)", r"year(\1)", s)),
    ("derived-column-list",
     lambda s: re.sub(r"(?i)\)\s*as\s+c_orders\s*\(\s*c_custkey\s*,\s*c_count\s*\)", ") AS c_orders",
                      re.sub(r"(?i)count\(o_orderkey\)(?=\s+FROM)", "count(o_orderkey) AS c_count", s))
     if re.search(r"(?i)c_orders\s*\(", s) else s),
]


def rewrite(sql):
    """(rewritten sql, [names of the rules that changed it])."""
    used = []
    for name, rule in REWRITES:
        new = rule(sql)
        if new != sql:
            used.append(name)
            sql = new
    return sql, used


# ── suite B ──
X = "x.id1, x.id2, x.id3, x.id4, x.id5, x.id6, x.v1"
SQL = {
    "g1": "SELECT id1, sum(v1) AS v1 FROM g GROUP BY id1",
    "g2": "SELECT id1, id2, sum(v1) AS v1 FROM g GROUP BY id1, id2",
    "g3": "SELECT id3, sum(v1) AS v1, avg(v3) AS v3 FROM g GROUP BY id3",
    "g4": "SELECT id4, avg(v1) AS v1, avg(v2) AS v2, avg(v3) AS v3 FROM g GROUP BY id4",
    "g5": "SELECT id6, sum(v1) AS v1, sum(v2) AS v2, sum(v3) AS v3 FROM g GROUP BY id6",
    "g6": "SELECT id4, id5, median(v3) AS median_v3, stddev_samp(v3) AS sd_v3 FROM g GROUP BY id4, id5",
    "g7": "SELECT id3, max(v1) - min(v2) AS range_v1_v2 FROM g GROUP BY id3",
    "g8": ("SELECT id6, v3 AS largest2_v3 FROM (SELECT id6, v3, row_number() OVER (PARTITION BY id6 ORDER BY v3 DESC) "
           "AS order_v3 FROM g WHERE v3 IS NOT NULL) sub_query WHERE order_v3 <= 2"),
    "g9": "SELECT id2, id4, power(corr(v1, v2), 2) AS r2 FROM g GROUP BY id2, id4",
    "g10": ("SELECT id1, id2, id3, id4, id5, id6, sum(v3) AS v3, count(*) AS cnt FROM g "
            "GROUP BY id1, id2, id3, id4, id5, id6"),
    "j1": f"SELECT {X}, small.id4 AS small_id4, small.v2 FROM x JOIN small ON x.id1 = small.id1",
    "j2": (f"SELECT {X}, medium.id1 AS medium_id1, medium.id4 AS medium_id4, medium.id5 AS medium_id5, medium.v2 "
           "FROM x JOIN medium ON x.id2 = medium.id2"),
    "j3": (f"SELECT {X}, medium.id1 AS medium_id1, medium.id4 AS medium_id4, medium.id5 AS medium_id5, medium.v2 "
           "FROM x LEFT JOIN medium ON x.id2 = medium.id2"),
    "j4": (f"SELECT {X}, medium.id1 AS medium_id1, medium.id2 AS medium_id2, medium.id4 AS medium_id4, medium.v2 "
           "FROM x JOIN medium ON x.id5 = medium.id5"),
    "j5": (f"SELECT {X}, big.id1 AS big_id1, big.id2 AS big_id2, big.id4 AS big_id4, big.id5 AS big_id5, "
           "big.id6 AS big_id6, big.v2 FROM x JOIN big ON x.id3 = big.id3"),
}

IDS = ["id1", "id2", "id3", "id4", "id5", "id6"]
XCOLS = IDS + ["v1"]
# join -> (right table, join key, right columns kept, how)
JOINS = {
    "j1": ("small", "id1", ["id4", "v2"], "inner"),
    "j2": ("medium", "id2", ["id1", "id4", "id5", "v2"], "inner"),
    "j3": ("medium", "id2", ["id1", "id4", "id5", "v2"], "left"),
    "j4": ("medium", "id5", ["id1", "id2", "id4", "v2"], "inner"),
    "j5": ("big", "id3", ["id1", "id2", "id4", "id5", "id6", "v2"], "inner"),
}
# columns pandas reads per group-by question (its recommended `columns=`)
GCOLS = {"g1": ["id1", "v1"], "g2": ["id1", "id2", "v1"], "g3": ["id3", "v1", "v3"], "g4": ["id4", "v1", "v2", "v3"],
         "g5": ["id6", "v1", "v2", "v3"], "g6": ["id4", "id5", "v3"], "g7": ["id3", "v1", "v2"], "g8": ["id6", "v3"],
         "g9": ["id2", "id4", "v1", "v2"], "g10": IDS + ["v1", "v3"]}


def _renamed(table, cols):
    return {c: (c if c == "v2" else f"{table}_{c}") for c in cols}


def _join_output(qid):
    table, key, cols, _ = JOINS[qid]
    return XCOLS + [_renamed(table, cols)[c] for c in cols if c != key]


def polars_query(qid, frame):
    """frame(name) -> LazyFrame."""
    import polars as pl
    if qid in JOINS:
        table, key, cols, how = JOINS[qid]
        names = {c: n for c, n in _renamed(table, cols).items() if c != key}
        right = frame(table).select([key] + list(names)).rename(names)
        return frame("x").join(right, on=key, how=how).select(_join_output(qid))
    g = frame("g")
    if qid == "g1":
        return g.group_by("id1").agg(pl.sum("v1"))
    if qid == "g2":
        return g.group_by("id1", "id2").agg(pl.sum("v1"))
    if qid == "g3":
        return g.group_by("id3").agg(pl.sum("v1"), pl.mean("v3"))
    if qid == "g4":
        return g.group_by("id4").agg(pl.mean("v1"), pl.mean("v2"), pl.mean("v3"))
    if qid == "g5":
        return g.group_by("id6").agg(pl.sum("v1"), pl.sum("v2"), pl.sum("v3"))
    if qid == "g6":
        return g.group_by("id4", "id5").agg(pl.median("v3").alias("median_v3"), pl.std("v3").alias("sd_v3"))
    if qid == "g7":
        return g.group_by("id3").agg((pl.max("v1") - pl.min("v2")).alias("range_v1_v2"))
    if qid == "g8":
        return (g.drop_nulls("v3").group_by("id6").agg(pl.col("v3").top_k(2).alias("largest2_v3"))
                .explode("largest2_v3"))
    if qid == "g9":
        return g.group_by("id2", "id4").agg((pl.corr("v1", "v2") ** 2).alias("r2"))
    return g.group_by(IDS).agg(pl.sum("v3"), pl.len().alias("cnt"))


def pandas_columns(qid, table):
    if qid not in JOINS:
        return GCOLS[qid]
    right, key, cols, _ = JOINS[qid]
    return XCOLS if table == "x" else list(dict.fromkeys([key] + cols))


def pandas_query(qid, frame):
    """frame(name) -> DataFrame."""
    import pandas as pd
    if qid in JOINS:
        table, key, cols, how = JOINS[qid]
        names = {c: n for c, n in _renamed(table, cols).items() if c != key}
        right = frame(table)[[key] + list(names)].rename(columns=names)
        return frame("x").merge(right, on=key, how=how)[_join_output(qid)]
    g = frame("g")

    def by(keys):
        return g.groupby(keys, as_index=False, sort=False, observed=True, dropna=False)
    if qid == "g1":
        return by("id1").agg(v1=("v1", "sum"))
    if qid == "g2":
        return by(["id1", "id2"]).agg(v1=("v1", "sum"))
    if qid == "g3":
        return by("id3").agg(v1=("v1", "sum"), v3=("v3", "mean"))
    if qid == "g4":
        return by("id4").agg(v1=("v1", "mean"), v2=("v2", "mean"), v3=("v3", "mean"))
    if qid == "g5":
        return by("id6").agg(v1=("v1", "sum"), v2=("v2", "sum"), v3=("v3", "sum"))
    if qid == "g6":
        return by(["id4", "id5"]).agg(median_v3=("v3", "median"), sd_v3=("v3", "std"))
    if qid == "g7":
        r = by("id3").agg(max_v1=("v1", "max"), min_v2=("v2", "min"))
        r["range_v1_v2"] = r["max_v1"] - r["min_v2"]
        return r[["id3", "range_v1_v2"]]
    if qid == "g8":
        s = g[["id6", "v3"]].dropna(subset=["v3"]).sort_values("v3", ascending=False)
        return s.groupby("id6", sort=False).head(2)
    if qid == "g9":
        return g[["id2", "id4", "v1", "v2"]].groupby(["id2", "id4"], as_index=False, sort=False).apply(
            lambda d: pd.Series({"r2": d["v1"].corr(d["v2"]) ** 2}))
    return by(IDS).agg(v3=("v3", "sum"), cnt=("v1", "size"))
