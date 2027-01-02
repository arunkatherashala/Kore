//! Self-checking mode (docs/DIRECTION.md S1, exit test (b)): a deliberately broken fast path
//! (`testing::set_break_fast_path`) is caught on every query and the reference answer is returned.
//! Own test binary: the switches are process-wide.

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext, VerifyMode};
use std::sync::Mutex;

static SERIAL: Mutex<()> = Mutex::new(());

fn ctx() -> KqlContext {
    let n = 20_000usize;
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column { name: "id".into(), data: ColumnData::Int64((0..n as i64).map(Some).collect()) },
            Column { name: "g".into(), data: ColumnData::Int64((0..n as i64).map(|i| Some(i % 7)).collect()) },
            Column {
                name: "x".into(),
                data: ColumnData::Float64(
                    (0..n).map(|i| if i % 13 == 0 { None } else { Some((i % 101) as f64 * 0.25) }).collect(),
                ),
            },
            Column { name: "s".into(), data: ColumnData::Str((0..n).map(|i| Some(format!("k{}", i % 5))).collect()) },
        ])
        .unwrap(),
    );
    c
}

fn cell(b: &DataBlock, col: usize) -> String {
    format!("{:?}", b.columns[col].data.get_value(0))
}

/// Queries the fused filter + aggregate path serves (no GROUP BY, no joins, >= 4096 rows).
const QS: [&str; 6] = [
    "SELECT COUNT(*) AS n FROM t WHERE g > 2",
    "SELECT SUM(x) AS s, COUNT(x) AS c FROM t WHERE id >= 100",
    "SELECT MIN(id) AS mn, MAX(x) AS mx FROM t WHERE s = 'k3'",
    "SELECT AVG(x) AS a FROM t WHERE g <> 4 AND x > 1",
    "SELECT SUM(id) AS s FROM t",
    "SELECT COUNT(*) AS n, SUM(g) AS sg FROM t WHERE x IS NULL",
];

#[test]
fn broken_fast_path_is_caught_every_time() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let c = ctx();
    let truth: Vec<DataBlock> = QS.iter().map(|q| c.query(q).unwrap()).collect();
    testing::set_break_fast_path(true);
    // verify off: the injected fault is really visible (every query goes through the broken path)
    for (q, t) in QS.iter().zip(&truth) {
        let b = c.query(q).unwrap();
        assert_ne!(cell(&b, 0), cell(t, 0), "fault not injected: {q}");
    }
    c.set_verify(VerifyMode::All);
    for (q, t) in QS.iter().zip(&truth) {
        let b = c.query(q).unwrap();
        for i in 0..t.columns.len() {
            assert_eq!(cell(&b, i), cell(t, i), "reference answer not returned: {q}");
        }
    }
    testing::set_break_fast_path(false);
    let st = c.verify_stats();
    assert_eq!((st.checked, st.mismatches, st.reference_errors), (QS.len() as u64, QS.len() as u64, 0));
    let log = c.verify_log();
    assert_eq!(log.len(), QS.len());
    for (e, q) in log.iter().zip(QS) {
        assert_eq!(e.kind, "mismatch");
        assert_eq!(e.query, q);
        assert!(e.first_diff.contains("differs"), "{}", e.first_diff);
        assert!(e.reference_plan.contains("no_fused") && e.fast_plan.contains("fast paths on"));
        assert_eq!((e.fast_rows, e.reference_rows), (1, 1));
    }
    // the log through SQL
    let b = c.query("select * from KORE_VERIFY_LOG()").unwrap();
    assert_eq!(b.num_rows, QS.len());
    assert_eq!(b.columns[1].data.get_str(0), Some("mismatch"));
    // fault removed: no new mismatch
    c.clear_verify_log();
    for q in QS {
        c.query(q).unwrap();
    }
    assert_eq!(c.verify_stats().mismatches, 0);
}

#[test]
fn verify_set_statement_and_sampling() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let c = ctx();
    let v = c.query("SET verify = 'sample:0.5'").unwrap();
    assert_eq!(v.columns[1].data.get_str(0), Some("sample:0.5"));
    assert_eq!(c.verify_mode(), VerifyMode::Sample(0.5));
    assert!(c.query("SET verify = 'sometimes'").is_err());
    let picks = |seed: u64| -> u64 {
        c.query(&format!("SET verify_seed = {seed}")).unwrap();
        c.clear_verify_log();
        for i in 0..40 {
            c.query(&format!("SELECT COUNT(*) AS n FROM t WHERE g > {}", i % 7)).unwrap();
        }
        c.verify_stats().checked
    };
    let (a, b) = (picks(7), picks(7));
    assert_eq!(a, b, "sampling must be deterministic for a seed");
    assert!(a > 5 && a < 35, "{a} of 40 sampled at p = 0.5");
    // non-read-only and non-deterministic statements are never checked
    c.query("SET verify = 'all'").unwrap();
    c.clear_verify_log();
    c.query("SELECT RAND() AS r FROM t LIMIT 1").unwrap();
    c.query("SET dquote = 'identifier'").unwrap();
    assert_eq!(c.verify_stats().checked, 0);
    // ORDER BY results are compared in order, others as multisets; all agree on the healthy engine
    for q in [
        "SELECT g, COUNT(*) AS n, SUM(x) AS s FROM t GROUP BY g ORDER BY g DESC",
        "SELECT s, AVG(x) AS a FROM t GROUP BY s",
        "SELECT id, x FROM t WHERE id < 50 LIMIT 10",
        "WITH a AS (SELECT g, SUM(x) AS s FROM t GROUP BY g) SELECT * FROM a WHERE s > 0",
    ] {
        c.query(q).unwrap();
    }
    let st = c.verify_stats();
    assert_eq!((st.checked, st.mismatches, st.reference_errors), (4, 0, 0), "{:?}", c.verify_log());
    c.query("SET verify = 'off'").unwrap();
    assert_eq!(c.verify_mode(), VerifyMode::Off);
}

/// Found by the S1 run over the SF coverage probes: on the general (reference) path a CAST of an aggregate in a
/// grouped select list failed with "expression 'DATE' is neither present in the GROUP BY nor an aggregate".
#[test]
fn general_path_cast_of_aggregate() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let c = ctx();
    c.set_sf_dialect(true); // `x::type`
    let q = "SELECT g, CAST(MIN(id) AS DOUBLE) AS m, TRY_CAST(SUM(x) AS BIGINT) AS s, MAX(id)::varchar AS v FROM t GROUP BY g ORDER BY g";
    let fast = c.query(q).unwrap();
    testing::set_force_general(true);
    let gen = c.query(q);
    testing::set_force_general(false);
    let gen = gen.unwrap();
    assert_eq!(gen.num_rows, 7);
    for i in 0..fast.columns.len() {
        assert_eq!(fast.columns[i].data.get_value(3), gen.columns[i].data.get_value(3));
    }
}
