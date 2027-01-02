//! Proven data laws (docs/LAWS.md): planted laws and planted violations on synthetic tables.
//! LAW-a (laws on = laws off), LAW-b (inexact rules rejected, never used), LAW-c (table change invalidates).

use kore_core::{Column, DataBlock};
use kore_sql::laws::Law;
use kore_sql::KqlContext;

const N: usize = 20_000;

/// k in {1,2,3} never NULL; flag in {A,B} or NULL; amt in [0, 100.00]; amt <= 50.00 when k = 1;
/// fee = 0 when k = 2; fee <= 1.50 unless flag = B; cnt >= 0 or NULL.
fn table() -> DataBlock {
    let mut k = Vec::new();
    let mut flag = Vec::new();
    let mut amt = Vec::new();
    let mut fee = Vec::new();
    let mut cnt = Vec::new();
    for i in 0..N {
        let kk = (i % 3) as i64 + 1;
        k.push(Some(kk));
        flag.push(match i % 5 {
            0 => None,
            1 | 2 => Some("A".to_string()),
            _ => Some("B".to_string()),
        });
        let a = ((i * 37) % 10_001) as f64 / 100.0;
        amt.push(if i % 97 == 0 { None } else { Some(if kk == 1 { (a / 2.0 * 100.0).floor() / 100.0 } else { a }) });
        let f = if kk == 2 {
            0.0
        } else if i % 5 >= 3 {
            2.5
        } else {
            1.5
        };
        fee.push(if i % 89 == 0 { None } else { Some(f) });
        cnt.push(if i % 13 == 0 { None } else { Some((i % 7) as i64) });
    }
    DataBlock::new(vec![
        Column::int64("k", k),
        Column::str_col("flag", flag),
        Column::float64("amt", amt),
        Column::float64("fee", fee),
        Column::int64("cnt", cnt),
    ])
    .unwrap()
}

const CODES: [&str; 9] = [
    "notnull|k",
    "dom|k|1;2;3",
    "dom|flag|A;B",
    "thr|amt|10000",
    "neg|cnt",
    "thr|cnt|6",
    "imp|k|2|fee|0",
    "idea|eq:k:1|thr~amt~5000",
    "idea|out:flag:B|thr~fee~150",
];

fn ctx_with_laws() -> KqlContext {
    let mut ctx = KqlContext::new();
    ctx.register("t", table());
    let reg = ctx.register_law_codes("t", &CODES).unwrap();
    assert_eq!(reg.accepted.len(), CODES.len(), "rejected {:?} unsupported {:?}", reg.rejected, reg.unsupported);
    ctx
}

fn run(ctx: &KqlContext, sql: &str) -> String {
    format!("{:?}", ctx.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}")))
}

