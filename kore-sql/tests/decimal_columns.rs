//! DECIMAL columns as the Parquet loader makes them (fixed-scale text, marked by
//! `KqlContext::mark_decimal_columns`): ordering, comparisons and exact SUM / AVG of products.
use kore_core::{Column, DataBlock};
use kore_sql::{execute, KqlContext};

/// `cents` at scale 2, the text form the loader writes.
fn dec(c: i64) -> String {
    format!("{}{}.{:02}", if c < 0 { "-" } else { "" }, c.abs() / 100, c.abs() % 100)
}

fn dec_col(name: &str, v: &[Option<i64>]) -> Column {
    Column::str_col(name, v.iter().map(|x| x.map(dec)).collect())
}

const BAL: &[Option<i64>] =
    &[Some(28716), Some(188337), None, Some(-99999), Some(5), Some(-5), Some(1000000), Some(900)];

fn small(mark: bool) -> KqlContext {
    let mut c = KqlContext::new();
    let id = Column::int64("id", (0..BAL.len() as i64).map(Some).collect());
    let g = Column::str_col("g", (0..BAL.len()).map(|i| Some(["a", "b"][i % 2].to_string())).collect());
    // the same digits in a VARCHAR column: must keep text order
    let code = dec_col("code", BAL);
    c.register("t", DataBlock::new(vec![id, g, dec_col("bal", BAL), code]).unwrap());
    if mark {
        c.mark_decimal_columns("t", &["bal".to_string()]);
    }
    c
}

fn col(c: &KqlContext, sql: &str, name_ix: usize) -> Vec<Option<String>> {
    let b = execute(sql, c).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let d = &b.columns[name_ix].data;
    (0..b.num_rows)
        .map(|r| match d {
            kore_core::ColumnData::Int64(v) => v[r].map(|x| x.to_string()),
            kore_core::ColumnData::Float64(v) => v[r].map(|x| x.to_string()),
            kore_core::ColumnData::Bool(v) => v[r].map(|x| x.to_string()),
            d => d.get_str(r).map(str::to_string),
        })
        .collect()
}

fn want(v: &[Option<i64>]) -> Vec<Option<String>> {
    v.iter().map(|x| x.map(dec)).collect()
}

fn sorted(desc: bool) -> Vec<Option<i64>> {
    let mut v: Vec<i64> = BAL.iter().flatten().copied().collect();
    v.sort();
    if desc {
        v.reverse();
    }
    let mut out: Vec<Option<i64>> = v.into_iter().map(Some).collect();
    // Spark: NULLS FIRST ascending, LAST descending
    if desc {
        out.push(None);
    } else {
        out.insert(0, None);
    }
    out
}

#[test]
fn order_by_marked_decimal() {
    let c = small(true);
    for desc in [false, true] {
        let dir = if desc { "DESC" } else { "ASC" };
        let all = want(&sorted(desc));
        assert_eq!(col(&c, &format!("SELECT bal FROM t ORDER BY bal {dir}"), 0), all, "{dir}");
        assert_eq!(col(&c, &format!("SELECT bal AS x FROM t ORDER BY x {dir}"), 0), all, "alias {dir}");
        assert_eq!(col(&c, &format!("SELECT id, bal FROM t ORDER BY bal {dir}, id LIMIT 3"), 1), all[..3], "lim {dir}");
        assert_eq!(col(&c, &format!("SELECT * FROM t ORDER BY g, bal {dir}"), 2).len(), BAL.len());
        let sub = format!("SELECT x FROM (SELECT bal AS x FROM t ORDER BY bal {dir} LIMIT 4) q ORDER BY x {dir}");
        assert_eq!(col(&c, &sub, 0), all[..4], "subquery {dir}");
        let cte = format!("WITH q AS (SELECT bal AS y FROM t) SELECT y FROM q ORDER BY y {dir}");
        assert_eq!(col(&c, &cte, 0), all, "cte {dir}");
        let win = format!("SELECT bal, ROW_NUMBER() OVER (ORDER BY bal {dir}) AS r FROM t ORDER BY r");
        assert_eq!(col(&c, &win, 0), all, "window {dir}");
    }
}

#[test]
fn unmarked_text_and_other_names_keep_text_order() {
    let mut texts: Vec<String> = BAL.iter().flatten().map(|&x| dec(x)).collect();
    texts.sort();
    let c = small(true);
    assert_eq!(
        col(&c, "SELECT code FROM t WHERE code IS NOT NULL ORDER BY code", 0),
        texts.iter().cloned().map(Some).collect::<Vec<_>>()
    );
    // an alias that reuses the decimal column's name for a VARCHAR column stays text
    assert_eq!(
        col(&c, "SELECT code AS bal FROM t WHERE code IS NOT NULL ORDER BY bal", 0),
        texts.iter().cloned().map(Some).collect::<Vec<_>>()
    );
    let c = small(false);
    assert_eq!(
        col(&c, "SELECT bal FROM t WHERE bal IS NOT NULL ORDER BY bal", 0),
        texts.into_iter().map(Some).collect::<Vec<_>>()
    );
}

