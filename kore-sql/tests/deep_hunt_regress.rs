//! Regression locks from the 2026-12-25 deep issue hunt (differential vs DuckDB):
//! COUNT(DISTINCT <expr>) silently returned 0, integer arithmetic wrapped on
//! overflow, ORDER BY an unprojected GROUP BY key errored, and COUNT(*) over a
//! skewed equi-join materialised the join (OOM) instead of counting frequencies.
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

fn ctx(n: usize) -> KqlContext {
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock {
            num_rows: n,
            columns: vec![
                Column { name: "id".into(), data: ColumnData::Int64((0..n).map(|i| Some(i as i64)).collect()) },
                Column {
                    name: "g".into(),
                    data: ColumnData::Int64(
                        (0..n).map(|i| if i % 13 == 0 { None } else { Some((i % 17) as i64) }).collect(),
                    ),
                },
                Column {
                    name: "v".into(),
                    data: ColumnData::Int64(
                        (0..n).map(|i| if i % 5 == 0 { None } else { Some(((i * 37) % 1000) as i64 - 500) }).collect(),
                    ),
                },
                Column {
                    name: "b".into(),
                    data: ColumnData::Bool((0..n).map(|i| if i % 4 == 0 { None } else { Some(i % 3 == 0) }).collect()),
                },
            ],
        },
    );
    let m = n / 4;
    c.register(
        "u",
        DataBlock {
            num_rows: m,
            columns: vec![
                Column { name: "id".into(), data: ColumnData::Int64((0..m).map(|i| Some((i * 3) as i64)).collect()) },
                Column {
                    name: "g".into(),
                    data: ColumnData::Int64(
                        (0..m).map(|i| if i % 6 == 0 { None } else { Some((i % 17) as i64) }).collect(),
                    ),
                },
            ],
        },
    );
    c
}
fn one(c: &KqlContext, sql: &str) -> i64 {
    let r = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    match &r.columns[0].data {
        ColumnData::Int64(v) => v[0].unwrap(),
        o => panic!("{sql}: {o:?}"),
    }
}

#[test]
fn count_distinct_expression_not_zero() {
    let c = ctx(2000);
    assert_eq!(one(&c, "SELECT COUNT(DISTINCT CASE WHEN v > 0 THEN g END) FROM t"), 17);
    assert_eq!(one(&c, "SELECT COUNT(DISTINCT g + 1) FROM t"), 17);
    assert_eq!(one(&c, "SELECT COUNT(DISTINCT COALESCE(g, -1)) FROM t"), 18);
    assert_eq!(one(&c, "SELECT COUNT(DISTINCT b) FROM t"), 2);
}

#[test]
fn integer_overflow_is_loud() {
    let c = ctx(10);
    for sql in [
        "SELECT 9223372036854775807 + 1",
        "SELECT 9223372036854775807 * 2",
        "SELECT -9223372036854775807 - 2",
        "SELECT ABS(-9223372036854775807 - 1)",
    ] {
        assert!(c.query(sql).is_err(), "{sql} must error, not wrap");
    }
    assert_eq!(one(&c, "SELECT 9223372036854775807 - 1"), 9223372036854775806);
}

#[test]
fn order_by_unprojected_group_key() {
    for n in [2000usize, 20_000] {
        let c = ctx(n);
        let r = c.query("SELECT COUNT(*) FROM t GROUP BY g ORDER BY g LIMIT 5").unwrap();
        assert_eq!(r.num_rows, 5);
        assert_eq!(r.columns.len(), 1, "hidden order column must be dropped");
        // NULL group first (Spark ordering), then g=0..
        let r2 = c.query("SELECT COUNT(*) FROM t GROUP BY g ORDER BY g DESC LIMIT 3").unwrap();
        assert_eq!(r2.num_rows, 3);
    }
}

#[test]
fn count_skewed_join_by_frequency() {
    // 200k x 50k on 17 keys = ~452M joined rows; must count, not materialise
    let c = ctx(200_000);
    let got = one(&c, "SELECT COUNT(*) FROM t JOIN u ON t.g = u.g");
    // brute-force expectation from the generator formulas
    let mut tf = [0i64; 17];
    let mut uf = [0i64; 17];
    for i in 0..200_000usize {
        if i % 13 != 0 {
            tf[i % 17] += 1;
        }
    }
    for i in 0..50_000usize {
        if i % 6 != 0 {
            uf[i % 17] += 1;
        }
    }
    let want: i64 = tf.iter().zip(&uf).map(|(a, b)| a * b).sum();
    assert_eq!(got, want);
}
