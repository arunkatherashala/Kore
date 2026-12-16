//! Exit tests pre-registered in docs/BAYES_RL.md (temp home only, seeded synthetic).

use super::bandit::Bandit;
use super::Beta;
use crate::learners::{mean_ci, Rng};
use serde_json::{json, Value};

fn call(owner: &str, name: &str, a: Value) -> Value {
    let r = crate::log_tools::handle(name, &a, owner).expect("tool is handled");
    let t = r["content"][0]["text"].as_str().unwrap_or("").to_string();
    serde_json::from_str(&t).unwrap_or_else(|_| json!({"error_text": t}))
}

#[test]
fn bayes_exit_i_closed_form() {
    let mut worst: f64 = 0.0;
    let mut chk = |got: f64, want: f64| {
        worst = worst.max((got - want).abs());
        assert!((got - want).abs() < 1e-9, "got {got} want {want}");
    };
    // Beta(a, 1): prior Beta(1,1) + (a-1) supports
    for s in [0u32, 1, 4, 9, 29] {
        let mut b = Beta::new(1.0, 1.0);
        (0..s).for_each(|_| b.update(true, 1.0));
        let a = 1.0 + s as f64;
        chk(b.mean(), a / (a + 1.0));
        let (lo, hi) = b.interval(0.9);
        chk(lo, 0.05f64.powf(1.0 / a));
        chk(hi, 0.95f64.powf(1.0 / a));
    }
    // Beta(1, b)
    for f in [1u32, 3, 7, 19] {
        let mut b = Beta::new(1.0, 1.0);
        (0..f).for_each(|_| b.update(false, 1.0));
        let bb = 1.0 + f as f64;
        chk(b.mean(), 1.0 / (1.0 + bb));
        let (lo, hi) = b.interval(0.9);
        chk(lo, 1.0 - 0.95f64.powf(1.0 / bb));
        chk(hi, 1.0 - 0.05f64.powf(1.0 / bb));
    }
    // Beta(2, 2): CDF 3x^2 - 2x^3, solved by Newton independently
    let mut b = Beta::new(1.0, 1.0);
    b.update(true, 1.0);
    b.update(false, 1.0);
    chk(b.mean(), 0.5);
    let solve = |q: f64| {
        let mut x: f64 = 0.5;
        for _ in 0..100 {
            x -= (3.0 * x * x - 2.0 * x.powi(3) - q) / (6.0 * x - 6.0 * x * x);
        }
        x
    };
    let (lo, hi) = b.interval(0.9);
    chk(lo, solve(0.05));
    chk(hi, solve(0.95));
    // weighted evidence: support weight 2.5 on Beta(1,1) = Beta(3.5, 1)
    let mut w = Beta::new(1.0, 1.0);
    w.update(true, 2.5);
    chk(w.interval(0.9).0, 0.05f64.powf(1.0 / 3.5));
    eprintln!("BAYES_EXIT i: max abs error vs closed form = {worst:.2e}");
}

#[test]
fn bayes_exit_ii_calibration() {
    let mut rng = Rng::new(7);
    let n = 10_000;
    let mut cover = 0;
    for _ in 0..n {
        let p = rng.f();
        let obs = 1 + rng.below(50);
        let mut b = Beta::new(1.0, 1.0);
        for _ in 0..obs {
            b.update(rng.f() < p, 1.0);
        }
        let (lo, hi) = b.interval(0.9);
        if lo <= p && p <= hi {
            cover += 1;
        }
    }
    let c = cover as f64 / n as f64;
    eprintln!("BAYES_EXIT ii: 90% interval coverage on {n} claims = {c:.4}");
    assert!((0.85..=0.95).contains(&c), "coverage {c}");
}

