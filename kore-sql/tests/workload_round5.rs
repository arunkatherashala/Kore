//! Round-5 workload paths (docs/WORKLOAD_BENCH.md, "Round 5"): fdlibm LN in the fused GROUP BY, typed
//! `CAST(NULL AS DOUBLE)` projections, dictionary-rank sort keys, packed multi-column GROUP BY keys, the parallel
//! first-appearance order of the partitioned GROUP BY and one-branch CASE aggregates without the CASE column. Each
//! query runs with all switches on and off: same names and the same rows in the same order (DOUBLE values within
//! 1e-12 relative).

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
    let ml = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let (mut m, mut d) = (0usize, i);
    while d >= ml[m] {
        d -= ml[m];
        m += 1;
    }
    format!("{}-{:02}-{:02}", 2024 + m / 12, m % 12 + 1, d + 1)
}

fn ctx() -> KqlContext {
    let mut r = Rng(11);
    let mut c = KqlContext::new();
    // transactions: account, dictionary date (some NULL), amount (some NULL / negative), type, quantity
    let n = 150_000usize;
    let dict: Vec<String> = (0..700).map(day).collect();
    let mut dict_shuffled = dict.clone();
    for i in (1..dict_shuffled.len()).rev() {
        let j = r.below(i + 1);
        dict_shuffled.swap(i, j);
    }
    let codes: Vec<u32> = (0..n).map(|_| if r.below(60) == 0 { u32::MAX } else { r.below(700) as u32 }).collect();
    let types = ["BUY", "SELL", "DEP", "WD", "FEE"];
    c.register(
        "tx",
        DataBlock::new(vec![
            Column::int64(
                "acct",
                (0..n).map(|_| if r.below(500) == 0 { None } else { Some(r.below(40_000) as i64 - 300) }).collect(),
            ),
            Column::str_dict("d", codes, dict_shuffled),
            Column::float64(
                "amt",
                (0..n)
                    .map(|_| if r.below(25) == 0 { None } else { Some(r.below(200_000) as f64 / 100.0 - 1000.0) })
                    .collect(),
            ),
            Column::str_col(
                "ty",
                (0..n).map(|_| if r.below(40) == 0 { None } else { Some(types[r.below(5)].to_string()) }).collect(),
            ),
            Column::int64("qty", (0..n).map(|_| Some(r.below(1000) as i64 - 100)).collect()),
            Column::float64("ret", (0..n).map(|_| Some((r.below(20_000) as f64 - 10_000.0) / 1e6)).collect()),
        ])
        .unwrap(),
    );
    // positions / prices for an as-of window over a UNION ALL
    let np = 60_000usize;
    c.register(
        "pos",
        DataBlock::new(vec![
            Column::int64("sec", (0..np).map(|_| Some(r.below(300) as i64)).collect()),
            Column::str_dict("pd", (0..np).map(|_| r.below(400) as u32).collect(), dict[..400].to_vec()),
            Column::float64(
                "q",
                (0..np).map(|_| if r.below(30) == 0 { None } else { Some(r.below(5000) as f64) }).collect(),
            ),
        ])
        .unwrap(),
    );
    let nr = 40_000usize;
    c.register(
        "px",
        DataBlock::new(vec![
            Column::int64("sec", (0..nr).map(|_| Some(r.below(320) as i64)).collect()),
            Column::str_dict(
                "xd",
                (0..nr).map(|_| r.below(400) as u32).collect(),
                dict[..400].iter().rev().cloned().collect(),
            ),
            Column::float64(
                "p",
                (0..nr).map(|_| if r.below(20) == 0 { None } else { Some(r.below(10_000) as f64 / 100.0) }).collect(),
            ),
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
    testing::set_no_fast_ln(on);
    testing::set_no_typed_null_cast(on);
    testing::set_no_dict_rank_sort(on);
    testing::set_no_packed_keys(on);
    testing::set_no_par_group_order(on);
    testing::set_no_cond_accum(on);
}

fn same_row(a: &str, b: &str) -> bool {
    a == b
        || a.split('|').zip(b.split('|')).all(|(x, y)| {
            x == y
                || match (x.strip_prefix('F'), y.strip_prefix('F')) {
                    (Some(x), Some(y)) => {
                        let (x, y) = (f64::from_bits(x.parse().unwrap()), f64::from_bits(y.parse().unwrap()));
                        (x - y).abs() <= 1e-12 * x.abs().max(y.abs()).max(1.0)
                    }
                    _ => false,
                }
        })
}

#[test]
fn round5_paths_equal_the_old_paths() {
    let c = ctx();
    let qs: Vec<&str> = vec![
        // many groups over two keys (integer + dictionary date): packed key, partitioned, first-appearance order
        "SELECT acct, d, SUM(CASE WHEN amt > 0 THEN amt ELSE 0 END) AS inflow, SUM(CASE WHEN amt < 0 THEN -amt ELSE 0 END) AS outflow, \
         SUM(CASE WHEN ty IN ('DEP', 'WD') THEN amt ELSE 0 END) AS ext, SUM(CASE WHEN ty = 'BUY' THEN qty WHEN ty = 'SELL' THEN qty ELSE 0 END) AS u, \
         COUNT(*) AS n FROM tx WHERE d >= '2024-03-01' GROUP BY acct, d",
        "SELECT d, acct, ty, COUNT(*) AS n, MAX(amt) AS mx FROM tx GROUP BY d, acct, ty",
        // few groups, one-branch CASE aggregates and LN
        "SELECT acct, SUM(CASE WHEN d > '2025-01-31' THEN amt END) AS f1, SUM(CASE WHEN d > '2024-06-30' THEN amt END) AS f2, \
         EXP(SUM(CASE WHEN d > '2025-01-31' THEN LN(1 + ret) END)) - 1 AS r1, EXP(SUM(LN(1 + ret))) - 1 AS r_all, \
         COUNT(CASE WHEN qty > 500 THEN qty END) AS nq, MIN(CASE WHEN ty = 'FEE' THEN amt END) AS mf, AVG(CASE WHEN qty < 0 THEN qty END) AS aq \
         FROM tx WHERE acct < 600 GROUP BY acct",
        "SELECT ty, SUM(LN(amt)) AS l, SUM(CASE WHEN amt > 100 THEN LN(amt) END) AS l2, COUNT(*) AS n FROM tx GROUP BY ty",
        // as-of window over a UNION ALL with CAST(NULL AS DOUBLE) arms, ordered by a dictionary date
        "WITH ev AS (SELECT sec, pd AS d, 1 AS ord, q, CAST(NULL AS DOUBLE) AS p FROM pos UNION ALL \
                     SELECT sec, xd AS d, 0 AS ord, CAST(NULL AS DOUBLE) AS q, p FROM px), \
         f AS (SELECT sec, d, ord, q, LAST_VALUE(p) IGNORE NULLS OVER (PARTITION BY sec ORDER BY d, ord ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS p FROM ev) \
         SELECT d, sec, COUNT(*) AS n, COUNT(p) AS np, SUM(q * p) AS mv FROM f WHERE ord = 1 GROUP BY d, sec",
        "SELECT sec, pd, q, LAG(q) OVER (PARTITION BY sec ORDER BY pd DESC) AS prev FROM pos",
        "SELECT acct, d, amt FROM tx WHERE acct < 50 ORDER BY d DESC NULLS LAST, acct, amt",
        "SELECT CAST(NULL AS DOUBLE) AS x, CAST(NULL AS BIGINT) AS y, 7 AS z, sec FROM pos WHERE sec < 3",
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
            assert!(same_row(a, b), "{q}\n new {a}\n old {b}");
        }
        assert!(old.num_rows > 0, "{q}");
    }
    assert!(testing::packed_key_hits() >= 2, "packed keys: {}", testing::packed_key_hits());
}
