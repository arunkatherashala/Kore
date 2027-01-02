//! Pre-registered (round E7b): BIGINT values between 2^53 and 2^63 stay exact, with no overflow involved, in SUM,
//! AVG, MIN/MAX, `+ - *`, comparisons, GROUP BY, ORDER BY and JOIN keys, on every path (fast paths on,
//! set_force_general, set_no_vecexpr, both), on a small table and above the parallel thresholds. Expected values
//! are computed here in i128 from the generator, never read from the engine. A DOUBLE result is accepted for an
//! integer only when the integer is below 2^53. AVG is the exact sum and count, divided as DOUBLE. One test
//! function (process-wide switches).

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext};

const P53: i64 = 1 << 53;
const P62: i64 = 1 << 62;

#[derive(Clone, Copy)]
struct Row {
    id: i64,
    g: i64,
    v: i64,
    w: i64,
    m: i64,
}

/// v: small, except ~100 rows just above 2^53 (odd, so not representable as DOUBLE); the SUM stays in BIGINT range.
/// w: 2^62 + 0..5, all five of which are the same DOUBLE.
fn rows(n: usize) -> Vec<Row> {
    let step = n / 100;
    (0..n)
        .map(|i| {
            let v = if i % step == 0 { P53 + 1 + 2 * ((i / step) % 3) as i64 } else { (i % 7) as i64 };
            Row { id: i as i64, g: (i % 4) as i64, v, w: P62 + (i % 5) as i64, m: (1 << 45) + (i % 7) as i64 }
        })
        .collect()
}

fn table(rs: &[Row]) -> KqlContext {
    let col = |name: &str, f: &dyn Fn(&Row) -> i64| Column::int64(name, rs.iter().map(|r| Some(f(r))).collect());
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            col("id", &|r| r.id),
            col("g", &|r| r.g),
            col("v", &|r| r.v),
            col("w", &|r| r.w),
            col("m", &|r| r.m),
        ])
        .unwrap(),
    );
    c.register("u", DataBlock::new(vec![Column::int64("k", (1..4).map(|d| Some(P62 + d)).collect())]).unwrap());
    c
}

#[derive(Debug, Clone, Copy)]
enum E {
    I(i128),
    F(f64),
}

