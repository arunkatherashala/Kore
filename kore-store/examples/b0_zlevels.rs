//! Local only (not committed): zstd level cost/size on the B0 table's Plain column bytes.
use kore_core::ColumnData;
use kore_store::{codec, KoreReader, Transform};
use std::time::Instant;
fn med(mut v: Vec<f64>) -> f64 { v.sort_by(|a, b| a.partial_cmp(b).unwrap()); v[v.len() / 2] }
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let b = KoreReader::read_file(std::path::Path::new(&a[1])).unwrap();
    let levels = [3, 9, 12, 15, 17, 19];
    let mut tot = vec![(0f64, 0usize); levels.len() + 1];
    println!("{:<24} {:>7} {}", "column", "raw", levels.iter().map(|l| format!("{:>14}", format!("L{l} ms/bytes"))).collect::<String>() + "  L19ctx-reuse ms");
    for c in &b.columns {
        if matches!(c.data, ColumnData::StrDict { .. }) { continue; }
        let raw = codec::encode_transform(&c.data, Transform::Plain).unwrap();
        let mut line = format!("{:<24} {:>7}", c.name, raw.len());
        for (i, &l) in levels.iter().enumerate() {
            let mut ts = vec![]; let mut n = 0;
            for _ in 0..5 { let t = Instant::now(); n = zstd::bulk::compress(&raw, l).unwrap().len(); ts.push(t.elapsed().as_secs_f64() * 1e3); }
            let m = med(ts); tot[i].0 += m; tot[i].1 += n;
            line += &format!("{:>14}", format!("{m:.1}/{n}"));
        }
        let mut z = zstd::bulk::Compressor::new(19).unwrap();
        let mut ts = vec![];
        for _ in 0..5 { let t = Instant::now(); let _ = z.compress(&raw).unwrap(); ts.push(t.elapsed().as_secs_f64() * 1e3); }
        let m = med(ts); tot[levels.len()].0 += m;
        println!("{line}  {m:.1}");
    }
    println!("{:<24} {:>7} {}", "TOTAL", "", (0..levels.len()).map(|i| format!("{:>14}", format!("{:.0}/{}", tot[i].0, tot[i].1))).collect::<String>() + &format!("  {:.0}", tot[levels.len()].0));
}
