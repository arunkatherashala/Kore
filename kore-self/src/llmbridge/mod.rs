//! LLM as a source (docs/LLM_BRIDGE.md, pre-registered). A model answers the brain's questions through a
//! queue (`<owner>/llm_bridge/asks.kore`); the brain verifies each proposal itself and keeps a Beta posterior
//! per source. Proposal text is data only: it is redacted, truncated, stored, and (for sql/alias) run as one
//! read-only SELECT under verify=all. It never calls tools and never touches policy or files.

#[cfg(test)]
mod tests;

use crate::log_tools::{err, text};
use serde_json::{json, Value};
use std::path::PathBuf;

pub const TOOLS: [&str; 4] = ["self_llm_ask", "self_llm_pending", "self_llm_answer", "self_llm_trust"];
pub const MAX_PENDING: usize = 50;
pub const MAX_QUESTION: usize = 500;
pub const MAX_CONTEXT: usize = 2000;
pub const MAX_PROPOSAL: usize = 4000;
pub const ITEM_CHARS: usize = 200;
pub const DEFAULT_TRUST_MIN: f64 = 0.4;
pub const APPROVALS_FILE: &str = "llm_approvals.txt";
const SOURCE: &str = "llm_bridge";
const KINDS: [&str; 4] = ["sql", "alias", "plan", "explain"];

// ---------- controller keys (default off, fail closed) ----------

pub mod ctl {
    pub const BRIDGE: &str = "llm_bridge";
    pub const TRUST_MIN: &str = "llm_trust_min";
    #[allow(dead_code)]
    pub fn is_key(k: &str) -> bool {
        k == BRIDGE || k == TRUST_MIN
    }
    #[allow(dead_code)]
    pub fn validate_key(k: &str, v: &str) -> Result<(), String> {
        match k {
            BRIDGE if v == "on" || v == "off" => Ok(()),
            BRIDGE => Err(format!("{k} must be on or off")),
            _ => match v.parse::<f64>() {
                Ok(x) if (0.0..=1.0).contains(&x) => Ok(()),
                _ => Err(format!("{k} must be a number from 0 to 1")),
            },
        }
    }
    fn value(text: Option<&str>, key: &str) -> Option<String> {
        let text = text?;
        crate::being::controller::Controller::parse(text).ok()?;
        text.lines().filter_map(|l| l.split('#').next().unwrap_or("").split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_string())
    }
    pub fn on_from_text(text: Option<&str>) -> bool {
        value(text, BRIDGE).as_deref() == Some("on")
    }
    pub fn trust_min_from_text(text: Option<&str>) -> f64 {
        value(text, TRUST_MIN).and_then(|v| v.parse().ok()).unwrap_or(super::DEFAULT_TRUST_MIN)
    }
    pub fn on(owner: &str) -> bool {
        on_from_text(crate::being_v2_tools::load_controller_text(owner).as_deref())
    }
    pub fn trust_min(owner: &str) -> f64 {
        trust_min_from_text(crate::being_v2_tools::load_controller_text(owner).as_deref())
    }
}

// ---------- storage ----------

fn dir(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("llm_bridge")
}
fn asks_path(owner: &str) -> PathBuf {
    dir(owner).join("asks.kore")
}
fn load(owner: &str) -> Result<Vec<Value>, String> {
    crate::kore_rows::read(&asks_path(owner))
}
fn save(owner: &str, rows: &[Value]) -> Result<(), String> {
    std::fs::create_dir_all(dir(owner)).map_err(|e| e.to_string())?;
    crate::kore_rows::write(&asks_path(owner), rows)
}
fn audit(owner: &str, step: &str, body: Value) -> Result<String, String> {
    crate::authorize::append_event_locked(owner, SOURCE, "statement", &body.to_string(), vec![SOURCE.into(), format!("step:{step}")]).map(|r| r.0)
}

// ---------- scrubbing ----------

