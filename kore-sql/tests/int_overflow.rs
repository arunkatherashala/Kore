//! Pre-registered (round E7b): BIGINT overflow of `+ - *`, unary minus and ABS must raise the same error on every
//! path (fast paths on, set_force_general, set_no_vecexpr, both), on a small table and above the parallel
//! thresholds. Rows that are not evaluated (filtered out, untaken CASE branch, NULL operand) raise nothing, and
//! `x % -1` / `x / -1` (no overflow: the remainder is 0, `/` is DOUBLE) agree on every path. One test function
//! (process-wide switches).

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext};

const SMALL: usize = 1_000;
const BIG: usize = 150_000;

/// One special row at `bad`: a = i64::MAX, x = i64::MIN, g = 99, nb = NULL. Elsewhere a, x are small and g < 5.
fn table(n: usize, bad: usize) -> KqlContext {
    let col = |f: &dyn Fn(usize) -> i64| -> Vec<Option<i64>> { (0..n).map(|i| Some(f(i))).collect() };
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("a", col(&|i| if i == bad { i64::MAX } else { (i % 7) as i64 })),
            Column::int64("x", col(&|i| if i == bad { i64::MIN } else { (i % 7) as i64 })),
            Column::int64("b", col(&|_| 1)),
            Column::int64("two", col(&|_| 2)),
            Column::int64("m1", col(&|_| -1)),
            Column::int64("g", col(&|i| if i == bad { 99 } else { (i % 5) as i64 })),
            Column::int64("nb", (0..n).map(|i| if i == bad { None } else { Some(1) }).collect()),
        ])
        .unwrap(),
    );
    c.register("u", DataBlock::new(vec![Column::int64("k", (0..9).map(Some).collect())]).unwrap());
    c
}

const OVERFLOW: &[&str] = &[
    // WHERE
    "SELECT COUNT(*) FROM t WHERE a + b > 0",
    "SELECT COUNT(*) FROM t WHERE x - b < 100",
    "SELECT COUNT(*) FROM t WHERE x * two < 100",
    "SELECT COUNT(*) FROM t WHERE -x > 0",
    "SELECT COUNT(*) FROM t WHERE x * m1 > 0",
    "SELECT COUNT(*) FROM t WHERE ABS(x) > 0",
    "SELECT COUNT(*) FROM t WHERE a + b = 5",
    "SELECT COUNT(*) FROM t WHERE a + 1 > 0",
    "SELECT COUNT(*) FROM t WHERE (a + b) - b > 0",
    "SELECT COUNT(*) FROM t WHERE a + b BETWEEN 0 AND 10",
    "SELECT COUNT(*) FROM t WHERE a + b IN (1, 2)",
    "SELECT a FROM t WHERE a + b > 0 ORDER BY a LIMIT 3",
    // SELECT
    "SELECT x DIV m1 FROM t",
    // window SUM (an aggregate that wrapped)
    "SELECT SUM(a) OVER () FROM t",
    "SELECT SUM(a) OVER (ORDER BY g) FROM t",
    "SELECT a + b FROM t",
    "SELECT x - b FROM t",
    "SELECT x * two FROM t",
    "SELECT -x FROM t",
    "SELECT ABS(x) FROM t",
    // CASE
    "SELECT CASE WHEN a + b > 0 THEN 1 ELSE 0 END FROM t",
    "SELECT CASE WHEN g = 99 THEN a + b ELSE 0 END FROM t",
    "SELECT SUM(CASE WHEN a + b > 0 THEN 1 ELSE 0 END) FROM t",
    "SELECT g, SUM(CASE WHEN x - b < 0 THEN 1 ELSE 0 END) FROM t GROUP BY g",
    // GROUP BY expression
    "SELECT a + b, COUNT(*) FROM t GROUP BY a + b",
    "SELECT x * two AS k, COUNT(*) FROM t GROUP BY x * two",
    "SELECT a + b AS k, SUM(g) FROM t GROUP BY k",
    // aggregate argument
    "SELECT SUM(a + b) FROM t",
    "SELECT COUNT(a + b) FROM t",
    "SELECT MIN(x - b) FROM t",
    "SELECT MAX(a + b) FROM t",
    "SELECT AVG(a + b) FROM t",
    "SELECT COUNT(DISTINCT a + b) FROM t",
    "SELECT g, SUM(a + b) FROM t GROUP BY g",
    "SELECT g, MAX(x * two) FROM t GROUP BY g",
    "SELECT SUM(x * m1), COUNT(*) FROM t",
    // HAVING
    "SELECT g, COUNT(*) FROM t GROUP BY g HAVING MAX(a) + 1 > 0",
    "SELECT g, COUNT(*) FROM t GROUP BY g HAVING MIN(x) - 1 < 0",
    "SELECT g, COUNT(*) FROM t GROUP BY g HAVING SUM(a + b) > 0",
    // ORDER BY
    "SELECT a FROM t ORDER BY a + b",
    "SELECT a FROM t ORDER BY x - b LIMIT 3",
    // JOIN ON
    "SELECT COUNT(*) FROM t JOIN u ON t.a + t.b = u.k",
    "SELECT COUNT(*) FROM t JOIN u ON t.x * t.two = u.k",
    "SELECT COUNT(*) FROM t JOIN u ON t.b = u.k AND t.a + t.b > 0",
    "SELECT COUNT(*) FROM t LEFT JOIN u ON t.a + t.b = u.k",
];