/// (sql, expected use: 'c' contradiction, 'd' dropped conjunct, '-' none)
const QUERIES: &[(&str, char)] = &[
    ("SELECT COUNT(*), SUM(amt), MIN(fee), AVG(cnt) FROM t WHERE k = 2 AND fee > 0", 'c'),
    ("SELECT COUNT(*) FROM t WHERE k = 4", 'c'),
    ("SELECT COUNT(*) FROM t WHERE k IS NULL", 'c'),
    ("SELECT COUNT(*), SUM(amt) FROM t WHERE amt > 100", 'c'),
    ("SELECT COUNT(*), SUM(amt) FROM t WHERE amt > 100.005", 'c'),
    ("SELECT COUNT(*) FROM t WHERE cnt < 0", 'c'),
    ("SELECT COUNT(*) FROM t WHERE cnt > 6", 'c'),
    ("SELECT COUNT(*) FROM t WHERE flag = 'C'", 'c'),
    ("SELECT COUNT(*) FROM t WHERE flag IN ('C', 'D')", 'c'),
    ("SELECT k, COUNT(*), SUM(amt) FROM t WHERE k = 1 AND amt > 50 GROUP BY k", 'c'),
    ("SELECT COUNT(*) FROM t WHERE k = 1 AND amt BETWEEN 50.01 AND 80", 'c'),
    ("SELECT * FROM t WHERE flag = 'A' AND fee > 1.5", 'c'),
    ("SELECT COUNT(*) FROM t WHERE k IN (1, 3) AND flag = 'A' AND fee > 2", 'c'),
    ("SELECT k, amt FROM t WHERE 100 < amt ORDER BY amt LIMIT 5", 'c'),
    ("SELECT COUNT(*), SUM(fee) FROM t WHERE k > 3", 'c'),
    ("SELECT COUNT(*), SUM(fee) FROM t WHERE k > 1 AND k < 2", '-'),
    ("SELECT COUNT(*), SUM(amt) FROM t WHERE amt > 20 AND k IS NOT NULL", 'd'),
    ("SELECT COUNT(*) FROM t WHERE k IN (1, 2, 3) AND cnt = 4", 'd'),
    ("SELECT COUNT(*) FROM t WHERE amt <= 100 AND cnt >= 0", '-'),
    ("SELECT COUNT(*) FROM t WHERE amt <= 100 AND amt > 3 AND cnt >= 0 AND cnt < 5", 'd'),
    ("SELECT COUNT(*), SUM(amt) FROM t WHERE k = 1 AND amt <= 60 AND amt > 10", 'd'),
    ("SELECT COUNT(*) FROM t WHERE k = 2 AND fee = 0", '-'),
    ("SELECT COUNT(*) FROM t WHERE k = 2 AND fee = 0 AND fee IS NOT NULL", 'd'),
    ("SELECT COUNT(*) FROM t WHERE flag <> 'C' AND k = 3", '-'),
    ("SELECT COUNT(*) FROM t WHERE flag IS NOT NULL AND flag <> 'C' AND k = 3", 'd'),
    ("SELECT COUNT(*) FROM t WHERE amt > 20", '-'),
    ("SELECT COUNT(*) FROM t WHERE fee > 2", '-'),
    ("SELECT COUNT(*) FROM t WHERE amt > 100 OR k = 1", '-'),
    ("SELECT COUNT(*) FROM t WHERE amt * 2 > 300", '-'),
    ("SELECT COUNT(*) FROM t WHERE amt > 100 AND amt * 2 > 1", '-'),
    ("SELECT COUNT(*) FROM t WHERE amt > 5 AND amt < 3", '-'),
    ("SELECT COUNT(*) FROM t WHERE cnt IS NULL", '-'),
    ("SELECT COUNT(*) FROM t WHERE flag IS NULL AND fee > 2", 'c'),
    ("SELECT COUNT(*) FROM t WHERE k = 1 AND amt > 50 UNION ALL SELECT COUNT(*) FROM t", '-'),
    ("SELECT COUNT(*) FROM t WHERE k = 1 AND amt > (SELECT MIN(amt) FROM t)", '-'),
];

#[test]
fn law_a_laws_on_equals_laws_off() {
    let mut on = ctx_with_laws();
    let mut off = on.clone();
    off.set_laws_enabled(false);
    for (sql, want) in QUERIES {
        let a = run(&on, sql);
        let used = on.last_laws_used();
        let b = run(&off, sql);
        assert!(off.last_laws_used().is_empty());
        assert_eq!(a, b, "laws on/off differ: {sql}");
        let got = if used.is_empty() {
            '-'
        } else if used.iter().any(|l| l.contains("contradicts")) {
            'c'
        } else {
            'd'
        };
        assert_eq!(got, *want, "{sql}: {used:#?}");
    }
    on.set_laws_enabled(false);
    assert!(on.explain_laws(QUERIES[0].0).unwrap().is_empty());
}

#[test]
fn contradiction_answers_and_audit() {
    let ctx = ctx_with_laws();
    let b = ctx.query("SELECT COUNT(*) AS n, SUM(amt) AS s FROM t WHERE k = 2 AND fee > 0").unwrap();
    assert_eq!(b.num_rows, 1);
    assert_eq!(format!("{:?}", b.columns[0].data), "Int64([Some(0)])");
    assert!(format!("{:?}", b.columns[1].data).contains("None"));
    let used = ctx.last_laws_used();
    assert!(used.iter().any(|l| l.starts_with("law imp|k|2|fee|0 (table t, 20000 rows")), "{used:#?}");
    assert_eq!(used.iter().filter(|l| l.starts_with("law ")).count(), 1, "minimal set: {used:#?}");
    let g = ctx.query("SELECT k, COUNT(*) FROM t WHERE k = 1 AND amt > 50 GROUP BY k").unwrap();
    assert_eq!(g.num_rows, 0);
    let e = ctx.explain_laws("SELECT COUNT(*) FROM t WHERE cnt > 6").unwrap();
    assert!(e.iter().any(|l| l.contains("thr|cnt|6")), "{e:#?}");
    let d = ctx.explain_laws("SELECT COUNT(*) FROM t WHERE amt > 20 AND k IS NOT NULL").unwrap();
    assert!(
        d.iter().any(|l| l.contains("notnull|k")) && d.iter().any(|l| l.contains("dropped `(k IS NOT NULL)`")),
        "{d:#?}"
    );
}