fn regret(method: &str, probs: &[f64], steps: usize, seed: u64, switch_at: Option<usize>) -> (f64, Vec<usize>) {
    let mut rng = Rng::new(seed);
    let mut b = Bandit::new(method, probs.len());
    let mut p = probs.to_vec();
    let (mut reg, mut picks) = (0.0, Vec::with_capacity(steps));
    for t in 0..steps {
        if Some(t) == switch_at {
            p.reverse();
        }
        let best = p.iter().cloned().fold(0.0, f64::max);
        let i = b.choose(&mut rng);
        reg += best - p[i];
        let r = if rng.f() < p[i] { 1.0 } else { 0.0 };
        b.reward(i, r);
        picks.push(i);
    }
    (reg, picks)
}

#[test]
fn bayes_exit_iii_bandit_regret() {
    let probs = [0.1, 0.3, 0.5, 0.7, 0.9];
    let mut res = vec![];
    for m in ["thompson", "ucb1", "epsilon_greedy", "random"] {
        let v: Vec<f64> = (1..=10u64).map(|s| regret(m, &probs, 5000, s, None).0).collect();
        let (mu, h) = mean_ci(&v);
        eprintln!("BAYES_EXIT iii: {m} regret = {mu:.1} +- {h:.1}");
        res.push((mu, h));
    }
    let (t, u, e, r) = (res[0], res[1], res[2], res[3]);
    assert!(t.0 + t.1 < u.0 - u.1, "thompson {t:?} not CI-below ucb1 {u:?}");
    assert!(t.0 + t.1 < e.0 - e.1, "thompson {t:?} not CI-below eps-greedy {e:?}");
    for x in [t, u, e] {
        assert!(x.0 + x.1 < r.0 - r.1, "{x:?} not below random {r:?}");
    }
}

/// Steps after the switch until the share of new-best pulls in the last 50 steps reaches 0.8.
fn recovery(picks: &[usize], switch_at: usize, best: usize) -> usize {
    let w = 50;
    for t in (switch_at + w)..picks.len() {
        let share = picks[t - w..t].iter().filter(|&&i| i == best).count() as f64 / w as f64;
        if share >= 0.8 {
            return t - switch_at;
        }
    }
    picks.len() - switch_at
}

#[test]
fn bayes_exit_iv_nonstationary() {
    let probs = [0.9, 0.7, 0.5, 0.3, 0.1];
    let rec = |m: &str| -> Vec<usize> { (1..=10u64).map(|s| recovery(&regret(m, &probs, 5000, s, Some(2500)).1, 2500, 4)).collect() };
    let d = rec("discounted_thompson");
    let p = rec("thompson");
    let dm = d.iter().sum::<usize>() as f64 / d.len() as f64;
    let pm = p.iter().sum::<usize>() as f64 / p.len() as f64;
    eprintln!("BAYES_EXIT iv: recovery steps discounted_thompson mean {dm:.1} max {} {d:?}; thompson mean {pm:.1} {p:?}", d.iter().max().unwrap());
    assert!(dm <= 400.0 && *d.iter().max().unwrap() <= 800, "discounted recovery {d:?}");
}

