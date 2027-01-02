//! E6: SQL JOIN ON a = b, WHERE a = b and GROUP BY give one answer for join keys.

use kore_core::{Column, DataBlock, Value};
use kore_sql::executor::KqlContext;

fn col(name: &str, v: &Value) -> Column {
    match v {
        Value::Int(i) => Column::int64(name, vec![Some(*i)]),
        Value::Float(f) => Column::float64(name, vec![Some(*f)]),
        Value::Str(s) => Column::str_col(name, vec![Some(s.clone())]),
        Value::Bool(b) => Column::bool_col(name, vec![Some(*b)]),
        _ => Column::int64(name, vec![None]),
    }
}

fn count(ctx: &KqlContext, sql: &str) -> i64 {
    let out = ctx.query(sql).unwrap();
    match out.columns[0].data.get_value(0) {
        Value::Int(n) => n,
        v => panic!("{v:?}"),
    }
}

/// (rows of `JOIN ON l.a = r.b`, the same under a memory limit that forces the spilled join, rows of `WHERE a = b`)
fn run(a: &Value, b: &Value) -> (i64, i64, i64) {
    let mut ctx = KqlContext::new();
    ctx.register("l", DataBlock::new(vec![col("a", a)]).unwrap());
    ctx.register("r", DataBlock::new(vec![col("b", b)]).unwrap());
    ctx.register("p", DataBlock::new(vec![col("a", a), col("b", b)]).unwrap());
    let join = "SELECT COUNT(*) FROM l JOIN r ON l.a = r.b";
    let mem = count(&ctx, join);
    let pred = count(&ctx, "SELECT COUNT(*) FROM p WHERE a = b");
    ctx.set_memory_limit(1);
    (mem, count(&ctx, join), pred)
}

#[test]
fn join_agrees_with_where() {
    const P53: i64 = 1 << 53;
    use Value::{Bool, Float, Int, Null, Str};
    let cases = [
        (Null, Null, 0),
        (Null, Int(1), 0),
        (Float(f64::NAN), Float(1.0), 0),
        (Float(-0.0), Float(0.0), 1),
        (Int(0), Float(-0.0), 1),
        (Int(1), Float(1.0), 1),
        (Float(1.5), Float(1.5), 1),
        (Int(P53), Float(P53 as f64), 1),
        (Float(P53 as f64), Int(P53), 1),
        (Int(P53 - 1), Float(P53 as f64), 0),
        (Str("1".into()), Str("1".into()), 1),
        (Bool(true), Bool(true), 1),
    ];
    let mut bad = Vec::new();
    for (a, b, want) in cases {
        let got = run(&a, &b);
        if got != (want, want, want) {
            bad.push(format!("{a:?} = {b:?}: want {want}, (join, spilled, where) = {got:?}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Known dialect gap (E8): a join never matches across these types, while the predicate converts.
#[test]
fn cross_type_join_is_stricter_than_the_predicate() {
    use Value::{Int, Str};
    for (a, b) in [(Int(1), Str("1".into())), (Int(1), Str("x".into()))] {
        let (mem, spilled, _) = run(&a, &b);
        assert_eq!((mem, spilled), (0, 0), "{a:?} {b:?}");
    }
    assert_eq!(run(&Int(1), &Str("1".into())).2, 1);
    assert_eq!(run(&Int(1), &Str("x".into())).2, 0);
}

/// Known predicate gaps (not changed here): the column-to-column filter compares through f64, so it says
/// 2^53+1 = 2^53.0. The join is exact. (NaN = NaN in the filter too since docs/reviews/NAN_COMPARE_EXIT.md.)
#[test]
fn nan_and_above_2_53_join_exactly_while_the_column_predicate_does_not() {
    use Value::{Float, Int};
    let nan = || Float(f64::NAN);
    assert_eq!(run(&nan(), &nan()), (1, 1, 1));
    let f = (1i64 << 53) as f64;
    assert_eq!(run(&Int((1 << 53) + 1), &Float(f)), (0, 0, 1));
}

#[test]
fn group_by_has_one_nan_group() {
    let mut ctx = KqlContext::new();
    let other_nan = f64::from_bits(0xfff8_0000_0000_0001);
    ctx.register(
        "t",
        DataBlock::new(vec![Column::float64("k", vec![Some(f64::NAN), Some(other_nan), Some(0.0), Some(-0.0)])])
            .unwrap(),
    );
    assert_eq!(ctx.query("SELECT k, COUNT(*) FROM t GROUP BY k").unwrap().num_rows, 2);
}

/// Grace-hash join with every row on one key: one partitioning pass (no recursion), at most 64 files per side,
/// and each input row written once.
#[test]
fn one_shared_key_spills_a_bounded_amount() {
    const N: usize = 3000;
    for (key, want) in [(None, 0), (Some(f64::NAN), 2 * N as i64), (Some(1.5), 2 * N as i64)] {
        let mut ctx = KqlContext::new();
        ctx.register("l", DataBlock::new(vec![Column::float64("a", vec![key; N])]).unwrap());
        ctx.register("r", DataBlock::new(vec![Column::float64("b", vec![key; 2])]).unwrap());
        ctx.set_memory_limit(1);
        assert_eq!(count(&ctx, "SELECT COUNT(*) FROM l JOIN r ON l.a = r.b"), want, "{key:?}");
        let st = ctx.spill_stats();
        assert_eq!(st.join_spills, 1, "{key:?}");
        assert!(st.files_created <= 128, "{key:?}: {} files", st.files_created);
        assert!(st.bytes_written < 1 << 20, "{key:?}: {} bytes", st.bytes_written);
    }
}
