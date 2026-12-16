//! BRAIN_VPR (docs/BRAIN_VPR.md): fact checks over the versioned log, plans built from the
//! log, research expiry, and a propose -> verify seam for an external thinker.
//!
//! Claims live in `<owner dir>/vpr_claims.kore` (one row per claim, KORE via `kore_rows`).
//! A claim is `verified` only when the log passes `verify_dir` (the `self_verify` checks),
//! every cited event exists, and an attached SQL check re-run with engine evidence on gives
//! the recorded result hash. Callers that touch the log hold `log_tools::LOG_LOCK`.

#![allow(dead_code)]

pub mod plan;
pub mod thinker;

use crate::safety;
use crate::versioned::{self as vl, EventRow, Snapshot};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub const CLAIMS_FILE: &str = "vpr_claims.kore";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Claim {
    pub claim_id: String,
    pub text: String,
    pub cites: Vec<String>,
    /// Read-only SQL check ("" = none).
    pub sql: String,
    /// Engine result hash the SQL check must reproduce ("" = none).
    pub result_hash: String,
    /// Digest of the cited events at recording time ("" = not recorded).
    pub cited_digest: String,
    pub recorded_at: String,
    /// ISO-8601 UTC; "" = never expires.
    pub expires_at: String,
    /// `tool` or `thinker:<id>`.
    pub origin: String,
    /// What the check saw when the claim was stored (version, head hash, status).
    pub evidence: String,
}

impl Claim {
    fn to_row(&self) -> Value {
        let mut m = Map::new();
        for (k, v) in [
            ("claim_id", &self.claim_id), ("text", &self.text), ("sql", &self.sql), ("result_hash", &self.result_hash),
            ("cited_digest", &self.cited_digest), ("recorded_at", &self.recorded_at), ("expires_at", &self.expires_at),
            ("origin", &self.origin), ("evidence", &self.evidence),
        ] {
            m.insert(k.into(), json!(v));
        }
        m.insert("cites".into(), json!(self.cites.join(",")));
        Value::Object(m)
    }
    fn from_row(r: &Value) -> Claim {
        let s = |k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        Claim {
            claim_id: s("claim_id"), text: s("text"),
            cites: s("cites").split(',').filter(|x| !x.is_empty()).map(|x| x.to_string()).collect(),
            sql: s("sql"), result_hash: s("result_hash"), cited_digest: s("cited_digest"), recorded_at: s("recorded_at"),
            expires_at: s("expires_at"), origin: s("origin"), evidence: s("evidence"),
        }
    }
}

pub fn claims_path(owner: &str) -> std::path::PathBuf {
    safety::owner_dir(owner).join(CLAIMS_FILE)
}

pub fn load_claims(owner: &str) -> Result<Vec<Claim>, String> {
    Ok(crate::kore_rows::read(&claims_path(owner))?.iter().map(Claim::from_row).collect())
}

/// Insert or replace (by claim_id).
pub fn save_claim(owner: &str, c: &Claim) -> Result<(), String> {
    let p = claims_path(owner);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let mut rows: Vec<Value> = load_claims(owner)?.into_iter().filter(|x| x.claim_id != c.claim_id).map(|x| x.to_row()).collect();
    rows.push(c.to_row());
    crate::kore_rows::write(&p, &rows)
}

/// Insert or replace many claims (by claim_id) with one rewrite of the file.
pub fn save_claims(owner: &str, cs: &[Claim]) -> Result<(), String> {
    if cs.is_empty() {
        return Ok(());
    }
    let p = claims_path(owner);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let ids: std::collections::HashSet<&str> = cs.iter().map(|c| c.claim_id.as_str()).collect();
    let mut rows: Vec<Value> = load_claims(owner)?.into_iter().filter(|x| !ids.contains(x.claim_id.as_str())).map(|x| x.to_row()).collect();
    rows.extend(cs.iter().map(|c| c.to_row()));
    crate::kore_rows::write(&p, &rows)
}

