//! LQt: in-process open and commit timing of three logs (format 3, format 4, format 4 quick); numbers
//! only, no pass/fail (pre-registered in docs/live_design.md, section LQt).
//!
//!   cargo run -p kore-self --release --offline --example lq_timing -- OUT_DIR NAME=HOME[:quick] ...
//!
//! Each HOME's `demo/log` is copied into a fresh `OUT_DIR/<NAME>/demo/log`; only the copies are opened
//! and written. The originals are read once (by the copy) and never opened as a log.
//! Order: one warm-up open per home (not counted), then 20 opens per home round-robin, then 50
//! single-event commits per home round-robin on one open log per home.
#![allow(dead_code)]
#[path = "../src/versioned/mod.rs"]
mod versioned;

use std::path::{Path, PathBuf};
use std::time::Instant;
use versioned::{NewEvent, OpenOptions, VersionedLog};

const OWNER: &str = "demo";
const OPENS: usize = 20;
const COMMITS: usize = 50;

struct Home {
    name: String,
    root: PathBuf,
    opts: OpenOptions,
    open_ms: Vec<f64>,
    commit_ms: Vec<f64>,
    commit_bytes: Vec<u64>,
}

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for e in std::fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        let to = dst.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to);
        } else {
            std::fs::copy(e.path(), &to).unwrap();
        }
    }
}

/// (all files, bytes, segment files = files under a table folder, i.e. not MANIFEST and not dicts/).
fn walk(dir: &Path, top: bool, acc: &mut (u64, u64, u64)) {
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        if e.file_type().unwrap().is_dir() {
            let is_dicts = top && e.file_name() == "dicts";
            let mut sub = (0, 0, 0);
            walk(&p, false, &mut sub);
            acc.0 += sub.0;
            acc.1 += sub.1;
            if !is_dicts {
                acc.2 += sub.0;
            }
        } else {
            acc.0 += 1;
            acc.1 += e.metadata().unwrap().len();
        }
    }
}

fn log_stats(root: &Path) -> (u64, u64, u64) {
    let mut acc = (0, 0, 0);
    walk(&root.join(OWNER).join("log"), true, &mut acc);
    acc
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn pct(v: &[f64], p: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    // nearest-rank percentile
    let k = ((p / 100.0) * s.len() as f64).ceil().max(1.0) as usize;
    s[k - 1]
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = s.len();
    if n % 2 == 1 { s[n / 2] } else { (s[n / 2 - 1] + s[n / 2]) / 2.0 }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = PathBuf::from(&args[0]);
    assert!(!out.exists(), "OUT_DIR must be fresh");
    let mut homes: Vec<Home> = Vec::new();
    for a in &args[1..] {
        let (name, rest) = a.split_once('=').expect("NAME=HOME[:quick]");
        let (src, quick) = match rest.strip_suffix(":quick") {
            Some(s) => (s, true),
            None => (rest, false),
        };
        let root = out.join(name);
        copy_dir(&Path::new(src).join(OWNER).join("log"), &root.join(OWNER).join("log"));
        homes.push(Home { name: name.into(), root, opts: OpenOptions { fast_open: false, v4_quick: quick }, open_ms: vec![], commit_ms: vec![], commit_bytes: vec![] });
    }

    println!("copies under {}", out.display());
    for h in &homes {
        let (files, bytes, segs) = log_stats(&h.root);
        let l = VersionedLog::open_with(&h.root, OWNER, h.opts).unwrap();
        println!("{}: format {} v4_quick {} latest {} events {} | log files {files}, segments {segs}, log bytes {bytes}", h.name, l.format().number(), h.opts.v4_quick, l.latest_version(), l.event_count());
    }

    // warm-up (not counted): one open per home
    for h in &homes {
        let t = Instant::now();
        let l = VersionedLog::open_with(&h.root, OWNER, h.opts).unwrap();
        let w = ms(t);
        drop(l);
        println!("warm-up open {}: {w:.2} ms (not counted)", h.name);
    }

    // (a) opens, round-robin
    for _ in 0..OPENS {
        for h in homes.iter_mut() {
            let t = Instant::now();
            let l = VersionedLog::open_with(&h.root, OWNER, h.opts).unwrap();
            h.open_ms.push(ms(t));
            drop(l);
        }
    }

    // (b) commits, round-robin, one open log per home (opened before the loop, not timed)
    let mut logs: Vec<VersionedLog> = homes.iter().map(|h| VersionedLog::open_with(&h.root, OWNER, h.opts).unwrap()).collect();
    for i in 0..COMMITS {
        for (h, log) in homes.iter_mut().zip(logs.iter_mut()) {
            let before = log_stats(&h.root).1;
            let ev = NewEvent {
                source: "lq_timing".into(),
                occurred_at: format!("2026-12-08T15:{:02}:{:02}Z", i / 60, i % 60),
                kind: "note".into(),
                text: format!("LQt timing probe commit {i}: one short note of about the size of a live-run note, row {i}"),
                tags: vec!["lqt".into()],
                redacted: false,
            };
            let t = Instant::now();
            let info = log.append_events(&[ev]).unwrap();
            h.commit_ms.push(ms(t));
            assert!(info.created, "commit {i} on {} created nothing", h.name);
            h.commit_bytes.push(log_stats(&h.root).1 - before);
        }
    }
    drop(logs);

    println!();
    println!("| home | open median ms | open p90 ms | open min ms | commit median ms | commit p90 ms | commit min ms | bytes/commit mean | bytes/commit median |");
    println!("|---|---|---|---|---|---|---|---|---|");
    for h in &homes {
        let cb: Vec<f64> = h.commit_bytes.iter().map(|&b| b as f64).collect();
        let mean = cb.iter().sum::<f64>() / cb.len() as f64;
        println!(
            "| {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.1} | {:.0} |",
            h.name, median(&h.open_ms), pct(&h.open_ms, 90.0), pct(&h.open_ms, 0.0), median(&h.commit_ms), pct(&h.commit_ms, 90.0), pct(&h.commit_ms, 0.0), mean, median(&cb)
        );
    }
    println!();
    for h in &homes {
        let on = pct(&h.open_ms, 90.0) > 3.0 * median(&h.open_ms);
        let cn = pct(&h.commit_ms, 90.0) > 3.0 * median(&h.commit_ms);
        println!("{}: open noisy (p90 > 3x median) {on}; commit noisy {cn}; commit bytes min {} max {}", h.name, h.commit_bytes.iter().min().unwrap(), h.commit_bytes.iter().max().unwrap());
    }
    for h in &homes {
        let (files, bytes, segs) = log_stats(&h.root);
        println!("{} after: log files {files}, segments {segs}, log bytes {bytes}", h.name);
    }
}
