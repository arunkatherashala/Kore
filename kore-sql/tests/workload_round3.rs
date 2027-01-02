//! Round-3 workload paths (docs/WORKLOAD_BENCH.md, "Round 3"): keyed band joins (equality + BETWEEN), dictionary
//! text out of band joins, column-wise general-path projections and copies, fused aggregates over function calls,
//! shared CASE conditions, run reuse and sort-ordered partition merge. Each query runs with all switches on and off:
//! same names and the same rows (sorted where SQL leaves the order open).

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
    testing::set_no_keyed_band(on);
    testing::set_no_band_dict(on);
    testing::set_no_gen_vec_project(on);
    testing::set_no_fused_run_cache(on);
    testing::set_no_fused_func(on);
    testing::set_no_fused_case_fast(on);
    testing::set_no_part_sort_order(on);
}

fn same_row(a: &str, b: &str) -> bool {
    a == b
        || a.split('|').zip(b.split('|')).all(|(x, y)| {
            x == y
                || match (x.strip_prefix('F'), y.strip_prefix('F')) {
                    (Some(x), Some(y)) => {
                        let (x, y) = (f64::from_bits(x.parse().unwrap()), f64::from_bits(y.parse().unwrap()));
                        (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0)
                    }
                    _ => false,
                }
        })
}

#[test]
fn round3_paths_equal_the_old_paths() {
    let mut c = ctx();
    // validity intervals per account: 1-3 contiguous, some overlapping, some with NULL bounds, some keys missing
    let mut r = Rng(13);
    let (mut va, mut vf, mut vt, mut vg) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for a in 0..3300i64 {
        if a % 17 == 5 {
            continue;
        }
        let k = 1 + r.below(3);
        let mut s = r.below(200);
        for j in 0..k {
            let e = s + 50 + r.below(300);
            va.push(if a % 97 == 1 && j == 0 { None } else { Some(a) });
            vf.push(if a % 89 == 2 { None } else { Some(day(s.min(699))) });
            vt.push(Some(day(e.min(699))));
            vg.push(Some(r.below(40) as i64));
            s = if a % 13 == 0 { s + 20 } else { e + 1 };
        }
    }
    let lo_i: Vec<Option<i64>> = vf.iter().enumerate().map(|(i, _)| Some((i % 600) as i64)).collect();
    let hi_i: Vec<Option<i64>> = lo_i.iter().map(|x| x.map(|v| v + 40)).collect();
    c.register(
        "val",
        DataBlock::new(vec![
            Column::int64("acct", va),
            Column::str_col("vf", vf),
            Column::str_col("vt", vt),
            Column::int64("grp", vg),
            Column::int64("lo", lo_i),
            Column::int64("hi", hi_i),
        ])
        .unwrap(),
    );
    let qs: Vec<(bool, &str)> = vec![
        (false, "SELECT v.grp, COUNT(*) AS n, SUM(f.amt) AS s FROM fact f JOIN val v ON f.acct = v.acct AND f.d BETWEEN v.vf AND v.vt GROUP BY v.grp"),
        (false, "SELECT f.acct, f.d, f.amt, v.grp FROM fact f JOIN val v ON v.acct = f.acct AND f.d BETWEEN v.vf AND v.vt"),
        (false, "SELECT f.acct, v.grp, f.kind FROM val v JOIN fact f ON f.acct = v.acct AND f.d BETWEEN v.vf AND v.vt WHERE f.kind < 6"),
        (false, "SELECT f.acct, v.grp FROM fact f JOIN val v ON f.acct = v.acct AND f.kind * 50 BETWEEN v.lo AND v.hi"),
        (false, "SELECT f.acct, f.d, v.grp FROM fact f, val v WHERE f.acct = v.acct AND f.d BETWEEN v.vf AND v.vt AND v.grp > 3"),
        // band join with a small text side (dictionary output)
        (false, "SELECT a.acct, c.cal_date, c.n FROM acc a JOIN cal c ON c.cal_date BETWEEN a.open_date AND COALESCE(a.close_date, DATE '2025-12-31') WHERE a.branch < 10"),
        (false, "WITH sp AS (SELECT a.acct, c.cal_date AS d, a.lo_n FROM acc a JOIN cal c ON c.cal_date BETWEEN a.open_date AND COALESCE(a.close_date, DATE '2025-12-31') WHERE a.branch < 6), \
                fl AS (SELECT acct, d, SUM(amt) AS q FROM fact GROUP BY acct, d) \
                SELECT sp.acct, sp.d, sp.lo_n - COALESCE(SUM(fl.q) OVER (PARTITION BY sp.acct ORDER BY sp.d DESC ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING), 0) AS units, \
                fl.q * 2 + sp.lo_n AS z FROM sp LEFT JOIN fl ON fl.acct = sp.acct AND fl.d = sp.d"),
        // fused aggregation over function calls and shared CASE conditions
        (true, "SELECT acct, SUM(CASE WHEN d > DATE '2024-06-30' THEN amt END) AS s1, EXP(SUM(CASE WHEN d > DATE '2024-06-30' THEN LN(1 + amt / 1000) END)) - 1 AS r1, \
               SUM(CASE WHEN d > DATE '2025-01-31' THEN amt WHEN kind = 3 THEN -1 ELSE 0 END) AS s2, EXP(SUM(LN(1 + amt / 1000))) - 1 AS r0 FROM fact GROUP BY acct"),
        (true, "SELECT acct, d, COUNT(*) AS n, SUM(amt) AS s FROM fact WHERE d >= DATE '2024-03-01' GROUP BY acct, d"),
        (true, "SELECT kind, COUNT(*) AS n, SUM(CASE WHEN d > DATE '2024-02-01' THEN amt END) AS s FROM fact GROUP BY kind"),
        // general-path projections: bare names of qualified columns, DOUBLE arithmetic with COALESCE, constants
        (true, "SELECT acct, d, kind, amt * 2 - COALESCE(SUM(amt) OVER (PARTITION BY acct ORDER BY d ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING), 0) AS x, \
               kind + 1 AS k1, kind * 2 - COALESCE(LAG(kind) OVER (PARTITION BY acct ORDER BY d, kind), 0) AS k2 FROM fact"),
        (true, "SELECT acct, 7 AS k, CAST(NULL AS DOUBLE) AS z, 2.5 AS h, TRUE AS b FROM fact"),
    ];
    for (ordered, q) in &qs {
        set_all_old(true);
        let old = c.query(q).unwrap_or_else(|e| panic!("old path failed: {e}\n{q}"));
        set_all_old(false);
        let new = c.query(q).unwrap_or_else(|e| panic!("new path failed: {e}\n{q}"));
        let (mut dn, mut dold) = (dump(&new), dump(&old));
        assert_eq!(dn.0, dold.0, "{q}");
        assert_eq!(dn.1.len(), dold.1.len(), "{q}");
        if !ordered {
            dn.1.sort();
            dold.1.sort();
        }
        for (a, b) in dn.1.iter().zip(&dold.1) {
            assert!(same_row(a, b), "{q}\n new {a}\n old {b}");
        }
        assert!(old.num_rows > 0, "{q}");
    }
    assert!(testing::keyed_band_hits() >= 4, "keyed band joins: {}", testing::keyed_band_hits());
}
