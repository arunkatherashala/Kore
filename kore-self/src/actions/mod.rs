//! Actions (docs/ACTIONS.md): the brain proposes concrete actions from its plan; nothing runs until
//! approved (a person, or the owner's autonomy policy for listed kinds); runs have a time budget;
//! every outcome resolves a round prediction, updates a Beta belief and adds KG edges.
//! Queue = replay of `self_action` events in the versioned log (one event per state change).
//! Kinds are an allow-list; there is no kind for push, delete, network or process kills.

use crate::authorize::{self, PolicyState};
use crate::log_tools::{err, text, LOG_LOCK};
use crate::safety;
use crate::versioned::{self as vl, EventRow, NewEvent};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(test)]
#[path = "exit_tests.rs"]
mod exit_tests;

pub const TOOLS: [&str; 5] = ["self_action_propose_next", "self_action_list", "self_action_approve", "self_action_reject", "self_action_run"];
pub const SOURCE: &str = "self_action";
pub const KINDS: [&str; 6] = ["run_tests", "run_benchmark", "write_aru_cases", "ingest_source", "open_work_item", "train_model"];
pub const ROOTS_FILE: &str = "action_roots";
const DEFAULT_BUDGET_S: u64 = 600;
const MAX_BUDGET_S: u64 = 3600;
const SUPPRESS_BELOW: f64 = 0.25;
const RESERVED_BY: [&str; 5] = ["being", "thinker", "self", "policy", "policy:l2"];

#[derive(Clone, Debug, Default)]
pub struct Action {
    pub id: String,
    pub kind: String,
    pub params: BTreeMap<String, String>,
    pub rationale: String,
    pub cites: Vec<String>,
    pub pattern: String,
    pub expected: String,
    pub confidence: f64,
    pub risk: Value,
    pub status: String,
    pub by: String,
    pub result: Value,
    /// (status, event id) in order
    pub trail: Vec<(String, String)>,
}

impl Action {
    fn json(&self) -> Value {
        json!({ "id": self.id, "kind": self.kind, "params": self.params, "rationale": self.rationale, "cites": self.cites,
            "pattern": self.pattern, "expected": self.expected, "confidence": self.confidence, "risk": self.risk,
            "status": self.status, "by": self.by, "result": self.result,
            "evidence": self.trail.iter().map(|(s, e)| json!({"status": s, "event_id": e})).collect::<Vec<_>>() })
    }
}

fn allowed(from: &str, to: &str) -> bool {
    matches!((from, to), ("proposed", "approved") | ("proposed", "rejected") | ("approved", "running") | ("running", "done") | ("running", "failed"))
}

// ─── queue (replay) ─────────────────────────────────────────────────────────

fn tag_of<'a>(tags: &'a str, p: &str) -> Option<&'a str> {
    tags.split(',').map(str::trim).find_map(|t| t.strip_prefix(p))
}

/// Replay the `self_action` state events into actions (sorted by id).
pub fn replay(events: &HashMap<String, EventRow>) -> BTreeMap<String, Action> {
    let mut rows: Vec<(String, u64, &EventRow, Value)> = Vec::new();
    for e in events.values().filter(|e| e.source == SOURCE) {
        let (Some(id), Some(_)) = (tag_of(&e.tags, "action:"), tag_of(&e.tags, "action_status:")) else { continue };
        let Some(js) = e.text.split_once(": ").and_then(|(_, j)| serde_json::from_str::<Value>(j).ok()) else { continue };
        rows.push((id.to_string(), js["seq"].as_u64().unwrap_or(0), e, js));
    }
    rows.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    let mut out: BTreeMap<String, Action> = BTreeMap::new();
    for (id, _, e, js) in rows {
        let st = js["status"].as_str().unwrap_or("").to_string();
        if st == "proposed" {
            let params = js["params"].as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect()).unwrap_or_default();
            let s = |k: &str| js[k].as_str().unwrap_or("").to_string();
            out.insert(id.clone(), Action {
                id: id.clone(), kind: s("kind"), params, rationale: s("rationale"),
                cites: js["cites"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
                pattern: s("pattern"), expected: s("expected"), confidence: js["confidence"].as_f64().unwrap_or(0.5), risk: js["risk"].clone(),
                status: st.clone(), by: String::new(), result: Value::Null, trail: vec![(st, e.event_id.clone())],
            });
            continue;
        }
        let Some(a) = out.get_mut(&id) else { continue };
        if !allowed(&a.status, &st) {
            continue;
        }
        if let Some(b) = js["by"].as_str() {
            a.by = b.to_string();
        }
        if !js["result"].is_null() {
            a.result = js["result"].clone();
        }
        a.status = st.clone();
        a.trail.push((st, e.event_id.clone()));
    }
    out
}