const SECRET_WORDS: [&str; 10] = ["password", "passwd", "secret", "token", "apikey", "api_key", "api-key", "bearer", "authorization", "credential"];

/// Personal identifiers (the owner's redactor) plus secret-looking text: `word = value` after a secret word,
/// well-known token prefixes, long unbroken key-like runs.
pub fn scrub(owner: &str, s: &str, max: usize) -> String {
    let red = crate::redact::Redactor::load(&crate::safety::owner_dir(owner)).redact(s).text;
    let mut out: Vec<String> = Vec::new();
    let mut hide_next = false;
    for tok in red.split_inclusive(char::is_whitespace) {
        let t = tok.trim();
        let low = t.to_ascii_lowercase();
        let has_word = SECRET_WORDS.iter().any(|w| low.contains(w));
        let kv = low.split_once(|c| c == '=' || c == ':');
        let prefixed = ["sk-", "akia", "ghp_", "xox", "eyj"].iter().any(|p| low.starts_with(p)) && t.len() >= 12;
        let longrun = t.len() >= 32 && t.chars().all(|c| c.is_ascii_alphanumeric() || "+/=-_".contains(c));
        if hide_next || prefixed || longrun {
            out.push("[REDACTED:secret] ".into());
            hide_next = false;
        } else if has_word && kv.map_or(false, |(_, v)| !v.is_empty()) {
            let k = t.split(|c| c == '=' || c == ':').next().unwrap_or("");
            out.push(format!("{k}=[REDACTED:secret] "));
        } else {
            hide_next = has_word && (low.ends_with('=') || low.ends_with(':'));
            out.push(tok.to_string());
        }
    }
    crate::safety::trunc(out.concat().trim(), max).to_string()
}

fn hash_of(kind: &str, q: &str, ctx: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(format!("{kind}\n{q}\n{ctx}").as_bytes());
    h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn src_safe(s: &str) -> String {
    let t: String = s.chars().take(40).map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' { c } else { '_' }).collect();
    if t.is_empty() { "unknown".into() } else { t }
}

fn gs<'a>(r: &'a Value, k: &str) -> &'a str {
    r[k].as_str().unwrap_or("")
}

// ---------- ask ----------

/// Enqueue (or find) an ask. Returns (id, deduped, status).
fn enqueue(owner: &str, kind: &str, question: &str, context: &str, tables: Option<&Value>, expect: Option<&Value>) -> Result<(String, bool, String), String> {
    let q = scrub(owner, question, MAX_QUESTION);
    let c = scrub(owner, context, MAX_CONTEXT);
    if q.is_empty() {
        return Err("'question' is required".into());
    }
    let hash = hash_of(kind, &q, &c);
    let mut rows = load(owner)?;
    if let Some(r) = rows.iter().find(|r| gs(r, "hash") == hash) {
        return Ok((gs(r, "id").to_string(), true, gs(r, "status").to_string()));
    }
    if rows.iter().filter(|r| gs(r, "status") == "pending").count() >= MAX_PENDING {
        return Err(format!("the ask queue is full ({MAX_PENDING} pending): answer or wait"));
    }
    let id = format!("ask-{}", &hash[..8]);
    let mut row = json!({"id": id, "hash": hash, "kind": kind, "status": "pending", "question": q, "context": c, "created_at": crate::versioned::now_iso()});
    if let Some(t) = tables {
        row["tables"] = json!(t.to_string());
    }
    if let Some(e) = expect {
        row["expect"] = json!(e.to_string());
    }
    rows.push(row);
    save(owner, &rows)?;
    audit(owner, "ask", json!({"id": id, "kind": kind, "question": crate::safety::trunc(&q, 100)}))?;
    Ok((id, false, "pending".into()))
}

