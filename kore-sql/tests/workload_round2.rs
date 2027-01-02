//! Round-2 workload paths (docs/WORKLOAD_BENCH.md, "Round 2"): typed one-pass windows, column-wise UNION ALL of
//! text / dictionary / all-NULL columns, constant projections, CASE / LN / EXP / COALESCE plan nodes in the fused
//! aggregation. Every query run with all switches on and off: same names, same rows in the same order.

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
    testing::set_no_typed_window(on);
    testing::set_no_union_text(on);
    testing::set_no_const_project(on);
    testing::set_no_fused_case(on);
    testing::set_no_vec_coalesce(on);
}

#[test]
fn round2_paths_equal_the_old_paths() {
    let mut c = ctx();
    // a dictionary-text date column and a second fact table for unions
    let mut r = Rng(11);
    let n = 50_000usize;
    let dict: Vec<String> = (0..400).map(day).collect();
    c.register(
        "ev",
        DataBlock::new(vec![
            Column::int64("acct", (0..n).map(|_| Some(r.below(500) as i64)).collect()),
            Column::str_dict(
                "d",
                (0..n).map(|_| if r.below(40) == 0 { u32::MAX } else { r.below(400) as u32 }).collect(),
                dict,
            ),
            Column::int64(
                "q",
                (0..n).map(|_| if r.below(9) == 0 { None } else { Some(r.below(7) as i64 - 3) }).collect(),
            ),
            Column::float64(
                "px",
                (0..n).map(|_| if r.below(3) == 0 { None } else { Some(r.below(10_000) as f64 / 7.0) }).collect(),
            ),
        ])
        .unwrap(),
    );
    let w = "PARTITION BY acct ORDER BY d";
    let qs: Vec<String> = vec![
        format!("SELECT acct, d, ROW_NUMBER() OVER ({w}) AS rn, RANK() OVER ({w}) AS rk, DENSE_RANK() OVER ({w}) AS dr, LAG(amt) OVER ({w}) AS lg, LEAD(amt, 2) OVER ({w}) AS ld, LAG(code) OVER ({w}) AS lc FROM fact"),
        format!("SELECT acct, d, LAST_VALUE(amt) IGNORE NULLS OVER ({w} ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS ff, FIRST_VALUE(amt) IGNORE NULLS OVER ({w} ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS fv, LAST_VALUE(code) OVER ({w} ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS lv, FIRST_VALUE(code) OVER ({w}) AS fc FROM fact"),
        format!("SELECT acct, d, SUM(amt) OVER ({w} ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS s, SUM(kind) OVER ({w}) AS sk, AVG(amt) OVER ({w} ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS a, COUNT(code) OVER ({w} ROWS BETWEEN UNBOUNDED PRECEDING AND 2 FOLLOWING) AS cc, COUNT(*) OVER ({w}) AS cs, MIN(amt) OVER ({w}) AS mn, MAX(kind) OVER ({w} ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS mx FROM fact"),
        "SELECT kind, SUM(amt) OVER (PARTITION BY kind) AS s, ROW_NUMBER() OVER (ORDER BY d DESC NULLS LAST, acct) AS rn, MAX(amt) OVER (ORDER BY kind RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS m FROM fact".into(),
        "SELECT acct, d, SUM(q) OVER (PARTITION BY acct ORDER BY d DESC ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS later, LAST_VALUE(px) IGNORE NULLS OVER (PARTITION BY acct ORDER BY d, q ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS p FROM ev".into(),
        "SELECT * FROM (SELECT acct, d, amt, ROW_NUMBER() OVER (PARTITION BY acct, code ORDER BY amt DESC) AS rn FROM fact) x WHERE rn = 1".into(),
        // UNION ALL of text / dictionary / all-NULL columns (the as-of and dedup shapes)
        "WITH e AS (SELECT acct, d, 1 AS ord, amt AS qty, CAST(NULL AS DOUBLE) AS px FROM fact UNION ALL SELECT acct, d, 0 AS ord, CAST(NULL AS DOUBLE) AS qty, px FROM ev), \
         f AS (SELECT acct, d, ord, qty, LAST_VALUE(px) IGNORE NULLS OVER (PARTITION BY acct ORDER BY d, ord ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS px FROM e) \
         SELECT d, acct, COUNT(*) AS n, COUNT(px) AS np, SUM(qty * px) AS mv FROM f WHERE ord = 1 GROUP BY d, acct".into(),
        "WITH u AS (SELECT acct, d, amt, 2 AS prio FROM fact UNION ALL SELECT acct, d, px, 1 AS prio FROM ev UNION ALL SELECT acct, d, NULL, 3 AS prio FROM fact) \
         SELECT acct, d, amt, prio FROM (SELECT u.*, ROW_NUMBER() OVER (PARTITION BY acct, d ORDER BY prio) AS rn FROM u) x WHERE rn = 1".into(),
        "SELECT code, d FROM fact UNION ALL SELECT CAST(NULL AS STRING), d FROM ev".into(),
        // fused aggregation with CASE / LN / COALESCE nodes
        "SELECT acct, SUM(CASE WHEN d > DATE '2024-06-30' THEN amt END) AS s1, EXP(SUM(CASE WHEN d > DATE '2024-06-30' THEN LN(1 + amt / 1000) END)) - 1 AS r1, \
         SUM(CASE WHEN d > DATE '2025-01-31' THEN LN(1 + amt / 1000) WHEN kind = 3 THEN -1 ELSE 0 END) AS r2, MAX(COALESCE(amt, kind, 0)) AS m FROM fact GROUP BY acct".into(),
        "SELECT acct, d, MAX(COALESCE(px, q)) AS m, COUNT(*) AS n, SUM(CASE WHEN d >= DATE '2024-05-01' THEN q ELSE 0 END) AS sq FROM ev GROUP BY acct, d".into(),
        "SELECT acct, 7 AS k, CAST(NULL AS DOUBLE) AS z, 'x' AS t FROM ev".into(),
    ];
    for q in &qs {
        set_all_old(true);
        let old = c.query(q).unwrap_or_else(|e| panic!("old path failed: {e}\n{q}"));
        set_all_old(false);
        let new = c.query(q).unwrap_or_else(|e| panic!("new path failed: {e}\n{q}"));
        let (dn, dold) = (dump(&new), dump(&old));
        assert_eq!(dn.0, dold.0, "{q}");
        assert_eq!(dn.1.len(), dold.1.len(), "{q}");
        for (a, b) in dn.1.iter().zip(&dold.1) {
            // floats may differ in the last bits only where the old path adds a sum up in another order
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
            assert!(
                same,
                "{q}
 new {a}
 old {b}"
            );
        }
        assert!(old.num_rows > 0, "{q}");
    }
    assert!(testing::typed_window_hits() >= 20, "typed windows used: {}", testing::typed_window_hits());
}