const CLEAN: &[&str] = &[
    // filtered out earlier
    "SELECT COUNT(*) FROM t WHERE g < 99 AND a + b > 0",
    "SELECT a + b FROM t WHERE g < 99",
    "SELECT SUM(a + b), MIN(x - b), MAX(-x) FROM t WHERE g < 99",
    "SELECT g, SUM(x * two) FROM t WHERE g < 99 GROUP BY g ORDER BY g",
    "SELECT a + b AS k, COUNT(*) FROM t WHERE g < 99 GROUP BY a + b ORDER BY k",
    "SELECT a FROM t WHERE g < 99 ORDER BY a + b LIMIT 3",
    "SELECT COUNT(*) FROM (SELECT * FROM t WHERE g < 99) s WHERE a + b > 0",
    "SELECT COUNT(*) FROM t JOIN u ON t.g = u.k AND t.a + t.b > 0",
    "SELECT COUNT(*) FROM t JOIN u ON t.b = u.k WHERE t.g < 99 AND t.a + t.b > 0",
    // untaken CASE branch
    "SELECT CASE WHEN g = 99 THEN 0 ELSE a + b END FROM t",
    "SELECT SUM(CASE WHEN g < 99 THEN a + b ELSE 0 END) FROM t",
    "SELECT COUNT(*) FROM t WHERE CASE WHEN g = 99 THEN 0 ELSE x - b END < 100",
    // NULL operand
    "SELECT COUNT(*) FROM t WHERE a + nb > 0",
    "SELECT SUM(x - nb), SUM(x * nb - nb) FROM t WHERE g < 99",
    "SELECT COUNT(x - nb) FROM t",
    "SELECT a + nb FROM t",
    // no overflow at all
    "SELECT PMOD(a, x) FROM t WHERE g < 99",
    "SELECT a DIV m1 FROM t",
    "SELECT x % m1 FROM t",
    "SELECT x / m1 FROM t",
    "SELECT COUNT(*) FROM t WHERE x % m1 = 0",
    "SELECT COUNT(*) FROM t WHERE x / m1 > 0",
    // exact above 2^53 / at the ends of the range
    "SELECT COUNT(*) FROM t WHERE a - b = 9223372036854775806",
    "SELECT COUNT(*) FROM t WHERE x + b = -9223372036854775807",
];

fn run(c: &KqlContext, q: &str) -> Result<String, String> {
    // values only: column names and BIGINT / DOUBLE result types already differ between the paths
    let values = |r: DataBlock| {
        r.columns
            .iter()
            .map(|col| match &col.data {
                ColumnData::Int64(v) => format!("{:?}", v.iter().map(|x| x.map(|i| i as f64)).collect::<Vec<_>>()),
                ColumnData::Float64(v) => format!("{v:?}"),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join(";")
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.query(q).map(values).map_err(|e| e.to_string())))
        .unwrap_or_else(|_| Err("PANIC".into()))
}

fn short(r: &Result<String, String>) -> String {
    format!("{r:?}").chars().take(100).collect()
}

#[test]
fn int_overflow() {
    let tables: Vec<(usize, usize, KqlContext)> = [(SMALL, SMALL - 1), (BIG, BIG - 1), (BIG, 0), (BIG, BIG / 2)]
        .into_iter()
        .map(|(n, at)| (n, at, table(n, at)))
        .collect();
    let mut fails: Vec<String> = Vec::new();
    for (overflow, qs) in [(true, OVERFLOW), (false, CLEAN)] {
        for q in qs {
            // per table: the first outcome seen is the reference for the other switch settings
            for (n, at, c) in &tables {
                let mut first: Option<Result<String, String>> = None;
                for (fg, nv) in [(false, false), (true, false), (false, true), (true, true)] {
                    testing::set_force_general(fg);
                    testing::set_no_vecexpr(nv);
                    let r = run(c, q);
                    let good = match &r {
                        Err(m) => overflow && m.contains("overflow"),
                        Ok(_) => !overflow,
                    };
                    let same = first.as_ref().map_or(true, |f| *f == r);
                    if !good || !same {
                        fails.push(format!(
                            "{q} | n={n} at={at} general={fg} novec={nv} | {}{}",
                            short(&r),
                            if same { "" } else { " (differs)" }
                        ));
                        break;
                    }
                    first.get_or_insert(r);
                }
            }
        }
    }
    testing::set_force_general(false);
    testing::set_no_vecexpr(false);
    assert!(fails.is_empty(), "{} failures:\n{}", fails.len(), fails.join("\n"));
}
