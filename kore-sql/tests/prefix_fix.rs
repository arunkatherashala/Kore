//! docs/PREFIX_FIX.md: a query result names its columns with the table qualifier (`d.region`). Registered
//! as a table under another alias (`... JOIN d2 c`), a qualified reference `c.region` must resolve to that
//! column. Before the fix, `ON a.region = c.region` returned 0 rows with no error.
//! Expected rows are DuckDB 1.4.3's answers on the same tables (built with CREATE TABLE AS).
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

fn s(v: &[Option<&str>]) -> Vec<Option<String>> {
    v.iter().map(|x| x.map(|y| y.to_string())).collect()
}

fn cell(c: &Column, i: usize) -> String {
    match &c.data {
        ColumnData::Int64(v) => v[i].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Float64(v) => v[i].map_or("NULL".into(), |x| {
            if x.fract() == 0.0 && x.abs() < 1e15 {
                format!("{}", x as i64)
            } else {
                x.to_string()
            }
        }),
        ColumnData::Bool(v) => v[i].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Str(v) => v[i].clone().unwrap_or_else(|| "NULL".into()),
        ColumnData::StrDict { codes, dict } => {
            if codes[i] == u32::MAX {
                "NULL".into()
            } else {
                dict[codes[i] as usize].clone()
            }
        }
    }
}

fn rows(b: &DataBlock) -> Vec<String> {
    (0..b.num_rows).map(|i| b.columns.iter().map(|c| cell(c, i)).collect::<Vec<_>>().join(",")).collect()
}

fn names(b: &DataBlock) -> Vec<String> {
    b.columns.iter().map(|c| c.name.clone()).collect()
}

/// t(id, region, v); d(region, m); d2/d3/d4 = GROUP BY results of d registered as tables; j = a JOIN result.
fn ctx() -> KqlContext {
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", vec![Some(1), Some(2), Some(3), Some(4), Some(5)]),
            Column::str_col("region", s(&[Some("east"), Some("west"), Some("east"), Some("north"), None])),
            Column::int64("v", vec![Some(10), Some(20), Some(30), Some(40), Some(50)]),
        ])
        .unwrap(),
    );
    c.register(
        "d",
        DataBlock::new(vec![
            Column::str_col("region", s(&[Some("east"), Some("east"), Some("west"), Some("south")])),
            Column::int64("m", vec![Some(1), Some(1), Some(2), Some(3)]),
        ])
        .unwrap(),
    );
    for (name, sql) in [
        ("d2", "SELECT region, m FROM d GROUP BY region, m"),
        ("d3", "SELECT region, SUM(m) AS total FROM d GROUP BY region"),
        ("d4", "SELECT region AS region, m AS m FROM d GROUP BY region, m"),
        ("j", "SELECT a.id, a.region, b.region, b.m FROM t a JOIN d b ON a.region = b.region"),
    ] {
        let b = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        c.register(name, b);
    }
    c
}

fn check(c: &KqlContext, sql: &str, want: &[&str]) {
    let got = rows(&c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}")));
    assert_eq!(got, want.iter().map(|x| x.to_string()).collect::<Vec<_>>(), "{sql}");
}

/// The stored names the bug comes from. The fix does not change the names a query over base tables
/// returns; a query over a registered result now names its columns with the alias it reads them under.
#[test]
fn pf_result_names() {
    let c = ctx();
    assert_eq!(names(&c.query("SELECT region, m FROM d GROUP BY region, m").unwrap()), ["d.region", "d.m"]);
    assert_eq!(
        names(&c.query("SELECT region, SUM(m) AS total FROM d GROUP BY region").unwrap()),
        ["d.region", "total"]
    );
    assert_eq!(names(&c.query("SELECT region AS region, m AS m FROM d GROUP BY region, m").unwrap()), ["region", "m"]);
    assert_eq!(
        names(&c.query("SELECT a.id, a.region, b.region, b.m FROM t a JOIN d b ON a.region = b.region").unwrap()),
        ["a.id", "a.region", "b.region", "b.m"]
    );
    // before the fix: `d.region`, `d.m` (and `c.region` was not found)
    assert_eq!(names(&c.query("SELECT * FROM d2").unwrap()), ["d2.region", "d2.m"]);
    assert_eq!(names(&c.query("SELECT c.region, c.m FROM d2 c").unwrap()), ["c.region", "c.m"]);
    // a stored join result keeps the two qualified names it cannot tell apart
    assert_eq!(names(&c.query("SELECT * FROM j").unwrap()), ["j.id", "a.region", "b.region", "j.m"]);
    check(&c, "SELECT q.id, a.region, b.region FROM j q WHERE q.id = 2", &["2,west,west"]);
}

