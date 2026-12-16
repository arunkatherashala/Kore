//! BRAIN_VPR exit tests (docs/BRAIN_VPR.md), temp homes only.

use super::thinker::{parse_loopback_url, propose_verify, ScriptedFactThinker};
use serde_json::{json, Value};

fn call(owner: &str, name: &str, a: Value) -> (bool, String) {
    crate::safety::test_support::init();
    let r = crate::log_tools::handle(name, &a, owner).expect("tool");
    (r["isError"].as_bool().unwrap_or(false), r["content"][0]["text"].as_str().unwrap().to_string())
}
fn ok(owner: &str, name: &str, a: Value) -> Value {
    let (e, t) = call(owner, name, a);
    assert!(!e, "{name} failed: {t}");
    serde_json::from_str(&t).unwrap()
}
fn add(owner: &str, text: &str, kind: &str, tags: &[&str], at: &str) -> String {
    ok(owner, "self_event_add", json!({"text": text, "kind": kind, "tags": tags, "occurred_at": at}))["event_id"].as_str().unwrap().to_string()
}

#[test]
fn a1_a2_real_cites_verified_missing_unsupported() {
    let o = "vpr-a12";
    let e1 = add(o, "ran the test suite", "outcome", &[], "2026-01-01");
    let r = ok(o, "self_fact_record", json!({"claim_id": "c1", "text": "suite was run", "cites": [e1]}));
    assert_eq!(r["status"], "verified", "{r}");
    assert_eq!(ok(o, "self_fact_check", json!({"claim_id": "c1"}))["status"], "verified");
    assert_eq!(ok(o, "self_fact_check", json!({"text": "suite was run"}))["status"], "verified");
    let r = ok(o, "self_fact_record", json!({"claim_id": "c2", "text": "made up", "cites": ["0000deadbeef"]}));
    assert_eq!(r["status"], "unsupported", "{r}");
    assert_eq!(ok(o, "self_fact_check", json!({"claim_id": "c2"}))["status"], "unsupported");
    assert_eq!(ok(o, "self_fact_check", json!({"text": "no cites at all"}))["status"], "unsupported");
}

#[test]
fn a3_tampered_log_fails_verify() {
    let o = "vpr-a3";
    let e1 = add(o, "first", "note", &[], "2026-01-01");
    add(o, "second", "note", &[], "2026-01-02");
    assert_eq!(ok(o, "self_fact_record", json!({"claim_id": "t1", "text": "first happened", "cites": [e1]}))["status"], "verified");
    let dir = crate::safety::owner_dir(o).join("log").join("events");
    for f in std::fs::read_dir(&dir).unwrap().flatten() {
        let mut b = std::fs::read(f.path()).unwrap();
        let n = b.len() / 2;
        b[n] ^= 0xff;
        std::fs::write(f.path(), b).unwrap();
    }
    let r = ok(o, "self_fact_check", json!({"claim_id": "t1"}));
    assert_ne!(r["status"], "verified", "{r}");
    assert!(r["log_verify"].as_str().unwrap().contains("verify failed"), "{r}");
}

#[test]
fn a4_sql_check_changed_data_contradicted() {
    let o = "vpr-a4";
    let d1 = add(o, "use the KORE log", "decision", &[], "2026-01-01");
    let sql = "SELECT COUNT(*) AS n FROM events WHERE kind = 'decision'";
    let r = ok(o, "self_fact_record", json!({"claim_id": "s1", "text": "one decision so far", "cites": [d1], "sql": sql}));
    assert_eq!(r["status"], "verified", "{r}");
    assert!(r["sql_result_hash"].as_str().map_or(false, |h| !h.is_empty()), "{r}");
    add(o, "second decision", "decision", &[], "2026-01-02");
    let r = ok(o, "self_fact_check", json!({"claim_id": "s1"}));
    assert_eq!(r["status"], "contradicted", "{r}");
}

