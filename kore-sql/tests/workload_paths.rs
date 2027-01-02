//! The engine paths added for the workload benchmark (docs/WORKLOAD_BENCH.md) must give exactly the answers of the
//! old paths: band join (bandjoin.rs), first-table prefilter of join chains (joinpre.rs), DATE literals in the
//! vectorised evaluators (vecexpr.rs), LN / EXP in the vectorised numeric evaluator and parallel row evaluation of projections (executor.rs `par_eval_rows`).
//! Same rows in the same order, same column names; every query also run with each switch on and off.
//! One test function: the switches are process-wide and tests in a binary run in parallel threads.

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn day(i: usize) -> String {
    // 2024-01-01 + i days, i < 720 (month lengths of 2024/2025 are enough here)
    let ml = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let (mut m, mut d) = (0usize, i);
    while d >= ml[m] {
        d -= ml[m];
        m += 1;
    }
    format!("{}-{:02}-{:02}", 2024 + m / 12, m % 12 + 1, d + 1)
}

fn ctx() -> KqlContext {
    let mut r = Rng(7);
    let n = 120_000usize;
    let mut c = KqlContext::new();
    // fact rows: account, day (text date, some NULL), amount, a text code with NULLs
    let acct: Vec<Option<i64>> = (0..n).map(|_| Some(r.below(3200) as i64)).collect();
    let d: Vec<Option<String>> =
        (0..n).map(|_| if r.below(50) == 0 { None } else { Some(day(r.below(700))) }).collect();
    let amt: Vec<Option<f64>> =
        (0..n).map(|_| if r.below(20) == 0 { None } else { Some(r.below(100_000) as f64 / 100.0 - 300.0) }).collect();
    let code: Vec<Option<String>> =
        (0..n).map(|_| if r.below(4) == 0 { None } else { Some(format!("c{}", r.below(40))) }).collect();
    let kind: Vec<Option<i64>> = (0..n).map(|_| Some(r.below(12) as i64)).collect();
    c.register(
        "fact",
        DataBlock::new(vec![
            Column::int64("acct", acct),
            Column::str_col("d", d),
            Column::float64("amt", amt),
            Column::str_col("code", code),
            Column::int64("kind", kind),
        ])
        .unwrap(),
    );
    // accounts with open / close dates (close NULL for some), branch
    let na = 3000usize;
    let open: Vec<usize> = (0..na).map(|_| r.below(650)).collect();
    let close: Vec<Option<String>> =
        open.iter().map(|&o| if r.below(3) == 0 { None } else { Some(day(o + r.below(60))) }).collect();
    c.register(
        "acc",
        DataBlock::new(vec![
            Column::int64("acct", (0..na as i64).map(Some).collect()),
            Column::str_col("open_date", open.iter().map(|&o| Some(day(o))).collect()),
            Column::str_col("close_date", close),
            Column::int64("branch", (0..na).map(|_| Some(r.below(30) as i64)).collect()),
            Column::int64("lo_n", (0..na).map(|_| Some(r.below(50) as i64)).collect()),
        ])
        .unwrap(),
    );
    c.register(
        "cal",
        DataBlock::new(vec![
            Column::str_col("cal_date", (0..710).map(|i| Some(day(i))).collect()),
            Column::int64("n", (0..710).map(Some).collect()),
        ])
        .unwrap(),
    );
    // lookups, some keys missing
    c.register(
        "kinds",
        DataBlock::new(vec![
            Column::int64("kind", (0..10).map(Some).collect()),
            Column::str_col("kname", (0..10).map(|i| Some(format!("k{i}"))).collect()),
        ])
        .unwrap(),
    );
    c.register(
        "br",
        DataBlock::new(vec![
            Column::int64("branch", (0..25).map(Some).collect()),
            Column::str_col("bname", (0..25).map(|i| if i % 7 == 3 { None } else { Some(format!("b{i}")) }).collect()),
        ])
        .unwrap(),
    );
    c
}

fn cell(c: &Column, r: usize) -> String {
    match &c.data {
        ColumnData::Int64(v) => v[r].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Float64(v) => v[r].map_or("NULL".into(), |x| format!("F{}", x.to_bits())),
        ColumnData::Str(v) => v[r].clone().unwrap_or("NULL".into()),
        ColumnData::StrDict { codes, dict } => {
            if codes[r] == u32::MAX {
                "NULL".into()
            } else {
                dict[codes[r] as usize].clone()
            }
        }
        ColumnData::Bool(v) => format!("{:?}", v[r]),
    }
}

fn dump(b: &DataBlock) -> (Vec<String>, Vec<String>) {
    let names = b.columns.iter().map(|c| c.name.clone()).collect();
    let rows = (0..b.num_rows).map(|r| b.columns.iter().map(|c| cell(c, r)).collect::<Vec<_>>().join("|")).collect();
    (names, rows)
}

fn set_all_old(on: bool) {
    testing::set_no_band_join(on);
    testing::set_no_join_prefilter(on);
    testing::set_no_date_lit_fold(on);
    testing::set_no_par_project(on);
    testing::set_no_vec_math(on);
}

