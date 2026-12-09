//! S1: where a commit's time goes, and batched commits (pre-registered in docs/live_design.md, section S1).
//! Numbers only for speed; correctness checks S1c1-S1c5 print PASS/FAIL.
//!
//!   cargo run -p kore-self --release --offline --features commit-phase-timing --example s1_commit_phases -- \
//!       run OUT_DIR NAME=HOME[:quick] ...
//!   cargo run -p kore-self --release --offline [--features commit-phase-timing] --example s1_commit_phases -- \
//!       det OUT_DIR                      (S1c5: prints one sha256 over every file of fresh deterministic logs)
//!
//! `run` copies each HOME's `demo/log` into a fresh `OUT_DIR/<NAME>/demo/log` and opens only the copies.
#![allow(dead_code)]
#[path = "../src/versioned/mod.rs"]
mod versioned;

use std::path::{Path, PathBuf};
use std::time::Instant;
use versioned::model::sha256_hex;
use versioned::{LogFormat, NewEvent, OpenOptions, VersionedLog};

const OWNER: &str = "demo";
const ROUNDS: usize = 30;
const BATCHES: [usize; 3] = [1, 10, 100];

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

fn dir_bytes(dir: &Path) -> u64 {
    let mut n = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            n += dir_bytes(&e.path());
        } else {
            n += e.metadata().unwrap().len();
        }
    }
    n
}

/// Sorted (relative path, bytes) of every file under `dir`.
fn files(dir: &Path, rel: &str, out: &mut Vec<(String, Vec<u8>)>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let name = format!("{rel}/{}", e.file_name().to_string_lossy());
        if e.file_type().unwrap().is_dir() {
            files(&e.path(), &name, out);
        } else {
            out.push((name, std::fs::read(e.path()).unwrap()));
        }
    }
}

