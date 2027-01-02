//! Round 2026-12-26 gaps: `x::type` cast in the default dialect, `SELECT DISTINCT ON (..)`,
//! and `MODE() WITHIN GROUP (ORDER BY ..)`. Expected values cross-checked against DuckDB 2.0.1
//! (DISTINCT ON / MODE tie = smallest in the ordering, as in Postgres).
use kore_core::{Column, ColumnData, DataBlock, DICT_NULL};
use kore_sql::KqlContext;

fn ctx() -> KqlContext {
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..8).map(Some).collect()),
            Column::str_col(
                "g",
                ["a", "a", "a", "b", "b", "c", "c", "c"].iter().map(|s| Some(s.to_string())).collect(),
            ),
            Column::int64("v", vec![Some(10), Some(20), Some(20), Some(5), Some(5), Some(7), Some(7), Some(9)]),
            Column::str_col(
                "s",
                ["2026-01-02", "3.5", "x", "42", "2026-12-26", "-1", "0", "9"]
                    .iter()
                    .map(|s| Some(s.to_string()))
                    .collect(),
            ),
        ])
        .unwrap(),
    );
    c
}

fn rows(c: &KqlContext, sql: &str) -> Vec<String> {
    let b = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..b.num_rows)
        .map(|i| {
            b.columns
                .iter()
                .map(|col| match &col.data {
                    ColumnData::Int64(v) => format!("{:?}", v[i]),
                    ColumnData::Float64(v) => format!("{:?}", v[i]),
                    ColumnData::Bool(v) => format!("{:?}", v[i]),
                    ColumnData::Str(v) => format!("{:?}", v[i]),
                    ColumnData::StrDict { codes, dict } => format!(
                        "{:?}",
                        if codes[i] == DICT_NULL { None } else { Some(dict[codes[i] as usize].clone()) }
                    ),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

#[test]
fn double_colon_cast_default_dialect() {
    let c = ctx();
    assert_eq!(rows(&c, "SELECT '42'::INT AS x"), ["Some(42)"]);
    assert_eq!(rows(&c, "SELECT v::DOUBLE AS x FROM t WHERE id = 0"), ["Some(10.0)"]);
    assert_eq!(rows(&c, "SELECT s::INT AS x FROM t WHERE id = 3"), ["Some(42)"]);
    assert_eq!(rows(&c, "SELECT (v + 1)::TEXT AS x FROM t WHERE id = 0"), ["Some(\"11\")"]);
    // chained casts and cast of a cast
    assert_eq!(rows(&c, "SELECT '42'::INT::TEXT AS x"), ["Some(\"42\")"]);
    // invalid cast stays loud, never silent NULL
    assert!(c.query("SELECT 'abc'::INT AS x").is_err());
    // :: binds tighter than arithmetic: (1+2)::TEXT is '3', 1 + '2'::INT is 3
    assert_eq!(rows(&c, "SELECT 1 + '2'::INT AS x"), ["Some(3)"]);
}

#[test]
fn distinct_on_first_row_per_key() {
    let c = ctx();
    // DuckDB: [('a',20),('b',5),('c',9)]
    assert_eq!(
        rows(&c, "SELECT DISTINCT ON (g) g, v FROM t ORDER BY g, v DESC"),
        ["Some(\"a\")|Some(20)", "Some(\"b\")|Some(5)", "Some(\"c\")|Some(9)"]
    );
    assert_eq!(
        rows(&c, "SELECT DISTINCT ON (g) g, v FROM t ORDER BY g, v ASC"),
        ["Some(\"a\")|Some(10)", "Some(\"b\")|Some(5)", "Some(\"c\")|Some(7)"]
    );
    // multi-column key
    // pairs: (a,10) (a,20) (b,5) (c,7) (c,9)
    assert_eq!(rows(&c, "SELECT DISTINCT ON (g, v) g, v, id FROM t ORDER BY g, v, id").len(), 5);
    // LIMIT applies after DISTINCT ON, not before
    assert_eq!(rows(&c, "SELECT DISTINCT ON (g) g, v FROM t ORDER BY g, v DESC LIMIT 2").len(), 2);
    // key need not be projected
    assert_eq!(rows(&c, "SELECT DISTINCT ON (g) v FROM t ORDER BY g, v DESC"), ["Some(20)", "Some(5)", "Some(9)"]);
    // plain DISTINCT still works
    assert_eq!(rows(&c, "SELECT DISTINCT g FROM t ORDER BY g").len(), 3);
}

#[test]
fn mode_within_group() {
    let c = ctx();
    // values 10,20,20,5,5,7,7,9: 20/5/7 tie at 2 -> smallest in ORDER BY ordering (DuckDB/Postgres)
    assert_eq!(rows(&c, "SELECT MODE() WITHIN GROUP (ORDER BY v) AS m FROM t"), ["Some(5)"]);
    assert_eq!(rows(&c, "SELECT MODE() WITHIN GROUP (ORDER BY v DESC) AS m FROM t"), ["Some(20)"]);
    assert_eq!(
        rows(&c, "SELECT g, MODE() WITHIN GROUP (ORDER BY v) AS m FROM t GROUP BY g ORDER BY g"),
        ["Some(\"a\")|Some(20)", "Some(\"b\")|Some(5)", "Some(\"c\")|Some(7)"]
    );
    // plain MODE(x) unchanged (first-seen tie)
    assert_eq!(rows(&c, "SELECT MODE(v) AS m FROM t"), ["Some(20)"]);
    // empty / all-NULL -> NULL, not an error or a made-up value
    assert_eq!(rows(&c, "SELECT MODE() WITHIN GROUP (ORDER BY v) AS m FROM t WHERE v > 1000"), ["None"]);
}
