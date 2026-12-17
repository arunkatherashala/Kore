//! MCP tools of BRAIN_VPR (docs/BRAIN_VPR.md): self_fact_record, self_fact_check,
//! self_plan_next, self_research_due, self_work_done. Stateless (owner only); each holds `LOG_LOCK`.

use crate::log_tools::{err, text, LOG_LOCK};
use crate::versioned as vl;
use crate::vpr;
use serde_json::{json, Value};

pub const TOOLS: [&str; 5] = ["self_fact_record", "self_fact_check", "self_plan_next", "self_research_due", "self_work_done"];

fn now_arg(a: &Value) -> Result<String, Value> {
    match a.get("now").and_then(|v| v.as_str()) {
        Some(t) => vl::normalize_ts(t).map_err(err),
        None => Ok(vl::now_iso()),
    }
}

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let r = (|| -> Result<Value, Value> {
        match name {
            "self_fact_record" => {
                let c = vpr::claim_from_args(a).map_err(err)?;
                Ok(text(vpr::record(owner, c).map_err(err)?))
            }
            "self_fact_check" => {
                let now = now_arg(a)?;
                let claims = vpr::load_claims(owner).map_err(err)?;
                let id = a.get("claim_id").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
                let t = a.get("text").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
                let c = match (id, t) {
                    (Some(id), _) => claims.into_iter().find(|c| c.claim_id == id).ok_or_else(|| err(format!("no recorded claim '{id}'")))?,
                    (None, Some(t)) => match claims.into_iter().find(|c| c.text == t) {
                        Some(c) => c,
                        // ad hoc: check the text with the cites / sql / result_hash given here
                        None => vpr::claim_from_args(a).map_err(err)?,
                    },
                    (None, None) => return Err(err("pass 'claim_id' or 'text'")),
                };
                Ok(text(vpr::check(owner, &c, &now)))
            }
            "self_plan_next" => {
                let goal = a.get("goal").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                Ok(text(vpr::plan::plan_next(owner, &goal, &now_arg(a)?)))
            }
            "self_research_due" => Ok(text(vpr::research_due(owner, &now_arg(a)?).map_err(err)?)),
            "self_work_done" => {
                let s = |k: &str| a.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
                let id = s("event_id").ok_or_else(|| err("pass 'event_id'"))?;
                let outcome = s("outcome").ok_or_else(|| err("pass 'outcome'"))?;
                Ok(text(vpr::plan::work_done(owner, id, outcome, s("evidence_event")).map_err(err)?))
            }
            _ => unreachable!(),
        }
    })();
    Some(r.unwrap_or_else(|e| e))
}

pub fn tool_defs() -> Vec<Value> {
    let ts = json!({ "type": "string", "description": "ISO-8601 UTC; default now" });
    vec![
        json!({ "name": "self_fact_record",
          "description": "Record a claim that cites events of your versioned log, optionally with a read-only SQL check (its engine result hash is stored) and an expires_at. Returns the fact check result.",
          "inputSchema": { "type": "object", "required": ["claim_id", "text", "cites"], "properties": {
            "claim_id": {"type": "string"}, "text": {"type": "string"},
            "cites": {"type": "array", "items": {"type": "string"}, "description": "event ids"},
            "sql": {"type": "string", "description": "read-only SELECT/WITH over the log"},
            "expires_at": {"type": "string", "description": "ISO-8601 UTC; after it the claim is stale and due for re-check"} } } }),
        json!({ "name": "self_fact_check",
          "description": "Check a claim against the log: verified only if the log passes self_verify, every cited event exists and an attached SQL check reproduces its recorded result hash. Statuses: verified, unsupported, contradicted, stale.",
          "inputSchema": { "type": "object", "properties": {
            "claim_id": {"type": "string"}, "text": {"type": "string", "description": "a recorded claim's text, or ad hoc with cites/sql/result_hash"},
            "cites": {"type": "array", "items": {"type": "string"}}, "sql": {"type": "string"}, "result_hash": {"type": "string"}, "now": ts } } }),
        json!({ "name": "self_plan_next",
          "description": "Ordered next steps built only from the log (failed tests, claims that no longer verify, open work: decisions, open/todo items, 'Open work:' text), ranked by goal relevance, importance and recency; goals are context, internal loop decisions are listed apart. Each step cites event ids and has an exit test ('Exit test:' text when present) and a risk. Says 'insufficient evidence' when nothing in the log matches the goal.",
          "inputSchema": { "type": "object", "properties": { "goal": {"type": "string"}, "now": ts } } }),
        json!({ "name": "self_work_done",
          "description": "Close an open work item: append an outcome event tagged done:<event_id> (optionally citing an evidence event), so self_plan_next stops planning it.",
          "inputSchema": { "type": "object", "required": ["event_id", "outcome"], "properties": {
            "event_id": {"type": "string", "description": "the open item's event id"}, "outcome": {"type": "string"},
            "evidence_event": {"type": "string", "description": "event id that proves the outcome"} } } }),
        json!({ "name": "self_research_due",
          "description": "Recorded claims that need a re-check: expires_at passed, or a cited event changed or is gone.",
          "inputSchema": { "type": "object", "properties": { "now": ts } } }),
    ]
}
