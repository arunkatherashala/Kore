//! `self_kg_build`, `self_kg_query`, `self_kg_neighbors`, `self_kg_path`, `self_world_predict` (docs/KG_WORLD.md).

use super::{world, Graph};
use crate::log_tools::{err, text};
use crate::versioned::{self as vl, Batch, NewEvent, NewPrediction, PredictionRow};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};

pub const TOOLS: [&str; 5] = ["self_kg_build", "self_kg_query", "self_kg_neighbors", "self_kg_path", "self_world_predict"];
const WORLD_SOURCE: &str = "kg_world";
const MAX_ROWS: usize = 200;
const MAX_NEIGHBORS: usize = 200;
const MAX_GIT_LOG: u64 = 4 * 1024 * 1024;

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    Some(match run(name, a, owner) {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

fn as_of(a: &Value) -> Result<Option<u64>, String> {
    match a.get("as_of_version") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| "'as_of_version' must be a non-negative integer".into()),
    }
}

fn req<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    a.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| format!("'{k}' is required"))
}

fn run(name: &str, a: &Value, owner: &str) -> Result<Value, String> {
    crate::safety::validate_owner(owner)?;
    match name {
        "self_kg_build" => {
            let log = match a.get("git_log").and_then(|v| v.as_str()) {
                Some(p) => {
                    let path = crate::safety::safe_path_or_err(owner, p)?;
                    let len = std::fs::metadata(&path).map_err(|e| format!("git_log: {e}"))?.len();
                    if len > MAX_GIT_LOG {
                        return Err(format!("git_log is larger than {MAX_GIT_LOG} bytes"));
                    }
                    Some(std::fs::read_to_string(&path).map_err(|e| format!("git_log: {e}"))?)
                }
                None => None,
            };
            super::build::build(owner, log.as_deref())
        }
        "self_kg_query" => query(a, owner),
        "self_kg_neighbors" => neighbors(a, owner),
        "self_kg_path" => path(a, owner),
        _ => predict(a, owner),
    }
}

fn query(a: &Value, owner: &str) -> Result<Value, String> {
    let sql = req(a, "sql")?;
    let clean = vl::sql::check_readonly(sql).map_err(|e| e.to_string())?;
    let g = super::load(owner, as_of(a)?)?;
    let (n, e) = super::blocks(&g);
    let mut ctx = kore_sql::KqlContext::new();
    ctx.register("kg_nodes", n);
    ctx.register("kg_edges", e);
    let b = ctx.query(&clean).map_err(|e| format!("query error: {e}"))?;
    let cols: Vec<String> = b.columns.iter().map(|c| c.name.clone()).collect();
    let rows = vl::sql::block_strings(&b);
    let total = rows.len();
    Ok(json!({"kg_version": g.version, "columns": cols, "rows": rows.into_iter().take(MAX_ROWS).collect::<Vec<_>>(), "row_count": total,
        "note": if total > MAX_ROWS { format!("output cut at {MAX_ROWS} rows; add LIMIT or WHERE") } else { String::new() }}))
}

fn known(g: &Graph, n: &str) -> Result<(), String> {
    if g.nodes.iter().any(|x| x.node_id == n) {
        Ok(())
    } else {
        Err(format!("unknown node '{n}' (node ids are '<kind>:<name>', e.g. crate:kore-sql)"))
    }
}

/// Undirected adjacency: node -> [(other, rel, dir, evidence)].
fn adjacency<'a>(g: &'a Graph, rel: Option<&str>) -> HashMap<&'a str, Vec<(&'a str, &'a str, &'static str, &'a str)>> {
    let mut adj: HashMap<&str, Vec<(&str, &str, &str, &str)>> = HashMap::new();
    for e in g.edges.iter().filter(|e| rel.map_or(true, |r| e.rel == r)) {
        adj.entry(&e.src).or_default().push((&e.dst, &e.rel, "out", &e.evidence_event));
        adj.entry(&e.dst).or_default().push((&e.src, &e.rel, "in", &e.evidence_event));
    }
    adj
}