fn ask_tool(a: &Value, owner: &str) -> Result<Value, String> {
    if !ctl::on(owner) {
        return Err("llm_bridge is off (controller.txt: llm_bridge = on); no ask was stored".into());
    }
    let kind = a.get("kind").and_then(|v| v.as_str()).unwrap_or("sql");
    if !KINDS.contains(&kind) {
        return Err("'kind' must be sql, alias, plan or explain".into());
    }
    let q = a.get("question").and_then(|v| v.as_str()).ok_or("'question' is required")?;
    let c = match a.get("context") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    };
    let (id, deduped, status) = enqueue(owner, kind, q, &c, a.get("tables"), a.get("expect"))?;
    Ok(json!({"id": id, "deduped": deduped, "status": status}))
}

/// Hook for `self_ask_data`: a refusal enqueues one sql ask when the bridge is on. Called inside the log lock.
pub fn on_refusal(owner: &str, question: &str, tables: &[(String, String)]) -> Option<String> {
    if !ctl::on(owner) {
        return None;
    }
    let t: Vec<Value> = tables.iter().map(|(n, p)| json!({"name": n, "path": p})).collect();
    enqueue(owner, "sql", question, "auto: self_ask_data refused", Some(&Value::Array(t)), None).ok().map(|r| r.0)
}

// ---------- pending ----------

fn pending_tool(a: &Value, owner: &str) -> Result<Value, String> {
    let limit = a.get("limit").and_then(|v| v.as_u64()).unwrap_or(10).clamp(1, MAX_PENDING as u64) as usize;
    let rows = load(owner)?;
    let pend: Vec<&Value> = rows.iter().filter(|r| gs(r, "status") == "pending").collect();
    let items: Vec<Value> = pend.iter().take(limit).map(|r| {
        let s = format!("{} [{}] {} | {}", gs(r, "id"), gs(r, "kind"), gs(r, "question"), gs(r, "context"));
        Value::String(s.chars().take(ITEM_CHARS).collect())
    }).collect();
    Ok(json!({"pending": items, "total_pending": pend.len()}))
}

// ---------- trust ----------

fn claim(src: &str) -> String {
    format!("llm_source:{src}")
}
fn r4(x: f64) -> f64 {
    (x * 1e4).round() / 1e4
}

fn trust_tool(a: &Value, owner: &str) -> Result<Value, String> {
    let rows = crate::bayes::updates(owner)?;
    let asks = load(owner)?;
    let min = ctl::trust_min(owner);
    let count = |src: &str, st: &str| asks.iter().filter(|r| gs(r, "source") == src && gs(r, "status") == st).count();
    let mut names: Vec<String> = asks.iter().map(|r| gs(r, "source").to_string()).filter(|s| !s.is_empty()).collect();
    names.sort();
    names.dedup();
    if let Some(s) = a.get("source").and_then(|v| v.as_str()) {
        names = vec![src_safe(s)];
    }
    let list: Vec<Value> = names.iter().map(|n| {
        let p = crate::bayes::posterior(&rows, &claim(n), None);
        let (lo, hi) = p.interval(0.9);
        json!({"source": n, "mean": r4(p.mean()), "interval90": [r4(lo), r4(hi)], "alpha": p.a, "beta": p.b, "evidence_events": p.n,
            "below_threshold": p.mean() < min, "verified": count(n, "verified"), "rejected": count(n, "rejected"),
            "held_for_approval": count(n, "needs_approval"), "suggestions": count(n, "suggestion")})
    }).collect();
    Ok(json!({"threshold": min, "sources": list}))
}

// ---------- answer ----------

fn parse_tables(v: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let owned;
    let arr = match v {
        Some(Value::String(s)) => {
            owned = serde_json::from_str::<Value>(s).map_err(|_| "stored tables are not valid".to_string())?;
            &owned
        }
        Some(x) => x,
        None => return Err("a sql/alias answer needs tables: [{name, path}] (in the ask or the answer)".into()),
    };
    arr.as_array().ok_or("tables must be a list")?.iter()
        .map(|t| Some((t.get("name")?.as_str()?.to_string(), t.get("path")?.as_str()?.to_string())))
        .collect::<Option<Vec<_>>>().ok_or_else(|| "every table needs name and path".to_string())
}