pub(crate) fn open_events(owner: &str) -> Result<HashMap<String, EventRow>, String> {
    match crate::vpr::open_verified(owner) {
        Ok(v) => Ok(v.events),
        Err(e) if e.contains("no log") => Ok(HashMap::new()),
        Err(e) => Err(e),
    }
}

pub(crate) fn append(owner: &str, kind: &str, txt: String, tags: Vec<String>) -> Result<(String, u64), String> {
    let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log open failed").to_string())?;
    let at = vl::now_iso();
    let id = vl::event_id(SOURCE, &at, &txt);
    let info = log.append_events(&[NewEvent { source: SOURCE.into(), occurred_at: at, kind: kind.into(), text: txt, tags, redacted: false }]).map_err(|e| e.to_string())?;
    Ok((info.event_ids.first().cloned().unwrap_or(id), info.version))
}

/// Append one state event for `a` moving to `status`; evidence = the previous state event.
pub(crate) fn transition(owner: &str, a: &mut Action, status: &str, extra: Value) -> Result<(String, u64), String> {
    if !allowed(&a.status, status) {
        return Err(format!("refused: action {} is {}, cannot become {status}", a.id, a.status));
    }
    let mut js = json!({ "status": status, "seq": a.trail.len() });
    if let Value::Object(m) = extra {
        for (k, v) in m {
            js[k] = v;
        }
    }
    let prev = a.trail.last().map(|t| t.1.clone()).unwrap_or_default();
    let tags = vec![format!("action:{}", a.id), format!("action_status:{status}"), format!("action_kind:{}", a.kind), format!("evidence:{prev}")];
    let r = append(owner, "action", format!("action {} {status}: {js}", a.id), tags)?;
    if let Some(b) = js["by"].as_str() {
        a.by = b.to_string();
    }
    if !js["result"].is_null() {
        a.result = js["result"].clone();
    }
    a.status = status.to_string();
    a.trail.push((status.to_string(), r.0.clone()));
    Ok(r)
}

// ─── validation (allow-list) ────────────────────────────────────────────────

fn token_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 120 && s.chars().all(|c| c.is_ascii_alphanumeric() || "_:.-".contains(c))
}

/// Canonical folders listed in `<owner dir>/action_roots` (hand-edited).
pub fn action_roots(owner: &str) -> Vec<PathBuf> {
    let Ok(t) = std::fs::read_to_string(safety::owner_dir(owner).join(ROOTS_FILE)) else { return vec![] };
    t.lines()
        .map(|l| l.trim().trim_matches('"'))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| Path::new(l).canonicalize().ok())
        .filter(|p| p.is_dir())
        .collect()
}

fn resolve_worktree(owner: &str, p: &str) -> Result<PathBuf, String> {
    let c = Path::new(p).canonicalize().map_err(|e| format!("worktree {p}: {e}"))?;
    if !c.is_dir() {
        return Err(format!("worktree {p} is not a folder"));
    }
    if !action_roots(owner).iter().any(|r| c.starts_with(r)) {
        return Err(format!("worktree {p} is outside the allow-list ({ROOTS_FILE})"));
    }
    Ok(c)
}

fn resolve_script(wt: &Path, s: &str) -> Result<PathBuf, String> {
    let p = Path::new(s);
    if p.is_absolute() || p.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(format!("script {s} must be a relative path inside the worktree without '..'"));
    }
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ext != "py" && ext != "sh" {
        return Err(format!("script {s} must end in .py or .sh"));
    }
    let c = wt.join(p).canonicalize().map_err(|e| format!("script {s}: {e}"))?;
    if !c.starts_with(wt) || !c.is_file() {
        return Err(format!("script {s} is not a file inside the worktree"));
    }
    Ok(c)
}

