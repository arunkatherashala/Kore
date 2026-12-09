//! S3 measurement helper (not a test result; docs/live_design.md "S3"): the time of one file check per phase, on a
//! scratch copy of a live home and the taxi slices of a staging folder (both only read).
//!
//!   S3_STAGING=<slices dir> [S3_BASE=<copy of a home's owner dir>] [S3_PAR=on] [S3_REPS=1] \
//!     cargo test -p kore-self --offline --release live::s3_bench -- --ignored --nocapture
//!
//! Scenario "fresh": an empty owner with the controller keys of the base home (or the default S3 keys), the slices
//! added one at a time, one run each. Scenario "home" (S3_BASE set): the base owner dir copied into the test data
//! root, then the CSV slices with one more trailing line end (the same rows, a new sha) added one at a time.

use super::run::{self, Hooks};
use crate::safety;
use std::collections::BTreeMap;
use std::path::Path;

fn plenty(_: &Path) -> Option<u64> {
    Some(1_000_000)
}
fn nothing(_: &str) {}

const KEYS: &str = "live_robust_evidence = on\nlive_neg_with = on\nlive_auto_resume = on\nlive_finish_pending = on\nlive_note_gap = on\nlive_learn_from_wrong = on\nlive_idea_search = on\nlive_idea_sets = on\nlive_idea_backcheck = on\nlive_allow_correction = on\nlog_v4_quick = on\n";

/// A run-only value blanked: `key=<value>` up to the next space or line end.
fn blank(text: &str, key: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(key) {
        let json = key.starts_with('"');
        let boundary = json || i == 0 || matches!(rest.as_bytes()[i - 1], b' ' | b'\n');
        out.push_str(&rest[..i + key.len()]);
        rest = &rest[i + key.len()..];
        if boundary {
            let end = if json { rest.find('"') } else { rest.find([' ', '\n']) }.unwrap_or(rest.len());
            out.push('_');
            rest = &rest[end..];
        }
    }
    out.push_str(rest);
    out
}

/// S3a: the content of the log without times (pre-registered in docs/live_design.md): every event's source, kind,
/// tags and text, every revision's entity type, key, stance, confidence, rationale, author and its causes; event and
/// revision ids replaced by their position (also where a text names one); the nonces, `wall_ms=` and the `live gap` values (`secs=`, `last=`)
/// blanked. Both sides must use the same owner name and folder path (they are in the authorize audit).
pub(crate) fn log_digest(owner: &str) -> (String, String) {
    let (evs, revs) = run::load(owner).unwrap();
    let causes: Vec<crate::versioned::CauseRow> = crate::log_tools::open(owner).unwrap().open_latest().rows();
    let eix: BTreeMap<&str, usize> = evs.iter().enumerate().map(|(i, e)| (e.event_id.as_str(), i)).collect();
    let rix: BTreeMap<&str, usize> = revs.iter().enumerate().map(|(i, r)| (r.rev_id.as_str(), i)).collect();
    // an event or revision id inside a text (e.g. `rev=` of a finding, the ids a decision cites) becomes its position
    let ids = |text: &str| -> String {
        let mut out = String::with_capacity(text.len());
        let mut word = String::new();
        let flush = |w: &mut String, out: &mut String| {
            if let Some(k) = eix.get(w.as_str()) {
                out.push_str(&format!("<E{k}>"));
            } else if let Some(k) = rix.get(w.as_str()) {
                out.push_str(&format!("<R{k}>"));
            } else {
                out.push_str(w);
            }
            w.clear();
        };
        for ch in text.chars() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                word.push(ch);
            } else {
                flush(&mut word, &mut out);
                out.push(ch);
            }
        }
        flush(&mut word, &mut out);
        out
    };
    let mut s = String::new();
    for (i, e) in evs.iter().enumerate() {
        let mut text = e.text.clone();
        // run-only values: the nonces (also the authorize audit's JSON `"nonce":"..."`), the wall time, the gap
        for k in ["nonce=", "\"nonce\":\"", "wall_ms=", "secs=", "last="] {
            text = blank(&text, k);
        }
        s.push_str(&format!("E{i}|{}|{}|{}|{}|{}\n", e.source, e.kind, ids(&e.tags), e.redacted, ids(&text)));
    }
    for (i, r) in revs.iter().enumerate() {
        let sup = r.supersedes.as_deref().map(|x| rix.get(x).map_or(format!("?{x}"), |k| k.to_string())).unwrap_or_default();
        s.push_str(&format!("R{i}|{}|{}|{}|{:?}|{}|{}|{sup}\n", r.entity_type, ids(&r.key), ids(&r.stance), r.confidence, ids(&r.rationale), r.author));
    }
    let mut cs: Vec<String> = causes.iter().map(|c| format!("C|{}|{}", rix.get(c.rev_id.as_str()).map_or(usize::MAX, |k| *k), eix.get(c.event_id.as_str()).map_or(usize::MAX, |k| *k))).collect();
    cs.sort();
    for c in cs {
        s.push_str(&c);
        s.push('\n');
    }
    let h = crate::versioned::sha256_hex(&[s.as_bytes()]);
    (h, s)
}

