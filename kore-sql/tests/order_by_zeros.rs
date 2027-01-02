//! ORDER BY of -0.0, 0.0, NaN and NULL (docs/BRAIN_NEEDS.md): -0.0 = 0.0 (a tie: the sort is stable, the next key
//! decides), NaN = NaN after every number. Every expected list below is DuckDB 1.4.3's answer to the same query with
//! `, id` appended (its sort is not stable); `kore-sql/examples/order_by_oracle_gen.rs` +
//! `tests/oracle_duckdb/compare_order_by.py` run 4,412 such queries against DuckDB (and SQLite where there is no NaN).
//!
//! `kore_sql::testing::set_old_float_order` brings back the old order (-0.0 before 0.0); the switch is global, so
//! these tests take one lock.

use std::sync::Mutex;

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

static LOCK: Mutex<()> = Mutex::new(());

const NZ: f64 = -0.0;

/// ids 1..10: f = -0.0, 0.0, -0.0, 0.0, NaN, NULL, -1.0, 1.0, NaN, 0.0; g = 0, 1, 0, 1, ...
fn ctx() -> KqlContext {
    let f = [
        Some(NZ),
        Some(0.0),
        Some(NZ),
        Some(0.0),
        Some(f64::NAN),
        None,
        Some(-1.0),
        Some(1.0),
        Some(f64::NAN),
        Some(0.0),
    ];
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (1..=10).map(Some).collect()),
            Column::float64("f", f.to_vec()),
            Column::int64(
                "g",
                vec![Some(0), Some(1), Some(0), Some(1), Some(0), Some(1), Some(0), Some(1), Some(1), Some(0)],
            ),
        ])
        .unwrap(),
    );
    c
}

fn ints(c: &KqlContext, sql: &str, col: usize) -> Vec<i64> {
    let b = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    match &b.columns[col].data {
        ColumnData::Int64(v) => v.iter().map(|x| x.unwrap()).collect(),
        ColumnData::Float64(v) => v.iter().map(|x| x.unwrap() as i64).collect(),
        other => panic!("{other:?}"),
    }
}

fn ids(c: &KqlContext, sql: &str) -> Vec<i64> {
    ints(c, sql, 0)
}

const CASES: [(&str, [i64; 10]); 8] = [
    ("f ASC NULLS LAST", [7, 1, 2, 3, 4, 10, 8, 5, 9, 6]),
    ("f ASC NULLS FIRST", [6, 7, 1, 2, 3, 4, 10, 8, 5, 9]),
    ("f ASC", [6, 7, 1, 2, 3, 4, 10, 8, 5, 9]), // KORE default: NULLs first ascending
    ("f DESC NULLS LAST", [5, 9, 8, 1, 2, 3, 4, 10, 7, 6]),
    ("f DESC NULLS FIRST", [6, 5, 9, 8, 1, 2, 3, 4, 10, 7]),
    ("f DESC", [5, 9, 8, 1, 2, 3, 4, 10, 7, 6]), // NULLs last descending
    ("f ASC NULLS FIRST, g DESC NULLS FIRST", [6, 7, 2, 4, 1, 3, 10, 8, 9, 5]),
    ("g ASC NULLS FIRST, f DESC NULLS LAST", [5, 1, 3, 10, 7, 9, 8, 2, 4, 6]),
];

#[test]
fn zeros_tie_and_nan_is_last_like_duckdb() {
    let _l = LOCK.lock().unwrap();
    let c = ctx();
    for (ob, want) in CASES {
        assert_eq!(ids(&c, &format!("SELECT id FROM t ORDER BY {ob}")), want, "ORDER BY {ob}");
        // LIMIT / OFFSET take the first rows of the same order
        assert_eq!(
            ids(&c, &format!("SELECT id FROM t ORDER BY {ob} LIMIT 4 OFFSET 2")),
            want[2..6],
            "ORDER BY {ob} LIMIT 4 OFFSET 2"
        );
        // ORDER BY an expression, and the general path, sort the same way
        let e = ob.replacen("f ", "f * 1.0 ", 1);
        assert_eq!(ids(&c, &format!("SELECT id FROM t ORDER BY {e}")), want, "ORDER BY {e}");
        kore_sql::testing::set_force_general(true);
        let g = ids(&c, &format!("SELECT id FROM t ORDER BY {ob}"));
        kore_sql::testing::set_no_typed_sort(true);
        let gg = ids(&c, &format!("SELECT id FROM t ORDER BY {ob}"));
        kore_sql::testing::set_no_typed_sort(false);
        kore_sql::testing::set_force_general(false);
        assert_eq!(g, want, "general path: ORDER BY {ob}");
        assert_eq!(gg, want, "general path, generic comparator: ORDER BY {ob}");
    }
}