/// LAW-b: one planted violating row per law form: that law (and only laws it breaks) is rejected.
#[test]
fn law_b_one_violation_rejects() {
    // (code, column, row, new value): each makes exactly that code inexact
    type Edit = fn(&mut DataBlock, usize);
    fn set_i(b: &mut DataBlock, c: &str, r: usize, v: Option<i64>) {
        if let kore_core::ColumnData::Int64(x) = &mut b.columns.iter_mut().find(|x| x.name == c).unwrap().data {
            x[r] = v;
        }
    }
    fn set_f(b: &mut DataBlock, c: &str, r: usize, v: Option<f64>) {
        if let kore_core::ColumnData::Float64(x) = &mut b.columns.iter_mut().find(|x| x.name == c).unwrap().data {
            x[r] = v;
        }
    }
    fn set_s(b: &mut DataBlock, c: &str, r: usize, v: Option<&str>) {
        if let kore_core::ColumnData::Str(x) = &mut b.columns.iter_mut().find(|x| x.name == c).unwrap().data {
            x[r] = v.map(str::to_string);
        }
    }
    let cases: Vec<(&str, Vec<&str>, Edit)> = vec![
        ("k NULL", vec!["notnull|k"], |b, r| set_i(b, "k", r, None)),
        ("k = 4", vec!["dom|k|1;2;3"], |b, r| set_i(b, "k", r, Some(4))),
        // row 9_999 has flag B and fee 2.50: flag C also breaks the exception rule (fee <= 1.50 unless flag = B)
        ("flag = C", vec!["dom|flag|A;B", "idea|out:flag:B|thr~fee~150"], |b, r| set_s(b, "flag", r, Some("C"))),
        ("amt = 100.01", vec!["thr|amt|10000"], |b, r| set_f(b, "amt", r + 1, Some(100.01))),
        ("amt = NaN", vec!["thr|amt|10000"], |b, r| set_f(b, "amt", r + 1, Some(f64::NAN))),
        ("cnt = -1", vec!["neg|cnt"], |b, r| set_i(b, "cnt", r + 1, Some(-1))),
        ("cnt = 7", vec!["thr|cnt|6"], |b, r| set_i(b, "cnt", r + 1, Some(7))),
        ("fee = 0.01 on k = 2", vec!["imp|k|2|fee|0"], |b, r| set_f(b, "fee", r + 1, Some(0.01))),
        ("amt = 50.01 on k = 1", vec!["idea|eq:k:1|thr~amt~5000"], |b, r| set_f(b, "amt", r, Some(50.01))),
        ("fee = 1.51 on flag = A", vec!["idea|out:flag:B|thr~fee~150"], |b, r| set_f(b, "fee", r + 2, Some(1.51))),
        ("fee = 1.51 on flag NULL", vec!["idea|out:flag:B|thr~fee~150"], |b, _| set_f(b, "fee", 5, Some(1.51))),
    ];
    // r = 9_999: k = 1, flag B; r + 1: k = 2, flag NULL; r + 2: k = 3, flag A; row 5: k = 3, flag NULL
    for (what, bad, edit) in cases {
        let mut b = table();
        edit(&mut b, 9_999);
        let mut ctx = KqlContext::new();
        ctx.register("t", b);
        let reg = ctx.register_law_codes("t", &CODES).unwrap();
        let rejected: Vec<&str> = reg.rejected.iter().map(|(c, _, _)| c.as_str()).collect();
        assert_eq!(rejected, bad, "{what}: {reg:#?}");
        for (_, n, first) in &reg.rejected {
            assert_eq!(*n, 1, "{what}");
            assert!(first.is_some());
        }
        assert_eq!(reg.accepted.len() + reg.rejected.len(), CODES.len(), "{what}");
        // the rejected law is never used: the query it would answer runs over the data and both modes agree
        let mut off = ctx.clone();
        off.set_laws_enabled(false);
        for (sql, _) in QUERIES {
            let a = run(&ctx, sql);
            for l in ctx.last_laws_used() {
                for r in &rejected {
                    assert!(!l.contains(&format!("law {r} ")), "{what}: used {l}");
                }
            }
            assert_eq!(a, run(&off, sql), "{what}: {sql}");
        }
    }
}

