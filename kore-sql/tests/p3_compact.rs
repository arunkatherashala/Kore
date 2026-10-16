//! The compact column side cache (compact.rs) must give exactly the answers of the `Option` layout path: NULL
//! columns (not mirrored), NaN, -0.0, infinities, huge ints, non-ASCII text, empty / below-threshold / multi-window
//! tables, and after INSERT / UPDATE / DELETE / re-register. One test function: the switch is process-wide.

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize }
}

const TAGS: [&str; 6] = ["alpha", "beta", "Ünï", "日本語", "", "a b"];

fn block(n: usize, seed: u64) -> DataBlock {
    let mut r = Rng(seed);
    let id: Vec<Option<i64>> = (0..n as i64).map(Some).collect();
    let k: Vec<Option<i64>> = (0..n).map(|_| Some(r.below(50) as i64)).collect();
    let qty: Vec<Option<i64>> = (0..n).map(|_| Some(match r.below(40) {
        0 => i64::MAX, 1 => i64::MIN, 2 => (1i64 << 53) + 1, 3 => -(1i64 << 53) - 1, 4 => 0, _ => r.below(60) as i64 - 5,
    })).collect();
    let price: Vec<Option<f64>> = (0..n).map(|_| Some(match r.below(30) {
        0 => f64::NAN, 1 => -0.0, 2 => 0.0, 3 => f64::INFINITY, 4 => f64::NEG_INFINITY, 5 => 1e308, _ => (r.below(100_000) as f64) / 100.0,
    })).collect();
    let disc: Vec<Option<f64>> = (0..n).map(|_| Some(r.below(11) as f64 / 100.0)).collect();
    let tag: Vec<Option<String>> = (0..n).map(|_| Some(TAGS[r.below(TAGS.len())].to_string())).collect();
    let txt: Vec<Option<String>> = (0..n).map(|i| Some(format!("row-{i}-é{}", r.below(1000)))).collect();
    let nq: Vec<Option<i64>> = (0..n).map(|_| if r.below(10) == 0 { None } else { Some(r.below(100) as i64) }).collect();
    let nf: Vec<Option<f64>> = (0..n).map(|_| if r.below(10) == 0 { None } else { Some(r.below(100) as f64 / 4.0) }).collect();
    let ns: Vec<Option<String>> = (0..n).map(|_| if r.below(10) == 0 { None } else { Some(TAGS[r.below(TAGS.len())].to_string()) }).collect();
    DataBlock::new(vec![
        Column::int64("id", id), Column::int64("k", k), Column::int64("qty", qty), Column::float64("price", price),
        Column::float64("disc", disc), Column::str_col("tag", tag), Column::str_col("txt", txt),
        Column::int64("nq", nq), Column::float64("nf", nf), Column::str_col("ns", ns),
    ]).unwrap()
}

fn small_dim() -> DataBlock {
    DataBlock::new(vec![Column::int64("k", (0..50).map(Some).collect()), Column::int64("w", (0..50).map(|i| Some(i * 3)).collect())]).unwrap()
}

fn cell(c: &Column, r: usize) -> String {
    match &c.data {
        ColumnData::Int64(v) => v[r].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Float64(v) => v[r].map_or("NULL".into(), |x| format!("{:?}", x)),
        ColumnData::Str(v) => v[r].clone().unwrap_or("NULL".into()),
        ColumnData::StrDict { codes, dict } => if codes[r] == u8::MAX { "NULL".into() } else { dict[codes[r] as usize].clone() },
        ColumnData::Bool(v) => format!("{:?}", v[r]),
    }
}

fn rows(c: &KqlContext, sql: &str) -> Vec<String> {
    let b = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..b.num_rows).map(|r| b.columns.iter().map(|c| cell(c, r)).collect::<Vec<_>>().join("|")).collect()
}

fn predicates() -> Vec<String> {
    let mut p: Vec<String> = Vec::new();
    for op in ["<", "<=", ">", ">=", "=", "<>"] {
        for lit in ["0", "10", "-3", "9223372036854775807", "-9223372036854775807", "9007199254740993", "2.5", "-0.0"] {
            p.push(format!("qty {op} {lit}"));
            p.push(format!("{lit} {op} qty"));
            p.push(format!("price {op} {lit}"));
            p.push(format!("nq {op} {lit}"));
            p.push(format!("nf {op} {lit}"));
        }
        for lit in ["'alpha'", "'beta'", "'Ünï'", "'日本語'", "''", "'zzz'"] {
            p.push(format!("tag {op} {lit}"));
            p.push(format!("ns {op} {lit}"));
            p.push(format!("txt {op} {lit}"));
        }
        p.push(format!("price {op} disc"));
        p.push(format!("qty {op} k"));
        p.push(format!("price {op} qty"));
    }
    for s in [
        "qty between 0 and 10", "qty not between 0 and 10", "price between 0 and 100",
        "disc between 0.05 and 0.07 and qty < 24", "nq between 10 and 20",
        "qty in (0, 1, 2, 9223372036854775807)", "qty not in (0, 1, 2)", "price in (0.0, 1.5, 2.5)",
        "k in (1,2,3,4,5,6,7,8,9,10,11,12)", "nq in (1, 2, 3)",
        "tag in ('alpha', 'Ünï')", "tag not in ('alpha', '')", "ns in ('beta', '日本語')",
        "tag like 'a%'", "tag like '%ï'", "tag not like '%a%'", "txt like 'row-1%é9%'",
        "substr(tag, 1, 2) = 'al'", "substr(tag, 2) = 'ap'", "substr(txt, 5, 3) = '12-'",
        "price + disc > 10", "price * 2 < qty", "case when qty > 5 then disc else price end < 0.5",
        "not (qty < 3)", "qty < 3 or price > 500", "tag = 'beta' and disc < 0.05",
        "nq is null", "qty is not null", "price is not null",
    ] { p.push(s.to_string()); }
    p
}