/// (required, optional) param names of an allowed kind.
pub fn param_spec(kind: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match kind {
        "run_tests" => (&["worktree", "crate"], &["filter"]),
        "run_benchmark" => (&["worktree", "script"], &[]),
        "write_aru_cases" => (&[], &[]),
        "ingest_source" => (&["path"], &[]),
        "open_work_item" => (&["title"], &[]),
        "train_model" => (&["corpus"], &["budget_minutes", "threads"]),
        _ => return None,
    })
}

/// Pure part of `validate`: the kind is allowed and every param key is on its allow-list.
pub fn param_keys_ok(kind: &str, params: &BTreeMap<String, String>) -> Result<(), String> {
    let (req, opt) = param_spec(kind).ok_or_else(|| format!("kind '{}' is not allowed", safety::trunc(kind, 40)))?;
    match params.keys().find(|k| !req.contains(&k.as_str()) && !opt.contains(&k.as_str())) {
        Some(k) => Err(format!("param '{}' is not allowed for {kind}", safety::trunc(k, 40))),
        None => Ok(()),
    }
}

/// Check kind + params against the allow-list; returns the normalised params.
pub fn validate(owner: &str, kind: &str, params: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, String> {
    let Some((req, opt)) = param_spec(kind) else {
        return Err(format!("kind '{}' is not allowed (allowed: {})", safety::trunc(kind, 40), KINDS.join(", ")));
    };
    for k in params.keys() {
        if !req.contains(&k.as_str()) && !opt.contains(&k.as_str()) {
            return Err(format!("param '{}' is not allowed for {kind}", safety::trunc(k, 40)));
        }
    }
    for k in req {
        if params.get(*k).map_or(true, |v| v.trim().is_empty()) {
            return Err(format!("{kind} needs param '{k}'"));
        }
    }
    let mut out = params.clone();
    for k in ["crate", "filter"] {
        if let Some(v) = params.get(k) {
            if !token_ok(v) {
                return Err(format!("param {k} has characters outside [A-Za-z0-9_:.-]"));
            }
        }
    }
    if let Some(w) = params.get("worktree") {
        let wt = resolve_worktree(owner, w)?;
        if let Some(s) = params.get("script") {
            resolve_script(&wt, s)?;
        }
        out.insert("worktree".into(), wt.display().to_string());
    }
    if let Some(p) = params.get("path") {
        let c = crate::daily::resolve_source(owner, p).map_err(|e| format!("path {p}: {e}"))?;
        out.insert("path".into(), c.display().to_string());
    }
    if kind == "train_model" {
        out = crate::selftrain::check_params(params)?;
    }
    if let Some(t) = params.get("title") {
        if t.len() > 300 {
            return Err("title is longer than 300 bytes".into());
        }
    }
    Ok(out)
}

/// `action: <kind> key=value ...` inside an event text.
pub fn parse_spec(txt: &str) -> Option<(String, BTreeMap<String, String>)> {
    let low = txt.to_lowercase();
    let i = low.find("action:")?;
    let rest = &txt[i + "action:".len()..];
    let mut it = rest.split_whitespace();
    let kind = it.next()?.to_string();
    let mut params = BTreeMap::new();
    for t in it {
        let (k, v) = t.split_once('=').unwrap_or((t, ""));
        params.insert(k.to_string(), v.to_string());
    }
    Some((kind, params))
}

// ─── beliefs, policy, risk ──────────────────────────────────────────────────

fn posterior(owner: &str, claim: &str) -> f64 {
    let rows = crate::bayes::updates(owner).unwrap_or_default();
    crate::bayes::posterior(&rows, claim, None).mean()
}

pub fn policy_tool(kind: &str) -> String {
    format!("action_{kind}")
}

/// True when the owner's policy lists `action_<kind>` under [L2] and the KILL file is absent.
pub fn auto_approves(owner: &str, kind: &str) -> bool {
    if kind == "train_model" || authorize::kill_active(owner) || !crate::autonomy::envelope::allow_auto(owner) {
        return false;
    }
    matches!(authorize::load_policy(owner), PolicyState::Ok(m) if m.get(&policy_tool(kind)) == Some(&2))
}

fn risk(owner: &str, kind: &str, params: &BTreeMap<String, String>) -> Value {
    let Some(c) = params.get("crate").filter(|_| kind == "run_tests") else { return json!({"source": "none", "level": "unknown"}) };
    match crate::kg::load(owner, None) {
        Ok(g) if !g.nodes.is_empty() => {
            let (items, unknown) = crate::kg::world::predict(&g, &[format!("crate:{c}")]);
            let top: Vec<Value> = items.iter().take(3).map(|i| json!({"target": i.target, "effect": i.effect, "probability": i.probability})).collect();
            json!({"source": "kg_world_predict", "items": top, "unknown": unknown})
        }
        _ => json!({"source": "none", "level": "unknown"}),
    }
}

// ─── tools ──────────────────────────────────────────────────────────────────

fn propose_next(owner: &str, goal: &str) -> Result<Value, String> {
    let plan = crate::vpr::plan::plan_next(owner, goal, &vl::now_iso());
    let events = open_events(owner)?;
    let actions = replay(&events);
    let refused_for: Vec<&str> = events.values().filter(|e| e.source == SOURCE).filter_map(|e| tag_of(&e.tags, "refused_for:")).collect();
    let (mut proposed, mut refused, mut suppressed, mut skipped) = (vec![], vec![], vec![], 0usize);
    for step in plan["steps"].as_array().cloned().unwrap_or_default() {
        let why: Vec<String> = step["why"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let title = step["title"].as_str().unwrap_or("").to_string();
        let Some(src_id) = why.first().cloned() else { skipped += 1; continue };
        let src = events.get(&src_id);
        if src.map_or(false, |e| e.source == SOURCE) || actions.values().any(|a| a.cites.first() == Some(&src_id)) || refused_for.contains(&src_id.as_str()) {
            skipped += 1;
            continue;
        }
        let (kind, raw) = match src.and_then(|e| parse_spec(&e.text)) {
            Some(s) => s,
            None => ("open_work_item".to_string(), BTreeMap::from([("title".to_string(), safety::trunc(&title, 300).to_string())])),
        };
        let params = match validate(owner, &kind, &raw) {
            Ok(p) => p,
            Err(reason) => {
                let txt = format!("action refused at proposal for {src_id}: {reason}");
                let tags = vec!["action_refused".to_string(), format!("refused_for:{src_id}"), format!("evidence:{src_id}")];
                let (ev, _) = append(owner, "action", txt, tags)?;
                refused.push(json!({"source_event": src_id, "kind": safety::trunc(&kind, 40), "reason": reason, "event_id": ev}));
                continue;
            }
        };
        let class = title.split([':', ' ']).next().unwrap_or("step").to_lowercase();
        let pattern = format!("{kind}:{class}");
        let prior = posterior(owner, &format!("action_pattern:{pattern}"));
        if prior < SUPPRESS_BELOW {
            suppressed.push(json!({"source_event": src_id, "pattern": pattern, "prior": prior}));
            continue;
        }
        let confidence = crate::planrank::calibrated_confidence(owner, &kind);
        let pj = serde_json::to_string(&params).unwrap_or_default();
        let id = vl::sha256_hex(&[src_id.as_bytes(), b"|", kind.as_bytes(), b"|", pj.as_bytes()])[..12].to_string();
        let expected = format!("{kind} completes with exit 0 ({})", step["exit_test"].as_str().unwrap_or("no exit test"));
        let mut a = Action {
            id: id.clone(), kind: kind.clone(), params, rationale: title.clone(), cites: why.clone(), pattern, expected, confidence,
            risk: risk(owner, &kind, &raw), status: "proposed".into(), ..Default::default()
        };
        let js = json!({"status": "proposed", "seq": 0, "kind": a.kind, "params": a.params, "rationale": a.rationale, "cites": a.cites,
            "pattern": a.pattern, "expected": a.expected, "confidence": a.confidence, "risk": a.risk});
        let mut tags = vec![format!("action:{id}"), "action_status:proposed".into(), format!("action_kind:{kind}")];
        tags.extend(why.iter().filter(|w| events.contains_key(*w)).map(|w| format!("evidence:{w}")));
        let (ev, _) = append(owner, "action", format!("action {id} proposed: {js}"), tags)?;
        a.trail.push(("proposed".into(), ev));
        let pred = crate::round_ledger::handle("self_round_predict", &json!({"round": format!("action-{id}"), "target": kind, "prediction": a.expected, "confidence": confidence}), owner);
        let pred = pred.map(|v| v["content"][0]["text"].as_str().and_then(|t| serde_json::from_str::<Value>(t).ok()).unwrap_or(Value::Null)).unwrap_or_else(|e| e);
        if auto_approves(owner, &kind) {
            transition(owner, &mut a, "approved", json!({"by": "policy:L2"}))?;
        }
        let mut out = a.json();
        out["prediction"] = pred;
        proposed.push(out);
    }
    Ok(json!({"plan_status": plan["status"], "proposed": proposed, "refused": refused, "suppressed": suppressed, "skipped": skipped}))
}

/// Record a proposed action of `kind` (used by the self-train stage): the round prediction is written
/// FIRST, then the `proposed` state event. Caller holds `LOG_LOCK`. Never auto-approves train_model.
/// Gate helper: the action `id` must exist and its kind must be listed (any tier) in the policy as `action_<kind>`.
pub fn kind_listed_in_policy(owner: &str, id: &str) -> Result<(), String> {
    let events = {
        let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        open_events(owner)?
    };
    let a = replay(&events).remove(id).ok_or_else(|| format!("no action '{id}'"))?;
    match authorize::load_policy(owner) {
        PolicyState::Ok(m) if m.contains_key(&policy_tool(&a.kind)) => Ok(()),
        PolicyState::Ok(_) => Err(format!("action kind '{}' is not listed in the policy as {}", a.kind, policy_tool(&a.kind))),
        _ => Err("policy missing or invalid".into()),
    }
}

pub(crate) fn propose_raw(owner: &str, kind: &str, raw: &BTreeMap<String, String>, rationale: &str, cites: Vec<String>, seed: &str, expected: &str) -> Result<(Action, Value), String> {
    let params = validate(owner, kind, raw)?;
    let events = open_events(owner)?;
    let pj = serde_json::to_string(&params).unwrap_or_default();
    let id = vl::sha256_hex(&[seed.as_bytes(), b"|", kind.as_bytes(), b"|", pj.as_bytes()])[..12].to_string();
    let confidence = crate::planrank::calibrated_confidence(owner, &kind);
    let pred = crate::round_ledger::handle("self_round_predict", &json!({"round": format!("action-{id}"), "target": kind, "prediction": expected, "confidence": confidence}), owner);
    let pred = pred.map(|v| v["content"][0]["text"].as_str().and_then(|t| serde_json::from_str::<Value>(t).ok()).unwrap_or(Value::Null)).unwrap_or_else(|e| e);
    let mut a = Action {
        id: id.clone(), kind: kind.to_string(), params, rationale: rationale.to_string(), cites: cites.clone(), pattern: format!("{kind}:selftrain"),
        expected: expected.to_string(), confidence, risk: json!({"source": "none", "level": "unknown"}), status: "proposed".into(), ..Default::default()
    };
    let js = json!({"status": "proposed", "seq": 0, "kind": a.kind, "params": a.params, "rationale": a.rationale, "cites": a.cites,
        "pattern": a.pattern, "expected": a.expected, "confidence": a.confidence, "risk": a.risk});
    let mut tags = vec![format!("action:{id}"), "action_status:proposed".into(), format!("action_kind:{kind}")];
    tags.extend(cites.iter().filter(|w| events.contains_key(*w)).map(|w| format!("evidence:{w}")));
    let (ev, _) = append(owner, "action", format!("action {id} proposed: {js}"), tags)?;
    a.trail.push(("proposed".into(), ev));
    if auto_approves(owner, kind) {
        transition(owner, &mut a, "approved", json!({"by": "policy:L2"}))?;
    }
    Ok((a, pred))
}

fn decide(owner: &str, id: &str, by: &str, approve: bool, reason: Option<&str>) -> Result<Value, String> {
    if RESERVED_BY.contains(&by.trim().to_lowercase().as_str()) || by.trim().to_lowercase().starts_with("policy") {
        return Err(format!("refused: '{by}' may not approve or reject actions (a person decides)"));
    }
    let events = open_events(owner)?;
    let mut a = replay(&events).remove(id).ok_or_else(|| format!("no action '{id}'"))?;
    let to = if approve { "approved" } else { "rejected" };
    let (ev, _) = transition(owner, &mut a, to, json!({"by": by, "reason": reason}))?;
    let claim = format!("action_pattern:{}", a.pattern);
    let v = crate::bayes::append_update(owner, &claim, approve, 1.0, &ev, (1.0, 1.0))?;
    let mut out = a.json();
    out["pattern_prior"] = json!(posterior(owner, &claim));
    out["belief_version"] = json!(v);
    Ok(out)
}

/// A process to run (built from a validated action; replaced by a shim in tests).
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

#[cfg(test)]
thread_local! {
    pub static SHIM: std::cell::RefCell<Option<fn(&Action) -> Cmd>> = const { std::cell::RefCell::new(None) };
    pub static SHIM_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn build_cmd(a: &Action, owner: &str) -> Result<Cmd, String> {
    let p = validate(owner, &a.kind, &a.params)?; // re-checked at run time (roots may have changed)
    #[cfg(test)]
    if let Some(f) = SHIM.with(|s| *s.borrow()) {
        SHIM_CALLS.with(|c| c.set(c.get() + 1));
        return Ok(f(a));
    }
    let wt = PathBuf::from(&p["worktree"]);
    match a.kind.as_str() {
        "run_tests" => {
            let mut args: Vec<String> = ["test", "--offline", "--release", "-p", &p["crate"]].iter().map(|s| s.to_string()).collect();
            if let Some(f) = p.get("filter") {
                args.push(f.clone());
            }
            Ok(Cmd { program: "cargo".into(), args, cwd: wt })
        }
        "run_benchmark" => {
            let s = resolve_script(&wt, &p["script"])?;
            let prog = if s.extension().map_or(false, |e| e == "py") { "python" } else { "sh" };
            Ok(Cmd { program: prog.into(), args: vec![s.display().to_string()], cwd: wt })
        }
        k => Err(format!("{k} is not a process kind")),
    }
}

/// Run with a time budget: (exit code, timed out, output tail).
pub(crate) fn run_process(c: &Cmd, budget: Duration) -> Result<(Option<i32>, bool, String), String> {
    run_process_env(c, budget, &[])
}

/// `run_process` with extra environment variables (the trainer thread cap).
pub(crate) fn run_process_env(c: &Cmd, budget: Duration, env: &[(String, String)]) -> Result<(Option<i32>, bool, String), String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(&c.program);
    cmd.args(&c.args).current_dir(&c.cwd).envs(env.iter().map(|(k, v)| (k, v))).env_remove("CARGO_TARGET_DIR").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("cannot start {}: {e}", c.program))?;
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let mut readers: Vec<Box<dyn Read + Send>> = vec![];
    if let Some(o) = child.stdout.take() {
        readers.push(Box::new(o));
    }
    if let Some(e) = child.stderr.take() {
        readers.push(Box::new(e));
    }
    let n = readers.len();
    for mut r in readers {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = r.read_to_end(&mut b);
            let _ = tx.send(b);
        });
    }
    let start = Instant::now();
    let (code, timed_out) = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break (s.code(), false);
        }
        if start.elapsed() >= budget {
            let _ = child.kill(); // the runner's own child, at the end of its budget
            let _ = child.wait();
            break (None, true);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // a killed child's own children may still hold the pipes: collect for at most 1 s in total
    let mut out = String::new();
    let deadline = Instant::now() + Duration::from_secs(1);
    for _ in 0..n {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(b) => out.push_str(&String::from_utf8_lossy(&b)),
            Err(_) => break,
        }
    }
    let lines: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut tail: Vec<&str> = lines.iter().filter(|l| l.contains("test result:")).copied().collect();
    tail.extend(lines.iter().rev().take(8).rev().copied());
    Ok((code, timed_out, safety::trunc(&tail.join("\n"), 2000).to_string()))
}