#[test]
fn bayes_exit_v_evidence_required_and_tools() {
    crate::safety::test_support::init();
    let o = "bayes-exit-v";
    let ev = call(o, "self_event_add", json!({"source": "test", "kind": "statement", "occurred_at": "2026-01-05T10:00:00Z", "text": "t_scan passed after the fix"}));
    let id = ev["event_id"].as_str().or_else(|| ev["id"].as_str()).unwrap_or_else(|| panic!("event id in {ev}")).to_string();
    let c = "fact:t_scan_green";
    let r = call(o, "self_belief_update", json!({"claim": c, "outcome": "support"}));
    assert!(r["error_text"].as_str().unwrap_or("").contains("evidence_event"), "{r}");
    let r = call(o, "self_belief_update", json!({"claim": c, "outcome": "support", "evidence_event": "ev-does-not-exist"}));
    assert!(r["error_text"].as_str().unwrap_or("").contains("refused"), "{r}");
    assert!(!super::dir(o).join("belief_updates.kore").exists(), "refused update wrote a file");
    assert_eq!(call(o, "self_belief_prob", json!({"claim": c}))["evidence_count"], 0);
    for (out, w) in [("support", 1.0), ("support", 2.0), ("contradict", 1.0)] {
        let r = call(o, "self_belief_update", json!({"claim": c, "outcome": out, "weight": w, "evidence_event": id}));
        assert!(r["posterior_mean"].is_number(), "{r}");
    }
    let p = call(o, "self_belief_prob", json!({"claim": c}));
    assert_eq!(p["evidence_count"], 3, "{p}");
    assert!((p["posterior_mean"].as_f64().unwrap() - 4.0 / 6.0).abs() < 1e-6, "{p}");
    let p1 = call(o, "self_belief_prob", json!({"claim": c, "as_of_version": 1}));
    assert!((p1["posterior_mean"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-6, "{p1}");
    let r = call(o, "self_belief_update", json!({"claim": c, "outcome": "support", "evidence_event": id, "prior_alpha": 5}));
    assert!(r["error_text"].is_string(), "{r}");
    // bandit persists across calls
    let arms = json!(["fix_a", "fix_b", "fix_c"]);
    for i in 0..30u64 {
        let ch = call(o, "self_bandit_choose", json!({"problem": "next_fix", "arms": arms, "seed": i}));
        let a = ch["chosen"].as_str().unwrap_or_else(|| panic!("{ch}")).to_string();
        let r = call(o, "self_bandit_reward", json!({"problem": "next_fix", "arm": a, "reward": if a == "fix_b" { 1.0 } else { 0.0 }}));
        assert!(r["arms"].is_array(), "{r}");
    }
    let ch = call(o, "self_bandit_choose", json!({"problem": "next_fix", "arms": arms, "seed": 99}));
    let pulls: u64 = ch["arms"].as_array().unwrap().iter().map(|a| a["pulls"].as_u64().unwrap()).sum();
    assert_eq!(pulls, 30, "{ch}");
    let r = call(o, "self_bandit_choose", json!({"problem": "next_fix", "arms": arms, "method": "ucb1"}));
    assert!(r["error_text"].is_string(), "{r}");
    let r = call(o, "self_bandit_reward", json!({"problem": "next_fix", "arm": "nope", "reward": 1}));
    assert!(r["error_text"].is_string(), "{r}");
}

const LOG: &str = "commit b1 2026-01-01 one
file a/src/x.rs crate-a
file b/src/y.rs crate-b
test t1 fail
commit b2 2026-01-02 two
file a/src/x.rs crate-a
test t1 fail
commit b3 2026-01-03 three
file b/src/y.rs crate-b
test t2 fail
commit b4 2026-01-04 four
file b/src/y.rs crate-b
";

#[test]
fn bayes_exit_vi_world_intervals() {
    crate::safety::test_support::init();
    let o = "bayes-exit-vi";
    let d = crate::safety::owner_dir(o);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("g.txt"), LOG).unwrap();
    let b = call(o, "self_kg_build", json!({"git_log": "g.txt"}));
    assert!(b["edges_total"].as_u64().unwrap_or(0) > 0, "{b}");
    let g = crate::kg::load(o, None).unwrap();
    for comps in [vec!["crate:crate-a"], vec!["crate:crate-a", "crate:crate-b"]] {
        let comps: Vec<String> = comps.into_iter().map(String::from).collect();
        let (items, _) = crate::kg::world::predict(&g, &comps);
        assert!(!items.is_empty());
        for it in &items {
            assert!(it.interval.0 <= it.probability + 1e-9 && it.probability <= it.interval.1 + 1e-9 && it.interval.0 < it.interval.1, "{it:?}");
        }
    }
    let p = call(o, "self_world_predict", json!({"change": {"crate": ["crate-a", "crate-b"]}, "round": "bv"}));
    let items = p["items"].as_array().unwrap_or_else(|| panic!("{p}"));
    for it in items {
        let iv = it["interval_90"].as_array().unwrap();
        let (lo, pr, hi) = (iv[0].as_f64().unwrap(), it["probability"].as_f64().unwrap(), iv[1].as_f64().unwrap());
        assert!(lo <= pr && pr <= hi && lo < hi, "{it}");
    }
    eprintln!("BAYES_EXIT vi: {} items with interval_90, e.g. {}", items.len(), items[0]);
}
