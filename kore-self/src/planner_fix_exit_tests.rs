//! Exit tests pre-registered in docs/PLANNER_FIX.md (temp home only).

use super::*;

const GOALS: [&str; 2] = [
    "Goal: make KORE engine beat DuckDB and Spark on every workload query with equal answers; current 11/12 wins.",
    "Goal: brain works by itself every minute and helps engine work.",
];
const BUG: &str = "Open work: fix engine bug - parquet loader loses all columns of a 0-row file, breaks LEFT JOIN. Exit test: 0-row parquet keeps schema; LEFT JOIN with empty right side returns left rows with NULLs.";
const OPEN: [&str; 5] = [
    "Open work: run Killer full integration test suite.",
    "Open work: evolutionary search over engine switch/config combinations.",
    "Open work: update live brain binary and restart watchbee.",
    "Open work: quiet-machine clean re-run of workload benchmark.",
    "Open work: real-data 4-engine read-only check needs owner SSO login.",
];

fn body(r: &Value) -> Value {
    serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn plan(o: &str, goal: &str) -> Value {
    body(&log_tools::handle("self_plan_next", &json!({"goal": goal}), o).unwrap())
}

#[test]
fn planner_fix_exit_tests() {
    safety::test_support::init();
    let o = "planner-fix-exit";
    let mut kore = KoreSelf::load_or_new(o);
    for g in GOALS {
        handle_tool("self_ingest", &json!({"content": g, "kind": "goal", "importance": 0.9}), &mut kore);
    }
    handle_tool("self_ingest", &json!({"content": BUG, "kind": "decision", "importance": 1.0}), &mut kore);
    for t in OPEN {
        handle_tool("self_ingest", &json!({"content": t, "kind": "decision", "importance": 0.6}), &mut kore);
    }
    // an internal loop decision blob (as written by the being loop)
    log_tools::handle("self_event_add", &json!({"text": "{\"actor\":\"being\",\"tool\":\"controller:x\",\"decision\":\"allow\"}", "kind": "decision", "tags": ["policy:x"], "occurred_at": "2026-12-01"}), o).unwrap();

    // (i) all 6 open items, goal-matched, engine bug first, no blob in steps
    let p = plan(o, "make KORE engine and brain better");
    assert_eq!(p["status"], "ok", "{p}");
    let steps = p["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 6, "{p}");
    assert!(p["goal_matched_items"].as_u64().unwrap() >= 2, "{p}");
    let titles: Vec<&str> = steps.iter().map(|s| s["title"].as_str().unwrap()).collect();
    for t in std::iter::once(BUG).chain(OPEN) {
        let core = t.trim_start_matches("Open work: ");
        let core = &core[..core.find(" Exit test:").unwrap_or(core.len())];
        assert!(titles.iter().any(|x| x.contains(&core[..30.min(core.len())])), "missing {t}: {titles:?}");
    }
    let sc: Vec<f64> = steps.iter().map(|s| s["score"].as_f64().unwrap()).collect();
    assert!(sc.windows(2).all(|w| w[0] >= w[1]), "steps ordered by relevance + importance + recency: {sc:?}");
    assert!(titles[0].contains("parquet loader"), "engine bug first: {:?}", steps.iter().map(|s| (s["score"].clone(), s["importance"].clone())).collect::<Vec<_>>());
    assert!(!titles.iter().any(|t| t.contains("actor")), "blob in steps: {titles:?}");
    assert_eq!(p["internal"].as_array().unwrap().len(), 1, "{p}");
    for s in steps {
        assert!(!s["why"].as_array().unwrap().is_empty() && s["risk"].is_string(), "{s}");
    }
    // (iii) exit test text extracted
    assert_eq!(steps[0]["exit_test"], "0-row parquet keeps schema; LEFT JOIN with empty right side returns left rows with NULLs.", "{}", steps[0]);
    assert_eq!(steps[1]["exit_test"], "define exit test", "{}", steps[1]);

    // (ii) closing one removes it from the next plan
    let closed = steps[1]["why"][0].as_str().unwrap().to_string();
    let r = log_tools::handle("self_work_done", &json!({"event_id": closed, "outcome": "done and checked"}), o).unwrap();
    assert!(!r["isError"].as_bool().unwrap_or(false), "{r}");
    let r = log_tools::handle("self_work_done", &json!({"event_id": "nope", "outcome": "x"}), o).unwrap();
    assert!(r["isError"].as_bool().unwrap_or(false), "{r}");
    let p2 = plan(o, "make KORE engine and brain better");
    let s2 = p2["steps"].as_array().unwrap();
    assert_eq!(s2.len(), 5, "{p2}");
    assert!(!s2.iter().any(|s| s["why"][0] == closed.as_str()), "closed item planned: {p2}");

    // (iv) unrelated goal
    let p3 = plan(o, "learn to bake sourdough bread");
    assert_eq!(p3["status"], "insufficient evidence", "{p3}");
    assert!(p3["steps"].as_array().unwrap().is_empty());
}

#[test]
fn planner_dedupes_action_copies() {
    safety::test_support::init();
    let o = "planner-dedupe";
    let mut kore = KoreSelf::load_or_new(o);
    handle_tool("self_ingest", &json!({"content": "Open work: tune the flaky scheduler retry loop.", "kind": "decision", "importance": 0.8}), &mut kore);
    // live-observed copies made by open_work_item actions
    for t in ["open: do: tune the flaky scheduler retry loop.", "open: do: do: tune the flaky scheduler retry loop.", "open: carry out decision: tune the flaky scheduler retry loop."] {
        log_tools::handle("self_event_add", &json!({"text": t, "kind": "note", "tags": ["open", "work_item"], "occurred_at": "2999-01-01"}), o).unwrap();
    }
    let p = plan(o, "");
    let steps = p["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1, "{p}");
    // closing a copy closes the whole group
    let r = log_tools::handle("self_event_add", &json!({"text": "x", "kind": "note"}), o);
    drop(r);
    let copy_id = {
        let v = crate::vpr::open_verified(o).unwrap();
        v.events.values().find(|e| e.text.starts_with("open: do: do:")).unwrap().event_id.clone()
    };
    let r = log_tools::handle("self_work_done", &json!({"event_id": copy_id, "outcome": "done"}), o).unwrap();
    assert!(!r["isError"].as_bool().unwrap_or(false), "{r}");
    let p2 = plan(o, "");
    assert!(p2["steps"].as_array().unwrap().is_empty(), "{p2}");
}
