//! Round-6 workload paths (docs/WORKLOAD_BENCH.md, "Round 6"): pooled value buffers of computed GROUP BY inputs,
//! background freeing of large intermediates, the fused GROUP BY under a dense DATE filter, partition keys written in
//! partition order, output straight from the partitions, side-by-side accumulators, run-wise register accumulation and
//! spread windows for short vectorised projections. Each query runs with all switches off (old paths), each one alone
//! on the old path, and all on: same names and the same rows in the same order (DOUBLE values within 1e-12 relative).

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
    let mut r = Rng(23);
    let mut c = KqlContext::new();
    // flows: many (account, date) groups, unclustered; dictionary dates (some NULL), a deleted flag
    let n = 260_000usize;
    let dict: Vec<String> = (0..700).map(day).collect();
    let mut dict_shuffled = dict.clone();
    for i in (1..dict_shuffled.len()).rev() {
        let j = r.below(i + 1);
        dict_shuffled.swap(i, j);
    }
    let types = ["BUY", "SELL", "DEP", "WD", "FEE"];
    c.register(
        "tx",
        DataBlock::new(vec![
            Column::int64(
                "acct",
                (0..n).map(|_| if r.below(700) == 0 { None } else { Some(r.below(60_000) as i64 - 300) }).collect(),
            ),
            Column::str_dict(
                "d",
                (0..n).map(|_| if r.below(80) == 0 { u32::MAX } else { r.below(700) as u32 }).collect(),
                dict_shuffled,
            ),
            Column::float64(
                "amt",
                (0..n)
                    .map(|_| if r.below(25) == 0 { None } else { Some(r.below(200_000) as f64 / 100.0 - 1000.0) })
                    .collect(),
            ),
            Column::str_dict(
                "ty",
                (0..n).map(|_| if r.below(40) == 0 { u32::MAX } else { r.below(5) as u32 }).collect(),
                types.iter().map(|s| s.to_string()).collect(),
            ),
            Column::float64("qty", (0..n).map(|_| Some(r.below(1000) as f64 - 100.0)).collect()),
            Column::bool_col("del", (0..n).map(|_| Some(r.below(12) == 0)).collect()),
        ])
        .unwrap(),
    );
    // daily values: rows clustered by account (runs), dates rising inside an account
    let mut acct = Vec::new();
    let mut dd = Vec::new();
    let mut a = 0i64;
    while acct.len() < 240_000 {
        let len = 1 + r.below(150);
        let start = r.below(500);
        for k in 0..len {
            acct.push(if a % 97 == 5 { None } else { Some(a) });
            dd.push(((start + k) % 700) as u32);
        }
        a += 1;
    }
    let m = acct.len();
    c.register(
        "dv",
        DataBlock::new(vec![
            Column::int64("acct", acct),
            Column::str_dict("vd", dd, dict.clone()),
            Column::float64(
                "flow",
                (0..m)
                    .map(|_| if r.below(30) == 0 { None } else { Some(r.below(100_000) as f64 / 10.0 - 5000.0) })
                    .collect(),
            ),
            Column::float64(
                "ret",
                (0..m)
                    .map(|_| if r.below(50) == 0 { None } else { Some((r.below(20_000) as f64 - 10_000.0) / 1e6) })
                    .collect(),
            ),
            Column::int64("units", (0..m).map(|_| Some(r.below(1000) as i64 - 100)).collect()),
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

fn set_all_old(on: bool) {
    for i in 0..SWITCHES.len() {
        SWITCHES[i](on);
    }
}

const SWITCHES: [fn(bool); 8] = [
    testing::set_no_pooled_nodes,
    testing::set_no_bg_drop,
    testing::set_no_fused_dense_filter,
    testing::set_no_part_keys,
    testing::set_no_lazy_groups,
    testing::set_no_row_acc,
    testing::set_no_run_accum,
    testing::set_no_small_windows,
];

#[test]
fn round6_paths_equal_the_old_paths() {
    let c = ctx();
    let qs: Vec<&str> = vec![
        // many groups, dense DATE filter: fused in place, partitioned, keys in partition order, output from partitions
        "SELECT acct, d, SUM(CASE WHEN amt > 0 THEN amt ELSE 0 END) AS inflow, SUM(CASE WHEN amt < 0 THEN -amt ELSE 0 END) AS outflow, \
         SUM(CASE WHEN ty IN ('DEP', 'WD') THEN amt ELSE 0 END) AS ext, SUM(CASE WHEN ty = 'BUY' THEN qty WHEN ty = 'SELL' THEN qty ELSE 0 END) AS u, \
         COUNT(*) AS n FROM tx WHERE NOT del AND d >= DATE '2024-02-01' GROUP BY acct, d",
        // selective DATE filter (the ordinary load first), MIN / MAX / AVG / COUNT(col)
        "SELECT acct, d, MIN(amt) AS mn, MAX(qty) AS mx, AVG(amt) AS av, COUNT(amt) AS na FROM tx WHERE d >= DATE '2025-09-01' GROUP BY acct, d",
        // one integer key, many groups, HAVING bound (accumulators copied out), no filter
        "SELECT acct, SUM(amt) AS s, COUNT(*) AS n, MAX(amt) AS mx FROM tx GROUP BY acct HAVING SUM(amt) > 100",
        "SELECT d, acct, ty, COUNT(*) AS n, MAX(amt) AS mx, MIN(qty) AS mq FROM tx GROUP BY d, acct, ty",
        // clustered keys (runs), one-branch CASE aggregates, LN / EXP, short vectorised projection after the GROUP BY
        "SELECT acct, SUM(CASE WHEN vd > DATE '2025-01-31' THEN flow END) AS f1, \
         EXP(SUM(CASE WHEN vd > DATE '2025-01-31' THEN LN(1 + ret) END)) - 1 AS r1, EXP(SUM(CASE WHEN vd > DATE '2024-06-30' THEN LN(1 + ret) END)) - 1 AS r2, \
         SUM(flow) AS f_all, EXP(SUM(LN(1 + ret))) - 1 AS r_all, COUNT(*) AS n, MIN(CASE WHEN units > 500 THEN flow END) AS mf, \
         MAX(units * 2) AS mu, AVG(CASE WHEN units < 0 THEN units END) AS au FROM dv GROUP BY acct",
        "SELECT acct, COUNT(*) AS n, SUM(units) AS su, SUM(COALESCE(flow, ret)) AS sc FROM dv WHERE units > 0 GROUP BY acct",
        "SELECT acct, vd, flow * 2 + 1 AS f2, EXP(ret) - 1 AS e FROM dv WHERE acct < 400",
    ];
    for q in &qs {
        set_all_old(true);
        let old = c.query(q).unwrap_or_else(|e| panic!("old path failed: {e}\n{q}"));
        let dold = dump(&old);
        assert!(old.num_rows > 0, "{q}");
        // each switch alone on its new path, then all of them
        for k in 0..=SWITCHES.len() {
            set_all_old(true);
            if k < SWITCHES.len() {
                SWITCHES[k](false);
            } else {
                set_all_old(false);
            }
            let new = c.query(q).unwrap_or_else(|e| panic!("new path {k} failed: {e}\n{q}"));
            let dn = dump(&new);
            assert_eq!(dn.0, dold.0, "{k} {q}");
            assert_eq!(dn.1.len(), dold.1.len(), "{k} {q}");
            for (a, b) in dn.1.iter().zip(&dold.1) {
                assert!(same_row(a, b), "{k} {q}\n new {a}\n old {b}");
            }
        }
    }
    set_all_old(false);
}
