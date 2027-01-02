//! E6: the kore-sortmerge joins use the same key equality as kore-join.

use kore_core::{Column, DataBlock};
use kore_sortmerge::{broadcast_join, hash_join, nested_loop_join, sort_merge_join};

type Join = fn(&DataBlock, &DataBlock, &str, &str) -> DataBlock;
const JOINS: [(&str, Join); 4] =
    [("sort_merge", sort_merge_join), ("broadcast", broadcast_join), ("hash", hash_join), ("nested", nested_loop_join)];

fn rows(l: Column, r: Column, want: usize) {
    let (l, r) = (DataBlock::new(vec![l]).unwrap(), DataBlock::new(vec![r]).unwrap());
    for (name, j) in JOINS {
        assert_eq!(j(&l, &r, "k", "k").num_rows, want, "{name}");
    }
}

fn i(v: &[Option<i64>]) -> Column {
    Column::int64("k", v.to_vec())
}
fn f(v: &[Option<f64>]) -> Column {
    Column::float64("k", v.to_vec())
}

#[test]
fn null_never_matches() {
    rows(i(&[None, Some(1)]), i(&[None, Some(1)]), 1);
}

#[test]
fn floats_match_by_value() {
    rows(f(&[Some(1.5), Some(2.5)]), f(&[Some(9.5)]), 0);
    rows(f(&[Some(-0.0), Some(f64::NAN)]), f(&[Some(0.0), Some(f64::NAN)]), 2);
    rows(i(&[Some(1), Some((1 << 53) + 1)]), f(&[Some(1.0), Some((1i64 << 53) as f64)]), 1);
}

#[test]
fn other_cross_types_never_match() {
    rows(i(&[Some(1)]), Column::str_col("k", vec![Some("x".into())]), 0);
    rows(i(&[Some(1)]), Column::bool_col("k", vec![Some(true)]), 0);
}