#[test]
fn pf1_group_by_result_joined() {
    let c = ctx();
    check(&c, "SELECT a.id, c.m FROM t a JOIN d2 c ON a.region = c.region ORDER BY a.id", &["1,1", "2,2", "3,1"]);
    check(
        &c,
        "SELECT a.id, c.m FROM t a LEFT JOIN d2 c ON a.region = c.region ORDER BY a.id",
        &["1,1", "2,2", "3,1", "4,NULL", "5,NULL"],
    );
    check(&c, "SELECT a.id, c.total FROM t a JOIN d3 c ON a.region = c.region ORDER BY a.id", &["1,2", "2,2", "3,2"]);
    check(
        &c,
        "SELECT a.id, c.total FROM t a LEFT JOIN d3 c ON a.region = c.region WHERE c.total IS NULL ORDER BY a.id",
        &["4,NULL", "5,NULL"],
    );
    // implicit (comma) join with the equality in WHERE
    check(&c, "SELECT a.id, c.m FROM t a, d2 c WHERE a.region = c.region ORDER BY a.id", &["1,1", "2,2", "3,1"]);
}

#[test]
fn pf1_count_of_qualified_column() {
    let c = ctx();
    check(&c, "SELECT a.region, COUNT(c.region) FROM t a LEFT JOIN d2 c ON a.region = c.region GROUP BY a.region ORDER BY a.region NULLS LAST",
        &["east,2", "north,0", "west,1", "NULL,0"]);
    check(
        &c,
        "SELECT a.id, COUNT(c.m) FROM t a LEFT JOIN d2 c ON a.region = c.region GROUP BY a.id ORDER BY a.id",
        &["1,1", "2,1", "3,1", "4,0", "5,0"],
    );
}

#[test]
fn pf1_select_where_order_by_alias() {
    let c = ctx();
    check(&c, "SELECT c.region FROM d2 c ORDER BY c.region", &["east", "south", "west"]);
    check(&c, "SELECT c.m FROM d2 c WHERE c.region = 'west'", &["2"]);
    check(&c, "SELECT c.region, c.m FROM d2 c ORDER BY c.region DESC", &["west,2", "south,3", "east,1"]);
    check(
        &c,
        "SELECT c.region, COUNT(*) FROM d2 c GROUP BY c.region ORDER BY c.region",
        &["east,1", "south,1", "west,1"],
    );
    check(&c, "SELECT region, m FROM d2 ORDER BY region", &["east,1", "south,3", "west,2"]);
    check(&c, "SELECT d2.region FROM d2 ORDER BY d2.region", &["east", "south", "west"]);
}

#[test]
fn pf1_explicit_alias_already_worked() {
    let c = ctx();
    check(&c, "SELECT a.id, c.m FROM t a JOIN d4 c ON a.region = c.region ORDER BY a.id", &["1,1", "2,2", "3,1"]);
    check(
        &c,
        "SELECT a.id, c.m FROM t a LEFT JOIN d4 c ON a.region = c.region ORDER BY a.id",
        &["1,1", "2,2", "3,1", "4,NULL", "5,NULL"],
    );
}

