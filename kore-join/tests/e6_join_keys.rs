//! E6 join keys, cases J1-J6 (docs/reviews/PR_ENGINE_E5_E6.md), through the public join API.

use kore_core::{Column, DataBlock, JoinType, Value};
use kore_join::{BroadcastJoin, HashJoin, JoinConfig, SortMergeJoin};

const P53: i64 = 1 << 53;

fn ints(v: &[Option<i64>]) -> Column {
    Column::int64("k", v.to_vec())
}
fn floats(v: &[Option<f64>]) -> Column {
    Column::float64("k", v.to_vec())
}
fn strs(v: &[Option<&str>]) -> Column {
    Column::str_col("k", v.iter().map(|s| s.map(String::from)).collect())
}
fn bools(v: &[Option<bool>]) -> Column {
    Column::bool_col("k", v.to_vec())
}

/// A block with the key column `k` and a row number `i` (`j` on the right side).
fn block(k: Column, id: &str) -> DataBlock {
    let n = k.data.len() as i64;
    DataBlock::new(vec![k, Column::int64(id, (0..n).map(Some).collect())]).unwrap()
}

type Pairs = Vec<(Option<i64>, Option<i64>)>;

fn pairs(out: &DataBlock) -> Pairs {
    let get = |name: &str| -> Vec<Option<i64>> {
        let c = out.column(name).unwrap();
        (0..out.num_rows)
            .map(|r| match c.data.get_value(r) {
                Value::Int(i) => Some(i),
                _ => None,
            })
            .collect()
    };
    let mut p: Pairs = get("i").into_iter().zip(get("j")).collect();
    p.sort();
    p
}

/// (left row, right row) pairs of both joins; they must agree.
fn both(l: Column, r: Column, jt: JoinType) -> Pairs {
    let (l, r) = (block(l, "i"), block(r, "j"));
    let cfg = JoinConfig::new("k", "k", jt);
    let h = pairs(&HashJoin::join(&l, &r, &cfg).unwrap());
    let s = pairs(&SortMergeJoin::join(&l, &r, &cfg).unwrap());
    assert_eq!(h, s, "hash join and sort-merge join disagree ({jt:?})");
    s
}

fn inner(l: Column, r: Column) -> usize {
    both(l, r, JoinType::Inner).len()
}

fn smj(l: Column, r: Column) -> usize {
    SortMergeJoin::join(&block(l, "i"), &block(r, "j"), &JoinConfig::inner("k", "k")).unwrap().num_rows
}

#[test]
fn j1_null_never_matches_null() {
    assert_eq!(smj(ints(&[None, Some(1)]), ints(&[None, Some(1)])), 1);
    assert_eq!(inner(ints(&[None, Some(1)]), ints(&[None, Some(1)])), 1);
    assert_eq!(
        both(ints(&[None, Some(1)]), ints(&[None, Some(1)]), JoinType::Left),
        vec![(Some(0), None), (Some(1), Some(1))]
    );
}

#[test]
fn j1_outer_joins_keep_null_key_rows() {
    let cases: [(Column, Column); 4] = [
        (ints(&[None, Some(i64::MIN)]), ints(&[Some(i64::MIN), None])),
        (floats(&[None, Some(f64::MAX)]), floats(&[Some(f64::MAX), None])),
        (strs(&[None, Some("")]), strs(&[Some(""), None])),
        (bools(&[None, Some(false)]), bools(&[Some(false), None])),
    ];
    for (l, r) in cases {
        assert_eq!(both(l.clone(), r.clone(), JoinType::Inner), vec![(Some(1), Some(0))]);
        assert_eq!(both(l.clone(), r.clone(), JoinType::Left), vec![(Some(0), None), (Some(1), Some(0))]);
        assert_eq!(both(l.clone(), r.clone(), JoinType::Right), vec![(None, Some(1)), (Some(1), Some(0))]);
        assert_eq!(both(l, r, JoinType::Full), vec![(None, Some(1)), (Some(0), None), (Some(1), Some(0))]);
    }
}

#[test]
fn j2_floats_match_by_value() {
    assert_eq!(smj(floats(&[Some(1.5), Some(2.5)]), floats(&[Some(9.5)])), 0);
    assert_eq!(inner(floats(&[Some(1.5), Some(2.5)]), floats(&[Some(9.5)])), 0);
    assert_eq!(inner(floats(&[Some(1.5)]), floats(&[Some(1.5)])), 1);
    assert_eq!(inner(floats(&[Some(-0.0)]), floats(&[Some(0.0)])), 1);
    assert_eq!(inner(ints(&[Some(0)]), floats(&[Some(-0.0)])), 1);
    assert_eq!(inner(floats(&[Some(1.5)]), floats(&[Some(1.5000000001)])), 0);
    assert_eq!(inner(floats(&[Some(f64::INFINITY), Some(f64::NEG_INFINITY)]), floats(&[Some(f64::INFINITY)])), 1);
}

