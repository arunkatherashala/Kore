//! Brain smoke: the SQL path kore-self uses (KqlContext + execute) answers FFT and ASOF queries.
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{execute, KqlContext};

fn f(b: &DataBlock, c: usize, r: usize) -> f64 {
    match &b.columns[c].data {
        ColumnData::Float64(v) => v[r].expect("null"),
        ColumnData::Int64(v) => v[r].expect("null") as f64,
        _ => panic!("type"),
    }
}

#[test]
fn fft_and_asof_through_brain_path() {
    let mut c = KqlContext::new();
    let n = 64usize;
    let x: Vec<Option<f64>> = (0..n).map(|i| Some((2.0 * std::f64::consts::PI * 8.0 * i as f64 / n as f64).sin())).collect();
    let t: Vec<Option<i64>> = (0..n as i64).map(Some).collect();
    c.register("sig", DataBlock::new(vec![Column::int64("t", t), Column::float64("x", x)]).unwrap());
    let b = execute("SELECT DOMINANT_FREQ(x ORDER BY t, 64.0) FROM sig", &c).unwrap();
    assert!((f(&b, 0, 0) - 8.0).abs() < 1e-6);
    let b = execute("SELECT FFT_MAG(x ORDER BY t, 8) FROM sig", &c).unwrap();
    assert!(f(&b, 0, 0) > 30.0);

    c.register("l", DataBlock::new(vec![Column::int64("ts", vec![Some(5), Some(10)])]).unwrap());
    c.register("r", DataBlock::new(vec![Column::int64("ts", vec![Some(1), Some(8)]), Column::int64("v", vec![Some(10), Some(80)])]).unwrap());
    let b = execute("SELECT l.ts, r.v FROM l ASOF JOIN r ON l.ts >= r.ts ORDER BY l.ts", &c).unwrap();
    assert_eq!((f(&b, 1, 0), f(&b, 1, 1)), (10.0, 80.0));
}

#[test]
fn count_is_int64_through_brain_path() {
    let mut c = KqlContext::new();
    c.register("t", DataBlock::new(vec![Column::int64("a", vec![Some(1), None, Some(3)])]).unwrap());
    let b = execute("SELECT COUNT(*), COUNT(a) FROM t", &c).unwrap();
    for i in 0..2 {
        assert!(matches!(&b.columns[i].data, ColumnData::Int64(_)), "COUNT must be Int64");
    }
    assert_eq!((f(&b, 0, 0), f(&b, 1, 0)), (3.0, 2.0));
}
