//! Exit tests G1..G10 of docs/HARDENING.md (c): the MCP approval gate. Temp homes only.

use crate::actions;
use crate::authorize::{self, Outcome, MCP_TOOLS};
use crate::safety;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn home(name: &str, policy: Option<&str>, controller: Option<&str>) -> String {
    safety::test_support::init();
    let o = format!("gate-{name}");
    let d = safety::owner_dir(&o);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    if let Some(p) = policy {
        std::fs::write(d.join(authorize::POLICY_FILE), p).unwrap();
    }
    if let Some(c) = controller {
        std::fs::write(d.join("controller.txt"), c).unwrap();
    }
    o
}

/// (decision, tool) of every audit row written by `authorize`.
fn rows(o: &str) -> Vec<(String, String)> {
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let ev = actions::open_events(o).unwrap();
    let mut v: Vec<(String, String, String)> = ev
        .values()
        .filter(|e| e.source == authorize::SOURCE)
        .map(|e| {
            let t = |p: &str| e.tags.split(',').map(str::trim).find_map(|x| x.strip_prefix(p)).unwrap_or("").to_string();
            (e.occurred_at.clone(), t("decision:"), t("tool:"))
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, d, t)| (d, t)).collect()
}

fn denied(r: &Option<Value>) -> bool {
    r.as_ref().map_or(false, |v| v["isError"] == true || v["content"][0]["text"].as_str().map_or(false, |t| t.contains("denied by authorize")))
}

fn reason(r: &Option<Value>) -> String {
    r.as_ref().and_then(|v| v["content"][0]["text"].as_str()).unwrap_or("").to_string()
}

fn all_listed() -> String {
    format!("[L2]\n{}\n", MCP_TOOLS.iter().map(|t| t.0).collect::<Vec<_>>().join("\n"))
}

#[test]
fn g1_unknown_tool_and_wrong_actor_denied() {
    let o = home("g1", Some(&all_listed()), None);
    for actor in ["thinker", "being", "human", "someone"] {
        let d = authorize::authorize(&o, actor, "self_action_run", &json!({"id": "x"}));
        assert_eq!(d.outcome, Outcome::Deny, "{actor}: {}", d.reason);
    }
    let d = authorize::authorize(&o, "mcp", "rm_rf_everything", &json!({}));
    assert_eq!(d.outcome, Outcome::Deny, "{}", d.reason);
    // names that are not gated tools are not the gate's business: it returns None and the dispatcher says unknown tool
    assert!(authorize::gate_mcp(&o, "rm_rf_everything", &json!({})).is_none());
    // a policy that tries to list an unknown tool is a policy error: everything denied
    std::fs::write(safety::owner_dir(&o).join(authorize::POLICY_FILE), format!("{}rm_rf_everything\n", all_listed())).unwrap();
    assert!(denied(&authorize::gate_mcp(&o, "self_aru_write", &json!({}))));
}

#[test]
fn g2_default_deny_and_g10_one_audit_row_each() {
    let o = home("g2", None, None);
    for (t, _) in MCP_TOOLS {
        let r = authorize::gate_mcp(&o, t, &json!({"id": "x"}));
        assert!(denied(&r), "{t} must be denied without a policy: {r:?}");
    }
    let r = rows(&o);
    assert_eq!(r.len(), MCP_TOOLS.len(), "{r:?}");
    assert!(r.iter().all(|(d, _)| d == "deny"));
}

#[test]
fn g3_listed_l2_allowed_with_audit_row() {
    let o = home("g3", Some("[L2]\nself_aru_write\n"), None);
    assert!(authorize::gate_mcp(&o, "self_aru_write", &json!({"x": 1})).is_none());
    assert!(denied(&authorize::gate_mcp(&o, "self_model_rollback", &json!({}))), "unlisted stays denied");
    let r = rows(&o);
    assert_eq!(r, vec![("allow".to_string(), "self_aru_write".to_string()), ("deny".to_string(), "self_model_rollback".to_string())]);
}