fn neighbors(a: &Value, owner: &str) -> Result<Value, String> {
    let node = req(a, "node")?;
    let depth = a.get("depth").and_then(|v| v.as_u64()).unwrap_or(1);
    if !(1..=3).contains(&depth) {
        return Err("'depth' must be 1..3".into());
    }
    let rel = a.get("rel").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let g = super::load(owner, as_of(a)?)?;
    known(&g, node)?;
    let adj = adjacency(&g, rel);
    let mut seen: HashSet<&str> = HashSet::from([node]);
    let mut q = VecDeque::from([(node, 0u64)]);
    let mut out = vec![];
    while let Some((n, d)) = q.pop_front() {
        if d == depth {
            continue;
        }
        let mut next = adj.get(n).cloned().unwrap_or_default();
        next.sort();
        for (m, r, dir, ev) in next {
            if seen.insert(m) {
                out.push(json!({"node": m, "depth": d + 1, "via": n, "rel": r, "dir": dir, "evidence_event": ev}));
                q.push_back((m, d + 1));
            }
        }
    }
    let total = out.len();
    out.truncate(MAX_NEIGHBORS);
    Ok(json!({"node": node, "rel": rel, "depth": depth, "kg_version": g.version, "count": total, "neighbors": out}))
}

fn path(a: &Value, owner: &str) -> Result<Value, String> {
    let (from, to) = (req(a, "from")?, req(a, "to")?);
    let g = super::load(owner, as_of(a)?)?;
    known(&g, from)?;
    known(&g, to)?;
    let adj = adjacency(&g, None);
    let mut prev: HashMap<&str, (&str, &str, &str, &str)> = HashMap::new();
    let mut seen: HashSet<&str> = HashSet::from([from]);
    let mut q = VecDeque::from([from]);
    while let Some(n) = q.pop_front() {
        if n == to {
            break;
        }
        let mut next = adj.get(n).cloned().unwrap_or_default();
        next.sort();
        for (m, r, dir, ev) in next {
            if seen.insert(m) {
                prev.insert(m, (n, r, dir, ev));
                q.push_back(m);
            }
        }
    }
    if from != to && !prev.contains_key(to) {
        return Ok(json!({"from": from, "to": to, "status": "no path", "kg_version": g.version}));
    }
    let mut hops = vec![];
    let mut cur = to;
    while cur != from {
        let (p, r, dir, ev) = prev[cur];
        hops.push(json!({"from": p, "rel": r, "dir": dir, "to": cur, "evidence_event": ev}));
        cur = p;
    }
    hops.reverse();
    Ok(json!({"from": from, "to": to, "status": "ok", "hops": hops.len(), "path": hops, "kg_version": g.version}))
}

fn names(v: Option<&Value>) -> Result<Vec<String>, String> {
    match v {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(vec![s.trim().to_string()]),
        Some(Value::Array(a)) => a.iter().map(|x| x.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or_else(|| "component names must be strings".to_string())).collect(),
        _ => Err("component names must be a string or an array of strings".into()),
    }
}

fn r4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

fn predict(a: &Value, owner: &str) -> Result<Value, String> {
    let ch = a.get("change").filter(|c| c.is_object()).ok_or("'change' is required: {crate | file | switch: name or [names]}")?;
    let mut comps = vec![];
    for k in ["crate", "file", "switch"] {
        comps.extend(names(ch.get(k))?.into_iter().map(|n| super::node_id(k, &n)));
    }
    if comps.is_empty() {
        return Err("'change' needs at least one of crate, file, switch".into());
    }
    let top_k = a.get("top_k").and_then(|v| v.as_u64()).unwrap_or(10).clamp(1, 100) as usize;
    let g = super::load(owner, None)?;
    let (mut items, unknown) = world::predict(&g, &comps);
    items.truncate(top_k);
    if items.is_empty() {
        return Ok(json!({"status": "insufficient evidence", "change": comps, "unknown_components": unknown, "kg_version": g.version,
            "note": "the graph has no history that supports a prediction for this change; nothing was invented or recorded"}));
    }
    let now = vl::now_iso();
    let round = match a.get("round") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => format!("world-{}", now.chars().filter(|c| c.is_ascii_digit()).collect::<String>()),
    };
    // record every item in the round ledger (one batch, one statement event)
    let mut log = crate::log_tools::open(owner).map_err(|v| v.to_string())?;
    let existing: HashSet<String> = log.open_latest().rows::<PredictionRow>().into_iter().filter(|p| p.model_id == crate::round_ledger::MODEL_ID).map(|p| p.question_id).collect();
    let st_text = format!("world model prediction round {round} for change {}: {} items", comps.join(", "), items.len());
    let st_id = vl::event_id(WORLD_SOURCE, &now, &st_text);
    let mut batch = Batch::default();
    batch.events.push(NewEvent { source: WORLD_SOURCE.into(), occurred_at: now.clone(), kind: "statement".into(), text: st_text, tags: vec!["kg".into(), format!("round:{round}")], redacted: false });
    let mut skipped = 0;
    for it in &items {
        let target = format!("{}:{}", it.effect, it.target);
        let q = format!("round:{round}:{target}");
        if existing.contains(&q) {
            skipped += 1;
            continue;
        }
        let mut cite = vec![st_id.clone()];
        cite.extend(it.evidence.iter().take(20).cloned());
        let p = r4(it.probability).clamp(0.0, 1.0);
        batch.predictions.push(NewPrediction {
            made_at: now.clone(), question_id: q, target, options: vec!["won".into(), "lost".into()], probs: vec![p, r4(1.0 - p)],
            model_id: crate::round_ledger::MODEL_ID.into(), model_version: "kg_world_v1".into(), features_cite: cite, resolves_by: None,
        });
    }
    let recorded = if batch.predictions.is_empty() { vec![] } else { log.commit_batch(batch).map_err(|e| e.to_string())?.pred_ids };
    let out: Vec<Value> = items
        .iter()
        .map(|it| {
            json!({"target": it.target, "effect": it.effect, "probability": r4(it.probability),
                "interval_90": [r4(it.interval.0.min(it.probability)), r4(it.interval.1.max(it.probability))],
                "support": it.support.iter().map(|(c, k, n)| json!({"component": c, "k": k, "n": n, "text": format!("{k} of {n} changes to {c}")})).collect::<Vec<_>>(),
                "mean_ratio": if it.effect == "breaks" { Value::Null } else { json!(r4(it.mean_weight)) },
                "evidence": it.evidence.iter().take(10).collect::<Vec<_>>()})
        })
        .collect();
    Ok(json!({"status": "ok", "change": comps, "unknown_components": unknown, "round": round, "kg_version": g.version, "items": out,
        "recorded_pred_ids": recorded, "skipped_already_recorded": skipped,
        "method": "p = mean edge confidence * (k + 0.5) / (n + 1) per component; components combined by noisy-OR (independence assumed); answer each with self_round_outcome (won = the effect happened)"}))
}

