//! The SF_COVERAGE off-switches (kore_sql::testing) restore the earlier behaviour. One test, so the process-wide
//! switches never race with each other.

use kore_core::{Column, DataBlock};
use kore_sql::{testing, KqlContext};

fn ctx() -> KqlContext {
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("k", vec![Some(1), Some(2)]),
            Column::float64("v", vec![Some(1.5), Some(2.5)]),
        ])
        .unwrap(),
    );
    c
}

fn one(c: &KqlContext, sql: &str) -> String {
    let b = c.query(sql).unwrap();
    format!("{:?}", b.columns[0].data)
}

#[test]
fn switches_restore_old_behaviour() {
    testing::set_no_stmt_cache(true);
    let c = ctx();
    // `::` cast is lexed in every dialect since c8b892b (Postgres/DuckDB syntax);
    // only the no_sf_syntax off-switch below restores rejecting it
    assert!(c.query("select k::varchar from t").is_ok());
    c.set_sf_dialect(true);
    assert!(c.query("select k::varchar from t").is_ok());
    // new syntax / functions, and their off switch
    assert!(c.query("select iff(k > 1, 'a', 'b') from t").is_ok());
    assert!(c.query("select seq4() from table(generator(rowcount => 3))").is_ok());
    testing::set_no_sf_syntax(true);
    assert!(c.query("select k::varchar from t").is_err());
    assert!(c.query("select iff(k > 1, 'a', 'b') from t").is_err());
    assert!(c.query("select seq4() from table(generator(rowcount => 3))").is_err());
    testing::set_no_sf_syntax(false);
    c.set_sf_dialect(false);

    // CHARINDEX start position
    assert!(one(&c, "select charindex('-', 'a-b-c', 3)").contains("4"));
    testing::set_no_charindex_start(true);
    assert!(one(&c, "select charindex('-', 'a-b-c', 3)").contains("2"));
    testing::set_no_charindex_start(false);

    // dialect: CAST to INT rounds in the Snowflake dialect only; the global switch turns it off
    assert!(one(&c, "select cast(v as int) from t").contains("Some(1), Some(2)"));
    c.set_sf_dialect(true);
    assert!(one(&c, "select cast(v as int) from t").contains("Some(2), Some(3)"));
    testing::set_no_sf_dialect(true);
    assert!(one(&c, "select cast(v as int) from t").contains("Some(1), Some(2)"));
    testing::set_no_sf_dialect(false);
    c.set_sf_dialect(false);
    let r = c.query("SET dialect = 'snowflake'").unwrap();
    assert!(format!("{:?}", r.columns[1].data).contains("snowflake"));
    assert!(c.sf_dialect());

    // MERGE: the general implementation honours WHEN MATCHED AND ..; the old one ignores the predicate
    let merge = "merge into m using t s on m.k = s.k when matched and s.v > 2 then update set v = s.v * 10";
    let mut c2 = ctx();
    c2.execute_dml("create table m as select k, v from t").unwrap();
    c2.execute_dml(merge).unwrap();
    assert!(one(&c2, "select v from m order by k").contains("Float64([Some(1.5), Some(25.0)])"));
    testing::set_no_merge_v2(true);
    let mut c3 = ctx();
    c3.execute_dml("create table m as select k, v from t").unwrap();
    let _ = c3.execute_dml(merge);
    assert!(!one(&c3, "select v from m order by k").contains("Float64([Some(1.5), Some(25.0)])"));
    testing::set_no_merge_v2(false);
    testing::set_no_stmt_cache(false);
}