#[test]
fn j3_other_cross_types_never_match() {
    let cases = [
        (ints(&[Some(1)]), strs(&[Some("x")])),
        (ints(&[Some(1)]), strs(&[Some("1")])),
        (bools(&[Some(true)]), ints(&[Some(1)])),
        (bools(&[Some(true)]), strs(&[Some("true")])),
        (floats(&[Some(1.0)]), strs(&[Some("1.0")])),
        (floats(&[Some(1.0)]), bools(&[Some(true)])),
    ];
    for (l, r) in cases {
        assert_eq!(inner(l.clone(), r.clone()), 0, "{l:?} {r:?}");
        assert_eq!(inner(r.clone(), l.clone()), 0, "{r:?} {l:?}");
        assert_eq!(both(l, r, JoinType::Full).len(), 2);
    }
}

#[test]
fn j4_float_never_collides_with_text() {
    assert_eq!(inner(floats(&[Some(1.5)]), strs(&[Some("float#1.5")])), 0);
    assert_eq!(inner(strs(&[Some("float#1.5")]), strs(&[Some("float#1.5")])), 1);
}

#[test]
fn j5_int_float_exact_above_2_53() {
    let f = P53 as f64;
    assert_eq!(inner(floats(&[Some(f)]), ints(&[Some(P53)])), 1);
    assert_eq!(inner(ints(&[Some(P53)]), floats(&[Some(f)])), 1);
    assert_eq!(inner(ints(&[Some(P53 + 1)]), floats(&[Some(f)])), 0);
    assert_eq!(inner(ints(&[Some(i64::MAX)]), floats(&[Some(i64::MAX as f64)])), 0); // 2^63
    assert_eq!(inner(ints(&[Some(i64::MIN)]), floats(&[Some(i64::MIN as f64)])), 1);
    assert_eq!(inner(ints(&[Some(P53), Some(P53 + 1)]), ints(&[Some(P53 + 1)])), 1);
}

#[test]
fn j6_nan_equals_nan_only() {
    let other_nan = f64::from_bits(0xfff8_0000_0000_0001);
    assert_eq!(inner(floats(&[Some(f64::NAN)]), floats(&[Some(other_nan)])), 1);
    assert_eq!(inner(floats(&[Some(f64::NAN)]), floats(&[Some(1.0), Some(f64::INFINITY), None])), 0);
    assert_eq!(inner(floats(&[Some(f64::NAN)]), ints(&[Some(0), Some(i64::MAX)])), 0);
}

#[test]
fn sort_merge_output_is_in_total_key_order() {
    let l = block(floats(&[Some(f64::NAN), Some(2.0), None, Some(f64::INFINITY), Some(-1.5), Some(f64::MAX)]), "i");
    let r = block(floats(&[]), "j");
    let out = SortMergeJoin::join(&l, &r, &JoinConfig::left("k", "k")).unwrap();
    let c = out.column("i").unwrap();
    let order: Vec<Value> = (0..out.num_rows).map(|x| c.data.get_value(x)).collect();
    assert_eq!(order, [2, 4, 1, 5, 3, 0].map(Value::Int).to_vec()); // NULL, -1.5, 2, MAX, inf, NaN
}

#[test]
fn all_joins_agree_with_a_naive_oracle() {
    let f = P53 as f64;
    let cols = [
        ints(&[Some(1), None, Some(0), Some(1), Some(P53), Some(P53 + 1), Some(i64::MIN)]),
        floats(&[Some(1.0), None, Some(-0.0), Some(0.0), Some(f), Some(f64::NAN), Some(2.5), Some(1.0)]),
        strs(&[Some("1"), None, Some(""), Some("float#2.5"), Some("1")]),
        bools(&[Some(true), None, Some(false), Some(true)]),
    ];
    let eq = |a: &Value, b: &Value| match (a, b) {
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x == y || (x.is_nan() && y.is_nan()),
        (Value::Int(x), Value::Float(y)) | (Value::Float(y), Value::Int(x)) => {
            y.fract() == 0.0 && *y as i128 == *x as i128
        }
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        _ => false,
    };
    for l in &cols {
        for r in &cols {
            let mut want: Pairs = Vec::new();
            for i in 0..l.data.len() {
                for j in 0..r.data.len() {
                    if eq(&l.data.get_value(i), &r.data.get_value(j)) {
                        want.push((Some(i as i64), Some(j as i64)));
                    }
                }
            }
            want.sort();
            assert_eq!(both(l.clone(), r.clone(), JoinType::Inner), want, "{l:?} x {r:?}");
            let b = BroadcastJoin::join(&block(l.clone(), "i"), &block(r.clone(), "j"), &JoinConfig::inner("k", "k"))
                .unwrap();
            assert_eq!(pairs(&b), want, "broadcast {l:?} x {r:?}");
        }
    }
}
