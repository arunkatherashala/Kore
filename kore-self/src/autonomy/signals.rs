//! L2.1 detectors and the work-item lifecycle.
//!
//! A detector turns one condition into a `Signal` with a stable key and evidence. `sync` makes the log agree
//! with the active signals: one open work item per active key (deduped by the key), items whose signal cleared
//! are closed (`done:<id>` event via `vpr::plan::work_done`). Items are events of source `autonomy`, kind
//! `note`, text `open: [<key>] <title> -- evidence: <detail>`, tags `open,work_item,signal:<key>,evidence:<id>...`.
//! An item closed by someone else while its signal persists is not reopened; it is reopened when the signal
//! cleared and came back.

use crate::actions;
use crate::versioned::{NewEvent, OutcomeRow, PredictionRow};
use crate::vpr::LogView;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

pub const SOURCE: &str = "autonomy";
pub const DISK_LOW_GB: f64 = 20.0;
pub const REGRESSION: f64 = 0.15;
pub const MAX_NEW_ITEMS: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub struct Signal {
    pub key: String,
    pub title: String,
    pub detail: String,
    pub evidence: Vec<String>,
}

pub fn clean(k: &str) -> String {
    k.chars().map(|c| if c == ',' || c.is_whitespace() { '_' } else { c }).collect()
}

fn g(r: &Value, k: &str) -> String {
    r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

/// Some(true) = lower is better, Some(false) = higher is better, None = unknown (from the metric's name).
pub fn direction(key: &str) -> Option<bool> {
    let k = key.to_lowercase();
    let toks: Vec<&str> = k.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    let has = |ws: &[&str]| toks.iter().any(|t| ws.contains(t));
    if has(&["ms", "latency", "time", "sec", "secs", "seconds", "bytes", "size", "mem", "memory", "failed", "errors"]) {
        Some(true)
    } else if has(&["passed", "pass", "speedup", "throughput", "qps", "score", "accuracy", "acc", "hit", "correct"]) {
        Some(false)
    } else {
        None
    }
}

/// Relative worsening of `new` against `old` (positive = worse), None when direction or numbers are unknown.
pub fn worsening(key: &str, old: &str, new: &str) -> Option<f64> {
    let lower = direction(key)?;
    let (o, n): (f64, f64) = (old.trim().parse().ok()?, new.trim().parse().ok()?);
    if o == 0.0 || !o.is_finite() || !n.is_finite() {
        return None;
    }
    Some(if lower { (n - o) / o.abs() } else { (o - n) / o.abs() })
}

pub struct Inputs<'a> {
    pub view: &'a LogView,
    pub facts: &'a [Value],
    pub free_gb: Option<f64>,
    /// (checkout name, old head, new head)
    pub source_changes: &'a [(String, String, String)],
}

fn short(s: &str) -> &str {
    &s[..s.len().min(10)]
}

