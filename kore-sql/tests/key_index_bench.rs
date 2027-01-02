//! Opt-in timing of point lookups (docs/KEY_INDEX.md) on a generated table. Not run by default.
//! `cargo test --release -p kore-sql --test key_index_bench -- --ignored --nocapture`
//! `KORE_KEYIDX_ROWS` (default 2,000,000) sets the table size.
use kore_core::{Column, DataBlock};
use kore_sql::KqlContext;
use std::time::Instant;

/// `n` rows: `id` BIGINT (about 1,000 rows per key, some NULL), `code` text key (about 1,000 rows per key),
/// `amt` DOUBLE, `day` text.
fn table(n: usize) -> DataBlock {
    let keys = (n / 1_000).max(1) as i64;
    let mix = |i: usize| (i as i64).wrapping_mul(2_654_435_761) & i64::MAX;
    let id: Vec<Option<i64>> = (0..n).map(|i| if i % 997 == 3 { None } else { Some(mix(i) % keys) }).collect();
    let code: Vec<Option<String>> = (0..n).map(|i| Some(format!("C{:07}", mix(i + 7) % keys))).collect();
    let amt: Vec<Option<f64>> = (0..n).map(|i| Some((i % 10_007) as f64 * 0.5)).collect();
    let day: Vec<Option<String>> = (0..n).map(|i| Some(format!("2025-{:02}-{:02}", 1 + i % 12, 1 + i % 28))).collect();
    DataBlock::new(vec![
        Column::int64("id", id),
        Column::str_col("code", code),
        Column::float64("amt", amt),
        Column::str_col("day", day),
    ])
    .unwrap()
}

/// (min, median) of `runs` timings of `f`, in ns.
fn time(runs: usize, mut f: impl FnMut(usize)) -> (u128, u128) {
    let mut t: Vec<u128> = (0..runs)
        .map(|i| {
            let a = Instant::now();
            f(i);
            a.elapsed().as_nanos()
        })
        .collect();
    t.sort();
    (t[0], t[t.len() / 2])
}

#[test]
#[ignore]
fn bench_point_lookup_ns() {
    let n: usize = std::env::var("KORE_KEYIDX_ROWS").ok().and_then(|v| v.parse().ok()).unwrap_or(2_000_000);
    let keys = (n / 1_000).max(1) as i64;
    let mut c = KqlContext::new();
    c.register("t", table(n));
    let key = |i: usize| (i as i64 * 7_919) % keys;
    println!("{n} rows, {keys} distinct ids");
    for (label, off) in [("scan", true), ("key index", false)] {
        kore_sql::testing::set_no_key_index(off);
        for q in ["SELECT amt FROM t WHERE id = {}", "SELECT * FROM t WHERE id = {}"] {
            for i in 0..3 {
                c.query(&q.replace("{}", &key(i).to_string())).unwrap();
            }
            let runs = if off { 60 } else { 2_000 };
            let (mn, md) = time(runs, |i| {
                std::hint::black_box(c.query(&q.replace("{}", &key(i).to_string())).unwrap().num_rows);
            });
            println!("{label:9}  {q:36}  min {mn:>10} ns  median {md:>10} ns");
        }
    }
    kore_sql::testing::set_no_key_index(true);
    let (mn, md) = time(60, |i| {
        std::hint::black_box(c.query(&format!("SELECT amt FROM t WHERE code = 'C{:07}'", key(i))).unwrap().num_rows);
    });
    println!("scan       SELECT amt FROM t WHERE code = '..'   min {mn:>10} ns  median {md:>10} ns");
    kore_sql::testing::set_no_key_index(false);
    c.lookup("t", "id", &[0], Some(&["amt"])).unwrap();
    c.lookup_text("t", "code", &["C0000000"], Some(&["amt"])).unwrap();
    let empty: [&str; 0] = [];
    let ks: Vec<String> = (0..64).map(|i| format!("C{:07}", key(i))).collect();
    for (label, cols) in [("no columns", Some(&empty[..])), ("1 column", Some(&["amt"][..])), ("all columns", None)] {
        let (mn, md) = time(5_000, |i| {
            std::hint::black_box(c.lookup("t", "id", &[key(i % 64)], cols).unwrap().num_rows);
        });
        println!("lookup()       id, {label:12}              min {mn:>10} ns  median {md:>10} ns");
        let (mn, md) = time(5_000, |i| {
            std::hint::black_box(c.lookup_text("t", "code", &[ks[i % 64].as_str()], cols).unwrap().num_rows);
        });
        println!("lookup_text()  code, {label:12}            min {mn:>10} ns  median {md:>10} ns");
    }
    let (mn, md) = time(5_000, |i| {
        std::hint::black_box(c.lookup("t", "id", &[-1 - i as i64], Some(&empty)).unwrap().num_rows);
    });
    println!("lookup()       id, key absent                min {mn:>10} ns  median {md:>10} ns");
    c.register("t2", table(n));
    let a = Instant::now();
    c.lookup("t2", "id", &[0], Some(&empty)).unwrap();
    println!("first lookup() on a new table (builds the id index): {} ms", a.elapsed().as_millis());
    let a = Instant::now();
    c.lookup_text("t2", "code", &["C0000000"], Some(&empty)).unwrap();
    println!("first lookup_text() on a new table (builds the code index): {} ms", a.elapsed().as_millis());
}