#[test]
fn null_free_keys_full_permutation_core_sort_and_external_sort() {
    let _l = LOCK.lock().unwrap();
    let mut c = ctx();
    // NULL- and NaN-free: DuckDB 8, 1, 2, 3, 4, 10, 7 (DESC); with NaN, no NULL: 7, 1, 2, 3, 4, 10, 8, 5, 9 (ASC)
    let q1 = "SELECT id FROM (SELECT id, f FROM t WHERE id NOT IN (5, 6, 9)) s ORDER BY f DESC";
    let q2 = "SELECT id FROM (SELECT id, f FROM t WHERE f IS NOT NULL) s ORDER BY f ASC";
    let q3 = "SELECT id FROM (SELECT id, f, g FROM t WHERE f IS NOT NULL) s ORDER BY f ASC, g DESC";
    let w1 = [8, 1, 2, 3, 4, 10, 7];
    let w2 = [7, 1, 2, 3, 4, 10, 8, 5, 9];
    let w3 = [7, 2, 4, 1, 3, 10, 8, 9, 5];
    assert_eq!(ids(&c, q1), w1);
    assert_eq!(ids(&c, q2), w2);
    assert_eq!(ids(&c, q3), w3);
    // the same under a memory limit: the external multi-key sort
    c.set_memory_limit(64);
    let before = c.spill_stats().sort_spills;
    assert_eq!(ids(&c, q2), w2);
    assert_eq!(ids(&c, q3), w3);
    assert!(c.spill_stats().sort_spills >= before + 2, "the external sort ran");
}

#[test]
fn windows_rank_zeros_as_peers() {
    let _l = LOCK.lock().unwrap();
    let c = ctx();
    let sql = "SELECT id, ROW_NUMBER() OVER (ORDER BY f ASC NULLS FIRST) AS rn, RANK() OVER (ORDER BY f ASC NULLS FIRST) AS rk, \
               RANK() OVER (PARTITION BY g ORDER BY f DESC NULLS LAST) AS pr FROM t ORDER BY id";
    // DuckDB (ROW_NUMBER with `, id` as tie breaker)
    assert_eq!(ints(&c, sql, 1), [3, 4, 5, 6, 9, 1, 2, 8, 10, 7]);
    assert_eq!(ints(&c, sql, 2), [3, 3, 3, 3, 9, 1, 2, 8, 9, 3]);
    assert_eq!(ints(&c, sql, 3), [2, 3, 2, 3, 1, 5, 5, 2, 1, 2]);
}

#[test]
fn top_n_on_a_large_table() {
    let _l = LOCK.lock().unwrap();
    // 60,000 rows (above the top-N threshold): the pattern of `ctx` repeated; ids 1..60000
    let base = [
        Some(NZ),
        Some(0.0),
        Some(NZ),
        Some(0.0),
        Some(f64::NAN),
        None,
        Some(-1.0),
        Some(1.0),
        Some(f64::NAN),
        Some(0.0),
    ];
    let n = 60_000usize;
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (1..=n as i64).map(Some).collect()),
            Column::float64("f", (0..n).map(|i| if i < 10 { base[i] } else { Some(5.0) }).collect()),
        ])
        .unwrap(),
    );
    for (ob, want) in &CASES[..6] {
        let got = ids(&c, &format!("SELECT id FROM t ORDER BY {ob} LIMIT 12"));
        // the ten rows of `ctx` keep their order; the 59,990 rows of 5.0 (ids 11..) sit right after 1.0 (id 8)
        // ascending, right after the NaNs (ids 5, 9) descending
        let after = if ob.contains("ASC") { 8 } else { 9 };
        let at = want.iter().position(|&x| x == after).unwrap() + 1;
        let mut w: Vec<i64> = want[..at].to_vec();
        w.extend(11..(11 + 12 - at as i64));
        assert_eq!(got, w, "ORDER BY {ob} LIMIT 12");
    }
}

#[test]
fn off_switch_brings_back_the_old_order() {
    let _l = LOCK.lock().unwrap();
    let c = ctx();
    kore_sql::testing::set_old_float_order(true);
    let old = ids(&c, "SELECT id FROM t ORDER BY f ASC NULLS LAST");
    let old_win = ints(&c, "SELECT id, RANK() OVER (ORDER BY f ASC NULLS FIRST) AS rk FROM t ORDER BY id", 1);
    kore_sql::testing::set_old_float_order(false);
    // f64::total_cmp: -0.0 before 0.0
    assert_eq!(old, [7, 1, 3, 2, 4, 10, 8, 5, 9, 6]);
    assert_eq!(old_win, [3, 5, 3, 5, 9, 1, 2, 8, 9, 5]);
    assert_eq!(ids(&c, "SELECT id FROM t ORDER BY f ASC NULLS LAST"), CASES[0].1);
}
