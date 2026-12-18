//! W1b/W1c (brain docs/live_design.md): repeat v6 writes and check every result is the same. Local bench, not committed.
//! usage: w1_repeat repeat <t.kore> <n>   |   w1_repeat tie <n>
//! Set RAYON_NUM_THREADS to choose the thread count. Prints the number of distinct outputs and a hash of the first.

use kore_core::{Column, DataBlock};
use kore_store::{rules, CompactOptions, KoreReader, KoreWriter, RuleOptions};
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};

fn h(b: &[u8]) -> u64 {
    let mut s = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut s);
    s.finish()
}

fn repeat(name: &str, block: &DataBlock, opts: &RuleOptions, n: usize) {
    let mut seen = BTreeSet::new();
    let mut first = 0u64;
    let mut len = 0usize;
    for i in 0..n {
        let b = KoreWriter::to_bytes_rules(block, opts).unwrap();
        if i == 0 {
            first = h(&b);
            len = b.len();
            if let Ok(dir) = std::env::var("W1_SAVE") {
                std::fs::write(std::path::Path::new(&dir).join(format!("{name}.kore")), &b).unwrap();
            }
        }
        seen.insert(h(&b));
    }
    println!("{name}\twrites={n}\tdistinct={}\tfirst_hash={first:016x}\tbytes={len}", seen.len());
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a[1].as_str() {
        "repeat" => {
            let block = KoreReader::read_file(std::path::Path::new(&a[2])).unwrap();
            let n: usize = a[3].parse().unwrap();
            repeat("v6_rules", &block, &RuleOptions::default(), n);
            repeat("v6_rules_z19", &block, &CompactOptions::default().with_zstd_level(19).with_rules(), n);
        }
        "tie" => {
            // b is an exact copy of a, so "c from a" and "c from b" are the same relation: equal-size candidates
            let n: usize = a[2].parse().unwrap();
            let rows = 6000usize;
            let mut x: u64 = 12345;
            let av: Vec<Option<i64>> = (0..rows).map(|_| { x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); Some(((x >> 33) % 100_000) as i64) }).collect();
            let cv: Vec<Option<i64>> = av.iter().map(|v| v.map(|y| y * 3 + 7)).collect();
            let block = DataBlock::new(vec![Column::int64("a", av.clone()), Column::int64("b", av), Column::int64("c", cv)]).unwrap();
            let opts = RuleOptions::default();
            let mut sizes: Vec<(String, String, usize)> = rules::cross_candidates(&block, &opts).into_iter().filter(|c| c.0 == "c").collect();
            sizes.sort_by(|p, q| p.2.cmp(&q.2).then(p.1.cmp(&q.1)));
            for (t, d, s) in sizes.iter().take(4) {
                println!("candidate\t{t}\t{s}\t{d}");
            }
            let (_, ch) = rules::write_explained(&block, &opts).unwrap();
            for c in ch {
                println!("choice\t{}\t{:?}", c.name, c.rule);
            }
            repeat("tie_v6", &block, &opts, n);
        }
        _ => panic!("mode"),
    }
}
