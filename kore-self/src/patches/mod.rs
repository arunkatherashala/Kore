//! L3.5 bounded patches (docs/L3_5_L3_6.md): a closed catalogue of 5 template patch types, applied only inside an
//! allow-listed sandbox worktree, tested through the `run_tests` action path, and left PENDING for the owner.
//! The module never runs git, never merges, never pushes; `accepted` needs the id in the hand-edited
//! `patch_approvals.txt`.

pub mod catalogue;
#[cfg(test)]
mod exit_tests;

use crate::actions::{self, Action};
use crate::authorize;
use crate::log_tools::{err, text, LOG_LOCK};
use crate::safety;
use crate::versioned as vl;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::Duration;

pub const TOOLS: [&str; 3] = ["self_patch_propose", "self_patch_list", "self_patch_approve"];
pub const SOURCE: &str = "self_patch";
pub const APPROVALS_FILE: &str = "patch_approvals.txt";
const DEFAULT_CRATE: &str = "kore-self";
const TEST_BUDGET_S: u64 = 1800;

fn dir(owner: &str) -> PathBuf {
    safety::owner_dir(owner).join("patches")
}

fn emit(owner: &str, id: &str, status: &str, seq: u64, mut js: Value) -> Result<String, String> {
    js["status"] = json!(status);
    js["seq"] = json!(seq);
    let tags = vec![format!("patch:{id}"), format!("patch_status:{status}")];
    authorize::append_event_locked(owner, SOURCE, "statement", &format!("patch {id} {status}: {js}"), tags).map(|r| r.0)
}

/// Replay of the `self_patch` events: id -> merged metadata (latest status last).
pub fn replay(events: &HashMap<String, vl::EventRow>) -> BTreeMap<String, Value> {
    let mut rows: Vec<(String, u64, Value)> = Vec::new();
    for e in events.values().filter(|e| e.source == SOURCE) {
        let Some(id) = e.tags.split(',').map(str::trim).find_map(|t| t.strip_prefix("patch:")) else { continue };
        let Some(js) = e.text.split_once(": ").and_then(|(_, j)| serde_json::from_str::<Value>(j).ok()) else { continue };
        rows.push((id.to_string(), js["seq"].as_u64().unwrap_or(0), js));
    }
    rows.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    let mut out: BTreeMap<String, Value> = BTreeMap::new();
    for (id, _, js) in rows {
        let m = out.entry(id.clone()).or_insert_with(|| json!({"id": id}));
        if let Some(o) = js.as_object() {
            for (k, v) in o {
                m[k] = v.clone();
            }
        }
    }
    out
}

fn sha(b: &[u8]) -> String {
    vl::sha256_hex(&[b])
}

fn atomic_write(p: &std::path::Path, b: &[u8]) -> Result<(), String> {
    let tmp = p.with_extension("patchtmp");
    std::fs::write(&tmp, b).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, p).map_err(|e| e.to_string())
}

fn log_refusal(owner: &str, reason: &str) {
    let _ = authorize::append_event_locked(owner, SOURCE, "statement", &format!("patch refused: {}", json!({"status": "refused", "reason": safety::trunc(reason, 300)})), vec!["patch_refused".into()]);
}

/// Run the sandbox's tests through the `run_tests` action path. Ok(true) = passed.
fn run_sandbox_tests(owner: &str, wt: &str, krate: &str, filter: Option<&str>, id: &str) -> Result<(bool, Value), String> {
    let mut params = BTreeMap::from([("worktree".to_string(), wt.to_string()), ("crate".to_string(), krate.to_string())]);
    if let Some(f) = filter {
        params.insert("filter".into(), f.to_string());
    }
    let a = Action { id: format!("patch-{id}"), kind: "run_tests".into(), params, ..Default::default() };
    let cmd = actions::build_cmd(&a, owner)?;
    let (code, timed_out, tail) = actions::run_process(&cmd, Duration::from_secs(TEST_BUDGET_S))?;
    let pass = code == Some(0) && !timed_out && !tail.contains("FAILED");
    Ok((pass, json!({"exit_code": code, "timed_out": timed_out, "summary": tail})))
}

pub fn propose(owner: &str, req: &Value) -> Result<Value, String> {
    safety::validate_owner(owner)?;
    if authorize::kill_active(owner) {
        return Err("refused: the KILL file exists".into());
    }
    let r = propose_inner(owner, req);
    if let Err(e) = &r {
        log_refusal(owner, e);
    }
    r
}