fn cell_eq(a: &str, b: &str) -> bool {
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(x), Ok(y)) => (x - y).abs() <= 1e-6 * x.abs().max(1.0),
        _ => a.trim() == b.trim(),
    }
}
fn cell_str(v: &Value) -> String {
    match v { Value::String(s) => s.clone(), Value::Null => "NULL".into(), x => x.to_string() }
}
fn expect_rows(v: &Value) -> Option<Vec<Vec<String>>> {
    let v = match v { Value::String(s) => serde_json::from_str::<Value>(s).ok()?, x => x.clone() };
    v.as_array()?.iter().map(|r| Some(match r { Value::Array(c) => c.iter().map(cell_str).collect(), x => vec![cell_str(x)] })).collect()
}
fn matches_expect(got: &[Vec<String>], want: &[Vec<String>]) -> bool {
    got.len() == want.len() && got.iter().zip(want).all(|(g, w)| g.len() == w.len() && g.iter().zip(w).all(|(a, b)| cell_eq(a, b)))
}

/// The owner approves by listing an ask id in a hand-written file; no tool writes it.
fn approved(owner: &str, id: &str) -> bool {
    let p = crate::safety::owner_dir(owner).join(APPROVALS_FILE);
    std::fs::read_to_string(p).map(|t| t.lines().any(|l| l.split('#').next().unwrap_or("").trim() == id)).unwrap_or(false)
}

