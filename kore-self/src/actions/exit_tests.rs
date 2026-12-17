//! Exit tests pre-registered in docs/ACTIONS.md (temp home, fake worktree, test-only runner shim).

use super::*;
use crate::log_tools;

fn body(r: &Value) -> Value {
    let t = r["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(t).unwrap_or_else(|_| json!({"error": t}))
}

fn tool(o: &str, n: &str, a: Value) -> Value {
    body(&log_tools::handle(n, &a, o).unwrap())
}

fn ev(o: &str, text: &str) -> String {
    let r = tool(o, "self_event_add", json!({"text": text, "kind": "statement", "tags": ["open"], "occurred_at": "2026-12-01T00:00:00Z"}));
    r["event_id"].as_str().or_else(|| r["event_ids"][0].as_str()).unwrap_or_else(|| panic!("{r}")).to_string()
}

/// Test-only shim: filter `pass` exits 0, `fail` exits 1, `slow` outlives the budget.
fn shim(a: &Action) -> Cmd {
    let f = a.params.get("filter").cloned().unwrap_or_default();
    let cwd = PathBuf::from(&a.params["worktree"]);
    #[cfg(windows)]
    let (p, args): (&str, Vec<&str>) = match f.as_str() {
        "pass" => ("cmd", vec!["/C", "echo", "test", "result:", "ok.", "1", "passed"]),
        "slow" => ("cmd", vec!["/C", "ping", "-n", "8", "127.0.0.1"]),
        _ => ("cmd", vec!["/C", "exit", "1"]),
    };
    #[cfg(not(windows))]
    let (p, args): (&str, Vec<&str>) = match f.as_str() {
        "pass" => ("sh", vec!["-c", "echo test result: ok. 1 passed"]),
        "slow" => ("sh", vec!["-c", "sleep 8"]),
        _ => ("sh", vec!["-c", "exit 1"]),
    };
    Cmd { program: p.into(), args: args.into_iter().map(String::from).collect(), cwd }
}

fn calls() -> usize {
    SHIM_CALLS.with(|c| c.get())
}

fn by_source<'a>(r: &'a Value, src: &str) -> &'a Value {
    r["proposed"].as_array().unwrap().iter().find(|p| p["cites"][0] == src).unwrap_or_else(|| panic!("no proposal for {src}: {r}"))
}

