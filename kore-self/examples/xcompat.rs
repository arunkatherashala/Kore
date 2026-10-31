//! Cross-compat probe: `xcompat write ROOT N` / `xcompat read ROOT`. Temp dirs only.
//! Uses the versioned log API as-is (same source in both trees).
#![allow(dead_code)]
#[path = "../src/versioned/mod.rs"]
mod versioned;
use versioned::*;
use std::path::PathBuf;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let root = PathBuf::from(&a[2]);
    match a[1].as_str() {
        "write" => {
            let n: usize = a[3].parse().unwrap();
            let mut log = VersionedLog::open_or_create(&root, "bench").unwrap();
            for b in 0..(n / 100) {
                let evs: Vec<NewEvent> = (0..100).map(|i| {
                    let k = b * 100 + i;
                    NewEvent { source: format!("src{}", k % 8), occurred_at: format!("2030-01-01T{:02}:{:02}:{:02}Z", (k / 3600) % 24, (k / 60) % 60, k % 60),
                        kind: "note".into(), text: format!("xcompat event {k}"), tags: vec!["x".into()], redacted: false }
                }).collect();
                log.commit_batch(Batch { events: evs, ..Default::default() }).unwrap();
            }
            println!("WRITE ok versions={} verify={:?} hash={}", log.latest_version(), log.verify().is_ok(), log.open_latest().content_hash());
        }
        "append" => {
            let mut log = VersionedLog::open(&root, "bench").unwrap();
            let e = NewEvent { source: "src0".into(), occurred_at: "2031-01-01T00:00:00Z".into(), kind: "note".into(), text: "appended after crossing".into(), tags: vec![], redacted: false };
            let i = log.append_events(&[e]).unwrap();
            println!("APPEND ok created={} versions={} verify={:?}", i.created, log.latest_version(), log.verify().is_ok());
        }
        "read" => {
            let r = std::panic::catch_unwind(|| {
                match VersionedLog::open(&root, "bench") {
                    Err(e) => println!("OPEN err: {:?}", e),
                    Ok(log) => {
                        println!("OPEN ok versions={}", log.latest_version());
                        println!("VERIFY {:?}", log.verify());
                        let s = log.open_latest();
                        println!("EVENTS rows={} hash={}", s.raw(Table::Events).len(), s.content_hash());
                        println!("SNAP v1 {:?}", log.snapshot_hash(1));
                    }
                }
            });
            if r.is_err() { println!("PANIC during read"); }
        }
        _ => panic!("mode"),
    }
}