fn answer_tool(a: &Value, owner: &str) -> Result<Value, String> {
    if !ctl::on(owner) {
        return Err("llm_bridge is off (controller.txt: llm_bridge = on); the answer was not stored".into());
    }
    let id = a.get("id").and_then(|v| v.as_str()).ok_or("'id' is required")?;
    let mut rows = load(owner)?;
    let i = rows.iter().position(|r| gs(r, "id") == id).ok_or("unknown ask id")?;
    let status = gs(&rows[i], "status").to_string();
    let kind = gs(&rows[i], "kind").to_string();
    let proposal_in = a.get("proposal").and_then(|v| v.as_str());

    // re-submission without a proposal: apply a held answer the owner approved
    if proposal_in.is_none() && status == "needs_approval" {
        if !approved(owner, id) {
            return Ok(json!({"id": id, "status": "needs_approval", "note": format!("owner approval missing: list the id in {APPROVALS_FILE} by hand")}));
        }
        let src = gs(&rows[i], "source").to_string();
        let out = apply(owner, &rows[i], &src, &kind, true)?;
        rows[i]["status"] = json!("verified");
        rows[i]["evidence"] = json!(out["evidence_hash"].as_str().unwrap_or(""));
        save(owner, &rows)?;
        audit(owner, "approved_apply", json!({"id": id, "source": src}))?;
        return Ok(json!({"id": id, "status": "verified", "applied_after_approval": true, "evidence_hash": out["evidence_hash"], "source": src}));
    }
    if status != "pending" {
        return Err(format!("ask {id} is already {status}"));
    }
    let proposal = scrub(owner, proposal_in.ok_or("'proposal' is required")?, MAX_PROPOSAL);
    if proposal.is_empty() {
        return Err("'proposal' is empty".into());
    }
    let s = a.get("source").ok_or("'source': {name, model, session} is required")?;
    let name = src_safe(s.get("name").and_then(|v| v.as_str()).ok_or("source.name is required")?);
    let model = src_safe(s.get("model").and_then(|v| v.as_str()).unwrap_or("unknown"));
    let session = src_safe(s.get("session").and_then(|v| v.as_str()).unwrap_or("unknown"));
    rows[i]["proposal"] = json!(proposal);
    rows[i]["source"] = json!(name);
    rows[i]["model"] = json!(model);
    rows[i]["session"] = json!(session);
    rows[i]["answered_at"] = json!(crate::versioned::now_iso());
    if let Some(t) = a.get("tables") {
        rows[i]["tables"] = json!(t.to_string());
    }
    if let Some(e) = a.get("expect") {
        rows[i]["expect"] = json!(e.to_string());
    }

    let tag = json!({"name": name, "model": model, "session": session});
    if kind == "plan" || kind == "explain" {
        rows[i]["status"] = json!("suggestion");
        save(owner, &rows)?;
        audit(owner, "suggestion", json!({"id": id, "kind": kind, "source": name}))?;
        return Ok(json!({"id": id, "status": "suggestion", "verified": false, "note": "stored as an unverified suggestion; never a belief or fact", "source": tag}));
    }

    // sql / alias: verify on KORE
    let before = crate::bayes::posterior(&crate::bayes::updates(owner)?, &claim(&name), None);
    let held = before.mean() < ctl::trust_min(owner);
    let tables = parse_tables(rows[i].get("tables"))?;
    let question = gs(&rows[i], "question").to_string();
    let want = rows[i].get("expect").and_then(expect_rows);
    let verdict = verify(owner, &question, &tables, &proposal, want.as_deref());
    let (ok, why) = match &verdict { Ok(_) => (true, "verified".to_string()), Err(e) => (false, e.clone()) };
    let weight = if want.is_some() { 1.0 } else { 0.5 };
    let ev = audit(owner, "verify", json!({"id": id, "source": name, "ok": ok, "why": crate::safety::trunc(&why, 160), "held": held && ok}))?;
    crate::bayes::append_update(owner, &claim(&name), ok, weight, &ev, (1.0, 1.0))?;
    let after = crate::bayes::posterior(&crate::bayes::updates(owner)?, &claim(&name), None);
    let mut out = json!({"id": id, "source": tag, "posterior_mean": r4(after.mean()), "posterior_before": r4(before.mean())});
    if !ok {
        rows[i]["status"] = json!("rejected");
        rows[i]["outcome"] = json!(crate::safety::trunc(&why, 200));
        save(owner, &rows)?;
        out["status"] = json!("rejected");
        out["reason"] = json!(crate::safety::trunc(&why, 200));
        return Ok(out);
    }
    if held {
        rows[i]["status"] = json!("needs_approval");
        save(owner, &rows)?;
        out["status"] = json!("needs_approval");
        out["note"] = json!(format!("source trust {:.3} is below llm_trust_min; verified but nothing applied until the owner lists {id} in {APPROVALS_FILE}", before.mean()));
        return Ok(out);
    }
    let applied = apply(owner, &rows[i], &name, &kind, false)?;
    rows[i]["status"] = json!("verified");
    rows[i]["evidence"] = json!(applied["evidence_hash"].as_str().unwrap_or(""));
    save(owner, &rows)?;
    out["status"] = json!("verified");
    out["evidence_hash"] = applied["evidence_hash"].clone();
    out["event_id"] = applied["event_id"].clone();
    Ok(out)
}

/// Run the proposal read-only under verify=all; Ok when it matches the expectation (when given).
fn verify(owner: &str, question: &str, tables: &[(String, String)], sql: &str, want: Option<&[Vec<String>]>) -> Result<(), String> {
    let a = crate::ask::answer(owner, question, tables, Some(sql), &crate::ask::TemplateProposer)?;
    if a.verify != "ok" {
        return Err(format!("S1 verify: {}", a.verify));
    }
    if let Some(w) = want {
        let got = crate::kore_query::block_to_rows(&a.block);
        if !matches_expect(&got, w) {
            return Err("result differs from the expectation".into());
        }
    }
    Ok(())
}