fn queries(table: &str, p: &str) -> Vec<String> {
    vec![
        format!("select count(*) as n, sum(qty) as sq, min(qty) as mn, max(qty) as mx, sum(price) as sp, avg(disc) as ad, count(nq) as cn, sum(nf) as sn from {table} where {p}"),
        format!("select id from {table} where {p} order by id"),
        format!("select tag, count(*) as n, sum(price * (1 - disc)) as rev, sum(qty) as sq, min(price) as mn from {table} where {p} group by tag order by tag"),
        format!("select k, sum(disc) as sd, max(qty) as mq, count(qty) as c from {table} where {p} group by k order by k"),
        format!("select count(*) as n, sum(w) as sw from {table}, dim where {table}.k = dim.k and {p}"),
    ]
}

fn run_all(ctx: &KqlContext, table: &str, expect_hits: Option<bool>, label: &str) {
    let before = testing::compact_hits();
    let mut results: Vec<(String, Vec<Vec<String>>)> = Vec::new();
    for p in predicates() {
        results.push((p.clone(), queries(table, &p).iter().map(|q| rows(ctx, q)).collect()));
    }
    if let Some(want) = expect_hits { assert_eq!(testing::compact_hits() > before, want, "{label}: compact use mismatch"); }
    testing::set_no_compact(true);
    let h = testing::compact_hits();
    for (p, a) in &results {
        for (q, got) in queries(table, p).iter().zip(a) {
            assert_eq!(got, &rows(ctx, q), "{label}: differs for {q}");
        }
    }
    assert_eq!(h, testing::compact_hits(), "switch must disable the compact cache");
    testing::set_no_compact(false);
}

#[test]
fn compact_cache_matches_option_layout() {
    // multi-window (> 65536), mid, and below the activation threshold
    for (n, name, hits) in [(150_000usize, "t", true), (6_000, "s", true), (100, "tiny", false), (0, "empty", false)] {
        let mut ctx = KqlContext::new();
        ctx.register(name, block(n, 17));
        ctx.register("dim", small_dim());
        run_all(&ctx, name, Some(hits), name);
    }

    // DML: every statement builds a new table version, so the cache must not leak across versions
    let mut ctx = KqlContext::new();
    ctx.register_mut("m", block(6_000, 31));
    ctx.register("dim", small_dim());
    run_all(&ctx, "m", Some(true), "m initial");
    ctx.execute_dml("INSERT INTO m VALUES (100000, 3, 7, 1.5, 0.05, 'Ünï', 'row-x', 5, 2.5, 'beta')").unwrap();
    run_all(&ctx, "m", Some(true), "after insert");
    ctx.execute_dml("INSERT INTO m VALUES (100001, 3, 7, 1.5, 0.05, 'Ünï', 'row-y', NULL, NULL, NULL)").unwrap();
    run_all(&ctx, "m", Some(true), "after insert with NULLs");
    ctx.execute_dml("UPDATE m SET qty = 1000, price = 2.5, tag = '日本語' WHERE id < 100").unwrap();
    run_all(&ctx, "m", Some(true), "after update");
    ctx.execute_dml("DELETE FROM m WHERE id % 5 = 0").unwrap();
    run_all(&ctx, "m", Some(true), "after delete");
    // a stale mirror would show here: same table name, different data, re-registered
    ctx.register_mut("m", block(6_000, 99));
    run_all(&ctx, "m", Some(true), "after re-register");

    // a column that gets a NULL after the cache was built must not be served from the old mirror
    let mut ctx = KqlContext::new();
    ctx.register_mut("z", block(6_000, 5));
    ctx.register("dim", small_dim());
    let a = rows(&ctx, "select count(*), sum(qty) from z where qty > 3");
    ctx.execute_dml("UPDATE z SET qty = NULL WHERE id % 2 = 0").unwrap();
    let b = rows(&ctx, "select count(*), sum(qty) from z where qty > 3");
    testing::set_no_compact(true);
    assert_eq!(b, rows(&ctx, "select count(*), sum(qty) from z where qty > 3"));
    testing::set_no_compact(false);
    assert_ne!(a, b);
}