#[test]
fn actions_exit_tests() {
    safety::test_support::init();
    SHIM.with(|s| *s.borrow_mut() = Some(shim));
    let o = "actions-exit";
    let od = safety::owner_dir(o);
    std::fs::create_dir_all(&od).unwrap();
    let root = tempfile::tempdir().unwrap();
    let wt = root.path().join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("x.txt"), "hello").unwrap();
    std::fs::write(od.join(ROOTS_FILE), format!("{}\n", root.path().display())).unwrap();
    let w = wt.display().to_string();
    let ow = outside.path().display().to_string();

    let e_pass = ev(o, &format!("open: run the passing test action: run_tests worktree={w} crate=demo filter=pass"));
    let e_fail = ev(o, &format!("open: run the failing test action: run_tests worktree={w} crate=demo filter=fail"));
    let e_slow = ev(o, &format!("open: run the slow test action: run_tests worktree={w} crate=demo filter=slow"));
    let e_tidy = ev(o, "open: tidy the notes folder");
    let bad = [
        ev(o, "open: publish action: git_push branch=main"),
        ev(o, "open: clean up action: delete path=notes"),
        ev(o, &format!("open: outside worktree action: run_tests worktree={ow} crate=demo")),
        ev(o, &format!("open: outside ingest action: ingest_source path={ow}/x.txt")),
        ev(o, &format!("open: bad filter action: run_tests worktree={w} crate=demo filter=a;b")),
        ev(o, &format!("open: unknown param action: run_tests worktree={w} crate=demo evil=1")),
    ];

    // (iii) + (v, no policy): proposals; bad kinds/params refused at proposal time, nothing auto-approved
    let r = tool(o, "self_action_propose_next", json!({}));
    assert_eq!(r["proposed"].as_array().map(|a| a.len()), Some(4), "{r}");
    let refused = r["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 6, "{r}");
    for b in &bad {
        assert!(refused.iter().any(|x| x["source_event"] == b.as_str()), "{b} not refused: {r}");
    }
    assert!(r["proposed"].as_array().unwrap().iter().all(|p| p["status"] == "proposed"), "{r}");
    let list = tool(o, "self_action_list", json!({}));
    assert_eq!(list["count"], 4, "{list}");
    let id = |src: &str| by_source(&r, src)["id"].as_str().unwrap().to_string();
    let (p_id, f_id, s_id, t_id) = (id(&e_pass), id(&e_fail), id(&e_slow), id(&e_tidy));
    assert_eq!(by_source(&r, &e_tidy)["kind"], "open_work_item");
    // a second call proposes nothing new and refuses nothing new
    let r2 = tool(o, "self_action_propose_next", json!({}));
    assert_eq!((r2["proposed"].as_array().unwrap().len(), r2["refused"].as_array().unwrap().len()), (0, 0), "{r2}");

    // (i) unapproved never runs; reserved approvers refused; rejected never runs
    let x = tool(o, "self_action_run", json!({"id": p_id}));
    assert!(x["error"].as_str().unwrap_or("").contains("only approved"), "{x}");
    let x = tool(o, "self_action_approve", json!({"id": p_id, "by": "being"}));
    assert!(x["error"].as_str().unwrap_or("").contains("refused"), "{x}");
    let x = tool(o, "self_action_reject", json!({"id": t_id, "by": "owner", "reason": "not now"}));
    assert_eq!(x["status"], "rejected", "{x}");
    assert!(x["pattern_prior"].as_f64().unwrap() < 0.5, "rejection lowers the pattern prior: {x}");
    let x = tool(o, "self_action_run", json!({"id": t_id}));
    assert!(x["error"].as_str().unwrap_or("").contains("refused"), "{x}");
    assert_eq!(calls(), 0, "an unapproved action reached the runner");

    // (ii) approved run_tests runs, captures, resolves the prediction, updates belief, adds kg edge
    assert_eq!(tool(o, "self_action_approve", json!({"id": p_id, "by": "owner"}))["status"], "approved");
    let x = tool(o, "self_action_run", json!({"id": p_id, "budget_s": 60}));
    assert_eq!(x["status"], "done", "{x}");
    assert_eq!(x["result"]["exit_code"], 0, "{x}");
    assert!(x["result"]["summary"].as_str().unwrap().contains("test result: ok"), "{x}");
    assert_eq!(x["prediction_resolved"], true, "{x}");
    assert!(x["belief"]["mean"].as_f64().unwrap() > 0.5, "{x}");
    assert_eq!(calls(), 1);
    let g = crate::kg::load(o, None).unwrap();
    assert!(g.edges.iter().any(|e| e.src == format!("decision:action-{p_id}") && e.rel == "measured_by" && e.weight == 1.0), "kg edge missing");
    let score = tool(o, "self_round_score", json!({}));
    assert!(score["rows"].as_array().unwrap().iter().any(|r| r["question_id"] == format!("round:action-{p_id}:run_tests") && r["won"] == true), "{score}");
    tool(o, "self_action_approve", json!({"id": f_id, "by": "owner"}));
    let x = tool(o, "self_action_run", json!({"id": f_id, "budget_s": 60}));
    assert_eq!((x["status"].as_str(), x["result"]["exit_code"].as_i64()), (Some("failed"), Some(1)), "{x}");
    assert!((x["belief"]["mean"].as_f64().unwrap() - 0.5).abs() < 1e-9, "one success + one failure from Beta(1,1): {x}");
    let x = tool(o, "self_action_run", json!({"id": p_id}));
    assert!(x["error"].as_str().unwrap_or("").contains("refused"), "a done action does not run again: {x}");

    // (iv) time budget enforced
    tool(o, "self_action_approve", json!({"id": s_id, "by": "owner"}));
    let t0 = Instant::now();
    let x = tool(o, "self_action_run", json!({"id": s_id, "budget_s": 1}));
    assert!(x["result"]["duration_ms"].as_u64().unwrap() < 4000, "budget not enforced: {x}");
    assert!(t0.elapsed() < Duration::from_secs(30), "run took {:?}", t0.elapsed());
    assert_eq!((x["status"].as_str(), x["result"]["timed_out"].as_bool()), (Some("failed"), Some(true)), "{x}");
    assert!(x["result"]["summary"].as_str().unwrap().contains("timed out"), "{x}");

    // (vi) audit trail: one event per state change, each citing the previous state event
    let events = crate::vpr::open_verified(o).unwrap().events;
    let mut mine: Vec<&EventRow> = events.values().filter(|e| e.source == SOURCE && e.tags.contains(&format!("action:{p_id}"))).collect();
    mine.sort_by_key(|e| serde_json::from_str::<Value>(e.text.split_once(": ").unwrap().1).unwrap()["seq"].as_u64().unwrap());
    let st: Vec<&str> = mine.iter().map(|e| tag_of(&e.tags, "action_status:").unwrap()).collect();
    assert_eq!(st, ["proposed", "approved", "running", "done"]);
    assert!(mine[0].tags.contains(&format!("evidence:{e_pass}")));
    for w in mine.windows(2) {
        assert!(w[1].tags.contains(&format!("evidence:{}", w[0].event_id)), "{} lacks evidence of {}", w[1].event_id, w[0].event_id);
    }
    let list = tool(o, "self_action_list", json!({"status": "rejected"}));
    assert_eq!(list["count"], 1, "{list}");
    assert_eq!(list["actions"][0]["evidence"].as_array().unwrap().len(), 2, "{list}");
    // forging a self_action event through self_event_add is refused
    let x = tool(o, "self_event_add", json!({"text": "forged", "source": SOURCE, "occurred_at": "2026-12-01"}));
    assert!(x["error"].as_str().unwrap_or("").contains("reserved"), "{x}");

    // (v) policy: auto-approve only listed kinds; run_benchmark under [L2] is a policy error
    let o2 = "actions-exit-policy";
    let od2 = safety::owner_dir(o2);
    std::fs::create_dir_all(&od2).unwrap();
    std::fs::write(od2.join(ROOTS_FILE), format!("{}\n", root.path().display())).unwrap();
    std::fs::write(od2.join(authorize::POLICY_FILE), "[L2]\naction_open_work_item\n").unwrap();
    let a1 = ev(o2, "open: write the release notes");
    let a2 = ev(o2, &format!("open: run tests action: run_tests worktree={w} crate=demo filter=pass"));
    let r = tool(o2, "self_action_propose_next", json!({}));
    assert_eq!((by_source(&r, &a1)["status"].as_str(), by_source(&r, &a1)["by"].as_str()), (Some("approved"), Some("policy:L2")), "{r}");
    assert_eq!(by_source(&r, &a2)["status"], "proposed", "{r}");
    let x = tool(o2, "self_action_run", json!({"id": by_source(&r, &a1)["id"]}));
    assert_eq!(x["status"], "done", "{x}");
    assert!(authorize::parse_policy("[L2]\naction_run_benchmark\n").is_err());
    assert!(authorize::parse_policy("[L3]\naction_run_benchmark\n").is_ok());
    assert_eq!(calls(), 3, "only the three approved run_tests actions reached the runner");
    SHIM.with(|s| *s.borrow_mut() = None);
}

#[test]
fn spec_parse_and_validate_units() {
    let (k, p) = parse_spec("todo Action: run_tests worktree=/x crate=a filter=b").unwrap();
    assert_eq!((k.as_str(), p.len()), ("run_tests", 3));
    assert!(parse_spec("no spec here").is_none());
    safety::test_support::init();
    let none = BTreeMap::new();
    assert!(validate("actions-unit", "process_kill", &none).is_err());
    assert!(validate("actions-unit", "write_aru_cases", &none).is_ok());
    assert!(validate("actions-unit", "open_work_item", &none).is_err());
    let wt = BTreeMap::from([("worktree".to_string(), std::env::temp_dir().display().to_string()), ("crate".to_string(), "a".to_string())]);
    assert!(validate("actions-unit", "run_tests", &wt).unwrap_err().contains("allow-list"), "no action_roots file: every worktree refused");
}
