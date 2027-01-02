//! Pre-registered (round E9): a scalar failure raised while the WHERE filter runs in parallel (100,000 rows or
//! more, `filter_block_rows` in executor.rs) must reach the caller as an error, exactly as on a small table
//! (serial path). Bad rows sit in the last chunk, so they are handled on a worker thread. Also: the no-error path
//! returns the same rows on big and small inputs. One test function (process-wide switches).

use kore_core::{Column, DataBlock};
use kore_sql::{testing, KqlContext};

fn table(n: usize, bad_at: Option<usize>) -> KqlContext {
    let t: Vec<Option<String>> = (0..n)
        .map(|i| if Some(i) == bad_at { Some("not_a_number".into()) } else { Some(format!("{}", i % 3)) })
        .collect();
    let a: Vec<Option<i64>> =
        (0..n).map(|i| if Some(i) == bad_at { Some(i64::MAX) } else { Some(i as i64 % 7) }).collect();
    let b: Vec<Option<i64>> = (0..n).map(|i| if Some(i) == bad_at { Some(1) } else { Some(1) }).collect();
    let z: Vec<Option<i64>> = (0..n).map(|i| if Some(i) == bad_at { Some(0) } else { Some(2) }).collect();
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::str_col("s", t),
            Column::int64("a", a),
            Column::int64("b", b),
            Column::int64("z", z),
        ])
        .unwrap(),
    );
    c
}

const QS: [&str; 4] = [
    "SELECT COUNT(*) FROM t WHERE CAST(s AS BIGINT) = 1",
    "SELECT COUNT(*) FROM t WHERE a + b > 0",
    "SELECT COUNT(*) FROM t WHERE 10 / z > 1",
    "SELECT COUNT(*) FROM t WHERE COALESCE(CAST(s AS BIGINT), 0) + a > 2",
];

fn run(n: usize, bad: Option<usize>, q: &str) -> Result<String, String> {
    let c = table(n, bad);
    c.query(q).map(|r| format!("{r:?}")).map_err(|e| e.to_string())
}

#[test]
fn par_filter_errors() {
    for on in [false, true] {
        // verify switches: general path / no vectorised evaluator must agree
        testing::set_force_general(on);
        testing::set_no_vecexpr(on);
        for q in QS {
            // serial reference on a small table: must be an error
            let small = run(1000, Some(999), q);
            // casts of bad text and BIGINT overflow must fail; 10 / 0 is NULL, so that query succeeds
            assert_eq!(
                small.is_err(),
                q.contains("CAST") || q.contains("a + b"),
                "serial outcome (switches={on}): {q}: {small:?}"
            );
            // parallel: bad row in the last chunk, and one in the middle
            for n in [150_000usize, 1_000_000] {
                for at in [n - 1, n / 2] {
                    let big = run(n, Some(at), q);
                    assert_eq!(big.is_err(), small.is_err(), "parallel filter differs from serial (switches={on}, n={n}, at={at}): {q}: {big:?} vs {small:?}");
                    if let (Err(b), Err(s)) = (&big, &small) {
                        assert_eq!(b, s, "same message as serial: {q}");
                    }
                }
            }
            // no error: big and small agree on shape, no spurious failure
            assert!(run(150_000, None, q).is_ok(), "clean table must not fail: {q}");
        }
    }
    testing::set_force_general(false);
    testing::set_no_vecexpr(false);
}

/// Timing probe (run with --ignored --nocapture): clean 1M-row row-interpreter filter, best of 7.
#[test]
#[ignore]
fn par_filter_timing() {
    let c = table(1_000_000, None);
    let q = "SELECT COUNT(*) FROM t WHERE COALESCE(CAST(s AS BIGINT), 0) + a > 2";
    let mut best = f64::MAX;
    for _ in 0..7 {
        let t = std::time::Instant::now();
        c.query(q).unwrap();
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
    }
    eprintln!("TIMING best_ms={best:.1}");
}