/// (query, expected columns)
fn cases(rs: &[Row]) -> Vec<(String, Vec<Vec<E>>)> {
    let one = |x: i128| vec![vec![E::I(x)]];
    let count = |f: &dyn Fn(&Row) -> bool| rs.iter().filter(|r| f(r)).count() as i128;
    let sum = |f: &dyn Fn(&Row) -> i64| rs.iter().map(|r| f(r) as i128).sum::<i128>();
    let n = rs.len() as i128;
    let by_g = |f: &dyn Fn(&[&Row]) -> E| -> Vec<Vec<E>> {
        let keys = (0..4).map(|g| E::I(g)).collect();
        let vals = (0..4).map(|g| f(&rs.iter().filter(|r| r.g == g).collect::<Vec<_>>())).collect();
        vec![keys, vals]
    };
    let gsum = |s: &[&Row]| s.iter().map(|r| r.v as i128).sum::<i128>();
    let first = |f: &dyn Fn(&Row) -> i64| vec![rs.iter().take(6).map(|r| E::I(f(r) as i128)).collect::<Vec<_>>()];
    let keys: Vec<E> = (0..5).map(|d| E::I((P62 + d) as i128)).collect();
    let counts: Vec<E> = (0..5).map(|d| E::I(count(&|r| r.w == P62 + d))).collect();
    let top = |mut s: Vec<&Row>, f: &dyn Fn(&Row) -> (i64, i64)| {
        s.sort_by_key(|r| f(r));
        vec![s.iter().take(4).map(|r| E::I(r.id as i128)).collect::<Vec<_>>()]
    };
    let all = || rs.iter().collect::<Vec<_>>();
    let minmax = |f: &dyn Fn(&Row) -> i64| {
        vec![
            vec![E::I(rs.iter().map(|r| f(r)).min().unwrap() as i128)],
            vec![E::I(rs.iter().map(|r| f(r)).max().unwrap() as i128)],
        ]
    };
    let c: Vec<(&str, Vec<Vec<E>>)> = vec![
        // SUM / AVG / MIN / MAX
        ("SELECT SUM(v) FROM t", one(sum(&|r| r.v))),
        ("SELECT g, SUM(v) FROM t GROUP BY g ORDER BY g", by_g(&|s| E::I(gsum(s)))),
        ("SELECT AVG(v) FROM t", vec![vec![E::F(sum(&|r| r.v) as f64 / n as f64)]]),
        ("SELECT g, AVG(v) FROM t GROUP BY g ORDER BY g", by_g(&|s| E::F(gsum(s) as f64 / s.len() as f64))),
        ("SELECT MIN(v), MAX(v) FROM t", minmax(&|r| r.v)),
        ("SELECT MIN(w), MAX(w) FROM t", minmax(&|r| r.w)),
        ("SELECT SUM(v) FROM t WHERE g = 0", one(rs.iter().filter(|r| r.g == 0).map(|r| r.v as i128).sum())),
        // every value far below 2^53, the total far above it
        ("SELECT SUM(m) FROM t", one(sum(&|r| r.m))),
        ("SELECT g, SUM(m) FROM t GROUP BY g ORDER BY g", by_g(&|s| E::I(s.iter().map(|r| r.m as i128).sum()))),
        ("SELECT SUM(m + 1) FROM t", one(sum(&|r| r.m + 1))),
        ("SELECT SUM(m) FROM t WHERE g = 0", one(rs.iter().filter(|r| r.g == 0).map(|r| r.m as i128).sum())),
        ("SELECT AVG(m) FROM t", vec![vec![E::F(sum(&|r| r.m) as f64 / n as f64)]]),
        // + - *
        ("SELECT w + 1 FROM t LIMIT 6", first(&|r| r.w + 1)),
        ("SELECT w - g FROM t LIMIT 6", first(&|r| r.w - r.g)),
        ("SELECT v * 3 FROM t LIMIT 6", first(&|r| r.v * 3)),
        ("SELECT SUM(v + 1) FROM t", one(sum(&|r| r.v + 1))),
        ("SELECT SUM(v - g), COUNT(*) FROM t", vec![vec![E::I(sum(&|r| r.v - r.g))], vec![E::I(n)]]),
        ("SELECT g, SUM(v * 3) FROM t GROUP BY g ORDER BY g", by_g(&|s| E::I(s.iter().map(|r| r.v as i128 * 3).sum()))),
        (
            "SELECT MIN(w + g), MAX(w - g) FROM t",
            vec![
                vec![E::I(rs.iter().map(|r| r.w + r.g).min().unwrap() as i128)],
                vec![E::I(rs.iter().map(|r| r.w - r.g).max().unwrap() as i128)],
            ],
        ),
        // comparisons
        ("SELECT COUNT(*) FROM t WHERE w = 4611686018427387905", one(count(&|r| r.w == P62 + 1))),
        ("SELECT COUNT(*) FROM t WHERE w > 4611686018427387906", one(count(&|r| r.w > P62 + 2))),
        (
            "SELECT COUNT(*) FROM t WHERE w IN (4611686018427387905, 4611686018427387907)",
            one(count(&|r| r.w == P62 + 1 || r.w == P62 + 3)),
        ),
        (
            "SELECT COUNT(*) FROM t WHERE w BETWEEN 4611686018427387905 AND 4611686018427387906",
            one(count(&|r| r.w == P62 + 1 || r.w == P62 + 2)),
        ),
        ("SELECT COUNT(*) FROM t WHERE v = 9007199254740993", one(count(&|r| r.v == P53 + 1))),
        ("SELECT COUNT(*) FROM t WHERE v > 9007199254740992", one(count(&|r| r.v > P53))),
        ("SELECT COUNT(*) FROM t WHERE v + 1 = 9007199254740994", one(count(&|r| r.v + 1 == P53 + 2))),
        ("SELECT COUNT(*) FROM t WHERE w - g = 4611686018427387904", one(count(&|r| r.w - r.g == P62))),
        ("SELECT SUM(CASE WHEN w = 4611686018427387904 THEN 1 ELSE 0 END) FROM t", one(count(&|r| r.w == P62))),
        // GROUP BY
        ("SELECT w, COUNT(*) FROM t GROUP BY w ORDER BY w", vec![keys.clone(), counts.clone()]),
        (
            "SELECT w + 1 AS k, COUNT(*) FROM t GROUP BY w + 1 ORDER BY k",
            vec![(1..6).map(|d| E::I((P62 + d) as i128)).collect(), counts.clone()],
        ),
        ("SELECT COUNT(DISTINCT w) FROM t", one(5)),
        // ORDER BY
        ("SELECT id FROM t ORDER BY w DESC, id LIMIT 4", top(all(), &|r| (-r.w, r.id))),
        ("SELECT id FROM t ORDER BY w + g, id LIMIT 4", top(all(), &|r| (r.w + r.g, r.id))),
        ("SELECT id FROM t ORDER BY v DESC, id LIMIT 4", top(all(), &|r| (-r.v, r.id))),
        // JOIN keys (u.k = 2^62 + 1..4)
        ("SELECT COUNT(*) FROM t JOIN u ON t.w = u.k", one(count(&|r| (1..4).contains(&(r.w - P62))))),
        ("SELECT COUNT(*) FROM t JOIN u ON t.w + 1 = u.k", one(count(&|r| (0..3).contains(&(r.w - P62))))),
        (
            "SELECT COUNT(*) FROM t LEFT JOIN u ON t.w = u.k WHERE u.k IS NULL",
            one(count(&|r| !(1..4).contains(&(r.w - P62)))),
        ),
    ];
    c.into_iter().map(|(q, e)| (q.to_string(), e)).collect()
}

