//! Exit tests pre-registered in docs/KG_WORLD.md (temp home only).

use super::build::{parse_git_log, Commit};
use crate::learners::{mean_ci, Rng};
use serde_json::{json, Value};

fn call(owner: &str, name: &str, a: Value) -> Value {
    let r = crate::log_tools::handle(name, &a, owner).expect("kg tool is handled");
    let t = r["content"][0]["text"].as_str().unwrap_or("").to_string();
    serde_json::from_str(&t).unwrap_or_else(|_| json!({"error_text": t}))
}

fn write_log(owner: &str, file: &str, text: &str) {
    let d = crate::safety::owner_dir(owner);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join(file), text).unwrap();
}

fn render(cs: &[Commit]) -> String {
    let mut s = String::new();
    for c in cs {
        s += &format!("commit {} {} {}\n", c.id, &c.date[..10], c.subject);
        for (p, cr) in &c.files {
            s += &format!("file {p} {cr}\n");
        }
        for (t, st) in &c.tests {
            s += &format!("test {t} {st}\n");
        }
        for (b, r) in &c.benches {
            s += &format!("bench {b} {r}\n");
        }
    }
    s
}

/// Seeded synthetic history (docs/KG_WORLD.md): 8 crates, 12 tests, 4 benchmarks, 40 commits.
fn synth(seed: u64) -> Vec<Commit> {
    let mut rng = Rng::new(seed);
    let w = [8.0, 6.0, 5.0, 4.0, 3.0, 2.0, 1.0, 1.0];
    let pick = |rng: &mut Rng| -> usize {
        let mut x = rng.f() * w.iter().sum::<f64>();
        for (i, wi) in w.iter().enumerate() {
            if x < *wi {
                return i;
            }
            x -= wi;
        }
        7
    };
    let deps: Vec<Vec<usize>> = (0..12)
        .map(|_| {
            let mut d = vec![pick(&mut rng)];
            if rng.f() < 0.4 {
                let o = pick(&mut rng);
                if !d.contains(&o) {
                    d.push(o);
                }
            }
            d
        })
        .collect();
    let bdep: Vec<usize> = (0..4).map(|_| pick(&mut rng)).collect();
    (0..40)
        .map(|i| {
            let mut ch = vec![pick(&mut rng)];
            if rng.f() < 0.35 {
                let o = pick(&mut rng);
                if !ch.contains(&o) {
                    ch.push(o);
                }
            }
            let mut c = Commit { id: format!("s{seed}c{i:02}"), date: format!("2026-{:02}-{:02}T00:00:00Z", 1 + i / 28, 1 + i % 28), subject: format!("change {i}"), ..Default::default() };
            for &k in &ch {
                for _ in 0..1 + rng.below(2) {
                    c.files.push((format!("crate{k}/src/f{}.rs", rng.below(4)), format!("crate{k}")));
                }
            }
            c.files.sort();
            c.files.dedup();
            for (t, d) in deps.iter().enumerate() {
                let hit = d.iter().any(|x| ch.contains(x)) && rng.f() < 0.7;
                if hit || rng.f() < 0.03 {
                    c.tests.push((format!("t{t:02}"), "fail".into()));
                }
            }
            for (b, d) in bdep.iter().enumerate() {
                if ch.contains(d) {
                    let r = rng.f();
                    if r < 0.3 {
                        c.benches.push((format!("b{b}"), 0.8));
                    } else if r < 0.5 {
                        c.benches.push((format!("b{b}"), 1.2));
                    }
                }
            }
            c
        })
        .collect()
}

const HAND: &str = "commit a1 2026-01-01 add scan
file kore-io/src/scan.rs kore-io
test t_scan fail
commit a2 2026-01-02 fix scan
file kore-io/src/scan.rs kore-io
test t_scan fixed
bench q1 0.5
";
const HAND3: &str = "commit a3 2026-01-03 sql switch
file kore-sql/src/plan.rs kore-sql
switch fast_plan
test t_plan fail
";

fn ids(v: &Value, key: &str) -> Vec<String> {
    let mut x: Vec<String> = v[key].as_array().cloned().unwrap_or_default().iter().map(|n| n["node"].as_str().unwrap_or("").to_string()).collect();
    x.sort();
    x
}