/// Save a verified answer: the answer event with evidence (self_ask_data path), a source-tagged belief, and for alias the Reasoner lesson.
fn apply(owner: &str, row: &Value, src: &str, kind: &str, confirmed: bool) -> Result<Value, String> {
    let tables = parse_tables(row.get("tables"))?;
    let args = json!({"question": gs(row, "question"), "sql": gs(row, "proposal"),
        "tables": tables.iter().map(|(n, p)| json!({"name": n, "path": p})).collect::<Vec<_>>()});
    let r = crate::ask::handle("self_ask_data", &args, owner).map_err(|e| format!("save failed: {}", e["content"][0]["text"].as_str().unwrap_or("")))?;
    let v: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);
    if kind == "alias" {
        // L3.2: the alias gate (executes, equals the expectation or the owner confirmed, no ambiguity, evidence + rollback)
        let g = crate::aliaslearn::submit(&crate::aliaslearn::Req {
            owner,
            question: gs(row, "question"),
            tables: &tables,
            sql: gs(row, "proposal"),
            expect: row.get("expect").and_then(expect_rows),
            confirmed,
            source: src,
        })?;
        if g["status"] != "applied" && g["status"] != "noop" {
            return Err(format!("alias not applied ({}): {}", g["status"].as_str().unwrap_or("?"), g["reason"].as_str().unwrap_or("")));
        }
    }
    let ehash = v["evidence_hash"].as_str().unwrap_or("").to_string();
    let ev = audit(owner, "saved", json!({"id": gs(row, "id"), "kind": kind, "source": src, "evidence_hash": ehash, "tag": format!("src:{src}")}))?;
    crate::bayes::append_update(owner, &format!("llm_answer:{}", gs(row, "hash")), true, 1.0, &ev, (1.0, 1.0))?;
    Ok(json!({"evidence_hash": ehash, "event_id": ev}))
}

// ---------- registry ----------

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let r = crate::safety::validate_owner(owner).and_then(|_| match name {
        "self_llm_ask" => ask_tool(a, owner),
        "self_llm_pending" => pending_tool(a, owner),
        "self_llm_answer" => answer_tool(a, owner),
        _ => trust_tool(a, owner),
    });
    Some(match r {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

pub fn tool_defs() -> Vec<Value> {
    vec![
        json!({"name": "self_llm_ask",
          "description": "Queue a question for an LLM source (sql, alias, plan or explain); deduped by content hash, secrets and personal data redacted, capped. Needs controller key llm_bridge = on",
          "inputSchema": {"type": "object", "properties": {
            "question": {"type": "string"}, "context": {"type": "string"},
            "kind": {"type": "string", "enum": KINDS},
            "tables": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}, "path": {"type": "string"}}, "required": ["name", "path"]}},
            "expect": {"type": "array", "description": "optional expected result rows, compared with the verified result"}}, "required": ["question"]}}),
        json!({"name": "self_llm_pending",
          "description": "Compact list of pending LLM asks (at most 200 chars per item) for a cheap read by the LLM source",
          "inputSchema": {"type": "object", "properties": {"limit": {"type": "integer", "minimum": 1, "maximum": MAX_PENDING}}}}),
        json!({"name": "self_llm_answer",
          "description": "Give a proposal for an ask with a source tag; sql and alias are run read-only under verify=all and compared with the expectation, then saved with evidence or rejected; plan and explain stay unverified suggestions. A proposal is data only",
          "inputSchema": {"type": "object", "properties": {
            "id": {"type": "string"}, "proposal": {"type": "string"},
            "source": {"type": "object", "properties": {"name": {"type": "string"}, "model": {"type": "string"}, "session": {"type": "string"}}, "required": ["name"]},
            "tables": {"type": "array", "items": {"type": "object"}}, "expect": {"type": "array"}}, "required": ["id"]}}),
        json!({"name": "self_llm_trust",
          "description": "Per-source Beta posterior of the verified share of LLM answers, with counts; a source below llm_trust_min needs owner approval",
          "inputSchema": {"type": "object", "properties": {"source": {"type": "string"}}}}),
    ]
}