/// Run a read-only SQL check over `snap` with engine evidence on; returns (result hash, source).
pub fn sql_hash(snap: &Snapshot, sql: &str) -> Result<(String, &'static str), String> {
    let clean = vl::sql::check_readonly(sql).map_err(|e| e.to_string())?;
    let mut ctx = kore_sql::KqlContext::new();
    vl::register_into(&mut ctx, snap);
    ctx.set_evidence(true);
    let block = ctx.query(&clean).map_err(|e| format!("query error: {e}"))?;
    Ok(match ctx.last_evidence() {
        Some(rec) if !rec.result_hash.is_empty() => (rec.result_hash, "engine_evidence"),
        _ => (kore_sql::evidence::result_hash(&block, false), "result_hash"),
    })
}

/// Digest of the cited events (id, occurred_at, text), sorted by id; None if one is missing.
pub fn cited_digest(events: &HashMap<String, EventRow>, cites: &[String]) -> Option<String> {
    let mut ids: Vec<&String> = cites.iter().collect();
    ids.sort();
    ids.dedup();
    let mut parts: Vec<Vec<u8>> = Vec::new();
    for id in ids {
        let e = events.get(id)?;
        parts.push(format!("{}\u{1f}{}\u{1f}{}\u{1e}", e.event_id, e.occurred_at, e.text).into_bytes());
    }
    let refs: Vec<&[u8]> = parts.iter().map(|p| p.as_slice()).collect();
    Some(vl::sha256_hex(&refs))
}

pub struct LogView {
    pub snap: Snapshot,
    pub version: u64,
    pub head: String,
    pub events: HashMap<String, EventRow>,
}

/// Verify the log from disk (as `self_verify` does), then open it. Err = reason it can not be trusted.
pub fn open_verified(owner: &str) -> Result<LogView, String> {
    let base = safety::owner_dir(owner).join("log");
    if !base.exists() {
        return Err("no log exists".into());
    }
    vl::verify_dir(&base).map_err(|e| format!("log verify failed: {e}"))?;
    let log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log open failed").to_string())?;
    let version = log.latest_version();
    let head = log.snapshot_hash(version).unwrap_or_default();
    let snap = log.open_latest();
    let events = snap.rows::<EventRow>().into_iter().map(|e| (e.event_id.clone(), e)).collect();
    Ok(LogView { snap, version, head, events })
}

/// The fact check (A). `now` is an ISO-8601 UTC instant (expiry cut).
pub fn check(owner: &str, c: &Claim, now: &str) -> Value {
    let mut out = json!({ "claim_id": c.claim_id, "text": c.text, "cites": c.cites });
    fn fin(mut o: Value, status: &str, reasons: Vec<String>) -> Value {
        o["status"] = json!(status);
        o["reasons"] = json!(reasons);
        o
    }
    let view = match open_verified(owner) {
        Ok(v) => v,
        Err(e) => {
            out["log_verify"] = json!(e);
            return fin(out, "unsupported", vec![e]);
        }
    };
    out["log_verify"] = json!("OK");
    out["version"] = json!(view.version);
    out["head_hash"] = json!(view.head);
    if c.cites.is_empty() {
        return fin(out, "unsupported", vec!["cites no events".into()]);
    }
    let missing: Vec<&String> = c.cites.iter().filter(|id| !view.events.contains_key(*id)).collect();
    if !missing.is_empty() {
        out["missing"] = json!(missing);
        return fin(out, "unsupported", vec![format!("{} cited event(s) not in the log", missing.len())]);
    }
    if !c.sql.is_empty() {
        if c.result_hash.is_empty() {
            return fin(out, "unsupported", vec!["SQL check has no recorded result hash".into()]);
        }
        match sql_hash(&view.snap, &c.sql) {
            Ok((h, src)) => {
                out["sql_result_hash"] = json!(h);
                out["evidence_source"] = json!(src);
                if h != c.result_hash {
                    return fin(out, "contradicted", vec![format!("SQL check result hash {h} != recorded {}", c.result_hash)]);
                }
            }
            Err(e) => return fin(out, "contradicted", vec![format!("SQL check no longer runs: {e}")]),
        }
    }
    let mut stale = Vec::new();
    if !c.expires_at.is_empty() && c.expires_at.as_str() <= now {
        stale.push(format!("expired at {}", c.expires_at));
    }
    if !c.cited_digest.is_empty() && cited_digest(&view.events, &c.cites).as_deref() != Some(c.cited_digest.as_str()) {
        stale.push("cited events changed since recording".into());
    }
    if !stale.is_empty() {
        return fin(out, "stale", stale);
    }
    fin(out, "verified", vec![])
}