#[test]
fn min_max_and_comparisons() {
    let c = small(true);
    assert_eq!(col(&c, "SELECT MIN(bal) FROM t", 0), want(&[Some(-99999)]));
    assert_eq!(col(&c, "SELECT MAX(bal) FROM t", 0), want(&[Some(1000000)]));
    assert_eq!(
        col(&c, "SELECT g, MAX(bal) AS m FROM t GROUP BY g ORDER BY m DESC", 1),
        want(&[Some(1000000), Some(188337)])
    );
    let n = |w: &str| col(&c, &format!("SELECT COUNT(*) FROM t WHERE {w}"), 0)[0].clone().unwrap();
    assert_eq!(n("bal > 900"), "2");
    assert_eq!(n("bal > '9.00'"), "3");
    assert_eq!(n("bal BETWEEN -0.05 AND 9"), "3");
    assert_eq!(n("bal IN (9, 0.05, 10000.00)"), "3");
    assert_eq!(n("bal < code"), "0");
    assert_eq!(n("bal = code"), "7");
    assert_eq!(col(&c, "SELECT COUNT(*) FROM t a JOIN t b ON a.bal = b.bal", 0)[0].clone().unwrap(), "7");
}

/// l_extendedprice / l_discount shaped rows, enough for the fused and parallel paths.
fn lines(n: usize) -> (KqlContext, Vec<(i64, i64, usize)>) {
    let mut x = 12345u64;
    let mut rows = Vec::with_capacity(n);
    for _ in 0..n {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let price = 90_000 + ((x >> 20) % 10_000_000) as i64;
        let disc = ((x >> 50) % 11) as i64;
        rows.push((price, disc, ((x >> 60) % 3) as usize));
    }
    let mut c = KqlContext::new();
    let price = rows.iter().map(|r| Some(r.0)).collect::<Vec<_>>();
    let disc = rows.iter().map(|r| Some(r.1)).collect::<Vec<_>>();
    let flag = Column::str_col("flag", rows.iter().map(|r| Some(["A", "N", "R"][r.2].to_string())).collect());
    let k = Column::int64("k", rows.iter().map(|r| Some(r.2 as i64)).collect());
    c.register("l", DataBlock::new(vec![dec_col("price", &price), dec_col("disc", &disc), flag, k]).unwrap());
    c.register(
        "f",
        DataBlock::new(vec![
            Column::int64("fk", vec![Some(0), Some(1), Some(2)]),
            Column::str_col("name", vec![Some("x".into()), Some("y".into()), Some("z".into())]),
        ])
        .unwrap(),
    );
    c.mark_decimal_columns("l", &["price".to_string(), "disc".to_string()]);
    (c, rows)
}

/// The double nearest to `v / 10^4`, as the engine prints it.
fn at4(v: i128) -> f64 {
    format!("{}.{:04}", v / 10_000, v % 10_000).parse().unwrap()
}

fn nums(c: &KqlContext, sql: &str, ix: usize) -> Vec<f64> {
    col(c, sql, ix).into_iter().map(|s| s.unwrap().parse().unwrap()).collect()
}

#[test]
fn sum_of_decimal_products_is_exact() {
    for n in [100usize, 5_000, 70_000, 300_000] {
        let (c, rows) = lines(n);
        let total = |f: &dyn Fn(&(i64, i64, usize)) -> bool, g: &dyn Fn(i64, i64) -> i128| -> f64 {
            at4(rows.iter().filter(|r| f(r)).map(|r| g(r.0, r.1)).sum())
        };
        let ab = |p: i64, d: i64| p as i128 * d as i128;
        let rev = |p: i64, d: i64| p as i128 * (100 - d) as i128;
        let all = |_: &(i64, i64, usize)| true;
        assert_eq!(nums(&c, "SELECT SUM(price * disc) AS r FROM l", 0), [total(&all, &ab)], "a*b n={n}");
        assert_eq!(nums(&c, "SELECT SUM(price * (1 - disc)) AS r FROM l", 0), [total(&all, &rev)], "a*(1-b) n={n}");
        assert_eq!(
            nums(&c, "SELECT SUM(price * disc) AS r FROM l WHERE disc BETWEEN 0.05 AND 0.07 AND price < 50000", 0),
            [total(&|r| (5..=7).contains(&r.1) && r.0 < 5_000_000, &ab)],
            "filtered n={n}"
        );
        for key in ["flag", "k"] {
            let sql = format!("SELECT {key}, SUM(price * (1 - disc)) AS r FROM l GROUP BY {key} ORDER BY {key}");
            let want: Vec<f64> = (0..3).map(|g| total(&|r| r.2 == g, &rev)).collect();
            assert_eq!(nums(&c, &sql, 1), want, "grouped by {key} n={n}");
        }
        let join = "SELECT name, SUM(price * (1 - disc)) AS r FROM f, l WHERE fk = k GROUP BY name ORDER BY r DESC";
        let mut want: Vec<f64> = (0..3).map(|g| total(&|r| r.2 == g, &rev)).collect();
        want.sort_by(|a, b| b.total_cmp(a));
        assert_eq!(nums(&c, join, 1), want, "join n={n}");
        let s: i128 = rows.iter().map(|r| r.0 as i128).sum();
        assert_eq!(nums(&c, "SELECT SUM(price) AS r FROM l", 0), [at4(s * 100)], "sum n={n}");
        assert_eq!(nums(&c, "SELECT k, SUM(price) AS r FROM l GROUP BY k ORDER BY k", 1).len(), 3);
    }
}

