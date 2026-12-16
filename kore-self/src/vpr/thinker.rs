//! (D) Reasoning seam: a `FactThinker` proposes claims; `propose_verify` turns each proposal into
//! a candidate that must pass the fact check (A) before it is stored, with its evidence.
//!
//! External thinker: `KORE_SELF_VPR_THINKER = http://127.0.0.1:<port>/<path>` (or `http://[::1]:...`).
//! OFF when unset. Only loopback IP literals are accepted (no host names, no other addresses);
//! the client only connects, it never binds a socket. Request: one HTTP/1.0 POST with a JSON-RPC
//! 2.0 body `{"method":"propose","params":{"goal","context"}}`; the reply's `result` is an array of
//! `{claim_id, text, cites, sql?, result_hash?, expires_at?}`.

use super::{check, claim_from_args, cited_digest, open_verified, save_claim, Claim};
use crate::versioned as vl;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

pub const THINKER_ENV: &str = "KORE_SELF_VPR_THINKER";
const MAX_REPLY: u64 = 1 << 20;

pub trait FactThinker {
    fn id(&self) -> String;
    fn propose(&self, goal: &str, context: &Value) -> Result<Vec<Value>, String>;
}

/// Fixed proposals; no model, no network (tests and the default).
#[derive(Debug, Clone, Default)]
pub struct ScriptedFactThinker {
    pub proposals: Vec<Value>,
}

impl FactThinker for ScriptedFactThinker {
    fn id(&self) -> String {
        "scripted-fact-1".into()
    }
    fn propose(&self, _goal: &str, _context: &Value) -> Result<Vec<Value>, String> {
        Ok(self.proposals.clone())
    }
}

#[derive(Debug, Clone)]
pub struct LoopbackThinker {
    pub addr: SocketAddr,
    pub path: String,
    pub timeout: Duration,
}

/// Parse `http://<loopback ip>:<port>[/path]`; anything else is an error.
pub fn parse_loopback_url(url: &str) -> Result<(SocketAddr, String), String> {
    let rest = url.trim().strip_prefix("http://").ok_or("thinker URL must start with http://")?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let addr: SocketAddr = hostport.parse().map_err(|_| format!("thinker address '{hostport}' must be <loopback ip>:<port>"))?;
    let ip: IpAddr = addr.ip();
    if !ip.is_loopback() {
        return Err(format!("thinker address {ip} is not loopback; only 127.0.0.0/8 or ::1 are allowed"));
    }
    if addr.port() == 0 {
        return Err("thinker port must not be 0".into());
    }
    Ok((addr, path))
}

impl LoopbackThinker {
    /// None when the env var is unset or empty (OFF by default).
    pub fn from_env() -> Option<Result<LoopbackThinker, String>> {
        let v = std::env::var(THINKER_ENV).ok().filter(|s| !s.trim().is_empty())?;
        Some(parse_loopback_url(&v).map(|(addr, path)| LoopbackThinker { addr, path, timeout: Duration::from_secs(30) }))
    }
}

impl FactThinker for LoopbackThinker {
    fn id(&self) -> String {
        format!("loopback:{}", self.addr.port())
    }
    fn propose(&self, goal: &str, context: &Value) -> Result<Vec<Value>, String> {
        if !self.addr.ip().is_loopback() {
            return Err("refusing a non-loopback thinker".into());
        }
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "propose", "params": { "goal": goal, "context": context } }).to_string();
        let mut s = TcpStream::connect_timeout(&self.addr, self.timeout).map_err(|e| format!("thinker connect: {e}"))?;
        s.set_read_timeout(Some(self.timeout)).ok();
        s.set_write_timeout(Some(self.timeout)).ok();
        let req = format!("POST {} HTTP/1.0\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}", self.path, self.addr, body.len(), body);
        s.write_all(req.as_bytes()).map_err(|e| format!("thinker write: {e}"))?;
        let mut buf = Vec::new();
        s.take(MAX_REPLY).read_to_end(&mut buf).map_err(|e| format!("thinker read: {e}"))?;
        let text = String::from_utf8_lossy(&buf);
        let json_part = text.split_once("\r\n\r\n").map(|x| x.1).unwrap_or(&text);
        let v: Value = serde_json::from_str(json_part.trim()).map_err(|e| format!("thinker reply is not JSON: {e}"))?;
        v.get("result").and_then(|r| r.as_array()).cloned().ok_or_else(|| "thinker reply has no result array".into())
    }
}

/// propose -> verify: every proposal is checked (A); only `verified` ones are stored (origin
/// `thinker:<id>`, with the check's evidence). Takes `LOG_LOCK` itself.
pub fn propose_verify(owner: &str, thinker: &dyn FactThinker, goal: &str) -> Value {
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let context = match open_verified(owner) {
        Ok(v) => json!({ "version": v.version, "head_hash": v.head, "events": v.events.len() }),
        Err(e) => json!({ "log": e }),
    };
    let proposals = match thinker.propose(goal, &context) {
        Ok(p) => p,
        Err(e) => return json!({ "thinker": thinker.id(), "error": e, "stored": [], "rejected": [] }),
    };
    let now = vl::now_iso();
    let (mut stored, mut rejected) = (Vec::new(), Vec::new());
    for p in proposals {
        let mut c: Claim = match claim_from_args(&p) {
            Ok(c) if !c.claim_id.is_empty() && !c.text.is_empty() => c,
            Ok(_) => {
                rejected.push(json!({ "proposal": p, "status": "unsupported", "reasons": ["claim_id and text are required"] }));
                continue;
            }
            Err(e) => {
                rejected.push(json!({ "proposal": p, "status": "unsupported", "reasons": [e] }));
                continue;
            }
        };
        c.origin = format!("thinker:{}", thinker.id());
        // a proposed SQL check must carry the hash the thinker claims; it is never filled in for it
        let r = check(owner, &c, &now);
        if r["status"] != "verified" {
            rejected.push(json!({ "claim_id": c.claim_id, "status": r["status"], "reasons": r["reasons"] }));
            continue;
        }
        if let Ok(v) = open_verified(owner) {
            c.cited_digest = cited_digest(&v.events, &c.cites).unwrap_or_default();
        }
        c.recorded_at = now.clone();
        c.evidence = format!("status=verified version={} head={} sql_hash={}", r["version"], r["head_hash"].as_str().unwrap_or(""), r["sql_result_hash"].as_str().unwrap_or(""));
        match save_claim(owner, &c) {
            Ok(()) => stored.push(json!({ "claim_id": c.claim_id, "evidence": c.evidence, "cites": c.cites })),
            Err(e) => rejected.push(json!({ "claim_id": c.claim_id, "status": "verified", "reasons": [format!("store failed: {e}")] })),
        }
    }
    json!({ "thinker": thinker.id(), "stored": stored, "rejected": rejected })
}
