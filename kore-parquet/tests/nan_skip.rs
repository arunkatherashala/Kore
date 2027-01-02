//! Parquet min/max leave NaN out, and NaN is greater than every number: a float `>` can never skip a row group.

use kore_parquet::{ParquetFilter, ParquetValue};

#[test]
fn float_statistics_never_skip_a_possible_nan() {
    let (lo, hi) = (ParquetValue::Float(1.0), ParquetValue::Float(2.0));
    let v = ParquetValue::Float;
    assert!(!ParquetFilter::Gt("x".into(), v(5.0)).can_skip_row_group(&lo, &hi));
    assert!(!ParquetFilter::Between("x".into(), v(5.0), v(f64::NAN)).can_skip_row_group(&lo, &hi));
    assert!(!ParquetFilter::Lt("x".into(), v(f64::NAN)).can_skip_row_group(&lo, &hi));
    assert!(ParquetFilter::Lt("x".into(), v(0.5)).can_skip_row_group(&lo, &hi));
    // NaN is above 6.0, so this group can still be skipped
    assert!(ParquetFilter::Between("x".into(), v(5.0), v(6.0)).can_skip_row_group(&lo, &hi));
}
