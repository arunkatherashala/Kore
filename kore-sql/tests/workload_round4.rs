//! Round-4 workload paths (docs/WORKLOAD_BENCH.md, "Round 4"): GROUP BY over a keyed band join without the join,
//! vectorised QUALIFY with window-ordered kept rows, column-wise text / cast projections and the sorted-run GROUP BY
//! over two integer keys. Each query runs with all switches on and off: same names and the same rows (sorted where
//! SQL leaves the order open; DOUBLE sums within 1e-9 relative).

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
    testing::set_no_band_groupjoin(on);
    testing::set_no_qualify_fast(on);
    testing::set_no_vec_text_project(on);
    testing::set_no_sorted_multi(on);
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
fn round4_paths_equal_the_old_paths() {
    let mut c = ctx();
    let mut r = Rng(29);
    // validity intervals per account: 1-3, some overlapping, some NULL bounds / keys, some accounts missing
    let (mut va, mut vf, mut vt, mut vg, mut vl, mut vh) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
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
            vg.push(if a % 41 == 3 { None } else { Some(r.below(40) as i64) });
            vl.push(Some((s % 11) as i64));
            vh.push(Some((s % 11 + 3) as i64));
            s = if a % 13 == 0 { s + 20 } else { e + 1 };
        }
    }
    let nv = va.len();
    c.register(
        "val",
        DataBlock::new(vec![
            Column::int64("acct", va),
            Column::str_col("vf", vf),
            Column::str_col("vt", vt),
            Column::int64("grp", vg),
            Column::int64("lo", vl),
            Column::int64("hi", vh),
            Column::str_col(
                "tag",
                (0..nv).map(|i| if i % 5 == 0 { None } else { Some(format!("t{}", i % 9)) }).collect(),
            ),
        ])
        .unwrap(),
    );
    // sorted two-key fact (account, item) for the sorted-run GROUP BY
    let ns = 90_000usize;
    let mut sa: Vec<i64> = (0..ns).map(|_| r.below(5000) as i64).collect();
    sa.sort_unstable();
    let si: Vec<Option<i64>> =
        (0..ns).map(|i| Some(((i * 7) % 3) as i64 + if i > 0 && sa[i] == sa[i - 1] { 0 } else { 0 })).collect();
    let mut keys: Vec<(i64, i64, usize)> =
        sa.iter().zip(&si).enumerate().map(|(i, (a, b))| (*a, b.unwrap(), i)).collect();
    keys.sort_unstable();
    c.register(
        "pos",
        DataBlock::new(vec![
            Column::int64("a", keys.iter().map(|k| Some(k.0)).collect()),
            Column::int64("s", keys.iter().map(|k| Some(k.1)).collect()),
            Column::float64(
                "q",
                (0..ns).map(|i| if i % 9 == 0 { None } else { Some((i % 1000) as f64 / 8.0) }).collect(),
            ),
            Column::float64("o", (0..ns).map(|i| if i % 4 == 0 { Some(i as f64) } else { None }).collect()),
        ])
        .unwrap(),
    );
    let qs: Vec<(bool, &str)> = vec![
        // band group join: COUNT(*), COUNT / SUM / MIN / MAX of x columns, both table orders, bare group names
        (true, "SELECT v.grp, COUNT(*) AS n, SUM(f.amt) AS s, MIN(f.amt) AS mn, MAX(f.kind) AS mk, COUNT(f.amt) AS na, SUM(f.kind) AS sk FROM fact f JOIN val v ON f.acct = v.acct AND f.d BETWEEN v.vf AND v.vt GROUP BY v.grp"),
        (false, "SELECT v.grp, v.tag, COUNT(*) AS n, SUM(f.amt) AS s FROM val v JOIN fact f ON v.acct = f.acct AND f.d BETWEEN v.vf AND v.vt GROUP BY v.grp, v.tag"),
        (true, "SELECT grp, COUNT(*) AS n FROM fact f JOIN val v ON f.acct = v.acct AND f.kind BETWEEN v.lo AND v.hi GROUP BY grp"),
        // QUALIFY: vectorised predicate, kept rows in the window's order
        (true, "SELECT acct, d, amt, kind FROM fact QUALIFY ROW_NUMBER() OVER (PARTITION BY acct ORDER BY d DESC, kind) = 1"),
        (true, "SELECT acct, d, kind FROM fact QUALIFY ROW_NUMBER() OVER (PARTITION BY acct, kind ORDER BY amt) <= 2"),
        (true, "SELECT * FROM (SELECT * FROM fact QUALIFY ROW_NUMBER() OVER (PARTITION BY acct ORDER BY d) = 1) x WHERE kind < 9"),
        // column-wise text / cast projections
        (true, "SELECT f.acct, COALESCE(k.kname, 'NONE') AS kn, NVL(f.code, 'x') AS c2, CASE WHEN f.amt >= 500 THEN 'HIGH' WHEN f.amt >= 0 THEN 'MID' ELSE 'LOW' END AS band, \
               CASE WHEN f.kind > 5 THEN 'big' END AS kb, CAST(f.kind AS STRING) AS ks, CAST(COALESCE(f.amt, 0.5) * COALESCE(f.amt, 1.0) AS DOUBLE) AS sq \
               FROM fact f LEFT JOIN kinds k ON k.kind = f.kind"),
        // sorted-run GROUP BY over two integer keys
        (true, "SELECT a, s, MAX(COALESCE(o, q)) AS m, COUNT(*) AS n, SUM(q) AS sq FROM pos GROUP BY a, s"),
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
    assert!(testing::band_groupjoin_hits() >= 3, "band group joins: {}", testing::band_groupjoin_hits());
}