#[test]
fn kg_parser_rejects_bad_lines() {
    assert_eq!(parse_git_log(HAND).unwrap().len(), 2);
    assert!(parse_git_log("file a b").is_err());
    assert!(parse_git_log("commit x notadate s").is_err());
    assert!(parse_git_log("commit x 2026-01-01 s\nbench q -1").is_err());
}

#[test]
fn kg_exit_hand_cases_idempotence_asof_insufficient() {
    crate::safety::test_support::init();
    let o = "kg-exit-hand";
    write_log(o, "hand.txt", HAND);
    let b1 = call(o, "self_kg_build", json!({"git_log": "hand.txt"}));
    assert_eq!(b1["kg_version"], 1, "{b1}");
    let (n1, e1) = (b1["nodes_total"].as_u64().unwrap(), b1["edges_total"].as_u64().unwrap());
    // (i) idempotent
    let again = call(o, "self_kg_build", json!({"git_log": "hand.txt"}));
    assert_eq!((again["nodes_added"].as_u64(), again["edges_added"].as_u64(), again["created_version"].as_bool()), (Some(0), Some(0), Some(false)), "{again}");
    // (vi) AS OF
    write_log(o, "hand.txt", &format!("{HAND}{HAND3}"));
    let b2 = call(o, "self_kg_build", json!({"git_log": "hand.txt"}));
    assert_eq!(b2["kg_version"], 2, "{b2}");
    assert!(b2["nodes_total"].as_u64().unwrap() > n1);
    let q = |v: Option<u64>| {
        let mut a = json!({"sql": "SELECT COUNT(*) AS n FROM kg_nodes"});
        if let Some(v) = v {
            a["as_of_version"] = json!(v);
        }
        call(o, "self_kg_query", a)["rows"][0][0].as_str().unwrap_or("").to_string()
    };
    assert_eq!(q(Some(1)), n1.to_string());
    assert_eq!(q(None), b2["nodes_total"].as_u64().unwrap().to_string());
    let qe = call(o, "self_kg_query", json!({"sql": "SELECT COUNT(*) AS n FROM kg_edges", "as_of_version": 1}));
    assert_eq!(qe["rows"][0][0].as_str().unwrap(), e1.to_string());
    let bad = call(o, "self_kg_query", json!({"sql": "DELETE FROM kg_nodes"}));
    assert!(bad.get("error_text").is_some(), "{bad}");
    eprintln!("KG_EXIT vi: as_of 1 nodes={n1} edges={e1}; latest nodes={}", b2["nodes_total"]);
    // (ii) every edge cites an existing event
    let log = crate::log_tools::open(o).unwrap();
    let g = super::load(o, None).unwrap();
    assert!(g.edges.iter().all(|e| log.has_event(&e.evidence_event)));
    drop(log);
    // (iii) neighbors / path
    let n = call(o, "self_kg_neighbors", json!({"node": "fix:a1"}));
    assert_eq!(ids(&n, "neighbors"), vec!["crate:kore-io", "file:kore-io/src/scan.rs", "test:t_scan"], "{n}");
    let n = call(o, "self_kg_neighbors", json!({"node": "fix:a1", "rel": "breaks"}));
    assert_eq!(ids(&n, "neighbors"), vec!["test:t_scan"]);
    let n = call(o, "self_kg_neighbors", json!({"node": "crate:kore-sql", "depth": 2}));
    assert_eq!(ids(&n, "neighbors"), vec!["file:kore-sql/src/plan.rs", "fix:a3", "switch:fast_plan", "test:t_plan"], "{n}");
    let p = call(o, "self_kg_path", json!({"from": "test:t_scan", "to": "benchmark_result:q1"}));
    assert_eq!(p["hops"], 2, "{p}");
    assert_eq!(p["path"][0]["to"], "fix:a2");
    assert_eq!(p["path"][1]["rel"], "speeds_up");
    let p = call(o, "self_kg_path", json!({"from": "test:t_scan", "to": "crate:kore-sql"}));
    assert_eq!(p["status"], "no path", "{p}");
    let w = call(o, "self_kg_query", json!({"sql": "SELECT weight FROM kg_edges WHERE rel = 'speeds_up'"}));
    assert_eq!(w["rows"][0][0], "2");
    assert!(call(o, "self_kg_neighbors", json!({"node": "fix:a1", "depth": 4})).get("error_text").is_some());
    // world model on the hand graph, recorded in the round ledger
    let wp = call(o, "self_world_predict", json!({"change": {"switch": "fast_plan"}, "round": "h1"}));
    assert_eq!(wp["items"][0]["target"], "test:t_plan", "{wp}");
    assert_eq!(wp["items"][0]["probability"], 0.75);
    assert_eq!(wp["recorded_pred_ids"].as_array().unwrap().len(), 1);
    let wf = call(o, "self_world_predict", json!({"change": {"file": "kore-io/src/other.rs"}}));
    assert_eq!(wf["status"], "insufficient evidence", "unknown file without crate link: {wf}");
    // (v) unknown component: insufficient evidence, nothing recorded
    let before = crate::log_tools::open(o).unwrap().latest_version();
    let u = call(o, "self_world_predict", json!({"change": {"crate": "kore-gpu"}}));
    assert_eq!(u["status"], "insufficient evidence", "{u}");
    assert_eq!(crate::log_tools::open(o).unwrap().latest_version(), before);
    // the recorded prediction becomes a round / prediction node on the next build
    let b3 = call(o, "self_kg_build", json!({}));
    let r = call(o, "self_kg_neighbors", json!({"node": "round:h1", "rel": "predicted"}));
    assert_eq!(r["count"], 1, "{b3} {r}");
}

