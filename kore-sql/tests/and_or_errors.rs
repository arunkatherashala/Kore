//! Pre-registered (round E7b): AND / OR around a BIGINT overflow. The rule does not depend on operand order:
//! a side that settles the result (FALSE for AND, TRUE for OR) hides the other side's overflow. In WHERE a row
//! with any conjunct FALSE or NULL is dropped and raises nothing. In an expression NULL does not settle anything,
//! so `NULL AND <overflow>` raises. NULL three-valued logic is unchanged. Same outcome with fast paths on,
//! set_force_general, set_no_vecexpr and both. One test function (process-wide switches).

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext};

/// Row `bad`: a = i64::MAX, g = 99, nb = NULL; elsewhere a is small, g < 5, nb = 1.
fn table(n: usize, bad: usize) -> KqlContext {
    let col = |name: &str, f: &dyn Fn(usize) -> Option<i64>| Column::int64(name, (0..n).map(f).collect());
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            col("a", &|i| Some(if i == bad { i64::MAX } else { (i % 7) as i64 })),
            col("b", &|_| Some(1)),
            col("g", &|i| Some(if i == bad { 99 } else { (i % 5) as i64 })),
            col("nb", &|i| if i == bad { None } else { Some(1) }),
        ])
        .unwrap(),
    );
    // all nine combinations of 1 / 0 / NULL
    let v = [Some(1), Some(0), None];
    c.register(
        "p",
        DataBlock::new(vec![
            Column::int64("x", (0..9).map(|i| v[i / 3]).collect()),
            Column::int64("y", (0..9).map(|i| v[i % 3]).collect()),
        ])
        .unwrap(),
    );
    c
}

fn ints(r: &DataBlock) -> Vec<i64> {
    match &r.columns[0].data {
        ColumnData::Int64(v) => v.iter().map(|x| x.unwrap_or(-1)).collect(),
        ColumnData::Float64(v) => v.iter().map(|x| x.map_or(-1, |f| f as i64)).collect(),
        other => panic!("{other:?}"),
    }
}

fn check(c: &KqlContext, q: &str, want: &Option<Vec<i64>>, tag: &str, fails: &mut Vec<String>) {
    for (fg, nv) in [(false, false), (true, false), (false, true), (true, true)] {
        testing::set_force_general(fg);
        testing::set_no_vecexpr(nv);
        let got = match c.query(q) {
            Ok(r) => Ok(ints(&r)),
            Err(e) => Err(e.to_string()),
        };
        let ok = match (want, &got) {
            (Some(w), Ok(g)) => w == g,
            (None, Err(e)) => e.contains("overflow"),
            _ => false,
        };
        if !ok {
            fails.push(format!(
                "{q} | {tag} general={fg} novec={nv} | {}",
                format!("{got:?}").chars().take(100).collect::<String>()
            ));
            break;
        }
    }
}

#[test]
fn and_or_errors() {
    let mut fails: Vec<String> = Vec::new();
    for (n, bad) in [(1_000, 999), (150_000, 0), (150_000, 75_000)] {
        let c = table(n, bad);
        let tag = format!("n={n} bad={bad}");
        let (all, rest) = (n as i64, n as i64 - 1);
        let filters: &[(&str, &str, &str, Option<i64>)] = &[
            ("a + b > 0", "AND", "g < 99", Some(rest)),
            ("a + b > 0", "AND", "nb > 0", Some(rest)),
            ("a + b > 0", "OR", "g = 99", Some(all)),
            ("a + b > 0", "OR", "nb > 0", None),
            ("a + b > 0", "AND", "g = 99", None),
            ("a + b > 0", "OR", "g > 99", None),
        ];
        for &(l, op, r, count) in filters {
            for (l, r) in [(l, r), (r, l)] {
                let want = count.map(|x| vec![x]);
                check(&c, &format!("SELECT COUNT(*) FROM t WHERE {l} {op} {r}"), &want, &tag, &mut fails);
            }
        }
        let exprs: &[(&str, &str, &str, Option<i64>)] = &[
            ("a + b > 0", "AND", "g < 99", Some(rest)),
            ("a + b > 0", "OR", "g = 99", Some(all)),
            ("a + b > 0", "AND", "nb > 0", None),
            ("a + b > 0", "OR", "nb > 0", None),
        ];
        for &(l, op, r, count) in exprs {
            for (l, r) in [(l, r), (r, l)] {
                let want = count.map(|x| vec![x]);
                check(
                    &c,
                    &format!("SELECT SUM(CASE WHEN {l} {op} {r} THEN 1 ELSE 0 END) FROM t"),
                    &want,
                    &tag,
                    &mut fails,
                );
            }
        }
    }
    // truth tables: 1 = TRUE, 0 = FALSE, 2 = NULL
    let c = table(10, 9);
    for (op, want) in [("AND", [1, 0, 2, 0, 0, 0, 2, 0, 2]), ("OR", [1, 1, 1, 1, 0, 2, 1, 2, 2])] {
        let q =
            format!("SELECT CASE WHEN x = 1 {op} y = 1 THEN 1 WHEN NOT (x = 1 {op} y = 1) THEN 0 ELSE 2 END FROM p");
        check(&c, &q, &Some(want.to_vec()), "truth", &mut fails);
    }
    testing::set_force_general(false);
    testing::set_no_vecexpr(false);
    assert!(fails.is_empty(), "{} failures:\n{}", fails.len(), fails.join("\n"));
}
