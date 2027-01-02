//! docs/DIRECTION.md T1: `ASOF [LEFT] JOIN`. Expected rows are DuckDB 1.4.3's answers on the same tables; the
//! generated comparison (50+ cases) is scripts/asof_check.py.
use std::sync::{Mutex, MutexGuard};

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext};

/// The off-switch is process-wide: tests that read or flip it run one at a time.
fn lock() -> MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

fn s(v: &[Option<&str>]) -> Vec<Option<String>> {
    v.iter().map(|x| x.map(|y| y.to_string())).collect()
}

fn cell(c: &Column, i: usize) -> String {
    match &c.data {
        ColumnData::Int64(v) => v[i].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Float64(v) => v[i].map_or("NULL".into(), |x| x.to_string()),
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
    (0..b.num_rows).map(|i| b.columns.iter().map(|c| cell(c, i)).collect::<Vec<_>>().join(":")).collect()
}

fn ctx() -> KqlContext {
    let mut c = KqlContext::new();
    c.register(
        "l",
        DataBlock::new(vec![
            Column::int64("id", vec![Some(1), Some(2), Some(3), Some(4), Some(5), Some(6)]),
            Column::str_col("k", s(&[Some("a"), Some("a"), Some("b"), None, Some("a"), Some("c")])),
            Column::int64("ts", vec![Some(5), Some(10), Some(3), Some(7), None, Some(4)]),
        ])
        .unwrap(),
    );
    c.register(
        "r",
        DataBlock::new(vec![
            Column::str_col("k", s(&[Some("a"), Some("a"), Some("b"), Some("a"), None, Some("b")])),
            Column::int64("ts", vec![Some(5), Some(8), Some(4), Some(1), Some(2), None]),
            Column::int64("v", vec![Some(50), Some(80), Some(40), Some(10), Some(0), Some(99)]),
        ])
        .unwrap(),
    );
    c
}

const CASES: &[(&str, &[&str])] = &[
    (
        "SELECT l.id, r.v FROM l ASOF LEFT JOIN r ON l.k = r.k AND l.ts >= r.ts ORDER BY l.id",
        &["1:50", "2:80", "3:NULL", "4:NULL", "5:NULL", "6:NULL"],
    ),
    (
        "SELECT l.id, r.v FROM l LEFT ASOF JOIN r ON l.k = r.k AND l.ts >= r.ts ORDER BY l.id",
        &["1:50", "2:80", "3:NULL", "4:NULL", "5:NULL", "6:NULL"],
    ),
    (
        "SELECT l.id, r.v FROM l ASOF LEFT JOIN r ON l.k = r.k AND l.ts > r.ts ORDER BY l.id",
        &["1:10", "2:80", "3:NULL", "4:NULL", "5:NULL", "6:NULL"],
    ),
    (
        "SELECT l.id, r.v FROM l ASOF LEFT JOIN r ON l.k = r.k AND l.ts <= r.ts ORDER BY l.id",
        &["1:50", "2:NULL", "3:40", "4:NULL", "5:NULL", "6:NULL"],
    ),
    (
        "SELECT l.id, r.v FROM l ASOF LEFT JOIN r ON l.k = r.k AND r.ts > l.ts ORDER BY l.id",
        &["1:80", "2:NULL", "3:40", "4:NULL", "5:NULL", "6:NULL"],
    ),
    ("SELECT l.id, r.v FROM l ASOF JOIN r ON l.k = r.k AND l.ts >= r.ts ORDER BY l.id", &["1:50", "2:80"]),
    ("SELECT l.id, r.v FROM l ASOF JOIN r ON l.ts >= r.ts ORDER BY l.id", &["1:50", "2:80", "3:0", "4:50", "6:40"]),
    ("SELECT x.id, y.v FROM l x ASOF JOIN r y ON x.k = y.k AND x.ts >= y.ts ORDER BY x.id", &["1:50", "2:80"]),
];

#[test]
fn asof_matches_duckdb_on_both_paths() {
    let _g = lock();
    for off in [false, true] {
        testing::set_no_asof(off);
        let c = ctx();
        for (sql, want) in CASES {
            let got = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
            assert_eq!(rows(&got), want.iter().map(|x| x.to_string()).collect::<Vec<_>>(), "{sql} (no_asof = {off})");
        }
    }
    testing::set_no_asof(false);
}

#[test]
fn asof_bad_conditions_are_errors() {
    let _g = lock();
    let c = ctx();
    for sql in [
        "SELECT l.id FROM l ASOF JOIN r ON l.k = r.k",
        "SELECT l.id FROM l ASOF JOIN r ON l.ts >= r.ts AND l.ts <= r.v",
        "SELECT l.id FROM l ASOF JOIN r ON l.ts <> r.ts",
    ] {
        assert!(c.query(sql).is_err(), "{sql} should be an error");
    }
}

#[test]
fn asof_is_still_an_alias_elsewhere() {
    let _g = lock();
    let c = ctx();
    let got = c.query("SELECT asof.id FROM l asof WHERE asof.id = 2").unwrap();
    assert_eq!(rows(&got), vec!["2".to_string()]);
}