fn tree_hash(dir: &Path) -> (usize, String) {
    let mut v = Vec::new();
    files(dir, "", &mut v);
    v.sort();
    let mut parts: Vec<&[u8]> = Vec::new();
    for (n, b) in &v {
        parts.push(n.as_bytes());
        parts.push(b"\0");
        parts.push(b);
        parts.push(b"\0");
    }
    (v.len(), sha256_hex(&parts))
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn pct(v: &[f64], p: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let k = ((p / 100.0) * s.len() as f64).ceil().max(1.0) as usize;
    s[k - 1]
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = s.len();
    if n % 2 == 1 { s[n / 2] } else { (s[n / 2 - 1] + s[n / 2]) / 2.0 }
}

fn event(tag: &str, round: usize, batch: usize, k: usize) -> NewEvent {
    NewEvent {
        source: "s1_commit_phases".into(),
        occurred_at: format!("2026-12-09T{:02}:{:02}:{:02}Z", batch % 24, round % 60, k % 60),
        kind: "note".into(),
        text: format!("S1 probe {tag} round {round} batch {batch} event {k}: one short note of about the size of a live-run note"),
        tags: vec!["s1".into()],
        redacted: false,
    }
}

fn row_hash(r: &versioned::EventRow) -> String {
    let red = if r.redacted { "1" } else { "0" };
    sha256_hex(&[r.event_id.as_bytes(), b"\0", r.occurred_at.as_bytes(), b"\0", r.recorded_at.as_bytes(), b"\0", r.source.as_bytes(), b"\0", r.kind.as_bytes(), b"\0", r.text.as_bytes(), b"\0", r.tags.as_bytes(), b"\0", red.as_bytes()])
}

#[cfg(feature = "commit-phase-timing")]
fn phases_take() -> [f64; versioned::phase_timing::N] {
    let ns = versioned::phase_timing::take();
    let mut out = [0.0; versioned::phase_timing::N];
    for i in 0..ns.len() {
        out[i] = ns[i] as f64 / 1e6;
    }
    out
}

// ── det: S1c5 ────────────────────────────────────────────────────────────────

fn det(out: &Path) {
    assert!(!out.exists(), "OUT_DIR must be fresh");
    let mut all = Vec::new();
    for (name, fmt, quick) in [("f3", LogFormat::V3, false), ("f4", LogFormat::V4, false), ("f4q", LogFormat::V4, true)] {
        let root = out.join(name);
        std::fs::create_dir_all(&root).unwrap();
        let opts = OpenOptions { fast_open: false, v4_quick: quick };
        let mut log = VersionedLog::open_or_create_opts(&root, OWNER, || "2026-12-09T00:00:00Z".to_string(), fmt, opts).unwrap();
        for round in 0..3 {
            for &b in &BATCHES {
                let evs: Vec<NewEvent> = (0..b).map(|k| event(name, round, b, k)).collect();
                assert!(log.append_events(&evs).unwrap().created);
            }
        }
        drop(log);
        let (n, h) = tree_hash(&root.join(OWNER).join("log"));
        println!("det {name}: files {n} sha256 {h}");
        all.push(h);
    }
    let refs: Vec<&[u8]> = all.iter().map(|s| s.as_bytes()).collect();
    println!("det all: sha256 {} (feature commit-phase-timing {})", sha256_hex(&refs), cfg!(feature = "commit-phase-timing"));
}

// ── run ──────────────────────────────────────────────────────────────────────

struct Home {
    name: String,
    root: PathBuf,
    opts: OpenOptions,
    start_events: usize,
    /// per batch-size index: commit ms, bytes written, phases (ms)
    commit_ms: [Vec<f64>; 3],
    bytes: [Vec<f64>; 3],
    phases: [Vec<Vec<f64>>; 3],
    sent: Vec<(String, NewEvent)>,
    created_ok: bool,
    last_batch100_seg: Option<String>,
}

fn run(out: &Path, specs: &[String]) {
    assert!(!out.exists(), "OUT_DIR must be fresh");
    let mut homes: Vec<Home> = Vec::new();
    for a in specs {
        let (name, rest) = a.split_once('=').expect("NAME=HOME[:quick]");
        let (src, quick) = match rest.strip_suffix(":quick") {
            Some(s) => (s, true),
            None => (rest, false),
        };
        let src_log = Path::new(src).join(OWNER).join("log");
        let root = out.join(name);
        println!("original {}: log bytes {} sha256 {}", src_log.display(), dir_bytes(&src_log), tree_hash(&src_log).1);
        copy_dir(&src_log, &root.join(OWNER).join("log"));
        homes.push(Home {
            name: name.into(),
            root,
            opts: OpenOptions { fast_open: false, v4_quick: quick },
            start_events: 0,
            commit_ms: Default::default(),
            bytes: Default::default(),
            phases: Default::default(),
            sent: vec![],
            created_ok: true,
            last_batch100_seg: None,
        });
    }
    let mut logs: Vec<VersionedLog> = Vec::new();
    for h in homes.iter_mut() {
        let l = VersionedLog::open_with(&h.root, OWNER, h.opts).unwrap();
        h.start_events = l.event_count();
        println!("{}: format {} v4_quick {} latest {} events {}", h.name, l.format().number(), h.opts.v4_quick, l.latest_version(), h.start_events);
        logs.push(l);
    }

    // warm-up: one commit per batch size per home (not counted, but checked)
    for (h, log) in homes.iter_mut().zip(logs.iter_mut()) {
        for &b in &BATCHES {
            let evs: Vec<NewEvent> = (0..b).map(|k| event("warm", 0, b, k)).collect();
            let info = log.append_events(&evs).unwrap();
            h.created_ok &= info.created && info.event_ids.len() == b;
            h.sent.extend(info.event_ids.into_iter().zip(evs));
        }
    }
    #[cfg(feature = "commit-phase-timing")]
    let _ = phases_take();

    for round in 0..ROUNDS {
        for (h, log) in homes.iter_mut().zip(logs.iter_mut()) {
            for (bi, &b) in BATCHES.iter().enumerate() {
                let evs: Vec<NewEvent> = (0..b).map(|k| event("timed", round, b, k)).collect();
                let log_dir = h.root.join(OWNER).join("log");
                let before = dir_bytes(&log_dir);
                let v = log.latest_version() + 1;
                let t = Instant::now();
                let info = log.append_events(&evs).unwrap();
                let total = ms(t);
                #[cfg(feature = "commit-phase-timing")]
                {
                    let p = phases_take();
                    let mut row: Vec<f64> = p.to_vec();
                    row.push(total - p.iter().sum::<f64>());
                    h.phases[bi].push(row);
                }
                h.commit_ms[bi].push(total);
                h.bytes[bi].push((dir_bytes(&log_dir) - before) as f64);
                h.created_ok &= info.created && info.event_ids.len() == b && info.version == v;
                h.sent.extend(info.event_ids.into_iter().zip(evs));
                if b == 100 {
                    h.last_batch100_seg = Some(format!("events/{v:010}.kore"));
                }
            }
        }
    }

    // writer-side row hashes (S1c2 reference), then close the writers
    let mut writer_hashes: Vec<Vec<String>> = Vec::new();
    for (h, log) in homes.iter().zip(logs.iter()) {
        writer_hashes.push(h.sent.iter().map(|(id, _)| log.get_event(id).unwrap().map(|r| row_hash(&r)).unwrap_or_default()).collect());
    }
    drop(logs);

    // ── tables ──
    println!();
    println!("| home | batch | commit median ms | commit p90 ms | per event median ms | per event p90 ms | bytes/event mean | noisy |");
    println!("|---|---|---|---|---|---|---|---|");
    for h in &homes {
        for (bi, &b) in BATCHES.iter().enumerate() {
            let c = &h.commit_ms[bi];
            let pe: Vec<f64> = c.iter().map(|x| x / b as f64).collect();
            let be = h.bytes[bi].iter().sum::<f64>() / h.bytes[bi].len() as f64 / b as f64;
            let noisy = pct(c, 90.0) > 3.0 * median(c);
            println!("| {} | {b} | {:.2} | {:.2} | {:.3} | {:.3} | {:.1} | {noisy} |", h.name, median(c), pct(c, 90.0), median(&pe), pct(&pe, 90.0), be);
        }
    }
    #[cfg(feature = "commit-phase-timing")]
    {
        let names: Vec<&str> = versioned::phase_timing::NAMES.iter().copied().chain(["other"]).collect();
        for (bi, &b) in BATCHES.iter().enumerate() {
            println!();
            println!("phases, batch {b}: median ms (p90 ms) per commit; noisy = p90 > 3x median");
            println!("| phase | {} |", homes.iter().map(|h| h.name.as_str()).collect::<Vec<_>>().join(" | "));
            println!("|---|{}", "---|".repeat(homes.len()));
            for (pi, n) in names.iter().enumerate() {
                let cells: Vec<String> = homes
                    .iter()
                    .map(|h| {
                        let v: Vec<f64> = h.phases[bi].iter().map(|r| r[pi]).collect();
                        let (m, p) = (median(&v), pct(&v, 90.0));
                        let noisy = p > 3.0 * m && p > 0.05;
                        format!("{m:.3} ({p:.3}){}", if noisy { " noisy" } else { "" })
                    })
                    .collect();
                println!("| {n} | {} |", cells.join(" | "));
            }
        }
    }

    // ── correctness ──
    println!();
    let mut all_pass = true;
    for (hi, h) in homes.iter().enumerate() {
        let l = VersionedLog::open_with(&h.root, OWNER, h.opts).unwrap();
        let c1 = h.created_ok && l.event_count() == h.start_events + h.sent.len();
        let mut c2_bad = 0usize;
        for (k, (id, ev)) in h.sent.iter().enumerate() {
            match l.get_event(id).unwrap() {
                Some(r) => {
                    let same = row_hash(&r) == writer_hashes[hi][k] && r.source == ev.source && r.occurred_at == ev.occurred_at && r.kind == ev.kind && r.text == ev.text;
                    if !same {
                        c2_bad += 1;
                    }
                }
                None => c2_bad += 1,
            }
        }
        let c2 = c2_bad == 0;
        let v3 = l.verify();
        let c3 = v3.is_ok();
        drop(l);
        // S1c4: flip one byte in the middle of the last 100-event segment, on a further copy
        let flip_root = out.join(format!("{}-flip", h.name));
        copy_dir(&h.root.join(OWNER).join("log"), &flip_root.join(OWNER).join("log"));
        let seg = h.last_batch100_seg.clone().unwrap();
        let p = flip_root.join(OWNER).join("log").join(&seg);
        let mut b = std::fs::read(&p).unwrap();
        let mid = b.len() / 2;
        b[mid] ^= 0x01;
        std::fs::write(&p, &b).unwrap();
        let flipped = VersionedLog::open_with(&flip_root, OWNER, h.opts).and_then(|l| l.verify().map_err(Into::into));
        let c4_detect = flipped.is_err();
        let c4_orig = VersionedLog::open_with(&h.root, OWNER, h.opts).unwrap().verify().is_ok();
        let c4 = c4_detect && c4_orig;
        all_pass &= c1 && c2 && c3 && c4;
        let pf = |b: bool| if b { "PASS" } else { "FAIL" };
        println!(
            "{}: S1c1 {} (events {} = start {} + sent {}) | S1c2 {} ({} of {} rows bad) | S1c3 {} | S1c4 {} (flip byte {mid} of {seg} ({} bytes): {:?}; unflipped copy verifies {c4_orig})",
            h.name,
            pf(c1),
            h.start_events + h.sent.len(),
            h.start_events,
            h.sent.len(),
            pf(c2),
            c2_bad,
            h.sent.len(),
            pf(c3),
            pf(c4),
            b.len(),
            flipped.err().map(|e| format!("{e}")),
        );
    }
    println!("S1c1-S1c4 all: {}", if all_pass { "PASS" } else { "FAIL" });
    for a in specs {
        let src = a.split_once('=').unwrap().1;
        let src = src.strip_suffix(":quick").unwrap_or(src);
        let src_log = Path::new(src).join(OWNER).join("log");
        println!("original after {}: log bytes {} sha256 {}", src_log.display(), dir_bytes(&src_log), tree_hash(&src_log).1);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("det") => det(Path::new(&args[1])),
        Some("run") => run(Path::new(&args[1]), &args[2..]),
        _ => panic!("usage: s1_commit_phases (det OUT_DIR | run OUT_DIR NAME=HOME[:quick] ...)"),
    }
}