fn mismatch(r: &DataBlock, want: &[Vec<E>]) -> Option<String> {
    if r.columns.len() != want.len() {
        return Some(format!("{} columns", r.columns.len()));
    }
    for (k, (col, w)) in r.columns.iter().zip(want).enumerate() {
        if r.num_rows != w.len() {
            return Some(format!("{} rows, want {}", r.num_rows, w.len()));
        }
        for (i, e) in w.iter().enumerate() {
            let (ok, got) = match &col.data {
                ColumnData::Int64(v) => (
                    v[i].is_some_and(|x| match *e {
                        E::I(y) => x as i128 == y,
                        E::F(_) => false,
                    }),
                    format!("{:?}", v[i]),
                ),
                ColumnData::Float64(v) => (
                    v[i].is_some_and(|x| match *e {
                        E::I(y) => y.abs() < P53 as i128 && x == y as f64,
                        E::F(y) => x == y,
                    }),
                    format!("{:?}", v[i]),
                ),
                _ => (false, "other type".into()),
            };
            if !ok {
                return Some(format!("col {k} row {i}: {got}, want {e:?}"));
            }
        }
    }
    None
}

#[test]
fn int_precision() {
    let mut fails: Vec<String> = Vec::new();
    for n in [1_000, 150_000] {
        let rs = rows(n);
        let c = table(&rs);
        for (q, want) in cases(&rs) {
            let mut bad: Vec<String> = Vec::new();
            for (fg, nv) in [(false, false), (true, false), (false, true), (true, true)] {
                testing::set_force_general(fg);
                testing::set_no_vecexpr(nv);
                let msg = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match c.query(&q) {
                    Ok(r) => mismatch(&r, &want),
                    Err(e) => Some(e.to_string()),
                }))
                .unwrap_or_else(|_| Some("PANIC".into()));
                if let Some(m) = msg {
                    bad.push(format!("general={fg} novec={nv}: {}", m.chars().take(90).collect::<String>()));
                }
            }
            if !bad.is_empty() {
                fails.push(format!("{q} | n={n} | {} of 4 | {}", bad.len(), bad[0]));
            }
        }
    }
    testing::set_force_general(false);
    testing::set_no_vecexpr(false);
    assert!(fails.is_empty(), "{} failures:\n{}", fails.len(), fails.join("\n"));
}