pub fn tool_defs() -> Vec<Value> {
    let asof = json!({"type": "integer", "minimum": 0, "description": "Read the graph as it was at this KG version"});
    vec![
        json!({"name": "self_kg_build",
          "description": "Build the knowledge graph (typed .kore kg_nodes / kg_edges, versioned) from loop facts, the round ledger, vpr claims, decision events and an optional commit summary file; idempotent, every edge cites a log event",
          "inputSchema": {"type": "object", "properties": {
            "git_log": {"type": "string", "description": "Commit summary file inside the owner dir (format in docs/KG_WORLD.md)"}}}}),
        json!({"name": "self_kg_query",
          "description": "Run one read-only SELECT/WITH over kg_nodes(node_id, kind, name, attrs, first_seen, last_seen, source_event) and kg_edges(src, rel, dst, weight, confidence, evidence_event, valid_from, valid_to)",
          "inputSchema": {"type": "object", "properties": {"sql": {"type": "string"}, "as_of_version": asof}, "required": ["sql"]}}),
        json!({"name": "self_kg_neighbors",
          "description": "Nodes connected to a node (both directions) up to depth 3, optionally through one relation only, with the evidence event of each edge",
          "inputSchema": {"type": "object", "properties": {
            "node": {"type": "string", "description": "Node id '<kind>:<name>'"},
            "rel": {"type": "string", "enum": super::RELS},
            "depth": {"type": "integer", "minimum": 1, "maximum": 3},
            "as_of_version": asof}, "required": ["node"]}}),
        json!({"name": "self_kg_path",
          "description": "Shortest path between two nodes of the knowledge graph (edges in either direction), with the evidence event of each hop",
          "inputSchema": {"type": "object", "properties": {"from": {"type": "string"}, "to": {"type": "string"}, "as_of_version": asof}, "required": ["from", "to"]}}),
        json!({"name": "self_world_predict",
          "description": "Predict which tests and benchmarks a change to a crate, file or switch is likely to affect, with probabilities from graph history (noisy-OR) and cited evidence; every item is recorded in the round ledger; returns insufficient evidence when the graph has no support",
          "inputSchema": {"type": "object", "properties": {
            "change": {"type": "object", "properties": {
              "crate": {"description": "Crate name or list"}, "file": {"description": "File path or list"}, "switch": {"description": "Switch name or list"}}},
            "round": {"type": "string", "description": "Round id for the ledger. Default world-<timestamp>"},
            "top_k": {"type": "integer", "minimum": 1, "maximum": 100}}, "required": ["change"]}}),
    ]
}