/// Build a claim from tool/thinker arguments (validated; SQL hash and digest filled in by `record`).
pub fn claim_from_args(a: &Value) -> Result<Claim, String> {
    let s = |k: &str| a.get(k).and_then(|v| v.as_str()).map(|x| x.trim().to_string()).unwrap_or_default();
    let cites: Vec<String> = match a.get("cites") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(v)) => v.iter().map(|x| x.as_str().map(|s| s.trim().to_string()).ok_or("'cites' must be an array of event ids")).collect::<Result<_, _>>()?,
        Some(_) => return Err("'cites' must be an array of event ids".into()),
    };
    if cites.iter().any(|c| c.is_empty() || c.contains(',')) {
        return Err("event ids must be non-empty and contain no commas".into());
    }
    let expires_at = match s("expires_at") {
        e if e.is_empty() => e,
        e => vl::normalize_ts(&e)?,
    };
    Ok(Claim { claim_id: s("claim_id"), text: s("text"), cites, sql: s("sql"), result_hash: s("result_hash"), expires_at, origin: "tool".into(), ..Default::default() })
}

/// Record a claim: fills the SQL result hash (if a check is attached and none given), the cited
/// digest and recorded_at, stores it, and returns the check result.
pub fn record(owner: &str, mut c: Claim) -> Result<Value, String> {
    if c.claim_id.is_empty() || c.text.is_empty() {
        return Err("'claim_id' and 'text' are required".into());
    }
    let view = open_verified(owner)?;
    if !c.sql.is_empty() && c.result_hash.is_empty() {
        c.result_hash = sql_hash(&view.snap, &c.sql)?.0;
    }
    c.cited_digest = cited_digest(&view.events, &c.cites).unwrap_or_default();
    c.recorded_at = vl::now_iso();
    drop(view);
    let r = check(owner, &c, &vl::now_iso());
    c.evidence = format!("status={} version={} head={}", r["status"].as_str().unwrap_or(""), r["version"], r["head_hash"].as_str().unwrap_or(""));
    save_claim(owner, &c)?;
    Ok(r)
}

/// (C) Claims that need a re-check: expiry passed, or cited events changed / vanished.
pub fn research_due(owner: &str, now: &str) -> Result<Value, String> {
    let claims = load_claims(owner)?;
    let events: HashMap<String, EventRow> = match open_verified(owner) {
        Ok(v) => v.events,
        Err(e) => return Ok(json!({ "now": now, "error": e, "due": claims.iter().map(|c| json!({"claim_id": c.claim_id, "reason": "log can not be verified"})).collect::<Vec<_>>() })),
    };
    let mut due = Vec::new();
    for c in &claims {
        let mut why = Vec::new();
        if !c.expires_at.is_empty() && c.expires_at.as_str() <= now {
            why.push(format!("expired at {}", c.expires_at));
        }
        match cited_digest(&events, &c.cites) {
            None => why.push("a cited event is no longer in the log".into()),
            Some(d) if !c.cited_digest.is_empty() && d != c.cited_digest => why.push("cited events changed".into()),
            _ => {}
        }
        if !why.is_empty() {
            due.push(json!({ "claim_id": c.claim_id, "text": safety::trunc(&c.text, 120), "expires_at": c.expires_at, "reasons": why }));
        }
    }
    Ok(json!({ "now": now, "claims": claims.len(), "due_count": due.len(), "due": due }))
}

#[cfg(test)]
mod tests;
