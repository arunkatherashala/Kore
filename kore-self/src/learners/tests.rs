use super::*;

#[test]
fn every_learner_outputs_a_distribution_and_is_deterministic() {
    let (s, d, k) = tasks::t2(7, false);
    for grid in grids() {
        let spec = &grid[0];
        let a = bench::run_cls(&s[..300].to_vec(), d, k, spec, 7).0;
        let b = bench::run_cls(&s[..300].to_vec(), d, k, spec, 7).0;
        assert_eq!(a.acc, b.acc, "{spec:?} not deterministic");
        let mut l = spec.build(d, k, 1);
        let p = l.predict(&s[0].0);
        assert!((p.iter().sum::<f64>() - 1.0).abs() < 1e-9 && p.iter().all(|v| *v >= 0.0), "{spec:?}");
    }
}

#[test]
fn generators_are_seeded() {
    assert_eq!(tasks::t1(3).0, tasks::t1(3).0);
    assert_ne!(tasks::t1(3).0, tasks::t1(4).0);
    let (v, c) = tasks::t3_raw(1, 0);
    assert!(v.len() == 2000 && (600..=1400).contains(&c));
}

#[test]
fn params_round_trip() {
    let (s, d, k) = tasks::t2(5, false);
    for spec in [Spec::Logit { lr: 0.05 }, Spec::Mlp { hidden: 16, relu: true, lr: 0.1 }, Spec::Knn { k: 15 }, Spec::Oja { eta: 0.05, beta: 5.0 }] {
        let mut a = spec.build(d, k, 1);
        for (x, y) in &s[..200] {
            a.learn(x, *y);
        }
        let mut b = spec.build(d, k, 2);
        b.set_params(&a.params().unwrap()).unwrap();
        assert_eq!(a.predict(&s[300].0), b.predict(&s[300].0), "{spec:?}");
    }
}

#[test]
fn spiking_model_spikes() {
    let (s, d, k) = tasks::t2(1, false);
    let mut l = models::Lif::new(d, k, 16, 0.01, true, 1);
    let mut any = false;
    for (x, y) in &s[..50] {
        let p = l.predict(x);
        any |= p.iter().any(|v| (v - 0.5).abs() > 1e-12);
        l.learn(x, *y);
    }
    assert!(any, "readout never moved: no hidden spikes");
}

/// Full pre-registered bake-off. Run with:
/// `LEARNERS_OUT=<file> cargo test --release -p kore-self learners::tests::bakeoff -- --ignored`
#[test]
#[ignore]
fn bakeoff() {
    let (_, md) = bench::run_all();
    if let Ok(p) = std::env::var("LEARNERS_OUT") {
        std::fs::write(p, &md).unwrap();
    }
    println!("{md}");
}

#[test]
fn learner_tools_store_typed_kore_and_refuse_non_winners() {
    use serde_json::json;
    let root = crate::safety::test_support::init();
    let owner = "learner-tools-test";
    let call = |n: &str, a: serde_json::Value| tools::handle(n, &a, owner).unwrap().to_string();
    assert!(call("self_learner_predict", json!({"task": "fix_wins", "features": [0.1, 0.2]})).contains("no_data"));
    assert!(call("self_learner_feed", json!({"task": "anomaly", "features": [1.0], "outcome": 0})).contains("no learner passed"));
    let (s, _, _) = tasks::t2(3, false);
    for (x, y) in &s[..60] {
        let r = call("self_learner_feed", json!({"task": "fix_wins", "features": x, "outcome": y}));
        assert!(r.contains("events_seen"), "{r}");
    }
    let r = call("self_learner_predict", json!({"task": "fix_wins", "features": s[100].0}));
    assert!(r.contains("probabilities") && r.contains("60"), "{r}");
    assert!(call("self_learner_feed", json!({"task": "fix_wins", "features": [0.1], "outcome": 0})).contains("started with 6 features"));
    assert!(call("self_learner_feed", json!({"task": "fix_wins", "features": s[0].0, "outcome": 5})).contains("must be <"));
    let f = crate::safety::owner_dir(owner).join("learners").join("fix_wins.kore");
    assert!(f.starts_with(&root) && f.exists());
    assert!(!crate::safety::owner_dir(owner).join("learners").read_dir().unwrap().flatten().any(|e| e.path().extension().map_or(false, |x| x == "json" || x == "jsonl")));
}