fn copy_dir(a: &Path, b: &Path) {
    std::fs::create_dir_all(b).unwrap();
    for e in std::fs::read_dir(a).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &b.join(e.file_name()));
        } else {
            std::fs::copy(&p, b.join(e.file_name())).unwrap();
        }
    }
}

/// The controller of the run: the keys of the base (its folder and poll lines replaced), one poll per run.
fn controller(base: Option<&Path>, folder: &str, par: bool) -> String {
    let keys = base.and_then(|b| std::fs::read_to_string(b.join("controller.txt")).ok()).unwrap_or_else(|| KEYS.to_string());
    let mut s = format!("live_watch = on\nlive_folder = {folder}\nlive_max_polls = 1\nlive_poll_secs = 5\n");
    for l in keys.lines() {
        let k = l.split('=').next().unwrap_or("").trim();
        if ["live_watch", "live_folder", "live_max_polls", "live_poll_secs", "live_parallel_check"].contains(&k) || k.is_empty() {
            continue;
        }
        s.push_str(l);
        s.push('\n');
    }
    if par {
        s.push_str("live_parallel_check = on\n");
    }
    s
}

/// One sequence: per file, the phases (ms, count) of its run.
pub(crate) fn run_seq(owner: &str, copy: Option<&Path>, base: Option<&Path>, files: &[(String, Vec<u8>)], par: bool, folder: &Path) -> Vec<BTreeMap<&'static str, (f64, u64)>> {
    safety::test_support::init();
    let dir = safety::owner_dir(owner);
    let _ = std::fs::remove_dir_all(&dir);
    if let Some(b) = copy {
        copy_dir(b, &dir);
        let _ = std::fs::remove_file(dir.join("KILL"));
    } else {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("autonomy_policy.txt"), "[L2]\nlive_watch\n").unwrap();
    }
    for e in std::fs::read_dir(folder).unwrap().flatten() {
        std::fs::remove_file(e.path()).unwrap();
    }
    let f = folder.to_string_lossy().replace('\\', "/");
    std::fs::write(dir.join("controller.txt"), controller(base, &f, par)).unwrap();
    let hooks = Hooks { disk: &plenty, after_parse: &nothing, pause_ms: Some(0) };
    let mut out = vec![];
    for (name, bytes) in files {
        std::fs::write(folder.join(name), bytes).unwrap();
        // runs in different seconds: two runs ending in the same second write the same `live gap` text in the same
        // second, which the log keeps once (event ids are content hashes); that would depend on the speed, not the key
        std::thread::sleep(std::time::Duration::from_millis(1100));
        run::PHASE_US.with(|m| m.borrow_mut().clear());
        let t0 = std::time::Instant::now();
        let v = run::run_live_with(owner, &f, &hooks).unwrap();
        let wall = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(v["files"], 1, "{name}: {v}");
        if std::env::var("S3_DIAG").is_ok() {
            let evs = run::load(owner).unwrap().0;
            let gaps = evs.iter().filter(|e| e.tags.split(',').any(|t| t == "live_gap")).count();
            let starts = evs.iter().filter(|e| e.tags.split(',').any(|t| t == "live_run") && e.text.starts_with("live run start")).count();
            println!("S3 diag {owner} par={par} {name}: events {} starts {starts} gaps {gaps}", evs.len());
        }
        let mut m: BTreeMap<&'static str, (f64, u64)> = run::PHASE_US.with(|m| m.borrow().iter().map(|(k, (us, n))| (*k, (*us as f64 / 1000.0, *n))).collect());
        m.insert("run_wall", (wall, 1));
        out.push(m);
    }
    out
}

pub(crate) fn staging(dir: &Path, csv_only_variant: bool) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().to_string(), e.path()))
        .filter(|(n, _)| n.ends_with(".csv") || (!csv_only_variant && n.ends_with(".parquet")))
        .map(|(n, p)| {
            let mut b = std::fs::read(&p).unwrap();
            if csv_only_variant {
                b.extend_from_slice(b"\r\n");
            }
            (n, b)
        })
        .collect();
    v.sort();
    v
}

