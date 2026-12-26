//! Regression locks for the 2026-12-25 photo report (agent validation vs DuckDB):
//! join must never match NULL = NULL, a subquery in FROM must work as a join input,
//! and COUNT(*) must stay an integer. The parquet DATE-as-NULL half is covered in
//! kore-parquet (`test_dictionary_date_and_other_types_not_silent_null`).

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

fn count(ctx: &KqlContext, sql: &str) -> i64 {
    let r = ctx.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    match &r.columns[0].data {
        ColumnData::Int64(v) => v[0].unwrap(),
        other => panic!("{sql}: COUNT(*) must be Int64, got {other:?}"),
    }
}

fn table(n: usize) -> DataBlock {
    DataBlock {
        num_rows: n,
        columns: vec![
            Column {
                name: "a".into(),
                data: ColumnData::Int64((0..n).map(|i| Some(i as i64)).collect()),
            },
            // 3 of every 5 rows have a date, the rest NULL (photo shape: 5 rows, 3 dates)
            Column {
                name: "d".into(),
                data: ColumnData::Str(
                    (0..n)
                        .map(|i| if i % 5 < 3 { Some(format!("2024-01-{:02}", i % 28 + 1)) } else { None })
                        .collect(),
                ),
            },
            Column {
                name: "g".into(),
                data: ColumnData::Str((0..n).map(|i| Some(format!("g{}", i % 50))).collect()),
            },
        ],
    }
}

#[test]
fn join_never_matches_null_null() {
    for n in [5usize, 20_000] {
        let mut ctx = KqlContext::new();
        ctx.register("t", table(n));
        let non_null = (n / 5 * 3) as i64;
        assert_eq!(count(&ctx, "SELECT COUNT(*) FROM t WHERE d IS NOT NULL"), non_null);
        // a is unique, so the self-join on (a, d) matches exactly the non-NULL-d rows;
        // NULL = NULL matching would return n instead.
        assert_eq!(
            count(&ctx, "SELECT COUNT(*) FROM t x JOIN t y ON x.a = y.a AND x.d = y.d"),
            non_null
        );
        assert_eq!(
            count(&ctx, "SELECT COUNT(*) FROM t x, t y WHERE x.a = y.a AND x.d = y.d"),
            non_null
        );
    }
    // all-NULL join key: zero matches, small and fast-path sizes
    for n in [5usize, 20_000] {
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            DataBlock {
                num_rows: n,
                columns: vec![
                    Column {
                        name: "a".into(),
                        data: ColumnData::Int64((0..n).map(|i| Some(i as i64)).collect()),
                    },
                    Column { name: "d".into(), data: ColumnData::Str(vec![None; n]) },
                ],
            },
        );
        assert_eq!(count(&ctx, "SELECT COUNT(*) FROM t x JOIN t y ON x.a = y.a AND x.d = y.d"), 0);
        assert_eq!(count(&ctx, "SELECT COUNT(*) FROM t x JOIN t y ON x.d = y.d"), 0);
    }
}

#[test]
fn subquery_in_from_as_join_input() {
    for n in [5usize, 20_000] {
        let mut ctx = KqlContext::new();
        ctx.register("v", table(n));
        assert_eq!(
            count(
                &ctx,
                "SELECT COUNT(*) FROM v JOIN (SELECT g, COUNT(*) AS c FROM v GROUP BY g) pp ON v.g = pp.g"
            ),
            n as i64
        );
        assert_eq!(
            count(
                &ctx,
                "SELECT COUNT(*) FROM (SELECT g, COUNT(*) AS c FROM v GROUP BY g) pp JOIN v ON v.g = pp.g"
            ),
            n as i64
        );
    }
}

#[test]
fn count_star_is_integer() {
    let mut ctx = KqlContext::new();
    ctx.register("t", table(20_000));
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM t"), 20_000);
    assert_eq!(count(&ctx, "SELECT COUNT(d) FROM t"), 12_000);
    assert_eq!(count(&ctx, "SELECT COUNT(DISTINCT g) FROM t"), 50);
}