fn run_in_process(owner: &str, a: &Action) -> Result<(Option<i32>, String), String> {
    let p = validate(owner, &a.kind, &a.params)?;
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    match a.kind.as_str() {
        "write_aru_cases" => match crate::aru_writer::write(owner, None, None, false) {
            Ok(v) => Ok((Some(0), format!("written {} new cases {}", v["written"], v["new_cases"].as_array().map_or(0, |x| x.len())))),
            Err(e) => Ok((Some(1), e)),
        },
        "ingest_source" => {
            let path = &p["path"];
            let b = std::fs::read(path).map_err(|e| e.to_string())?;
            let hash = vl::sha256_hex(&[&b]);
            let red = crate::redact::Redactor::load(&safety::owner_dir(owner)).redact(&String::from_utf8_lossy(&b));
            let txt = format!("ingested {path} sha256 {hash}: {}", safety::trunc(&red.text, 4000));
            let (ev, _) = append(owner, "note", txt, vec!["ingest_source".into(), format!("from_action:{}", a.id)])?;
            Ok((Some(0), format!("ingested {path} as event {ev}")))
        }
        "open_work_item" => {
            let (ev, _) = append(owner, "note", format!("open: {}", p["title"]), vec!["open".into(), "work_item".into(), format!("from_action:{}", a.id)])?;
            Ok((Some(0), format!("open work item event {ev}")))
        }
        k => Err(format!("{k} is not an in-process kind")),
    }
}