#[test]
fn law_b_unsupported_and_mismatched() {
    let mut ctx = KqlContext::new();
    ctx.register("t", table());
    let reg = ctx
        .register_law_codes("t", &["dur|a|b|4", "thr|flag|10", "dom|amt|1;2", "dom|k|x", "notnull|nope", "neg|k"])
        .unwrap();
    assert_eq!(reg.accepted, vec!["neg|k".to_string()]);
    assert_eq!(reg.unsupported.len(), 5, "{reg:#?}");
    assert!(ctx.register_laws("missing", vec![Law::NotNull("k".into())]).is_err());
}

/// LAW-c: a changed table does not use the old laws until they are verified again.
#[test]
fn law_c_change_invalidates() {
    let q = "SELECT COUNT(*) FROM t WHERE k = 4";
    // re-register with different content
    let mut ctx = ctx_with_laws();
    run(&ctx, q);
    assert!(!ctx.last_laws_used().is_empty());
    let mut b = table();
    if let kore_core::ColumnData::Int64(x) = &mut b.columns[0].data {
        x[7] = Some(4);
    }
    ctx.register("t", b);
    assert!(ctx.laws_of("t").is_empty());
    assert!(run(&ctx, q).contains("Some(1)"), "the k = 4 row is found");
    assert!(ctx.last_laws_used().is_empty());
    // re-registering the same content also needs a new verification (laws bind to the exact table value)
    let mut ctx = ctx_with_laws();
    ctx.register("t", table());
    assert!(ctx.laws_of("t").is_empty());
    run(&ctx, q);
    assert!(ctx.last_laws_used().is_empty());
    let reg = ctx.register_law_codes("t", &CODES).unwrap();
    assert_eq!(reg.accepted.len(), CODES.len());
    run(&ctx, q);
    assert!(!ctx.last_laws_used().is_empty());
    // append (INSERT) on a mutable table
    let mut ctx = KqlContext::new();
    ctx.register_mut("t", table());
    let reg = ctx.register_law_codes("t", &CODES).unwrap();
    assert_eq!(reg.accepted.len(), CODES.len());
    run(&ctx, q);
    assert!(!ctx.last_laws_used().is_empty());
    ctx.execute_dml("INSERT INTO t VALUES (4, 'A', 1.0, 0.0, 1)").unwrap();
    assert!(ctx.laws_of("t").is_empty());
    assert!(run(&ctx, q).contains("Some(1)"));
    assert!(ctx.last_laws_used().is_empty());
    // replace via drop + register of another table
    let mut ctx = ctx_with_laws();
    ctx.drop_table("t");
    let mut b = table();
    if let kore_core::ColumnData::Float64(x) = &mut b.columns[2].data {
        x[1] = Some(500.0);
    }
    ctx.register("t", b);
    assert!(ctx.laws_of("t").is_empty());
    assert!(run(&ctx, "SELECT COUNT(*) FROM t WHERE amt > 100").contains("Some(1)"));
    assert!(ctx.last_laws_used().is_empty());
    // UPDATE / DELETE on a mutable table
    for dml in ["UPDATE t SET k = 4 WHERE cnt = 3", "DELETE FROM t WHERE cnt = 3"] {
        let mut ctx = KqlContext::new();
        ctx.register_mut("t", table());
        ctx.register_law_codes("t", &CODES).unwrap();
        assert_eq!(ctx.laws_of("t").len(), CODES.len());
        ctx.execute_dml(dml).unwrap();
        assert!(ctx.laws_of("t").is_empty(), "{dml}");
    }
    // a clone of the context keeps the same table value and so its laws
    let ctx = ctx_with_laws();
    let c2 = ctx.clone();
    assert_eq!(c2.laws_of("t").len(), CODES.len());
}

/// No laws registered: nothing reported, results unchanged.
#[test]
fn no_laws_no_change() {
    let mut ctx = KqlContext::new();
    ctx.register("t", table());
    for (sql, _) in QUERIES {
        run(&ctx, sql);
        assert!(ctx.last_laws_used().is_empty());
    }
}