fn print(tag: &str, runs: &[Vec<BTreeMap<&'static str, (f64, u64)>>]) {
    // per phase: mean over files of the ms per file (mean over the repetitions), and the median file
    let mut keys: Vec<&'static str> = runs.iter().flatten().flat_map(|m| m.keys().copied()).collect();
    keys.sort();
    keys.dedup();
    let files = runs[0].len();
    println!("S3 {tag}: {files} files, {} repetitions", runs.len());
    println!("{:<20} {:>10} {:>10} {:>10} {:>8}", "phase", "mean_ms", "median_ms", "max_ms", "calls");
    for k in keys {
        let mut per: Vec<f64> = (0..files).map(|i| runs.iter().map(|r| r[i].get(k).map_or(0.0, |x| x.0)).sum::<f64>() / runs.len() as f64).collect();
        let calls: u64 = runs[0].iter().map(|m| m.get(k).map_or(0, |x| x.1)).sum();
        let mean = per.iter().sum::<f64>() / files as f64;
        per.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("{k:<20} {mean:>10.1} {:>10.1} {:>10.1} {calls:>8}", per[files / 2], per[files - 1]);
    }
    for (i, m) in runs[0].iter().enumerate() {
        println!("  file {:>2}: file_total {:>8.1} ms, check {:>8.1} ms, run {:>8.1} ms", i + 1, m.get("file_total").map_or(0.0, |x| x.0), m.get("check").map_or(0.0, |x| x.0), m["run_wall"].0);
    }
}

/// Off and on alternated per repetition (S3_PAR=off or on: one side only). After the sequence the key-off and
/// key-on owners of each repetition are compared (S3a: the log digest and the replay output) and replayed (S3b).
#[test]
#[ignore]
fn s3_bench_file_check_phases() {
    let Ok(stg) = std::env::var("S3_STAGING") else {
        println!("set S3_STAGING");
        return;
    };
    let sides: Vec<bool> = match std::env::var("S3_PAR").as_deref() {
        Ok("on") => vec![true],
        Ok("off") => vec![false],
        // the key-off code against itself (is the plain run deterministic on these inputs?)
        Ok("offoff") => vec![false, false],
        _ => vec![false, true],
    };
    let reps: usize = std::env::var("S3_REPS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let base = std::env::var("S3_BASE").ok().map(std::path::PathBuf::from);
    let out = std::env::var("S3_OUT").ok().map(std::path::PathBuf::from);
    let mut scen: Vec<(&str, Option<&Path>, Vec<(String, Vec<u8>)>)> = vec![("fresh", None, staging(Path::new(&stg), false))];
    if let Some(b) = base.as_deref() {
        scen.push(("home", Some(b), staging(Path::new(&stg), true)));
    }
    for (name, copy, files) in &scen {
        let mut runs: BTreeMap<bool, Vec<_>> = BTreeMap::new();
        for k in 0..reps {
            let mut digests = vec![];
            for &par in &sides {
                let tag = if par { "on" } else { "off" };
                // the same owner name and folder path on both sides (both are in the log)
                let o = format!("s3b-{name}-{k}");
                let folder = safety::test_support::init().join(format!("s3b-folder-{name}-{k}"));
                std::fs::create_dir_all(&folder).unwrap();
                let m = run_seq(&o, *copy, base.as_deref(), files, par, &folder);
                runs.entry(par).or_default().push(m);
                let f = folder.to_string_lossy().replace('\\', "/");
                let rp = super::report::replay(&o, Some(&f)).unwrap();
                println!("S3b {name} key {tag} rep {k}: replay mismatches {} ({} decisions, {} findings checked)", rp["mismatches"], rp["decisions"], rp["findings"]);
                let (h, text) = log_digest(&o);
                digests.push((tag, h, rp.to_string(), text));
                if let (Some(dst), 0) = (out.as_deref(), k) {
                    let d = dst.join(format!("{o}-{tag}"));
                    copy_dir(&safety::owner_dir(&o), &d.join(&o));
                    copy_dir(&folder, &d.join("folder"));
                }
            }
            if digests.len() == 2 {
                println!("S3a {name} rep {k}: log digest {} {} {} {} equal={}; replay output equal={}", digests[0].0, &digests[0].1[..16], digests[1].0, &digests[1].1[..16], digests[0].1 == digests[1].1, digests[0].2 == digests[1].2);
                let (a, b) = (&digests[0].3, &digests[1].3);
                for (x, y) in a.lines().zip(b.lines()).filter(|(x, y)| x != y).take(4) {
                    println!("S3a diff first:  {}", crate::safety::trunc(x, 700));
                    println!("S3a diff second: {}", crate::safety::trunc(y, 700));
                }
                if a.lines().count() != b.lines().count() {
                    println!("S3a diff: {} lines, {} lines", a.lines().count(), b.lines().count());
                }
            }
        }
        for (par, r) in &runs {
            print(&format!("{name} key {}", if *par { "on" } else { "off" }), r);
        }
    }
}
