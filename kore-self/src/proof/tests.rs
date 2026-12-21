//! Exit tests pre-registered in docs/L2_STREAM_B.md (temp home only, synthetic log, hand-computed values).

use crate::versioned::{Batch, NewEvent, NewPrediction};
use serde_json::{json, Value};

fn call(owner: &str, name: &str, a: Value) -> Value {
    let r = crate::log_tools::handle(name, &a, owner).expect("tool is handled");
    let t = r["content"][0]["text"].as_str().unwrap_or("").to_string();
    serde_json::from_str(&t).unwrap_or_else(|_| json!({"error_text": t}))
}

fn is_err(v: &Value) -> bool {
    v.get("error_text").is_some()
}

fn event(owner: &str, text: &str, kind: &str, at: &str, tags: Vec<&str>) -> String {
    let v = call(owner, "self_event_add", json!({"text": text, "occurred_at": at, "kind": kind, "tags": tags}));
    v["event_id"].as_str().unwrap_or_else(|| panic!("{v}")).to_string()
}

#[test]
fn l25_report_equals_hand_computed() {
    crate::safety::test_support::init();
    let o = "proof-hand";
    // lessons (M6): recorded before the rounds that name them
    let l1 = event(o, "Lesson: tune hash join spill by partitioning the build side", "note", "2026-01-20", vec!["lesson", "relevant_to:1"]);
    event(o, "hash notes", "note", "2026-01-21", vec![]);
    event(o, "join order remark", "note", "2026-01-22", vec![]);
    event(o, "gardening notes about tomatoes", "note", "2026-01-23", vec!["lesson", "relevant_to:3"]);

    // M1: four resolved round predictions + one action round + one unresolved (both must be ignored)
    for (r, conf, won) in [("1", 0.9, true), ("2", 0.7, true), ("3", 0.2, false), ("4", 0.6, true)] {
        call(o, "self_round_predict", json!({"round": r, "target": "ship", "prediction": "p", "confidence": conf}));
        call(o, "self_round_outcome", json!({"round": r, "target": "ship", "outcome": "o", "won": won}));
    }
    call(o, "self_round_predict", json!({"round": "action-9", "target": "bench", "prediction": "p", "confidence": 0.99}));
    call(o, "self_round_outcome", json!({"round": "action-9", "target": "bench", "outcome": "o", "won": false}));
    call(o, "self_round_predict", json!({"round": "5", "target": "ship", "prediction": "p", "confidence": 0.5}));

    // M2: world predictions (model_version kg_world_v1) committed directly
    let mut log = crate::log_tools::open(o).unwrap();
    let mut b = Batch::default();
    b.events.push(NewEvent { source: "kg_world".into(), occurred_at: "2026-02-01T00:00:00Z".into(), kind: "statement".into(), text: "world".into(), tags: vec![], redacted: false });
    for (r, t, p) in [
        ("1", "breaks:t_join", 0.9), ("1", "breaks:t_scan", 0.5), ("1", "slows_down:b_join", 0.4), ("1", "breaks:t_x", 0.1), ("1", "speeds_up:b_y", 0.95),
        ("3", "breaks:t_a", 0.7), ("3", "breaks:t_b", 0.2),
    ] {
        b.predictions.push(NewPrediction {
            made_at: "2026-02-01T00:00:00Z".into(), question_id: format!("round:{r}:{t}"), target: t.into(), options: vec!["won".into(), "lost".into()],
            probs: vec![p, 1.0 - p], model_id: crate::round_ledger::MODEL_ID.into(), model_version: "kg_world_v1".into(), features_cite: vec![], resolves_by: None,
        });
    }
    log.commit_batch(b).unwrap();
    drop(log);
    for (r, t, won) in [("1", "breaks:t_join", true), ("1", "breaks:t_scan", false), ("1", "slows_down:b_join", true), ("1", "breaks:t_x", true), ("1", "speeds_up:b_y", true), ("3", "breaks:t_a", false), ("3", "breaks:t_b", false)] {
        call(o, "self_round_outcome", json!({"round": r, "target": t, "outcome": "o", "won": won}));
    }

    // M3-M5: four rounds
    let goal = "tune hash join spill";
    for (r, m, at) in [("1", "B", "2026-02-01T00:00:00Z"), ("2", "C", "2026-02-02T00:00:00Z"), ("3", "B", "2026-02-03T00:00:00Z"), ("4", "C", "2026-02-04T00:00:00Z")] {
        let v = call(o, "self_round_open", json!({"round": r, "mode": m, "goal": goal, "at": at}));
        assert_eq!(v["mode"], m, "{v}");
    }
    let closes = [
        json!({"round": "1", "followup_fix": false, "all_green_at": "2026-02-01T01:00:00Z", "plan_steps_offered": 3, "plan_steps_accepted": 2, "failures": ["breaks:t_join"], "at": "2026-02-01T01:00:00Z"}),
        json!({"round": "2", "followup_fix": true, "all_green_at": "2026-02-02T02:00:00Z", "at": "2026-02-02T02:00:00Z"}),
        json!({"round": "3", "followup_fix": false, "all_green_at": "2026-02-03T00:30:00Z", "plan_steps_offered": 2, "plan_steps_accepted": 2, "failures": ["breaks:t_z"], "at": "2026-02-03T00:30:00Z"}),
        json!({"round": "4", "followup_fix": false, "abandoned": true, "at": "2026-02-04T03:00:00Z"}),
    ];
    for c in closes {
        let v = call(o, "self_round_close", c);
        assert!(!is_err(&v), "{v}");
    }

    // M7: ask_data events (reasoner confirmed right, confirmed wrong, confirm failed; template proposer without confirm)
    let mut log = crate::log_tools::open(o).unwrap();
    let asks = [
        json!({"proposer": "reasoner", "confirm": {"confirmed": true}}),
        json!({"proposer": "reasoner", "confirm": {"confirmed": false}}),
        json!({"proposer": "reasoner", "confirm": {"confirmed": false, "reason": "no such table"}}),
        json!({"proposer": "template"}),
    ];
    let evs: Vec<NewEvent> = asks.iter().map(|j| NewEvent { source: "ask".into(), occurred_at: "2026-02-05T00:00:00Z".into(), kind: "statement".into(), text: j.to_string(), tags: vec!["ask_data".into()], redacted: false }).collect();
    log.append_events(&evs).unwrap();
    drop(log);

    let rep = call(o, "self_proof_report", json!({}));
    let m = &rep["metrics"];
    let near = |v: &Value, want: f64, tol: f64| assert!((v.as_f64().unwrap_or_else(|| panic!("{v}")) - want).abs() <= tol, "{v} vs {want}");

    // M1: squared errors .01 .09 .04 .16 -> Brier .075; sd .065574; CI .075 +- .064263
    assert_eq!(m["M1"]["n"], 4, "{rep}");
    near(&m["M1"]["brier"], 0.075, 1e-9);
    near(&m["M1"]["ci95"][0], 0.010737, 6e-4);
    near(&m["M1"]["ci95"][1], 0.139263, 6e-4);
    assert_eq!(m["M1"]["pass"], true);
    // M2: actual {1: breaks:t_join, slows_down:b_join, breaks:t_x; 3: breaks:t_z}; top3 of round 1 = t_join, t_scan, b_join
    assert_eq!(m["M2"]["n"], 4, "{rep}");
    assert_eq!(m["M2"]["hits"], 2);
    near(&m["M2"]["recall_top3"], 0.5, 1e-9);
    near(&m["M2"]["frequency_baseline"], 0.75, 1e-9);
    assert_eq!(m["M2"]["pass"], false);
    // M3: B 0/2, C 2/2
    near(&m["M3"]["rework_B"], 0.0, 1e-9);
    near(&m["M3"]["rework_C"], 1.0, 1e-9);
    assert_eq!(m["M3"]["pass"], true);
    // M4: B median of 3600 and 1800 = 2700; C median of 7200 and infinity = unbounded
    near(&m["M4"]["median_seconds_B"], 2700.0, 1e-9);
    assert!(m["M4"]["median_seconds_C"].is_null(), "{rep}");
    assert_eq!(m["M4"]["pass"], true);
    // M5: 4 of 5 steps
    assert_eq!(m["M5"]["n"], 5, "{rep}");
    near(&m["M5"]["acceptance"], 0.8, 1e-9);
    assert_eq!(m["M5"]["pass"], true);
    // M6: lesson 1 found in top 3 of "tune hash join spill", lesson about tomatoes is not
    assert_eq!(m["M6"]["n"], 2, "{rep}");
    assert_eq!(m["M6"]["hits"], 1, "{rep}");
    assert_eq!(m["M6"]["lessons"][0]["lesson"], l1.as_str(), "{rep}");
    near(&m["M6"]["recall_top3"], 0.5, 1e-9);
    assert_eq!(m["M6"]["pass"], false);
    // M7: 2 usable confirmations, 1 wrong
    assert_eq!(m["M7"]["n"], 2, "{rep}");
    assert_eq!(m["M7"]["wrong_confident"], 1);
    assert_eq!(m["M7"]["pass"], false);
    assert_eq!(rep["rounds_closed"], 4);
    assert_eq!(rep["interim"], true);
    assert!(rep["verdict"].as_str().unwrap().starts_with("not shown"), "{rep}");
    eprintln!("L2.5 report matches hand-computed values: {}", rep["metrics"]);
}