#[test]
fn g4_l3_means_never_over_mcp() {
    let o = home("g4", Some("[L3]\nself_action_run\nself_action_approve\n"), None);
    let r = authorize::gate_mcp(&o, "self_action_run", &json!({"id": "x"}));
    assert!(denied(&r) && reason(&r).contains("L3"), "{r:?}");
    assert!(denied(&authorize::gate_mcp(&o, "self_action_approve", &json!({"id": "x", "by": "owner"}))));
    assert_eq!(rows(&o).len(), 2);
}

#[test]
fn g5_kill_switch_denies_everything() {
    let o = home("g5", Some(&all_listed()), None);
    assert!(authorize::gate_mcp(&o, "self_aru_write", &json!({})).is_none());
    std::fs::write(safety::owner_dir(&o).join(authorize::KILL_FILE), "stop").unwrap();
    for (t, _) in MCP_TOOLS {
        let r = authorize::gate_mcp(&o, t, &json!({}));
        assert!(denied(&r) && reason(&r).contains("kill"), "{t}: {r:?}");
    }
}

#[test]
fn g6_per_hour_cap() {
    let o = home("g6", Some(&all_listed()), Some("mcp_action_per_hour = 2\n"));
    assert_eq!(authorize::mcp_cap(&o), 2);
    assert!(authorize::gate_mcp(&o, "self_aru_write", &json!({"n": 1})).is_none());
    assert!(authorize::gate_mcp(&o, "self_aru_write", &json!({"n": 2})).is_none());
    let r = authorize::gate_mcp(&o, "self_aru_write", &json!({"n": 3}));
    assert!(denied(&r) && reason(&r).contains("cap"), "{r:?}");
    let a: Vec<String> = rows(&o).into_iter().map(|x| x.0).collect();
    assert_eq!(a, vec!["allow", "allow", "deny"]);
    // an invalid controller fails closed (cap 0), the default without a controller is bounded (20)
    let bad = home("g6b", Some(&all_listed()), Some("mcp_action_per_hour = lots\n"));
    assert_eq!(authorize::mcp_cap(&bad), 0);
    assert!(denied(&authorize::gate_mcp(&bad, "self_aru_write", &json!({}))));
    assert_eq!(authorize::mcp_cap(&home("g6c", None, None)), 20);
}

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn g7_outside_roots_and_unlisted_kind_refused() {
    let o = home("g7", Some("[L2]\nself_action_run\nself_action_approve\n[L3]\naction_open_work_item\n"), None);
    let od = safety::owner_dir(&o);
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let wt = root.path().join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    std::fs::write(od.join(actions::ROOTS_FILE), format!("{}\n", root.path().display())).unwrap();
    // a worktree outside action_roots cannot even be proposed
    let e = actions::propose_raw(&o, "run_tests", &params(&[("worktree", &outside.path().display().to_string()), ("crate", "demo")]), "t", vec![], "s1", "tests pass").unwrap_err();
    assert!(e.contains("outside") || e.contains("allow"), "{e}");
    // inside the root it can be proposed; running it is denied while run_tests is not in the policy
    let (a, _) = actions::propose_raw(&o, "run_tests", &params(&[("worktree", &wt.display().to_string()), ("crate", "demo")]), "t", vec![], "s2", "tests pass").unwrap();
    assert_eq!(a.status, "proposed");
    let r = authorize::gate_mcp(&o, "self_action_run", &json!({"id": a.id}));
    assert!(denied(&r) && reason(&r).contains("not listed"), "{r:?}");
    let r = authorize::gate_mcp(&o, "self_action_approve", &json!({"id": a.id, "by": "owner"}));
    assert!(denied(&r), "{r:?}");
    // an id that does not exist is denied at the gate, not passed on
    assert!(denied(&authorize::gate_mcp(&o, "self_action_run", &json!({"id": "nope"}))));
    // once the owner lists the kind by hand, the gate lets the call through to the handler (which still requires 'approved')
    std::fs::write(od.join(authorize::POLICY_FILE), "[L2]\nself_action_run\n[L3]\naction_run_tests\n").unwrap();
    assert!(authorize::gate_mcp(&o, "self_action_run", &json!({"id": a.id})).is_none());
    let run = actions::handle("self_action_run", &json!({"id": a.id}), &o).unwrap();
    assert!(run["content"][0]["text"].as_str().unwrap().contains("only approved actions run"), "{run}");
}

