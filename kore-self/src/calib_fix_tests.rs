//! Exit tests of docs/CALIB_FIX.md (pre-registered): calibrated confidence and plan noise. Temp homes only.

use crate::learners::Rng;
use crate::planrank::{calibrated_confidence, confidence_from};
use crate::versioned::now_iso;
use serde_json::{json, Value};

fn body(r: &Value) -> Value {
    serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn tool(o: &str, n: &str, a: Value) -> Value {
    body(&crate::log_tools::handle(n, &a, o).unwrap_or_else(|| panic!("no tool {n}")))
}

/// Brier of the predictions `from..30` for `n` actions with true rate `p`, confidence from the running posterior.
fn pure_run(seed: u64, p: f64, n: usize) -> (Vec<f64>, Vec<f64>) {
    let mut rng = Rng::new(seed);
    let (mut wins, mut seen) = (0u64, 0u64);
    let (mut sq, mut conf) = (vec![], vec![]);
    for _ in 0..n {
        let c = confidence_from(wins, seen);
        let won = rng.f() < p;
        sq.push((c - if won { 1.0 } else { 0.0 }).powi(2));
        conf.push(c);
        wins += won as u64;
        seen += 1;
    }
    (sq, conf)
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

#[test]
fn calib_i_posterior_confidence_beats_constant_half() {
    // "after the first 10": predictions 11..30
    let (mut late, mut first10, mut half_conf_ok) = (vec![], vec![], 0);
    for seed in 1..=100u64 {
        let (sq, _) = pure_run(seed, 0.9, 30);
        late.push(mean(&sq[10..]));
        first10.push(mean(&sq[..10]));
        let (_, c) = pure_run(seed + 1000, 0.5, 30);
        if c[10..].iter().all(|x| (0.2..=0.8).contains(x)) {
            half_conf_ok += 1;
        }
    }
    let m = mean(&late);
    let sd = (late.iter().map(|x| (x - m).powi(2)).sum::<f64>() / 99.0).sqrt();
    let hi = m + 1.96 * sd / 10.0;
    eprintln!("CALIB (i) true 0.9: Brier predictions 11..30 mean {m:.3} CI upper {hi:.3}; first 10 mean {:.3}; rate-0.5 kind conf within [0.2,0.8] after 10 in {half_conf_ok}/100 seeds", mean(&first10));
    assert!(m < 0.15, "Brier after the first 10 is {m}");
    assert!(hi < 0.25, "CI upper {hi} not below constant-0.5 Brier 0.25");
    assert!(half_conf_ok >= 90, "{half_conf_ok}");
}

#[test]
fn calib_i_ledger_backed_confidences_follow_history() {
    crate::safety::test_support::init();
    let o = "calib-ledger";
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut rng = Rng::new(42);
    let (mut sq_hi, mut conf_half) = (vec![], vec![]);
    for k in 0..30 {
        for (kind, p) in [("kind_hi", 0.9), ("kind_half", 0.5)] {
            let c = calibrated_confidence(o, kind);
            let round = format!("action-{kind}{k}");
            let r = crate::round_ledger::handle("self_round_predict", &json!({"round": round, "target": kind, "prediction": "x", "confidence": c}), o);
            assert!(r.is_ok());
            let won = rng.f() < p;
            let r = crate::round_ledger::handle("self_round_outcome", &json!({"round": round, "target": kind, "outcome": "o", "won": won}), o);
            assert!(r.is_ok());
            if kind == "kind_hi" && k >= 10 {
                sq_hi.push((c - won as u8 as f64).powi(2));
            }
            if kind == "kind_half" && k >= 10 {
                conf_half.push(c);
            }
        }
    }
    let b = mean(&sq_hi);
    eprintln!("CALIB (i, ledger) kind_hi Brier 11..30 {b:.3}; kind_half conf min {:.2} max {:.2}", conf_half.iter().cloned().fold(1.0, f64::min), conf_half.iter().cloned().fold(0.0, f64::max));
    assert!(b < 0.15, "{b}");
    assert!(conf_half.iter().all(|c| (0.2..=0.8).contains(c)), "{conf_half:?}");
}

#[test]
fn calib_ii_first_prediction_of_a_kind_is_half() {
    crate::safety::test_support::init();
    {
        let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(calibrated_confidence("calib-empty", "never_seen"), 0.5);
    }
    assert_eq!(confidence_from(0, 0), 0.5);
    assert_eq!(confidence_from(1000, 1000), 0.95);
    assert_eq!(confidence_from(0, 1000), 0.05);
}

#[test]
fn calib_iii_stale_claims_rank_last_and_group_into_one_step() {
    crate::safety::test_support::init();
    let o = "calib-plan";
    let mut ids = vec![];
    for t in ["L3.4 config evolution", "ship the report", "rotate the logs"] {
        let r = tool(o, "self_event_add", json!({"text": format!("Open work: {t}"), "occurred_at": "2026-12-01T00:00:00Z", "kind": "decision", "tags": ["open"]}));
        ids.push(r["event_id"].as_str().unwrap().to_string());
    }
    for n in 0..20 {
        let c = crate::vpr::Claim {
            claim_id: format!("loop:k{n}@abc"), text: format!("k{n} = {n} (dated unknown)"), cites: vec![ids[0].clone()],
            recorded_at: "2026-11-01T00:00:00Z".into(), expires_at: "2026-11-08T00:00:00Z".into(), origin: "self_loop".into(), ..Default::default()
        };
        crate::vpr::save_claim(o, &c).unwrap();
    }
    let plan = {
        let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        crate::vpr::plan::plan_next(o, "", &now_iso())
    };
    let steps = plan["steps"].as_array().unwrap();
    let titles: Vec<&str> = steps.iter().map(|s| s["title"].as_str().unwrap()).collect();
    eprintln!("CALIB (iii) steps: {titles:?}");
    for (i, s) in steps.iter().take(3).enumerate() {
        assert!(s["title"].as_str().unwrap().starts_with("do:"), "step {i}: {titles:?}");
    }
    let grouped: Vec<&&str> = titles.iter().filter(|t| t.contains("stale claims")).collect();
    assert_eq!(grouped.len(), 1, "{titles:?}");
    assert_eq!(titles[3], "20 stale claims awaiting re-check", "{titles:?}");
    assert!(!titles.iter().any(|t| t.starts_with("re-check claim")), "{titles:?}");
}