#[test]
fn pf1_star_and_self_join() {
    let c = ctx();
    check(&c, "SELECT c.* FROM d2 c ORDER BY c.region", &["east,1", "south,3", "west,2"]);
    check(
        &c,
        "SELECT a.id, c.* FROM t a JOIN d2 c ON a.region = c.region ORDER BY a.id",
        &["1,east,1", "2,west,2", "3,east,1"],
    );
    check(
        &c,
        "SELECT x.region, y.m FROM d2 x JOIN d2 y ON x.region = y.region ORDER BY x.region",
        &["east,1", "south,3", "west,2"],
    );
    check(
        &c,
        "SELECT x.region, y.m FROM d2 x JOIN d2 y ON x.m < y.m ORDER BY x.region, y.m",
        &["east,2", "east,3", "west,3"],
    );
}

#[test]
fn pf1_cte_and_derived_table() {
    let c = ctx();
    check(&c, "WITH g AS (SELECT region, SUM(m) AS s FROM d GROUP BY region) SELECT a.id, c.s FROM t a JOIN g c ON a.region = c.region ORDER BY a.id",
        &["1,2", "2,2", "3,2"]);
    check(&c, "WITH g AS (SELECT region, m FROM d GROUP BY region, m) SELECT a.id, COUNT(c.region) FROM t a LEFT JOIN g c ON a.region = c.region GROUP BY a.id ORDER BY a.id",
        &["1,1", "2,1", "3,1", "4,0", "5,0"]);
    check(&c, "SELECT a.id, c.m FROM t a JOIN (SELECT region, m FROM d GROUP BY region, m) c ON a.region = c.region ORDER BY a.id",
        &["1,1", "2,2", "3,1"]);
    check(&c, "SELECT a.id, COUNT(c.region) FROM t a LEFT JOIN (SELECT region, m FROM d GROUP BY region, m) c ON a.region = c.region GROUP BY a.id ORDER BY a.id",
        &["1,1", "2,1", "3,1", "4,0", "5,0"]);
}

#[test]
fn pf1_join_result_registered() {
    let c = ctx();
    check(&c, "SELECT q.id, q.m FROM j q ORDER BY q.id", &["1,1", "1,1", "2,2", "3,1", "3,1"]);
    check(
        &c,
        "SELECT a.v, q.m FROM t a JOIN j q ON a.id = q.id ORDER BY a.v",
        &["10,1", "10,1", "20,2", "30,1", "30,1"],
    );
    check(&c, "SELECT q.id FROM j q WHERE q.m = 2", &["2"]);
}

/// PF3: `j` holds both `a.region` and `b.region`. An unqualified `region` (or `q.region`) must not
/// silently pick one of them. (DuckDB renames the second to `region_1` at CREATE TABLE AS, so it has no
/// ambiguity to report; KORE keeps both names, so it must report one.)
#[test]
fn pf3_ambiguous_name_is_an_error() {
    let c = ctx();
    for sql in [
        "SELECT region FROM j",
        "SELECT q.region FROM j q",
        "SELECT q.id FROM j q WHERE q.region = 'west'",
        "SELECT a.v FROM t a JOIN j q ON a.region = q.region",
    ] {
        match c.query(sql) {
            Ok(b) => panic!("{sql}: expected an ambiguity error, got {:?} {:?}", names(&b), rows(&b)),
            Err(e) => assert!(e.to_string().to_lowercase().contains("ambiguous"), "{sql}: {e}"),
        }
    }
}

/// CREATE TABLE AS and a view over a GROUP BY, read under an alias.
#[test]
fn pf1_ctas_and_view() {
    let mut c = ctx();
    c.execute_dml("CREATE TABLE d5 AS SELECT region, m FROM d GROUP BY region, m").unwrap();
    check(&c, "SELECT a.id, c.m FROM t a JOIN d5 c ON a.region = c.region ORDER BY a.id", &["1,1", "2,2", "3,1"]);
    check(
        &c,
        "SELECT a.id, COUNT(c.region) FROM t a LEFT JOIN d5 c ON a.region = c.region GROUP BY a.id ORDER BY a.id",
        &["1,1", "2,1", "3,1", "4,0", "5,0"],
    );
    c.execute_dml("CREATE VIEW v5 AS SELECT region, m FROM d GROUP BY region, m").unwrap();
    check(&c, "SELECT a.id, c.m FROM t a JOIN v5 c ON a.region = c.region ORDER BY a.id", &["1,1", "2,2", "3,1"]);
}
