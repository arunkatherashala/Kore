//! A BIGINT above 2^53 that first appears late in a table must be aggregated exactly too: the fused path decides on
//! the whole column, not on its first rows. Expected values come from i128 arithmetic.
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

const BIG: i64 = (1 << 60) + 1;

fn ctx(n: usize) -> (KqlContext, Vec<i64>, Vec<i64>) {
    let g: Vec<i64> = (0..n as i64).map(|i| i % 3).collect();
    let x: Vec<i64> = (0..n).map(|i| if i == n - 2 { BIG } else { 1 + (i % 5) as i64 }).collect();
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column { name: "g".into(), data: ColumnData::Int64(g.iter().map(|v| Some(*v)).collect()) },
            Column { name: "x".into(), data: ColumnData::Int64(x.iter().map(|v| Some(*v)).collect()) },
        ])
        .unwrap(),
    );
    (c, g, x)
}

fn num(c: &ColumnData, r: usize) -> f64 {
    match c {
        ColumnData::Int64(v) => v[r].unwrap() as f64,
        ColumnData::Float64(v) => v[r].unwrap(),
        _ => panic!("not a number"),
    }
}

#[test]
fn late_big_value_is_exact() {
    let mut wrong = Vec::new();
    for n in [300usize, 40_000, 250_000] {
        let (c, g, x) = ctx(n);
        let total = |k: Option<i64>, f: &dyn Fn(i64) -> i128| -> (i128, i128) {
            x.iter()
                .zip(&g)
                .filter(|(_, g)| k.map_or(true, |k| **g == k))
                .fold((0, 0), |(s, m), (x, _)| (s + f(*x), m + 1))
        };
        let cases: [(&str, &dyn Fn(i64) -> i128, bool); 4] = [
            ("AVG(x)", &|x| x as i128, true),
            ("AVG(x + 1)", &|x| x as i128 + 1, true),
            ("SUM(x + 1)", &|x| x as i128 + 1, false),
            ("SUM(CASE WHEN x > 2 THEN x ELSE 0 END)", &|x| if x > 2 { x as i128 } else { 0 }, false),
        ];
        for (agg, f, avg) in cases {
            let want = |k| {
                let (s, m) = total(k, f);
                if avg {
                    s as f64 / m as f64
                } else {
                    s as f64
                }
            };
            let qualified = agg.replace('x', "a.x");
            for sql in [
                format!("SELECT {agg} AS v FROM t"),
                format!("SELECT {qualified} AS v FROM t a"),
                format!("SELECT {qualified} AS v FROM t a WHERE a.g >= 0"),
            ] {
                let b = c.query(&sql).unwrap();
                let got = num(&b.columns[0].data, 0);
                if got != want(None) {
                    wrong.push(format!("n={n} {sql}: {got} want {}", want(None)));
                }
            }
            for sql in [
                format!("SELECT g, {agg} AS v FROM t GROUP BY g ORDER BY g"),
                format!("SELECT a.g, {qualified} AS v FROM t a WHERE a.g >= 0 GROUP BY a.g ORDER BY a.g"),
            ] {
                let b = c.query(&sql).unwrap();
                for k in 0..3 {
                    let got = num(&b.columns[1].data, k);
                    if got != want(Some(k as i64)) {
                        wrong.push(format!("n={n} g={k} {sql}: {got} want {}", want(Some(k as i64))));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}
