//! NaN is greater than every number and equals NaN: a zone map must never skip a partition holding a matching NaN row.

use kore_core::{Column, DataBlock};
use kore_prune::{PartitionMeta, PrunePred};

#[test]
fn nan_rows_are_never_pruned() {
    let b = DataBlock::new(vec![Column::float64("x", vec![Some(1.0), Some(2.0), Some(f64::NAN)])]).unwrap();
    let m = PartitionMeta::from_block(0, &b);
    let x = || "x".to_string();
    let n = f64::NAN;
    for p in [
        PrunePred::ColGtF64 { col: x(), val: 5.0 },
        PrunePred::ColGeF64 { col: x(), val: f64::INFINITY },
        PrunePred::ColEqF64 { col: x(), val: n },
        PrunePred::ColGeF64 { col: x(), val: n },
        PrunePred::ColLeF64 { col: x(), val: n },
        PrunePred::ColLtF64 { col: x(), val: n },
        PrunePred::ColBetweenF64 { col: x(), lo: 5.0, hi: n },
    ] {
        assert!(p.can_match(&m), "{p:?}");
    }
    assert!(!PrunePred::ColLtF64 { col: x(), val: 0.5 }.can_match(&m));
}

#[test]
fn nan_bounds_without_nan_rows() {
    let b = DataBlock::new(vec![Column::float64("x", vec![Some(1.0), Some(2.0)])]).unwrap();
    let m = PartitionMeta::from_block(0, &b);
    let x = || "x".to_string();
    let n = f64::NAN;
    // every number is below NaN
    assert!(PrunePred::ColLeF64 { col: x(), val: n }.can_match(&m));
    assert!(PrunePred::ColLtF64 { col: x(), val: n }.can_match(&m));
    assert!(PrunePred::ColBetweenF64 { col: x(), lo: 0.0, hi: n }.can_match(&m));
    assert!(!PrunePred::ColGtF64 { col: x(), val: 5.0 }.can_match(&m));
}