/// Window ORDER BY over many rows and partitions (the parallel window paths).
#[test]
fn large_window_order_is_by_value() {
    let (c, rows) = lines(300_000);
    let sql = "SELECT k, price FROM (SELECT k, price, ROW_NUMBER() OVER (PARTITION BY k ORDER BY price DESC) AS r \
               FROM l) q WHERE r = 1 ORDER BY k";
    let top: Vec<Option<i64>> = (0..3).map(|g| rows.iter().filter(|r| r.2 == g).map(|r| r.0).max()).collect();
    assert_eq!(col(&c, sql, 1), want(&top));
}

/// TPC-H q17: a correlated scalar AVG over a DECIMAL column, compared with that column, at a size where the
/// joined and grouped paths run in parallel.
#[test]
fn correlated_avg_of_a_decimal_column() {
    let (np, n) = (20_000i64, 600_000i64);
    let mut c = KqlContext::new();
    let pk = Column::int64("p_partkey", (1..=np).map(Some).collect());
    let brand =
        Column::str_col("p_brand", (1..=np).map(|i| Some(if i % 100 == 0 { "B" } else { "A" }.into())).collect());
    c.register("part", DataBlock::new(vec![pk, brand]).unwrap());
    let keys: Vec<i64> = (0..n).map(|i| i % np + 1).collect();
    let qty: Vec<i64> = (0..n).map(|i| ((i / np) * 7 + i % 3) % 50 * 100 + 100).collect();
    let price: Vec<i64> = (0..n).map(|i| 90_000 + i % 1000).collect();
    c.register(
        "lineitem",
        DataBlock::new(vec![
            Column::int64("l_partkey", keys.iter().copied().map(Some).collect()),
            dec_col("l_quantity", &qty.iter().copied().map(Some).collect::<Vec<_>>()),
            dec_col("l_extendedprice", &price.iter().copied().map(Some).collect::<Vec<_>>()),
        ])
        .unwrap(),
    );
    c.mark_decimal_columns("lineitem", &["l_quantity".to_string(), "l_extendedprice".to_string()]);
    let mut per = std::collections::HashMap::<i64, (i64, i64)>::new();
    for i in 0..n as usize {
        let e = per.entry(keys[i]).or_default();
        e.0 += qty[i];
        e.1 += 1;
    }
    // qty < 0.2 * avg  <=>  5 * qty * count < sum
    let cents: i64 = (0..n as usize)
        .filter(|&i| keys[i] % 100 == 0 && 5 * qty[i] * per[&keys[i]].1 < per[&keys[i]].0)
        .map(|i| price[i])
        .sum();
    assert!(cents > 0);
    let sql = "SELECT SUM(l_extendedprice) / 7.0 AS avg_yearly FROM lineitem, part WHERE p_partkey = l_partkey \
               AND p_brand = 'B' AND l_quantity < (SELECT 0.2 * AVG(l_quantity) FROM lineitem WHERE l_partkey = p_partkey)";
    let got = col(&c, sql, 0)[0].clone().unwrap_or_else(|| "NULL".into());
    let got: f64 = got.parse().unwrap_or_else(|_| panic!("got {got}"));
    let want = cents as f64 / 100.0 / 7.0;
    assert!((got - want).abs() < 1e-6, "{got} vs {want}");
}

/// A sum with more digits than a double's shortest text carries (TPC-H q1 sum_charge at SF 1).
#[test]
fn long_decimal_sums_keep_every_digit() {
    let mut c = KqlContext::new();
    let g = Column::str_col("g", ["a", "a", "b"].iter().map(|s| Some(s.to_string())).collect());
    let v = Column::str_col(
        "v",
        ["55889619119.000000", "0.831932", "9.500000"].iter().map(|s| Some(s.to_string())).collect(),
    );
    c.register("t", DataBlock::new(vec![g, v]).unwrap());
    c.mark_decimal_columns("t", &["v".to_string()]);
    let big = Some("55889619119.831932".to_string());
    assert_eq!(col(&c, "SELECT SUM(v) FROM t WHERE g = 'a'", 0), [big.clone()]);
    assert_eq!(col(&c, "SELECT SUM(v * 1) FROM t WHERE g = 'a'", 0), [big.clone()]);
    let sql = "SELECT g, SUM(v) AS s FROM t GROUP BY g ORDER BY s DESC";
    assert_eq!(col(&c, sql, 0), [Some("a".to_string()), Some("b".to_string())]);
    assert_eq!(col(&c, sql, 1)[0], big);
}