#[test]
fn g8_self_approval_and_auto_cap() {
    let o = home("g8", Some("[L2]\nself_action_approve\n[L3]\naction_run_tests\n"), None);
    let od = safety::owner_dir(&o);
    let root = tempfile::tempdir().unwrap();
    let wt = root.path().join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    std::fs::write(od.join(actions::ROOTS_FILE), format!("{}\n", root.path().display())).unwrap();
    let w = wt.display().to_string();
    let (a, _) = actions::propose_raw(&o, "run_tests", &params(&[("worktree", &w), ("crate", "demo")]), "t", vec![], "s1", "tests pass").unwrap();
    for by in ["being", "thinker", "self", "policy", "Policy:L2", " BEING ", "policy:l2"] {
        let r = actions::handle("self_action_approve", &json!({"id": a.id, "by": by}), &o).unwrap();
        assert!(r["content"][0]["text"].as_str().unwrap().contains("refused"), "{by}: {r}");
    }
    let after = actions::replay(&actions::open_events(&o).unwrap()).remove(&a.id).unwrap();
    assert_eq!(after.status, "proposed", "no spoofed approver may change the state");
    // train_model never auto-approves, whatever the policy and controller say
    assert!(!actions::auto_approves(&o, "train_model"));
    // auto-approval by policy stops at the hourly cap
    std::fs::write(od.join(authorize::POLICY_FILE), "[L2]\naction_run_tests\n").unwrap();
    std::fs::write(od.join("controller.txt"), "autonomy = on\nauto_approve_per_hour = 1\n").unwrap();
    let (b, _) = actions::propose_raw(&o, "run_tests", &params(&[("worktree", &w), ("crate", "demo"), ("filter", "one")]), "t", vec![], "s2", "tests pass").unwrap();
    let (c, _) = actions::propose_raw(&o, "run_tests", &params(&[("worktree", &w), ("crate", "demo"), ("filter", "two")]), "t", vec![], "s3", "tests pass").unwrap();
    assert_eq!(b.status, "approved");
    assert_eq!(c.status, "proposed", "second auto-approval within the hour must wait for a person");
    // autonomy off stops it at once
    std::fs::write(od.join("controller.txt"), "autonomy = off\n").unwrap();
    assert!(!actions::auto_approves(&o, "run_tests"));
}

#[test]
fn g9_policy_roots_controller_and_key_are_not_tool_writable() {
    let o = home("g9", None, None);
    for f in ["autonomy_policy.txt", "action_roots", "controller.txt", "KILL", "enc.key", "Enc.Key.", "autonomy_policy.txt.bak"] {
        assert!(safety::safe_path(&o, f).is_err(), "{f} must be reserved");
    }
    assert!(safety::HAND_EDITED_FILES.contains(&"enc.key"));
    assert!(safety::safe_path(&o, "scratch/notes.txt").is_ok());
}

#[test]
fn g11_patch_tools_are_gated_over_mcp() {
    let names: Vec<&str> = MCP_TOOLS.iter().map(|t| t.0).collect();
    for t in ["self_patch_propose", "self_patch_approve"] {
        assert!(names.contains(&t), "{t} has effects and must be gated");
    }
    assert!(!names.contains(&"self_patch_list"), "list is read-only");
    let o = home("g11", None, None);
    for t in ["self_patch_propose", "self_patch_approve"] {
        assert!(denied(&authorize::gate_mcp(&o, t, &json!({"id": "x"}))), "{t} denied without policy");
    }
    assert!(authorize::gate_mcp(&o, "self_patch_list", &json!({})).is_none());
    let o2 = home("g11b", Some("[L2]\nself_patch_propose\nself_patch_approve\n"), None);
    for t in ["self_patch_propose", "self_patch_approve"] {
        assert!(authorize::gate_mcp(&o2, t, &json!({"id": "x"})).is_none(), "{t} allowed when listed");
    }
    let d = authorize::authorize(&o2, "thinker", "self_patch_approve", &json!({}));
    assert_eq!(d.outcome, Outcome::Deny);
}
