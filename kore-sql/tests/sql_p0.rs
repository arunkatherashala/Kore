//! SQL P0 correctness items (docs/SQL_P0.md). Synthetic data; expected values written by hand.

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

// id  d           code cd  cdn  v     s
// 0   2021-03-01  B    y   y    5     m
// 1   2020-01-15  A    x   x    3     NULL
// 2   2021-07-09  A    x   x    NULL  a
// 3   2020-11-30  B    y   y    3     z
// 4   2022-02-02  A    z   z    1     b
// 5   2020-05-05  A    x   x    3     a
// 6   2021-01-01  C    y   y    5     NULL
// 7   2022-08-08  B    x   NULL NULL  c
// 8   2020-02-02  B    z   z    1     a
// 9   2021-12-12  A    y   y    5     q
fn ctx() -> KqlContext {
    let s = |v: &[Option<&str>]| v.iter().map(|x| x.map(String::from)).collect::<Vec<_>>();
    let d = s(&[
        Some("2021-03-01"),
        Some("2020-01-15"),
        Some("2021-07-09"),
        Some("2020-11-30"),
        Some("2022-02-02"),
        Some("2020-05-05"),
        Some("2021-01-01"),
        Some("2022-08-08"),
        Some("2020-02-02"),
        Some("2021-12-12"),
    ]);
    let code = s(&[
        Some("B"),
        Some("A"),
        Some("A"),
        Some("B"),
        Some("A"),
        Some("A"),
        Some("C"),
        Some("B"),
        Some("B"),
        Some("A"),
    ]);
    let dict: Vec<String> = vec!["y".into(), "x".into(), "z".into()];
    let cd: Vec<u32> = vec![0, 1, 1, 0, 2, 1, 0, 1, 2, 0];
    let mut cdn = cd.clone();
    cdn[7] = u32::MAX;
    let v = vec![Some(5), Some(3), None, Some(3), Some(1), Some(3), Some(5), None, Some(1), Some(5)];
    let txt = s(&[Some("m"), None, Some("a"), Some("z"), Some("b"), Some("a"), None, Some("c"), Some("a"), Some("q")]);
    let block = DataBlock::new(vec![
        Column::int64("id", (0..10).map(Some).collect()),
        Column::str_col("d", d),
        Column::str_col("code", code),
        Column::str_dict("cd", cd, dict.clone()),
        Column::str_dict("cdn", cdn, dict),
        Column::int64("v", v),
        Column::str_col("s", txt),
    ])
    .unwrap();
    let mut c = KqlContext::new();
    c.register("t", block);
    c
}

fn cell(c: &ColumnData, r: usize) -> String {
    match c {
        ColumnData::Int64(v) => v[r].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Float64(v) => v[r].map_or("NULL".into(), |x| format!("{x:?}")),
        ColumnData::Bool(v) => v[r].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Str(v) => v[r].clone().unwrap_or_else(|| "NULL".into()),
        ColumnData::StrDict { codes, dict } => {
            if codes[r] == u32::MAX {
                "NULL".into()
            } else {
                dict[codes[r] as usize].clone()
            }
        }
    }
}

/// Rows as `a|b|c` strings.
fn rows(ctx: &KqlContext, sql: &str) -> Vec<String> {
    let b = ctx.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..b.num_rows).map(|r| b.columns.iter().map(|c| cell(&c.data, r)).collect::<Vec<_>>().join("|")).collect()
}

fn ids(ctx: &KqlContext, sql: &str) -> Vec<i64> {
    rows(ctx, sql).iter().map(|r| r.split('|').next().unwrap().parse().unwrap()).collect()
}

fn type_name(c: &ColumnData) -> &'static str {
    match c {
        ColumnData::Int64(_) => "Int64",
        ColumnData::Float64(_) => "Float64",
        ColumnData::Bool(_) => "Bool",
        ColumnData::Str(_) => "Str",
        ColumnData::StrDict { .. } => "StrDict",
    }
}