#[test]
fn workload_paths_equal_the_old_paths() {
    let c = ctx();
    let qs = [
        // band join (text dates, NULL close dates through COALESCE), then a window and a filter
        "SELECT a.acct, c.cal_date, a.branch FROM acc a JOIN cal c ON c.cal_date BETWEEN a.open_date AND COALESCE(a.close_date, DATE '2025-12-01') WHERE a.branch < 10",
        "SELECT a.acct, COUNT(*) AS n, MIN(c.cal_date) AS f FROM acc a, cal c WHERE c.cal_date BETWEEN a.open_date AND a.close_date GROUP BY a.acct ORDER BY a.acct",
        "SELECT a.acct, c.n FROM cal c, acc a WHERE c.n BETWEEN a.lo_n AND a.lo_n + 3 AND a.branch = 4",
        "WITH sp AS (SELECT a.acct, c.cal_date AS d FROM acc a JOIN cal c ON c.cal_date BETWEEN a.open_date AND COALESCE(a.close_date, DATE '2025-06-30') WHERE a.branch <= 3) \
         SELECT acct, d, COUNT(*) OVER (PARTITION BY acct ORDER BY d DESC ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS later FROM sp",
        // join chain with a WHERE on the first table (qualified, bare, mixed with a joined column)
        "SELECT f.acct, f.d, k.kname, b.bname FROM fact f LEFT JOIN kinds k ON k.kind = f.kind LEFT JOIN acc a ON a.acct = f.acct LEFT JOIN br b ON b.branch = a.branch WHERE f.d = DATE '2024-03-05'",
        "SELECT f.acct, k.kname, COALESCE(b.bname, 'none') AS bn FROM fact f JOIN kinds k ON k.kind = f.kind LEFT JOIN acc a ON a.acct = f.acct LEFT JOIN br b ON b.branch = a.branch WHERE amt > 600 AND (b.bname IS NULL OR f.kind < 3)",
        "SELECT f.acct, a.branch FROM fact f LEFT JOIN acc a ON a.acct = f.acct WHERE f.d >= '2025-11-01' AND a.branch IS NULL",
        // DATE literals in filters, CASE, aggregates
        "SELECT acct, SUM(CASE WHEN d > DATE '2024-12-31' THEN amt END) AS s1, COUNT(*) AS n FROM fact WHERE d BETWEEN DATE '2024-06-01' AND DATE '2025-06-30' GROUP BY acct ORDER BY acct",
        "SELECT COUNT(*) FROM fact WHERE d = DATE '2024-02-29' OR d IN ('2025-01-01', '2025-01-02')",
        "SELECT acct, MAX(COALESCE(amt, 0)) AS m FROM fact WHERE d = DATE '2024-07-04' GROUP BY acct",
        // parallel row evaluation of projections
        "SELECT acct, COALESCE(code, 'none') AS c, CASE WHEN amt >= 500 THEN 'H' WHEN amt >= 0 THEN 'M' ELSE 'L' END AS b, CAST(kind AS STRING) AS ks, \
         CAST(COALESCE(amt, 0) * 2 AS DOUBLE) AS a2, d BETWEEN DATE '2024-01-01' AND DATE '2024-12-31' AS in24 FROM fact",
        "SELECT COALESCE(code, d) AS x, kind IN (1, 2, 3) AS k3, TRY_CAST(code AS INT) AS ci, NOT (amt > 0) AS neg FROM fact",
        "SELECT COALESCE(code, 'z') FROM fact",
        // LN / EXP in the vectorised numeric evaluator (LN of x <= 0 is NULL)
        "SELECT acct, EXP(SUM(LN(1 + amt / 1000))) - 1 AS r, SUM(LN(amt)) AS l, EXP(SUM(CASE WHEN d > DATE '2025-01-01' THEN LN(1 + amt / 1000) END)) AS r2 FROM fact GROUP BY acct ORDER BY acct",
        "SELECT COUNT(*) FROM fact WHERE LN(amt) > 5 OR EXP(amt / 100) < 0.5",
    ];
    for q in qs {
        set_all_old(true);
        let old = c.query(q).unwrap_or_else(|e| panic!("old path failed: {e}\n{q}"));
        set_all_old(false);
        let new = c.query(q).unwrap_or_else(|e| panic!("new path failed: {e}\n{q}"));
        let (dn, dold) = (dump(&new), dump(&old));
        assert_eq!(dn.0, dold.0, "{q}");
        assert_eq!(dn.1.len(), dold.1.len(), "{q}");
        for (a, b) in dn.1.iter().zip(&dold.1) {
            // floats may differ in the last bits only where a sum is added up in another order
            let same = a == b
                || a.split('|').zip(b.split('|')).all(|(x, y)| {
                    x == y
                        || match (x.strip_prefix('F'), y.strip_prefix('F')) {
                            (Some(x), Some(y)) => {
                                let (x, y) = (f64::from_bits(x.parse().unwrap()), f64::from_bits(y.parse().unwrap()));
                                (x - y).abs() <= 1e-12 * x.abs().max(y.abs())
                            }
                            _ => false,
                        }
                });
            assert!(same, "{q}\n new {a}\n old {b}");
        }
        assert!(old.num_rows > 0, "the query should return rows: {q}");
    }
    assert!(testing::band_join_hits() >= 4, "band join used: {}", testing::band_join_hits());
    assert!(testing::join_prefilter_hits() >= 2, "prefilter used: {}", testing::join_prefilter_hits());
    assert!(testing::par_project_hits() >= 4, "parallel projection used: {}", testing::par_project_hits());
    // a failure inside a parallel projection still surfaces as the statement's error
    set_all_old(true);
    let old = c.query("SELECT CAST(acct AS NOSUCHTYPE) AS x FROM fact").map(|b| b.num_rows).map_err(|e| e.to_string());
    set_all_old(false);
    let new = c.query("SELECT CAST(acct AS NOSUCHTYPE) AS x FROM fact").map(|b| b.num_rows).map_err(|e| e.to_string());
    assert_eq!(new, old);
}