fn propose_inner(owner: &str, req: &Value) -> Result<Value, String> {
    let krate = req.get("crate").and_then(|v| v.as_str()).unwrap_or(DEFAULT_CRATE);
    let filter = req.get("filter").and_then(|v| v.as_str());
    let wt_in = req.get("worktree").and_then(|v| v.as_str()).ok_or("'worktree' is required (an allow-listed sandbox)")?;
    let mut vp = BTreeMap::from([("worktree".to_string(), wt_in.to_string()), ("crate".to_string(), krate.to_string())]);
    if let Some(f) = filter {
        vp.insert("filter".into(), f.to_string());
    }
    let norm = actions::validate(owner, "run_tests", &vp)?; // allow-list of worktrees + token rules
    let wt = PathBuf::from(&norm["worktree"]);
    let tmp = dir(owner);
    let plan = catalogue::plan(owner, &wt, req, &tmp)?;
    let id = format!("p-{}", &sha(format!("{}|{}|{}|{}|{}", plan.ty, plan.rel, sha(&plan.before), sha(&plan.after), vl::now_iso()).as_bytes())[..10]);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let diff_path = tmp.join(format!("{id}.diff"));
    std::fs::write(&diff_path, &plan.diff).map_err(|e| e.to_string())?;
    let meta = json!({"type": plan.ty, "file": plan.rel, "worktree": wt.display().to_string(), "crate": krate, "filter": filter,
        "sha_before": sha(&plan.before), "sha_after": sha(&plan.after), "diff_sha256": sha(plan.diff.as_bytes()), "diff_file": diff_path.display().to_string(),
        "diff_bytes": plan.diff.len(), "added": plan.added, "removed": plan.removed});
    emit(owner, &id, "proposed", 0, meta.clone())?;
    // apply (inside the sandbox only), verify the bytes, test, then revert or leave pending
    if std::fs::read(&plan.path).map_err(|e| e.to_string())? != plan.before {
        return Err("the target changed since validation: nothing applied".into());
    }
    atomic_write(&plan.path, &plan.after)?;
    if sha(&std::fs::read(&plan.path).map_err(|e| e.to_string())?) != sha(&plan.after) {
        atomic_write(&plan.path, &plan.before)?;
        return Err("applied bytes do not match the plan: reverted".into());
    }
    emit(owner, &id, "applied", 1, json!({}))?;
    let (pass, res) = match run_sandbox_tests(owner, &norm["worktree"], krate, filter, &id) {
        Ok(x) => x,
        Err(e) => (false, json!({"error": safety::trunc(&e, 300)})),
    };
    if pass {
        emit(owner, &id, "pending", 2, json!({"tests": res}))?;
        Ok(json!({"id": id, "status": "pending", "diff_file": diff_path.display().to_string(), "tests": res, "note": "left pending: the owner reviews the diff and lists the id in patch_approvals.txt; nothing is merged or pushed"}))
    } else {
        atomic_write(&plan.path, &plan.before)?;
        let restored = sha(&std::fs::read(&plan.path).map_err(|e| e.to_string())?) == sha(&plan.before);
        emit(owner, &id, "failed_reverted", 2, json!({"tests": res, "restored_exact": restored}))?;
        Ok(json!({"id": id, "status": "failed_reverted", "tests": res, "restored_exact": restored}))
    }
}

pub fn list(owner: &str) -> Result<Value, String> {
    let patches = replay(&actions::open_events(owner)?);
    let items: Vec<Value> = patches.into_values().filter(|p| p["status"] != "refused").collect();
    Ok(json!({"count": items.len(), "patches": items}))
}

fn approved(owner: &str, id: &str) -> bool {
    std::fs::read_to_string(safety::owner_dir(owner).join(APPROVALS_FILE)).map(|t| t.lines().any(|l| l.split('#').next().unwrap_or("").trim() == id)).unwrap_or(false)
}

pub fn approve(owner: &str, id: &str) -> Result<Value, String> {
    safety::validate_owner(owner)?;
    let p = replay(&actions::open_events(owner)?).remove(id).ok_or_else(|| format!("no patch '{}'", safety::trunc(id, 40)))?;
    if p["status"] != "pending" {
        return Err(format!("patch {id} is {}, only a pending patch can be approved", p["status"].as_str().unwrap_or("?")));
    }
    if !approved(owner, id) {
        return Ok(json!({"id": id, "status": "pending", "needs_approval": true, "note": format!("owner approval missing: list the id in {APPROVALS_FILE} by hand")}));
    }
    let ev = emit(owner, id, "accepted", 3, json!({"approved_by": "owner approvals file"}))?;
    Ok(json!({"id": id, "status": "accepted", "event_id": ev, "note": "reviewed by the owner; still not merged or pushed by the brain"}))
}

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let r = (|| {
        let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        match name {
            "self_patch_propose" => propose(owner, a),
            "self_patch_list" => list(owner),
            _ => approve(owner, a.get("id").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).ok_or("'id' is required")?),
        }
    })();
    Some(match r {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

pub fn tool_defs() -> Vec<Value> {
    vec![
        json!({ "name": "self_patch_propose",
          "description": "Propose a bounded patch of one of 5 template types (doc_section, probe_row, tune_constant, aru_case, alias_row): validated against its schema, saved as a unified diff plus a metadata event, applied only inside an allow-listed sandbox worktree, tested with the run_tests action path and left pending (a failing test restores the file). Anything outside the catalogue is refused",
          "inputSchema": { "type": "object", "properties": {
            "type": { "type": "string", "enum": ["doc_section", "probe_row", "tune_constant", "aru_case", "alias_row"] },
            "worktree": { "type": "string", "description": "sandbox folder listed in action_roots" },
            "file": { "type": "string", "description": "path inside the sandbox, fixed pattern per type" },
            "crate": { "type": "string", "description": "crate whose tests run (default kore-self)" },
            "filter": { "type": "string", "description": "optional test name filter" },
            "title": { "type": "string" }, "body": { "type": "string" }, "id": { "type": "string" }, "sql": { "type": "string" },
            "key": { "type": "string" }, "value": { "type": "string" }, "expected": { "type": "string" }, "obs": { "type": "array" },
            "token": { "type": "string" }, "question": { "type": "string" }, "tables": { "type": "array" }, "expect": { "type": "array" } },
            "required": ["type", "worktree", "file"] } }),
        json!({ "name": "self_patch_list",
          "description": "List patches with status (proposed, applied, pending, failed_reverted, accepted), file hashes, diff file and test summary",
          "inputSchema": { "type": "object", "properties": {} } }),
        json!({ "name": "self_patch_approve",
          "description": "Mark a pending patch accepted only when its id is listed by hand in the owner's patch_approvals.txt; otherwise it stays pending. Never merges or pushes",
          "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] } }),
    ]
}