pub fn detect(inp: &Inputs) -> Vec<Signal> {
    let ev = |ids: &[&str]| -> Vec<String> { ids.iter().filter(|i| !i.is_empty() && inp.view.events.contains_key(**i)).map(|i| i.to_string()).collect() };
    let mut out: Vec<Signal> = Vec::new();

    // failed action (cleared by a later done action of the same kind and params)
    let acts = actions::replay(&inp.view.events);
    let when = |a: &actions::Action| a.trail.last().and_then(|t| inp.view.events.get(&t.1)).map(|e| e.occurred_at.clone()).unwrap_or_default();
    for a in acts.values().filter(|a| a.status == "failed") {
        let fixed = acts.values().any(|b| b.status == "done" && b.kind == a.kind && b.params == a.params && b.id != a.id && when(b) >= when(a));
        if fixed {
            continue;
        }
        let last = a.trail.last().map(|t| t.1.clone()).unwrap_or_default();
        let why = a.result["summary"].as_str().unwrap_or("");
        let mut e = ev(&[&last]);
        e.extend(ev(&a.cites.iter().map(String::as_str).collect::<Vec<_>>()));
        out.push(Signal {
            key: format!("action_failed:{}", a.id),
            title: format!("fix failed action {} ({})", a.id, a.kind),
            detail: format!("action {} failed: exit {} {}", a.id, a.result["exit_code"], crate::safety::trunc(why, 160).replace('\n', " ")),
            evidence: e,
        });
    }

    // loop facts: stale / unsupported / contradicted / regression
    let by_claim: HashMap<String, &Value> = inp.facts.iter().map(|r| (g(r, "claim_id"), r)).collect();
    let current: HashSet<String> = inp.facts.iter().filter(|r| g(r, "status") == "current").map(|r| g(r, "key")).collect();
    for r in inp.facts {
        let (key, status) = (g(r, "key"), g(r, "status"));
        match status.as_str() {
            "stale" | "unsupported" if !current.contains(&key) => out.push(Signal {
                key: format!("fact_{status}:{key}"),
                title: format!("re-check {status} fact {key}"),
                detail: format!("fact {key} = {} is {status}", g(r, "value")),
                evidence: ev(&[&g(r, "event_id")]),
            }),
            "contradicted" => {
                let Some(new) = by_claim.get(&g(r, "superseded_by")).filter(|n| g(n, "status") == "current") else { continue };
                let (old_v, new_v) = (g(r, "value"), g(new, "value"));
                let e = ev(&[&g(r, "event_id"), &g(new, "event_id")]);
                match (direction(&key), worsening(&key, &old_v, &new_v)) {
                    (Some(_), Some(w)) if w > REGRESSION => out.push(Signal {
                        key: format!("bench_regression:{key}:{}", g(new, "claim_id")),
                        title: format!("regression in {key}"),
                        detail: format!("{key} went {old_v} -> {new_v} ({:.1}% worse, limit {:.0}%)", w * 100.0, REGRESSION * 100.0),
                        evidence: e,
                    }),
                    (Some(_), _) => {}
                    (None, _) => out.push(Signal {
                        key: format!("fact_contradicted:{}", g(r, "claim_id")),
                        title: format!("review contradicted fact {key}"),
                        detail: format!("{key} was {old_v}, now {new_v}"),
                        evidence: e,
                    }),
                }
            }
            _ => {}
        }
    }

    // ledger miss: a lost non-action prediction, cleared by a later won one on the same target
    let outs: HashMap<String, OutcomeRow> = inp.view.snap.rows::<OutcomeRow>().into_iter().map(|o| (o.pred_id.clone(), o)).collect();
    let mut by_target: BTreeMap<String, Vec<(String, PredictionRow, bool)>> = BTreeMap::new();
    for p in inp.view.snap.rows::<PredictionRow>().into_iter().filter(|p| p.model_id == crate::round_ledger::MODEL_ID && !p.question_id.starts_with("round:action-")) {
        if let Some(o) = outs.get(&p.pred_id) {
            by_target.entry(p.target.clone()).or_default().push((o.resolved_at.clone(), p.clone(), o.actual == "won"));
        }
    }
    for (target, mut v) in by_target {
        v.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.pred_id.cmp(&b.1.pred_id)));
        for (i, (_, p, won)) in v.iter().enumerate() {
            if *won || v[i + 1..].iter().any(|x| x.2) {
                continue;
            }
            let cites: Vec<String> = serde_json::from_str(&p.features_cite).unwrap_or_default();
            let e = ev(&cites.iter().map(String::as_str).collect::<Vec<_>>());
            out.push(Signal { key: format!("ledger_miss:{}", p.pred_id), title: format!("prediction lost on {target}"), detail: format!("round prediction {} was lost", p.question_id), evidence: e });
        }
    }

    // low disk
    if let Some(gb) = inp.free_gb.filter(|g| *g < DISK_LOW_GB) {
        out.push(Signal { key: "disk_low".into(), title: "free disk is low".into(), detail: format!("free disk {gb:.1} GB is below {DISK_LOW_GB:.0} GB"), evidence: vec![] });
    }

    // changed source checkout
    for (name, old, new) in inp.source_changes {
        out.push(Signal {
            key: format!("source_changed:{}:{}", clean(name), short(new)),
            title: format!("source {name} changed"),
            detail: format!("{name} HEAD {} -> {}", short(old), short(new)),
            evidence: vec![],
        });
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out.dedup_by(|a, b| a.key == b.key);
    out
}

pub struct SyncOut {
    pub opened: Vec<String>,
    pub closed: Vec<String>,
}

fn signal_of(tags: &str) -> Option<&str> {
    tags.split(',').map(str::trim).find_map(|t| t.strip_prefix("signal:"))
}

/// Make the log agree with `active`. `prior` = keys active at the previous detection (persisting-closed rule).
/// Caller holds `LOG_LOCK`.
pub fn sync(owner: &str, view: &LogView, active: &[Signal], prior: &HashSet<String>) -> Result<SyncOut, String> {
    let done: HashSet<String> = view
        .events
        .values()
        .flat_map(|e| e.tags.split(',').filter_map(|t| t.trim().strip_prefix("done:").map(str::to_string)).collect::<Vec<_>>())
        .collect();
    let mut items: BTreeMap<String, Vec<(String, bool)>> = BTreeMap::new(); // key -> (event id, open)
    for e in view.events.values().filter(|e| e.source == SOURCE) {
        if let Some(k) = signal_of(&e.tags) {
            items.entry(k.to_string()).or_default().push((e.event_id.clone(), !done.contains(&e.event_id)));
        }
    }
    let now = crate::versioned::now_iso();
    let mut news: Vec<NewEvent> = Vec::new();
    for s in active {
        let k = clean(&s.key);
        let has = items.get(&k);
        if has.map_or(false, |v| v.iter().any(|x| x.1)) || (has.is_some() && prior.contains(&k)) || news.len() >= MAX_NEW_ITEMS {
            continue;
        }
        let mut tags = vec!["open".to_string(), "work_item".into(), format!("signal:{k}")];
        tags.extend(s.evidence.iter().map(|e| format!("evidence:{e}")));
        let text = format!("open: [{k}] {} -- evidence: {}", s.title, s.detail);
        news.push(NewEvent { source: SOURCE.into(), occurred_at: now.clone(), kind: "note".into(), text, tags, redacted: false });
    }
    let mut out = SyncOut { opened: vec![], closed: vec![] };
    if !news.is_empty() {
        let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log open failed").to_string())?;
        let info = log.append_events(&news).map_err(|e| e.to_string())?;
        out.opened = info.event_ids.clone();
    }
    let active_keys: HashSet<String> = active.iter().map(|s| clean(&s.key)).collect();
    for (k, v) in &items {
        if active_keys.contains(k) {
            continue;
        }
        for (id, _) in v.iter().filter(|x| x.1) {
            if crate::vpr::plan::work_done(owner, id, &format!("signal {k} cleared"), None).is_ok() {
                out.closed.push(id.clone());
            }
        }
    }
    Ok(out)
}
