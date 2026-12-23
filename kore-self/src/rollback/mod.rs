//! L3.6 (docs/L3_5_L3_6.md): one rollback tool over the four promoted artifacts: model, rule, alias, config.
//! `self_rollback {kind, id|version}` restores the prior version through the existing mechanism of each kind
//! (model registry, rule revisions, alias versions) or the new config history, and appends an audit event with the
//! state hash before and after. Nothing is a silent no-op: no prior version is an error.

pub mod config;
#[cfg(test)]
mod exit_tests;

use crate::log_tools::{err, text, LOG_LOCK};
use crate::safety;
use crate::versioned::{self as vl, AsOf, RevisionRow};
use serde_json::{json, Value};
use std::path::Path;

pub const TOOLS: [&str; 1] = ["self_rollback"];
pub const SOURCE: &str = "self_rollback";
pub const KINDS: [&str; 4] = ["model", "rule", "alias", "config"];

fn sha_file(p: &Path) -> String {
    match std::fs::read(p) {
        Ok(b) => vl::sha256_hex(&[&b]),
        Err(_) => "absent".into(),
    }
}

/// Hash of the state a rollback of this kind changes.
pub fn state_hash(owner: &str, kind: &str, id: &str) -> Result<String, String> {
    match kind {
        "model" => Ok(sha_file(&crate::taskm::store_path(owner))),
        "alias" => Ok(sha_file(&safety::owner_dir(owner).join("reasoner").join("aliases.kore"))),
        "config" => Ok(config::state_hash(owner)),
        "rule" => {
            let log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log open failed").to_string())?;
            let _ = id;
            Ok(vl::sha256_hex(&[crate::learn::derive::current_params(&log).0.canonical().as_bytes()]))
        }
        _ => Err(format!("kind must be one of {}", KINDS.join(", "))),
    }
}

/// The newest log version whose rule set differs from the current one (the prior rule set), if any.
fn prior_rule_version(log: &vl::VersionedLog) -> Option<u64> {
    let head = crate::learn::derive::current_params(log).0;
    log.versions().iter().rev().map(|v| v.v).find(|v| {
        log.open_at(AsOf::Version(*v)).ok().map_or(false, |s| {
            let rows = s.rows::<RevisionRow>();
            let (p, id) = crate::learn::derive::current_params_in(&rows);
            id.is_some() && p != head
        })
    })
}

fn do_rollback(owner: &str, kind: &str, id: Option<&str>, version: Option<i64>) -> Result<Value, String> {
    safety::validate_owner(owner)?;
    if !KINDS.contains(&kind) {
        return Err(format!("kind must be one of {}", KINDS.join(", ")));
    }
    let key = id.unwrap_or("");
    let before = state_hash(owner, kind, key)?;
    let detail = match kind {
        "model" => {
            let corpus = id.ok_or("model rollback needs 'id' (the corpus)")?;
            crate::selftrain::rollback(owner, corpus, "self_rollback")?
        }
        "rule" => {
            let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log open failed").to_string())?;
            let v = match version {
                Some(v) if v >= 0 => v as u64,
                Some(_) => return Err("'version' must be >= 0".into()),
                None => prior_rule_version(&log).ok_or("no earlier rule set to restore")?,
            };
            let rec = crate::learn::evolve::rollback_rules(&mut log, v).map_err(|e| format!("{e:?}"))?;
            json!({"restored_rule_set_of_version": v, "recorded": rec.map(|r| json!({"event_id": r.event_id, "rev_id": r.rev_id, "version": r.version}))})
        }
        "alias" => match (id, version) {
            (Some(i), _) => crate::aliaslearn::disable(owner, i)?,
            (None, Some(v)) => crate::aliaslearn::revert_to(owner, v)?,
            _ => return Err("alias rollback needs 'id' (one alias) or 'version' (revert to)".into()),
        },
        _ => config::restore_locked(owner, version)?,
    };
    let after = state_hash(owner, kind, key)?;
    if after == before {
        return Err(format!("{kind} rollback changed nothing (state hash unchanged): no prior version to restore"));
    }
    let body = json!({"event": "rollback", "kind": kind, "id": key, "version": version, "before": before, "after": after, "detail": detail});
    let (ev, _) = crate::authorize::append_event_locked(owner, SOURCE, "statement", &body.to_string(), vec!["rollback".into(), format!("rollback_kind:{kind}")])?;
    Ok(json!({"kind": kind, "before": before, "after": after, "restored": detail, "event_id": ev}))
}

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let s = |k: &str| a.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let r = (|| {
        let kind = s("kind").ok_or("pass 'kind': model, rule, alias or config")?;
        let version = a.get("version").and_then(|v| v.as_i64());
        let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        do_rollback(owner, kind, s("id"), version)
    })();
    Some(match r {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

pub fn tool_defs() -> Vec<Value> {
    vec![json!({ "name": "self_rollback",
      "description": "Uniform rollback of a promoted artifact to its prior version, audited with the state hash before and after: kind model (id = corpus), rule (version = log version of the rule set to restore, default the previous set), alias (id = alias id, or version = revert to) or config (version = tuned-config version, default undo the last change). An absent prior version is an error",
      "inputSchema": { "type": "object", "properties": {
        "kind": { "type": "string", "enum": ["model", "rule", "alias", "config"] },
        "id": { "type": "string", "description": "model: corpus (sql, code, reasoner); alias: alias id" },
        "version": { "type": "integer", "description": "rule: log version; alias: revert to this alias version; config: config version" } },
        "required": ["kind"] } })]
}
