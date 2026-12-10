//! Opt-in timing of point lookups (docs/KEY_INDEX.md). Not run by default: needs a local Parquet file.
//! `KORE_AV_PARQUET=<file> cargo test --release -p kore-sql --test key_index_bench -- --ignored --nocapture`
use kore_core::ColumnData;
use kore_sql::KqlContext;
use std::time::Instant;

#[test]
#[ignore]
fn bench_point_lookup_ns() {
    let path = std::env::var("KORE_AV_PARQUET").expect("set KORE_AV_PARQUET");
    let mut c = KqlContext::new();
    c.register("av", kore_parquet::ParquetReader::new(&path).read().unwrap());
    let ids: Vec<i64> = match &c.query("SELECT DISTINCT AccountId FROM av").unwrap().columns[0].data {
        ColumnData::Int64(v) => v.iter().flatten().copied().take(500).collect(),
        _ => panic!("AccountId is not BIGINT"),
    };
    let rows = c.get("av").unwrap().num_rows;
    for (label, off) in [("scan", true), ("key index", false)] {
        kore_sql::testing::set_no_key_index(off);
        for q in ["SELECT * FROM av WHERE AccountId = {}", "SELECT EndingMarketValue FROM av WHERE AccountId = {}"] {
            for i in 0..3 { c.query(&q.replace("{}", &ids[i].to_string())).unwrap(); }
            let mut t: Vec<u128> = (0..500).map(|i| {
                let sql = q.replace("{}", &ids[i % ids.len()].to_string());
                let a = Instant::now();
                let r = c.query(&sql).unwrap();
                std::hint::black_box(r.num_rows);
                a.elapsed().as_nanos()
            }).collect();
            t.sort();
            println!("{label:9} {rows} rows  {:55}  p50 {:>9} ns  p95 {:>9} ns", q, t[t.len() / 2], t[t.len() * 95 / 100]);
        }
    }
}

#[test]
#[ignore]
fn bench_lookup_breakdown_ns() {
    let path = std::env::var("KORE_AV_PARQUET").expect("set KORE_AV_PARQUET");
    let mut c = KqlContext::new();
    c.register("av", kore_parquet::ParquetReader::new(&path).read().unwrap());
    let q = "SELECT EndingMarketValue FROM av WHERE AccountId = 56722066";
    for _ in 0..3 { c.query(q).unwrap(); }
    let time = |f: &dyn Fn()| { let mut t: Vec<u128> = (0..2000).map(|_| { let a = Instant::now(); f(); a.elapsed().as_nanos() }).collect(); t.sort(); t[t.len() / 2] };
    println!("parse only           p50 {:>7} ns", time(&|| { std::hint::black_box(kore_sql::parse_query(q).unwrap()); }));
    println!("whole query          p50 {:>7} ns", time(&|| { std::hint::black_box(c.query(q).unwrap()); }));
    println!("direct lookup 1 col  p50 {:>7} ns", time(&|| { std::hint::black_box(c.lookup("av", "AccountId", &[56722066], Some(&["EndingMarketValue"])).unwrap()); }));
    println!("direct lookup all    p50 {:>7} ns", time(&|| { std::hint::black_box(c.lookup("av", "AccountId", &[56722066], None).unwrap()); }));
}

#[test]
#[ignore]
fn bench_lookup_parts() {
    let path = std::env::var("KORE_AV_PARQUET").expect("set KORE_AV_PARQUET");
    let mut c = KqlContext::new();
    c.register("av", kore_parquet::ParquetReader::new(&path).read().unwrap());
    let r = c.lookup("av", "AccountId", &[56722066], None).unwrap();
    println!("rows for key: {}", r.num_rows);
    for col in &c.get("av").unwrap().columns {
        let kind = match &col.data { ColumnData::Int64(_) => "int64".to_string(), ColumnData::Float64(_) => "f64".into(), ColumnData::Str(_) => "str".into(), ColumnData::Bool(_) => "bool".into(), ColumnData::StrDict { dict, .. } => format!("dict({})", dict.len()) };
        println!("  {} {}", col.name, kind);
    }
}

#[test]
#[ignore]
fn bench_lookup_pieces_ns() {
    let path = std::env::var("KORE_AV_PARQUET").expect("set KORE_AV_PARQUET");
    let mut c = KqlContext::new();
    c.register("av", kore_parquet::ParquetReader::new(&path).read().unwrap());
    let time = |f: &dyn Fn()| { let mut t: Vec<u128> = (0..3000).map(|_| { let a = Instant::now(); f(); a.elapsed().as_nanos() }).collect(); t.sort(); t[t.len() / 2] };
    let empty: [&str; 0] = [];
    c.lookup("av", "AccountId", &[1], Some(&empty)).unwrap();
    println!("index probe, 2349-row key, no columns  p50 {:>7} ns", time(&|| { std::hint::black_box(c.lookup("av", "AccountId", &[56722066], Some(&empty)).unwrap()); }));
    println!("index probe, missing key               p50 {:>7} ns", time(&|| { std::hint::black_box(c.lookup("av", "AccountId", &[-1], Some(&empty)).unwrap()); }));
    let r = c.lookup("av", "AccountId", &[56722066], Some(&["AccountId"])).unwrap();
    let idx: Vec<usize> = (0..r.num_rows).collect();
    let emv = &c.get("av").unwrap().columns[3].data;
    println!("take_rows f64 2349 (contiguous idx)    p50 {:>7} ns", time(&|| { std::hint::black_box(emv.take_rows(&idx)); }));
}