#[test]
fn l25_insufficient_data_per_metric() {
    crate::safety::test_support::init();
    let o = "proof-empty";
    let rep = call(o, "self_proof_report", json!({}));
    for k in ["M1", "M2", "M3", "M4", "M5", "M6", "M7"] {
        assert_eq!(rep["metrics"][k]["status"], "insufficient data", "{k}: {rep}");
        assert!(rep["metrics"][k].get("brier").is_none() && rep["metrics"][k].get("pass").is_none());
    }
    assert!(rep["verdict"].as_str().unwrap().starts_with("insufficient data"));
    // only M3/M4 have data after one B round: the other mode is still missing -> still insufficient
    call(o, "self_round_open", json!({"round": 1, "mode": "B", "at": "2026-03-01"}));
    call(o, "self_round_close", json!({"round": 1, "followup_fix": false, "all_green_at": "2026-03-01T00:10:00Z"}));
    let rep = call(o, "self_proof_report", json!({}));
    assert_eq!(rep["metrics"]["M3"]["status"], "insufficient data", "{rep}");
    assert_eq!(rep["metrics"]["M4"]["status"], "insufficient data");
    assert_eq!(rep["metrics"]["M5"]["status"], "insufficient data");
}

#[test]
fn l25_open_close_validation() {
    crate::safety::test_support::init();
    let o = "proof-valid";
    assert!(is_err(&call(o, "self_round_close", json!({"round": 1, "followup_fix": false}))), "close before open");
    assert!(is_err(&call(o, "self_round_open", json!({"round": 1, "mode": "X"}))), "bad mode");
    assert!(!is_err(&call(o, "self_round_open", json!({"round": 1, "mode": "b", "at": "2026-03-01T10:00:00Z"}))));
    assert!(is_err(&call(o, "self_round_open", json!({"round": 1, "mode": "C"}))), "duplicate open");
    assert!(is_err(&call(o, "self_round_close", json!({"round": 1, "followup_fix": false, "plan_steps_offered": 1, "plan_steps_accepted": 2}))));
    assert!(is_err(&call(o, "self_round_close", json!({"round": 1, "followup_fix": false, "all_green_at": "2026-03-01T09:00:00Z"}))), "green before open");
    assert!(is_err(&call(o, "self_round_close", json!({"round": 1}))), "followup_fix required");
    assert!(!is_err(&call(o, "self_round_close", json!({"round": 1, "followup_fix": false, "all_green_at": "2026-03-01T11:00:00Z"}))));
    assert!(is_err(&call(o, "self_round_close", json!({"round": 1, "followup_fix": true}))), "double close");
}
