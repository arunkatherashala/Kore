//! B0b (brain docs/live_design.md): the fileformat writers on the B0 table. Local bench, not committed to fileformat.
//! usage: cargo run --release -p kore-store --example b0_sizes -- <t.kore from bench_b0> <work dir> [runs=5]

use kore_store::{CompactOptions, KoreReader, KoreWriter, RuleOptions};
use std::time::Instant;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let src = std::path::Path::new(&a[1]);
    let work = std::path::Path::new(&a[2]);
    let runs: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(5);
    std::fs::create_dir_all(work).unwrap();
    let block = KoreReader::read_file(src).unwrap();
    println!("input\trows={}\tcols={}\tbytes={}", block.num_rows, block.columns.len(), std::fs::metadata(src).unwrap().len());
    let cases: Vec<(&str, Box<dyn Fn() -> Vec<u8>>)> = vec![
        ("default", Box::new(|| KoreWriter::to_bytes(&block))),
        ("v4_compact", Box::new(|| KoreWriter::to_bytes_compact(&block, &CompactOptions::default()).unwrap())),
        ("v4_compact_z19", Box::new(|| KoreWriter::to_bytes_compact(&block, &CompactOptions::default().with_zstd_level(19)).unwrap())),
        ("v4_quick", Box::new(|| KoreWriter::to_bytes_compact(&block, &CompactOptions::quick()).unwrap())),
        ("v6_rules", Box::new(|| KoreWriter::to_bytes_rules(&block, &RuleOptions::default()).unwrap())),
        ("v6_rules_z19", Box::new(|| KoreWriter::to_bytes_rules(&block, &CompactOptions::default().with_zstd_level(19).with_rules()).unwrap())),
    ];
    for (name, f) in cases {
        let mut wt = vec![];
        let mut bytes = vec![];
        for _ in 0..runs {
            let t = Instant::now();
            bytes = f();
            wt.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let p = work.join(format!("{name}.kore"));
        std::fs::write(&p, &bytes).unwrap();
        let mut rt = vec![];
        for _ in 0..runs {
            let t = Instant::now();
            let b = KoreReader::read_file(&p).unwrap();
            rt.push(t.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(b.num_rows, block.num_rows);
        }
        // lossless: every cell equal to the input
        let back = KoreReader::read_file(&p).unwrap();
        let same = back.columns.len() == block.columns.len()
            && back.columns.iter().zip(&block.columns).all(|(x, y)| x.name == y.name && (0..block.num_rows).all(|i| x.data.get_value(i) == y.data.get_value(i)));
        println!("format\t{name}\tbytes={}\twrite_ms={:.1}\tread_ms={:.1}\tlossless={same}", bytes.len(), median(wt), median(rt));
    }
}