fn run(owner: &str, id: &str, budget_s: u64) -> Result<Value, String> {
    let mut a = {
        let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        if authorize::kill_active(owner) {
            return Err("refused: kill switch (the KILL file exists)".into());
        }
        let events = open_events(owner)?;
        let mut a = replay(&events).remove(id).ok_or_else(|| format!("no action '{id}'"))?;
        if a.status != "approved" {
            return Err(format!("refused: action {id} is {}; only approved actions run", a.status));
        }
        transition(owner, &mut a, "running", json!({"budget_s": budget_s}))?;
        a
    };
    let start = Instant::now();
    let mut won_override: Option<bool> = None;
    let (code, timed_out, summary) = if a.kind == "train_model" {
        match crate::selftrain::run_action(owner, &a) {
            Ok(r) => {
                won_override = Some(r.promoted);
                (Some(0), false, r.summary)
            }
            Err(e) => (None, e.timed_out, e.msg),
        }
    } else if a.kind == "run_tests" || a.kind == "run_benchmark" {
        match build_cmd(&a, owner).and_then(|c| run_process(&c, Duration::from_secs(budget_s))) {
            Ok(x) => x,
            Err(e) => (None, false, e),
        }
    } else {
        match run_in_process(owner, &a) {
            Ok((c, s)) => (c, start.elapsed() > Duration::from_secs(budget_s), s),
            Err(e) => (None, false, e),
        }
    };
    let ms = start.elapsed().as_millis() as u64;
    let verdict = crate::autonomy::outcome::judge(&a.expected, code, timed_out, &summary);
    let ok = verdict.passed;
    let summary = if timed_out { format!("timed out after {budget_s} s; {summary}") } else { summary };
    let result = json!({"exit_code": code, "timed_out": timed_out, "duration_ms": ms, "summary": summary});
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let status = if ok { "done" } else { "failed" };
    let (ev, log_version) = transition(owner, &mut a, status, json!({"result": result}))?;
    // evaluate: resolve the round prediction, update the belief, add KG edges
    let outcome = crate::round_ledger::handle("self_round_outcome", &json!({"round": format!("action-{}", a.id), "target": a.kind, "outcome": safety::trunc(&summary, 300), "won": won_override.unwrap_or(ok)}), owner);
    let outcome_ok = outcome.is_ok();
    let claim = format!("action_success:{}", a.kind);
    crate::bayes::append_update(owner, &claim, ok, 1.0, &ev, (1.0, 1.0))?;
    let at = vl::now_iso();
    let node = |kind: &str, name: String, attrs: Value| crate::kg::Node {
        node_id: crate::kg::node_id(kind, &name), kind: kind.into(), name, attrs: attrs.to_string(), first_seen: at.clone(), last_seen: at.clone(), source_event: ev.clone(),
    };
    let src = node("decision", format!("action-{}", a.id), json!({"kind": a.kind}));
    let dst = node("test", format!("action-{}-result", a.id), json!({"status": status, "exit_code": code}));
    let edge = crate::kg::Edge {
        src: src.node_id.clone(), rel: "measured_by".into(), dst: dst.node_id.clone(), weight: if ok { 1.0 } else { 0.0 }, confidence: 1.0,
        evidence_event: ev.clone(), valid_from: at.clone(), valid_to: String::new(),
    };
    let kgv = crate::kg::commit(owner, &[src, dst], &[edge], log_version)?;
    crate::autonomy::outcome::after_run(owner, &a, ok && won_override.unwrap_or(true), &verdict.reason, &ev);
    let mut out = a.json();
    out["prediction_resolved"] = json!(outcome_ok);
    out["belief"] = json!({"claim": claim, "mean": posterior(owner, &claim)});
    out["kg_version"] = json!(kgv);
    Ok(out)
}

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let s = |k: &str| a.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let r: Result<Value, String> = (|| {
        safety::validate_owner(owner)?;
        match name {
            "self_action_run" => {
                let id = s("id").ok_or("pass 'id'")?;
                let b = a.get("budget_s").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_BUDGET_S).clamp(1, MAX_BUDGET_S);
                run(owner, id, b)
            }
            _ => {
                let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
                match name {
                    "self_action_propose_next" => propose_next(owner, s("goal").unwrap_or("")),
                    "self_action_list" => {
                        let acts = replay(&open_events(owner)?);
                        let st = s("status");
                        let list: Vec<Value> = acts.values().filter(|x| st.map_or(true, |w| x.status == w)).map(Action::json).collect();
                        Ok(json!({"count": list.len(), "actions": list}))
                    }
                    "self_action_approve" => decide(owner, s("id").ok_or("pass 'id'")?, s("by").ok_or("pass 'by' (who approves)")?, true, None),
                    "self_action_reject" => decide(owner, s("id").ok_or("pass 'id'")?, s("by").ok_or("pass 'by' (who rejects)")?, false, s("reason")),
                    _ => unreachable!(),
                }
            }
        }
    })();
    Some(match r {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

pub fn tool_defs() -> Vec<Value> {
    let id = json!({"type": "string", "description": "action id"});
    vec![
        json!({ "name": "self_action_propose_next",
          "description": "Propose actions from the plan (self_plan_next): steps whose source event holds 'action: <kind> key=value' become that kind, others open_work_item. Allow-listed kinds only (run_tests, run_benchmark, write_aru_cases, ingest_source, open_work_item, train_model: always L3, never auto-approved); bad kinds or params are refused here. Each proposal records a round prediction; it auto-approves only if action_<kind> is under [L2] in autonomy_policy.txt",
          "inputSchema": { "type": "object", "properties": { "goal": {"type": "string"} } } }),
        json!({ "name": "self_action_list",
          "description": "Read-only list of the action queue (replayed from the log): kind, params, rationale, confidence, risk, status, result and the event trail",
          "inputSchema": { "type": "object", "properties": { "status": {"type": "string", "enum": ["proposed", "approved", "rejected", "running", "done", "failed"]} } } }),
        json!({ "name": "self_action_approve",
          "description": "Approve a proposed action (by = who approves; being, thinker, self and policy are refused). Supports the proposal pattern's Beta prior",
          "inputSchema": { "type": "object", "properties": { "id": id, "by": {"type": "string"} }, "required": ["id", "by"] } }),
        json!({ "name": "self_action_reject",
          "description": "Reject a proposed action (recorded with reason); lowers the proposal pattern's Beta prior, and a pattern below 0.25 is not proposed again",
          "inputSchema": { "type": "object", "properties": { "id": id, "by": {"type": "string"}, "reason": {"type": "string"} }, "required": ["id", "by"] } }),
        json!({ "name": "self_action_run",
          "description": "Run an approved action with a time budget (default 600 s, max 3600); captures exit code and summary, resolves its round prediction, updates the belief action_success:<kind> and adds a KG edge. Refused unless approved, and while the KILL file exists",
          "inputSchema": { "type": "object", "properties": { "id": id, "budget_s": {"type": "integer", "minimum": 1, "maximum": 3600} }, "required": ["id"] } }),
    ]
}