#[test]
fn b1_plan_cites_only_existing_events() {
    let o = "vpr-b1";
    let f = add(o, "parser test failed on dates", "outcome", &["fail"], "2026-02-01");
    let op = add(o, "todo: document the parser", "note", &["open"], "2026-02-02");
    let d = add(o, "parser will use ISO dates only", "decision", &[], "2026-02-03");
    let closed = add(o, "todo: old item", "note", &["open"], "2026-01-01");
    add(o, "old item finished", "outcome", &[&format!("done:{closed}")], "2026-01-05");
    let p = ok(o, "self_plan_next", json!({"goal": "parser dates"}));
    assert_eq!(p["status"], "ok", "{p}");
    let steps = p["steps"].as_array().unwrap();
    assert!(!steps.is_empty());
    let ids: Vec<String> = super::open_verified(o).unwrap().events.keys().cloned().collect();
    let mut cited = Vec::new();
    for s in steps {
        assert!(s["exit_test"].as_str().map_or(false, |t| !t.is_empty()) && s["risk"].is_string(), "{s}");
        for w in s["why"].as_array().unwrap() {
            let w = w.as_str().unwrap().to_string();
            assert!(ids.contains(&w), "cites unknown event {w}");
            cited.push(w);
        }
    }
    for id in [&f, &op, &d] {
        assert!(cited.contains(id), "missing step for {id}");
    }
    assert!(!cited.contains(&closed), "closed item planned");
    assert_eq!(steps[0]["why"][0], f.as_str(), "failed test first");
}

#[test]
fn b2_empty_home_insufficient_evidence() {
    let p = ok("vpr-b2", "self_plan_next", json!({"goal": "anything"}));
    assert_eq!(p["status"], "insufficient evidence", "{p}");
    assert!(p["steps"].as_array().unwrap().is_empty());
}

#[test]
fn c1_expired_claim_is_due() {
    let o = "vpr-c1";
    let e = add(o, "price was 10", "note", &[], "2026-01-01");
    ok(o, "self_fact_record", json!({"claim_id": "old", "text": "price is 10", "cites": [e], "expires_at": "2026-01-02"}));
    ok(o, "self_fact_record", json!({"claim_id": "fresh", "text": "price recorded", "cites": [e], "expires_at": "2099-01-01"}));
    let d = ok(o, "self_research_due", json!({}));
    let due: Vec<&str> = d["due"].as_array().unwrap().iter().map(|x| x["claim_id"].as_str().unwrap()).collect();
    assert_eq!(due, vec!["old"], "{d}");
    assert_eq!(ok(o, "self_fact_check", json!({"claim_id": "old"}))["status"], "stale");
    // the claims file is KORE
    assert!(super::claims_path(o).extension().map_or(false, |x| x == "kore"));
}

#[test]
fn d1_thinker_proposals_must_pass_check() {
    let o = "vpr-d1";
    let e = add(o, "benchmark finished in 3s", "outcome", &[], "2026-03-01");
    let t = ScriptedFactThinker {
        proposals: vec![
            json!({"claim_id": "p-bad", "text": "benchmark took 1s", "cites": ["ffffffffffff"]}),
            json!({"claim_id": "p-badsql", "text": "two outcomes", "cites": [e], "sql": "SELECT COUNT(*) FROM events", "result_hash": "0"}),
            json!({"claim_id": "p-good", "text": "benchmark finished", "cites": [e]}),
        ],
    };
    let r = propose_verify(o, &t, "benchmarks");
    let stored: Vec<&str> = r["stored"].as_array().unwrap().iter().map(|x| x["claim_id"].as_str().unwrap()).collect();
    assert_eq!(stored, vec!["p-good"], "{r}");
    assert_eq!(r["rejected"].as_array().unwrap().len(), 2, "{r}");
    let claims = super::load_claims(o).unwrap();
    assert_eq!(claims.len(), 1);
    assert!(claims[0].origin.starts_with("thinker:") && claims[0].evidence.contains("status=verified") && claims[0].cites == vec![e]);
}

#[test]
fn d_thinker_url_loopback_only_and_off_by_default() {
    assert!(parse_loopback_url("http://127.0.0.1:8080/rpc").is_ok());
    assert!(parse_loopback_url("http://[::1]:9000").is_ok());
    for bad in ["http://10.0.0.1:80/", "http://0.0.0.0:80/", "http://localhost:80/", "https://127.0.0.1:1/", "http://127.0.0.1:0/"] {
        assert!(parse_loopback_url(bad).is_err(), "{bad}");
    }
    if std::env::var(super::thinker::THINKER_ENV).is_err() {
        assert!(super::thinker::LoopbackThinker::from_env().is_none());
    }
}
