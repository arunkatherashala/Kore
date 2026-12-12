//! Common warehouse SQL spellings: catalog.schema.table names, a trailing comma before FROM, and `expr::type` casts.

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

fn ctx() -> KqlContext {
    let mut c = KqlContext::new();
    c.register("t", DataBlock { num_rows: 3, columns: vec![
        Column { name: "a".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3)]) },
        Column { name: "f".into(), data: ColumnData::Float64(vec![Some(1.75), Some(-2.5), None]) },
        Column { name: "s".into(), data: ColumnData::Str(vec![Some("10".into()), Some("abcdef".into()), None]) },
    ]});
    c
}

fn rows(c: &KqlContext, sql: &str) -> Vec<String> {
    let b = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..b.num_rows).map(|r| b.columns.iter().map(|col| format!("{:?}", col.data.get_value(r))).collect::<Vec<_>>().join("|")).collect()
}

#[test]
fn three_part_table_names() {
    let c = ctx();
    let want = rows(&c, "SELECT a FROM t ORDER BY a");
    assert_eq!(rows(&c, "SELECT a FROM db.t ORDER BY a"), want);
    assert_eq!(rows(&c, "SELECT a FROM cat.db.t ORDER BY a"), want);
    assert_eq!(rows(&c, "SELECT x.a FROM cat.db.t x ORDER BY x.a"), want);
    assert_eq!(rows(&c, "SELECT x.a FROM cat.db.t AS x JOIN cat.db.t y ON x.a = y.a ORDER BY x.a"), want);
    assert!(c.query("SELECT a FROM db.missing").is_err());
}

#[test]
fn exact_dotted_name_wins() {
    let mut c = ctx();
    c.register("db.t", DataBlock { num_rows: 1, columns: vec![Column { name: "a".into(), data: ColumnData::Int64(vec![Some(9)]) }] });
    assert_eq!(rows(&c, "SELECT a FROM db.t"), rows(&c, "SELECT 9 AS a"));
    assert_eq!(rows(&c, "SELECT COUNT(*) FROM t"), rows(&c, "SELECT 3"));
}

#[test]
fn trailing_comma_before_from() {
    let c = ctx();
    assert_eq!(rows(&c, "SELECT a, s, FROM t ORDER BY a"), rows(&c, "SELECT a, s FROM t ORDER BY a"));
    assert!(c.query("SELECT a, , s FROM t").is_err());
}

#[test]
fn double_colon_cast_matches_cast() {
    let c = ctx();
    for (short, long) in [
        ("SELECT a::varchar FROM t ORDER BY a", "SELECT CAST(a AS varchar) FROM t ORDER BY a"),
        ("SELECT s::varchar(3) FROM t ORDER BY a", "SELECT CAST(s AS varchar(3)) FROM t ORDER BY a"),
        ("SELECT s::varchar() FROM t ORDER BY a", "SELECT CAST(s AS varchar) FROM t ORDER BY a"),
        ("SELECT f::int FROM t ORDER BY a", "SELECT CAST(f AS int) FROM t ORDER BY a"),
        ("SELECT f::decimal(10, 1) FROM t ORDER BY a", "SELECT CAST(f AS decimal(10, 1)) FROM t ORDER BY a"),
        ("SELECT a FROM t WHERE s::int = 10", "SELECT a FROM t WHERE CAST(s AS int) = 10"),
        ("SELECT (a + 1)::double * 2 FROM t ORDER BY a", "SELECT CAST(a + 1 AS double) * 2 FROM t ORDER BY a"),
        ("SELECT a::varchar::int FROM t ORDER BY a", "SELECT CAST(CAST(a AS varchar) AS int) FROM t ORDER BY a"),
    ] {
        assert_eq!(rows(&c, short), rows(&c, long), "{short}");
    }
}