/// recall@3 of `ranked` against `actual` (|top3 ∩ actual| / min(|actual|, 3)).
fn recall3(ranked: &[String], actual: &[String]) -> f64 {
    let hit = ranked.iter().take(3).filter(|t| actual.contains(t)).count();
    hit as f64 / actual.len().min(3) as f64
}

#[test]
fn kg_exit_world_predict_heldout() {
    crate::safety::test_support::init();
    let (mut wm, mut base) = (vec![], vec![]);
    for seed in 1..=5u64 {
        let o = format!("kg-exit-s{seed}");
        let cs = synth(seed);
        let (train, held) = cs.split_at(30);
        write_log(&o, "train.txt", &render(train));
        let b = call(&o, "self_kg_build", json!({"git_log": "train.txt"}));
        assert!(b["edges_total"].as_u64().unwrap() > 50, "{b}");
        let again = call(&o, "self_kg_build", json!({"git_log": "train.txt"}));
        assert_eq!((again["nodes_added"].as_u64(), again["edges_added"].as_u64()), (Some(0), Some(0)), "seed {seed}: {again}");
        let log = crate::log_tools::open(&o).unwrap();
        let g = super::load(&o, None).unwrap();
        assert!(g.edges.iter().all(|e| log.has_event(&e.evidence_event)), "seed {seed}: edge without evidence");
        drop(log);
        // frequency baseline: tests by training break count
        let mut freq: std::collections::BTreeMap<String, usize> = Default::default();
        for c in train {
            for (t, _) in &c.tests {
                *freq.entry(format!("test:{t}")).or_default() += 1;
            }
        }
        let mut fb: Vec<(String, usize)> = freq.into_iter().collect();
        fb.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let fb: Vec<String> = fb.into_iter().map(|x| x.0).collect();
        let (mut sw, mut sb, mut n) = (0.0, 0.0, 0);
        for (i, c) in held.iter().enumerate() {
            let actual: Vec<String> = c.tests.iter().map(|t| format!("test:{}", t.0)).collect();
            if actual.is_empty() {
                continue;
            }
            let p = call(&o, "self_world_predict", json!({"change": {"crate": c.crates()}, "top_k": 100, "round": format!("ho{i}")}));
            let ranked: Vec<String> = p["items"].as_array().cloned().unwrap_or_default().iter().filter(|x| x["effect"] == "breaks").map(|x| x["target"].as_str().unwrap().to_string()).collect();
            sw += recall3(&ranked, &actual);
            sb += recall3(&fb, &actual);
            n += 1;
        }
        wm.push(sw / n.max(1) as f64);
        base.push(sb / n.max(1) as f64);
    }
    let (m, h) = mean_ci(&wm);
    let (bm, bh) = mean_ci(&base);
    eprintln!("KG_EXIT iv: world recall@3 = {m:.3} +- {h:.3}; frequency baseline = {bm:.3} +- {bh:.3}; per seed {wm:?} vs {base:?}");
    assert!(m >= 0.6, "world model recall@3 {m:.3} < 0.6");
    assert!(m > bm, "world model {m:.3} not better than baseline {bm:.3}");
}