/// Type and rows of one result column.
fn col(ctx: &KqlContext, sql: &str, i: usize) -> (&'static str, Vec<String>) {
    let b = ctx.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let c = &b.columns[i].data;
    (type_name(c), (0..b.num_rows).map(|r| cell(c, r)).collect())
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

// ─── 1. multi-column ORDER BY ────────────────────────────────────────────────

#[test]
fn p0_order_by_grouped_aliases_two_keys() {
    let c = ctx();
    assert_eq!(
        rows(&c, "SELECT SUBSTR(d,1,4) AS yr, code, COUNT(*) n FROM t GROUP BY 1,2 ORDER BY yr, code"),
        strs(&["2020|A|2", "2020|B|2", "2021|A|2", "2021|B|1", "2021|C|1", "2022|A|1", "2022|B|1"])
    );
    assert_eq!(
        rows(&c, "SELECT SUBSTR(d,1,4) AS yr, code, COUNT(*) n FROM t GROUP BY 1,2 ORDER BY yr DESC, code"),
        strs(&["2022|A|1", "2022|B|1", "2021|A|2", "2021|B|1", "2021|C|1", "2020|A|2", "2020|B|2"])
    );
}

#[test]
fn p0_order_by_three_keys_mixed_directions() {
    let c = ctx();
    assert_eq!(
        rows(&c, "SELECT SUBSTR(d,1,4) AS yr, code, COUNT(*) n FROM t GROUP BY 1,2 ORDER BY n DESC, yr, code DESC"),
        strs(&["2020|B|2", "2020|A|2", "2021|A|2", "2021|C|1", "2021|B|1", "2022|B|1", "2022|A|1"])
    );
    // plain columns, no NULL in the keys
    assert_eq!(ids(&c, "SELECT id FROM t ORDER BY code DESC, d DESC, id"), vec![6, 7, 0, 3, 8, 4, 9, 2, 5, 1]);
}

#[test]
fn p0_order_by_nulls() {
    let c = ctx();
    assert_eq!(
        ids(&c, "SELECT id, v, code FROM t ORDER BY v DESC NULLS LAST, code, id"),
        vec![9, 0, 6, 1, 5, 3, 4, 8, 2, 7]
    );
    assert_eq!(
        ids(&c, "SELECT id, v, code FROM t ORDER BY v DESC NULLS FIRST, code, id"),
        vec![2, 7, 9, 0, 6, 1, 5, 3, 4, 8]
    );
    // default NULL placement (Spark): first ascending, last descending
    assert_eq!(ids(&c, "SELECT id, v, code FROM t ORDER BY v, code, id"), vec![2, 7, 4, 8, 1, 5, 3, 9, 0, 6]);
    assert_eq!(ids(&c, "SELECT id FROM t ORDER BY s NULLS FIRST, v DESC, id"), vec![6, 1, 5, 8, 2, 4, 7, 0, 9, 3]);
    assert_eq!(ids(&c, "SELECT id FROM t ORDER BY s DESC NULLS LAST, v, id DESC"), vec![3, 9, 0, 7, 4, 2, 8, 5, 1, 6]);
}

#[test]
fn p0_order_by_dictionary_text() {
    let c = ctx();
    assert_eq!(ids(&c, "SELECT id FROM t ORDER BY cd DESC, d"), vec![8, 4, 3, 6, 0, 9, 1, 5, 2, 7]);
    assert_eq!(ids(&c, "SELECT id FROM t ORDER BY cdn NULLS LAST, id"), vec![1, 2, 5, 0, 3, 6, 9, 4, 8, 7]);
    assert_eq!(ids(&c, "SELECT id FROM t ORDER BY cdn DESC, code, id DESC"), vec![4, 8, 9, 3, 0, 6, 5, 2, 1, 7]);
    assert_eq!(
        rows(&c, "SELECT cd, code, COUNT(*) FROM t GROUP BY cd, code ORDER BY cd DESC, code DESC"),
        strs(&["z|B|1", "z|A|1", "y|C|1", "y|B|2", "y|A|1", "x|B|1", "x|A|3"])
    );
}

#[test]
fn p0_order_by_expression_keys() {
    let c = ctx();
    assert_eq!(ids(&c, "SELECT id FROM t ORDER BY SUBSTR(d,1,4) DESC, code, id"), vec![4, 7, 2, 9, 0, 6, 1, 5, 3, 8]);
    assert_eq!(ids(&c, "SELECT id FROM t ORDER BY code, SUBSTR(d,6,2) DESC, id"), vec![9, 2, 5, 4, 1, 3, 7, 0, 8, 6]);
}

#[test]
fn p0_order_by_large_top_n_and_full() {
    let n = 60_000i64;
    let a: Vec<Option<i64>> = (0..n).map(|i| Some(i % 7)).collect();
    let b: Vec<Option<String>> = (0..n).map(|i| Some(format!("k{:02}", i % 11))).collect();
    let mut bn = b.clone();
    for i in (0..n as usize).step_by(13) {
        bn[i] = None;
    }
    let blk = DataBlock::new(vec![
        Column::int64("id", (0..n).map(Some).collect()),
        Column::int64("a", a),
        Column::str_col("b", b),
        Column::str_col("bn", bn),
    ])
    .unwrap();
    let mut c = KqlContext::new();
    c.register("big", blk);
    // a = 0 and b = k10: id = 21 (mod 77)
    assert_eq!(ids(&c, "SELECT id FROM big ORDER BY a, b DESC, id LIMIT 5"), vec![21, 98, 175, 252, 329]);
    assert_eq!(ids(&c, "SELECT id FROM big ORDER BY a DESC, b, id DESC LIMIT 3"), vec![59_961, 59_884, 59_807]);
    // NULLs in a key (every 13th bn), explicit NULLS LAST
    let top = ids(&c, "SELECT id FROM big ORDER BY a, bn DESC NULLS LAST, id LIMIT 5");
    let want: Vec<i64> = (0..n).filter(|i| i % 77 == 21 && i % 13 != 0).take(5).collect();
    assert_eq!(top, want);
    // full sort, no LIMIT: check the whole order against the keys
    let all = ids(&c, "SELECT id FROM big ORDER BY b DESC, a, id DESC");
    let mut want: Vec<i64> = (0..n).collect();
    want.sort_by(|x, y| (y % 11).cmp(&(x % 11)).then((x % 7).cmp(&(y % 7))).then(y.cmp(x)));
    assert_eq!(all, want);
}

// ─── 2. leftover tokens ──────────────────────────────────────────────────────

fn err(ctx: &KqlContext, sql: &str) -> String {
    match ctx.query(sql) {
        Ok(b) => panic!("{sql}: expected an error, got {} rows", b.num_rows),
        Err(e) => e.to_string(),
    }
}

#[test]
fn p0_parser_rejects_trailing_tokens() {
    let c = ctx();
    for sql in [
        "SELECT code FROM t GROUP BY code garbage",
        "SELECT code FROM t GROUP BY code garbage more",
        "SELECT code FROM t WHERE v > 1 garbage",
        "SELECT code FROM t ORDER BY code garbage",
        "SELECT code FROM t ORDER BY code LIMIT 3 garbage",
        "SELECT code FROM t GROUP BY code HAVING COUNT(*) > 1 garbage",
        "SELECT code FROM t GROUP BY code)",
        "WITH x AS (SELECT code FROM t) SELECT code FROM x GROUP BY code garbage",
        "SELECT code FROM t UNION ALL SELECT code FROM t garbage more",
        "SELECT (SELECT MAX(v) FROM t garbage more) FROM t",
    ] {
        let e = err(&c, sql);
        assert!(e.to_lowercase().contains("unexpected") || e.to_lowercase().contains("expected"), "{sql}: {e}");
    }
    let e = err(&c, "SELECT code FROM t GROUP BY code garbage");
    assert!(e.contains("garbage"), "error should name the token: {e}");
    // a trailing semicolon is fine
    assert_eq!(rows(&c, "SELECT COUNT(*) FROM t GROUP BY code ORDER BY 1;").len(), 3);
}

// ─── 3. text aggregates in other paths ───────────────────────────────────────

#[test]
fn p0_window_min_max_text() {
    let c = ctx();
    assert_eq!(
        rows(
            &c,
            "SELECT id, MIN(s) OVER (PARTITION BY code) mn, MAX(d) OVER (PARTITION BY code) mx FROM t ORDER BY id"
        ),
        strs(&[
            "0|a|2022-08-08",
            "1|a|2022-02-02",
            "2|a|2022-02-02",
            "3|a|2022-08-08",
            "4|a|2022-02-02",
            "5|a|2022-02-02",
            "6|NULL|2021-01-01",
            "7|a|2022-08-08",
            "8|a|2022-08-08",
            "9|a|2022-02-02"
        ])
    );
    assert_eq!(
        col(&c, "SELECT MAX(s) OVER (ORDER BY id) FROM t ORDER BY id", 0).1,
        strs(&["m", "m", "m", "z", "z", "z", "z", "z", "z", "z"])
    );
    assert_eq!(
        col(&c, "SELECT MIN(d) OVER (ORDER BY id) FROM t ORDER BY id", 0).1,
        strs(&[
            "2021-03-01",
            "2020-01-15",
            "2020-01-15",
            "2020-01-15",
            "2020-01-15",
            "2020-01-15",
            "2020-01-15",
            "2020-01-15",
            "2020-01-15",
            "2020-01-15"
        ])
    );
    assert_eq!(rows(&c, "SELECT id, MIN(cd) OVER (PARTITION BY code), MAX(cd) OVER (PARTITION BY code), MIN(cdn) OVER (PARTITION BY code) FROM t ORDER BY id"),
        strs(&["0|x|z|y", "1|x|z|x", "2|x|z|x", "3|x|z|y", "4|x|z|x", "5|x|z|x", "6|y|y|y", "7|x|z|y", "8|x|z|y", "9|x|z|x"]));
}

#[test]
fn p0_correlated_subquery_text_aggregates() {
    let c = ctx();
    assert_eq!(rows(&c, "SELECT code, (SELECT MAX(s) FROM t t2 WHERE t2.code = t1.code) mx, (SELECT MIN(d) FROM t t2 WHERE t2.code = t1.code) mn FROM (SELECT DISTINCT code FROM t) t1 ORDER BY code"),
        strs(&["A|q|2020-01-15", "B|z|2020-02-02", "C|NULL|2021-01-01"]));
    assert_eq!(rows(&c, "SELECT code, (SELECT MAX(cd) FROM t t2 WHERE t2.code = t1.code) FROM (SELECT DISTINCT code FROM t) t1 ORDER BY code"),
        strs(&["A|z", "B|z", "C|y"]));
    assert_eq!(
        ids(&c, "SELECT id FROM t WHERE d = (SELECT MAX(d) FROM t t2 WHERE t2.code = t.code) ORDER BY id"),
        vec![4, 6, 7]
    );
    // in WHERE the old code decorrelated these into one f64 per key: text became 0 / NULL and no row matched
    assert_eq!(
        ids(&c, "SELECT id FROM t t1 WHERE d = (SELECT MAX(d) FROM t t2 WHERE t2.code = t1.code) ORDER BY id"),
        vec![4, 6, 7]
    );
    assert_eq!(
        ids(&c, "SELECT id FROM t t1 WHERE s = (SELECT MAX(s) FROM t t2 WHERE t2.code = t1.code) ORDER BY id"),
        vec![3, 9]
    );
    assert_eq!(
        ids(&c, "SELECT id FROM t t1 WHERE d > (SELECT MIN(d) FROM t t2 WHERE t2.code = t1.code) ORDER BY id"),
        vec![0, 2, 3, 4, 5, 7, 9]
    );
    assert_eq!(
        ids(&c, "SELECT id FROM t t1 WHERE cd = (SELECT MAX(cd) FROM t t2 WHERE t2.code = t1.code) ORDER BY id"),
        vec![4, 6, 8]
    );
    assert_eq!(
        ids(
            &c,
            "SELECT id FROM t t1 WHERE d = (SELECT MAX(d) FROM t t2 WHERE t2.code = t1.code AND t2.v > 1) ORDER BY id"
        ),
        vec![0, 6, 9]
    );
    // numeric aggregates keep the decorrelated path
    assert_eq!(
        ids(&c, "SELECT id FROM t t1 WHERE v = (SELECT MAX(v) FROM t t2 WHERE t2.code = t1.code) ORDER BY id"),
        vec![0, 6, 9]
    );
    assert_eq!(rows(&c, "SELECT (SELECT MAX(s) FROM t), (SELECT MIN(d) FROM t)"), strs(&["z|2020-01-15"]));
}

#[test]
fn p0_string_agg_dictionary() {
    let c = ctx();
    assert_eq!(
        rows(&c, "SELECT code, STRING_AGG(cd, ',') FROM t GROUP BY code ORDER BY code"),
        strs(&["A|x,x,z,x,y", "B|y,y,x,z", "C|y"])
    );
    assert_eq!(
        rows(&c, "SELECT code, STRING_AGG(cdn, ',') FROM t GROUP BY code ORDER BY code"),
        strs(&["A|x,x,z,x,y", "B|y,y,z", "C|y"])
    );
    assert_eq!(rows(&c, "SELECT STRING_AGG(cd, '|') FROM t"), strs(&["y|x|x|y|z|x|y|x|z|y"]));
}

// ─── 4. COUNT is Int64 everywhere ────────────────────────────────────────────

fn ints(ctx: &KqlContext, sql: &str, i: usize) -> Vec<String> {
    let (t, v) = col(ctx, sql, i);
    assert_eq!(t, "Int64", "{sql}: column {i} type");
    v
}

#[test]
fn p0_count_int64_group_global_having_order() {
    let c = ctx();
    let q = "SELECT code, COUNT(*), COUNT(s), COUNT(DISTINCT s), COUNT(DISTINCT cd) FROM t GROUP BY code ORDER BY code";
    assert_eq!(ints(&c, q, 1), strs(&["5", "4", "1"]));
    assert_eq!(ints(&c, q, 2), strs(&["4", "4", "0"]));
    assert_eq!(ints(&c, q, 3), strs(&["3", "4", "0"]));
    assert_eq!(ints(&c, q, 4), strs(&["3", "3", "1"]));
    let g = "SELECT COUNT(*), COUNT(v), COUNT(DISTINCT v), COUNT(DISTINCT cd), COUNT(DISTINCT s) FROM t";
    for (i, want) in ["10", "8", "3", "3", "6"].iter().enumerate() {
        assert_eq!(ints(&c, g, i), strs(&[want]));
    }
    assert_eq!(
        ints(&c, "SELECT code, COUNT(*) n FROM t GROUP BY code HAVING COUNT(*) > 1 ORDER BY code", 1),
        strs(&["5", "4"])
    );
    assert_eq!(
        ints(
            &c,
            "SELECT code, COUNT(DISTINCT s) n FROM t GROUP BY code HAVING COUNT(DISTINCT s) >= 3 ORDER BY code",
            1
        ),
        strs(&["3", "4"])
    );
    assert_eq!(rows(&c, "SELECT code, COUNT(*) n FROM t GROUP BY code ORDER BY n DESC"), strs(&["A|5", "B|4", "C|1"]));
    assert_eq!(ints(&c, "SELECT code, COUNT(*) FROM t GROUP BY code ORDER BY COUNT(*)", 1), strs(&["1", "4", "5"]));
    assert_eq!(
        ints(&c, "SELECT code, COUNT(DISTINCT s) n FROM t GROUP BY code ORDER BY n DESC, code", 1),
        strs(&["4", "3", "0"])
    );
    // a larger table (other aggregation paths)
    let n = 60_000i64;
    let blk = DataBlock::new(vec![
        Column::int64("a", (0..n).map(|i| Some(i % 7)).collect()),
        Column::str_col("b", (0..n).map(|i| Some(format!("k{:02}", i % 11))).collect()),
    ])
    .unwrap();
    let mut c2 = KqlContext::new();
    c2.register("big", blk);
    assert_eq!(
        ints(&c2, "SELECT a, COUNT(*), COUNT(DISTINCT b) FROM big GROUP BY a ORDER BY a", 1),
        strs(&["8572", "8572", "8572", "8571", "8571", "8571", "8571"])
    );
    assert_eq!(ints(&c2, "SELECT a, COUNT(*), COUNT(DISTINCT b) FROM big GROUP BY a ORDER BY a", 2), strs(&["11"; 7]));
    assert_eq!(ints(&c2, "SELECT COUNT(*), COUNT(DISTINCT b) FROM big", 1), strs(&["11"]));
    assert_eq!(
        ints(&c2, "SELECT b, COUNT(*) FROM big WHERE a = 0 GROUP BY b HAVING COUNT(*) > 0 ORDER BY b LIMIT 1", 1),
        strs(&["780"])
    );
}

#[test]
fn p0_count_int64_window_and_subqueries() {
    let c = ctx();
    assert_eq!(
        ints(&c, "SELECT id, COUNT(*) OVER (PARTITION BY code) FROM t ORDER BY id", 1),
        strs(&["4", "5", "5", "4", "5", "5", "1", "4", "4", "5"])
    );
    assert_eq!(
        ints(&c, "SELECT id, COUNT(s) OVER (PARTITION BY code) FROM t ORDER BY id", 1),
        strs(&["4", "4", "4", "4", "4", "4", "0", "4", "4", "4"])
    );
    assert_eq!(
        ints(&c, "SELECT id, COUNT(*) OVER (ORDER BY id) FROM t ORDER BY id", 1),
        strs(&["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"])
    );
    assert_eq!(ints(&c, "SELECT (SELECT COUNT(*) FROM t)", 0), strs(&["10"]));
    assert_eq!(ints(&c, "SELECT (SELECT COUNT(DISTINCT s) FROM t)", 0), strs(&["6"]));
    let q = "SELECT code, (SELECT COUNT(*) FROM t t2 WHERE t2.code = t1.code), (SELECT COUNT(DISTINCT s) FROM t t2 WHERE t2.code = t1.code) FROM (SELECT DISTINCT code FROM t) t1 ORDER BY code";
    assert_eq!(ints(&c, q, 1), strs(&["5", "4", "1"]));
    assert_eq!(ints(&c, q, 2), strs(&["3", "4", "0"]));
    assert_eq!(
        ints(&c, "SELECT n FROM (SELECT code, COUNT(*) n FROM t GROUP BY code) x ORDER BY n", 0),
        strs(&["1", "4", "5"])
    );
    assert_eq!(
        ints(&c, "WITH x AS (SELECT code, COUNT(DISTINCT s) n FROM t GROUP BY code) SELECT n FROM x ORDER BY n", 0),
        strs(&["0", "3", "4"])
    );
}

// ─── 5. CAST ─────────────────────────────────────────────────────────────────

/// `Ok((type, value))` or `Err(message)` for a one-value query.
fn one(ctx: &KqlContext, sql: &str) -> Result<(&'static str, String), String> {
    ctx.query(sql).map(|b| (type_name(&b.columns[0].data), cell(&b.columns[0].data, 0))).map_err(|e| e.to_string())
}

/// Bad input must give NULL or an error, never a value.
fn null_or_err(ctx: &KqlContext, sql: &str) {
    if let Ok((t, v)) = one(ctx, sql) {
        assert_eq!(v, "NULL", "{sql}: silent value of type {t}");
    }
}

#[test]
fn p0_cast_text_to_number() {
    let c = ctx();
    assert_eq!(one(&c, "SELECT CAST('12.5' AS DOUBLE)"), Ok(("Float64", "12.5".into())));
    assert_eq!(one(&c, "SELECT CAST('1e3' AS DOUBLE)"), Ok(("Float64", "1000.0".into())));
    assert_eq!(one(&c, "SELECT CAST('-0.25' AS DOUBLE)"), Ok(("Float64", "-0.25".into())));
    assert_eq!(one(&c, "SELECT CAST('12' AS BIGINT)"), Ok(("Int64", "12".into())));
    assert_eq!(one(&c, "SELECT CAST('-12' AS BIGINT)"), Ok(("Int64", "-12".into())));
    for bad in ["'abc'", "'12abc'", "''", "'1.2.3'", "'--1'"] {
        null_or_err(&c, &format!("SELECT CAST({bad} AS DOUBLE)"));
        null_or_err(&c, &format!("SELECT CAST({bad} AS BIGINT)"));
    }
    null_or_err(&c, "SELECT CAST('9223372036854775808' AS BIGINT)");
    // a fractional text to BIGINT: Spark truncates to 12; NULL or an error is also not a wrong value
    if let Ok((_, v)) = one(&c, "SELECT CAST('12.7' AS BIGINT)") {
        assert!(v == "12" || v == "NULL", "CAST('12.7' AS BIGINT) = {v}");
    }
    // columns: text that is not a number is NULL, not 0
    assert_eq!(col(&c, "SELECT TRY_CAST(s AS DOUBLE) FROM t ORDER BY id", 0).1, strs(&["NULL"; 10]));
    assert_eq!(col(&c, "SELECT TRY_CAST(code AS BIGINT) FROM t ORDER BY id", 0).1, strs(&["NULL"; 10]));
    assert_eq!(col(&c, "SELECT TRY_CAST(cd AS BIGINT) FROM t ORDER BY id", 0).1, strs(&["NULL"; 10]));
    assert_eq!(rows(&c, "SELECT COUNT(*) FROM t WHERE TRY_CAST(s AS DOUBLE) = 0"), strs(&["0"]));
}

#[test]
fn p0_cast_number_to_number_and_text() {
    let c = ctx();
    assert_eq!(one(&c, "SELECT CAST(3.9 AS BIGINT)"), Ok(("Int64", "3".into())));
    assert_eq!(one(&c, "SELECT CAST(-3.9 AS BIGINT)"), Ok(("Int64", "-3".into())));
    assert_eq!(one(&c, "SELECT CAST(7 AS DOUBLE)"), Ok(("Float64", "7.0".into())));
    assert_eq!(one(&c, "SELECT CAST(42 AS VARCHAR)"), Ok(("Str", "42".into())));
    assert_eq!(one(&c, "SELECT CAST(-7 AS VARCHAR)"), Ok(("Str", "-7".into())));
    assert_eq!(one(&c, "SELECT CAST(1.5 AS VARCHAR)"), Ok(("Str", "1.5".into())));
    assert_eq!(
        col(&c, "SELECT CAST(v AS VARCHAR) FROM t ORDER BY id", 0),
        ("Str", strs(&["5", "3", "NULL", "3", "1", "3", "5", "NULL", "1", "5"]))
    );
    assert_eq!(
        col(&c, "SELECT CAST(CAST(v AS VARCHAR) AS BIGINT) FROM t ORDER BY id", 0),
        ("Int64", strs(&["5", "3", "NULL", "3", "1", "3", "5", "NULL", "1", "5"]))
    );
}

#[test]
fn p0_cast_text_dates() {
    let c = ctx();
    assert_eq!(one(&c, "SELECT CAST('2021-03-01' AS DATE)").map(|x| x.1), Ok("2021-03-01".into()));
    assert_eq!(one(&c, "SELECT CAST('2021-03-01 10:20:30' AS DATE)").map(|x| x.1), Ok("2021-03-01".into()));
    for bad in ["'2021-02-30'", "'2021-13-01'", "'garbage'", "''", "'2021-3-x'"] {
        null_or_err(&c, &format!("SELECT CAST({bad} AS DATE)"));
    }
    assert_eq!(rows(&c, "SELECT COUNT(*) FROM t WHERE CAST(d AS DATE) >= DATE '2021-07-01'"), strs(&["4"]));
    assert_eq!(rows(&c, "SELECT MAX(CAST(d AS DATE)) FROM t"), strs(&["2022-08-08"]));
    assert_eq!(col(&c, "SELECT TRY_CAST(code AS DATE) FROM t ORDER BY id", 0).1, strs(&["NULL"; 10]));
}

// ─── 6. GROUP BY expression / ordinal ────────────────────────────────────────

#[test]
fn p0_group_by_expression_and_ordinal() {
    let c = ctx();
    let want = strs(&["2020|4", "2021|4", "2022|2"]);
    assert_eq!(rows(&c, "SELECT SUBSTR(d,1,4), COUNT(*) FROM t GROUP BY SUBSTR(d,1,4) ORDER BY 1"), want);
    assert_eq!(rows(&c, "SELECT SUBSTR(d,1,4) yr, COUNT(*) FROM t GROUP BY 1 ORDER BY yr"), want);
    assert_eq!(
        rows(&c, "SELECT v * 2 AS w, COUNT(*) FROM t GROUP BY v * 2 ORDER BY w"),
        strs(&["NULL|2", "2|2", "6|3", "10|3"])
    );
    assert_eq!(
        rows(&c, "SELECT code, SUBSTR(d,1,4) yr, SUM(v) FROM t GROUP BY code, 2 ORDER BY 1, 2"),
        strs(&["A|2020|6", "A|2021|5", "A|2022|1", "B|2020|4", "B|2021|5", "B|2022|NULL", "C|2021|5"])
    );
    assert_eq!(rows(&c, "SELECT CASE WHEN v >= 3 THEN 'hi' ELSE 'lo' END AS k, COUNT(*) FROM t GROUP BY CASE WHEN v >= 3 THEN 'hi' ELSE 'lo' END ORDER BY k"),
        strs(&["hi|6", "lo|4"]));
    assert_eq!(
        rows(&c, "SELECT UPPER(cd), COUNT(*) FROM t GROUP BY UPPER(cd) ORDER BY 1"),
        strs(&["X|4", "Y|4", "Z|2"])
    );
    assert_eq!(rows(&c, "SELECT COUNT(*), code FROM t GROUP BY 2 ORDER BY 2"), strs(&["5|A", "4|B", "1|C"]));
    err(&c, "SELECT code, COUNT(*) FROM t GROUP BY 3");
    err(&c, "SELECT code, COUNT(*) FROM t GROUP BY 0");
    let n = 60_000i64;
    let blk = DataBlock::new(vec![Column::int64("a", (0..n).map(|i| Some(i % 7)).collect())]).unwrap();
    let mut c2 = KqlContext::new();
    c2.register("big", blk);
    assert_eq!(rows(&c2, "SELECT a % 2, COUNT(*) FROM big GROUP BY 1 ORDER BY 1"), strs(&["0|34286", "1|25714"]));
    assert_eq!(
        rows(&c2, "SELECT a % 2 AS p, COUNT(*) FROM big GROUP BY a % 2 ORDER BY p"),
        strs(&["0|34286", "1|25714"])
    );
}

// ─── review regressions: 27 groups of (year, code) ───────────────────────────

/// Years 2018..2026 x codes A/B/C = 27 groups. Group (yi, ci) has n = 1 + (yi + ci) % 3 rows; its row k (0-based)
/// has d = <year>-0<k+1>-0<k+1>, name = n<k % 2>, v = k + 1. So per group: COUNT = n, COUNT(DISTINCT name) =
/// min(n, 2), MIN(d) = <year>-01-01, MAX(d) = <year>-0n-0n, SUM(v) = n(n+1)/2. Rows are stored out of order.
fn ctx27() -> (KqlContext, Vec<(i64, &'static str, i64)>) {
    let codes = ["A", "B", "C"];
    let mut groups = Vec::new();
    for yi in 0..9i64 {
        for (ci, code) in codes.iter().enumerate() {
            groups.push((2018 + yi, *code, 1 + (yi + ci as i64) % 3));
        }
    }
    let (mut d, mut code, mut name, mut v) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for k in 0..3i64 {
        for &(y, c, n) in groups.iter().rev() {
            if k < n {
                d.push(Some(format!("{y}-0{}-0{}", k + 1, k + 1)));
                code.push(Some(c.to_string()));
                name.push(Some(format!("n{}", k % 2)));
                v.push(Some(k + 1));
            }
        }
    }
    let blk = DataBlock::new(vec![
        Column::str_col("d", d),
        Column::str_col("code", code),
        Column::str_col("name", name),
        Column::int64("v", v),
    ])
    .unwrap();
    let mut c = KqlContext::new();
    c.register("t27", blk);
    (c, groups)
}

fn want27(groups: &[(i64, &str, i64)]) -> Vec<String> {
    groups
        .iter()
        .map(|&(y, c, n)| format!("{y}|{c}|{n}|{}|{y}-01-01|{y}-0{n}-0{n}|{}", n.min(2), n * (n + 1) / 2))
        .collect()
}

#[test]
fn p0_review_group_by_substr_code_27_groups() {
    let (c, groups) = ctx27();
    let want = want27(&groups);
    assert_eq!(want.len(), 27);
    for q in [
        "SELECT SUBSTR(d,1,4) AS yr, code, COUNT(*) n, COUNT(DISTINCT name) nd, MIN(d) mn, MAX(d) mx, SUM(v) sv FROM t27 GROUP BY SUBSTR(d,1,4), code ORDER BY yr, code",
        "SELECT SUBSTR(d,1,4) AS yr, code, COUNT(*) n, COUNT(DISTINCT name) nd, MIN(d) mn, MAX(d) mx, SUM(v) sv FROM t27 GROUP BY 1, 2 ORDER BY yr, code",
        "SELECT SUBSTR(d,1,4) AS yr, code, COUNT(*) n, COUNT(DISTINCT name) nd, MIN(d) mn, MAX(d) mx, SUM(v) sv FROM t27 GROUP BY SUBSTR(d,1,4), code ORDER BY 1, 2",
    ] {
        assert_eq!(rows(&c, q), want, "{q}");
        for i in [2, 3, 6] { assert_eq!(col(&c, q, i).0, "Int64", "{q}: column {i}"); }
    }
    let mut desc = want.clone();
    desc.reverse();
    assert_eq!(rows(&c, "SELECT SUBSTR(d,1,4) AS yr, code, COUNT(*) n, COUNT(DISTINCT name) nd, MIN(d) mn, MAX(d) mx, SUM(v) sv FROM t27 GROUP BY 1, 2 ORDER BY yr DESC, code DESC"), desc);
    // code first, then year: a different order of the same 27 rows
    let mut by_code = want.clone();
    by_code.sort_by(|a, b| a[5..6].cmp(&b[5..6]).then(a[..4].cmp(&b[..4])));
    assert_eq!(rows(&c, "SELECT SUBSTR(d,1,4) AS yr, code, COUNT(*) n, COUNT(DISTINCT name) nd, MIN(d) mn, MAX(d) mx, SUM(v) sv FROM t27 GROUP BY 1, 2 ORDER BY code, yr"), by_code);
}

#[test]
fn p0_review_min_max_date_text_and_count_distinct() {
    let (c, _) = ctx27();
    assert_eq!(
        rows(&c, "SELECT MIN(d), MAX(d), COUNT(DISTINCT name), COUNT(DISTINCT d) FROM t27"),
        strs(&["2018-01-01|2026-03-03|2|27"])
    );
    assert_eq!(
        rows(&c, "SELECT code, MIN(d), MAX(d), COUNT(DISTINCT name) FROM t27 GROUP BY code ORDER BY code"),
        strs(&["A|2018-01-01|2026-03-03|2", "B|2018-01-01|2026-01-01|2", "C|2018-01-01|2026-02-02|2"])
    );
}
