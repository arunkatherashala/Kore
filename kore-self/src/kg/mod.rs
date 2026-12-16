//! Knowledge graph and world model (docs/KG_WORLD.md, pre-registered).
//!
//! Two typed, append-only, versioned KORE tables under `<owner>/kg/`: `kg_nodes` and `kg_edges`. Version N adds
//! `vNNNNNN_nodes.kore` / `vNNNNNN_edges.kore` and then one manifest row in `versions.kore`; the graph AS OF N is the
//! union of versions 1..=N. Every edge cites an event of the owner's versioned log, checked when it is written.

pub mod build;
pub mod tools;
pub mod world;
#[cfg(test)]
mod tests;

use serde_json::{json, Value};
use std::path::PathBuf;

pub const KINDS: [&str; 12] =
    ["crate", "file", "query_shape", "fix", "switch", "test", "benchmark_result", "rule", "fact", "decision", "round", "prediction"];
pub const RELS: [&str; 11] =
    ["changes", "speeds_up", "slows_down", "breaks", "fixes", "depends_on", "measured_by", "predicted", "contradicts", "supersedes", "cites"];

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub node_id: String,
    pub kind: String,
    pub name: String,
    pub attrs: String,
    pub first_seen: String,
    pub last_seen: String,
    pub source_event: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub src: String,
    pub rel: String,
    pub dst: String,
    pub weight: f64,
    pub confidence: f64,
    pub evidence_event: String,
    pub valid_from: String,
    pub valid_to: String,
}

impl Edge {
    pub fn key(&self) -> (String, String, String, String) {
        (self.src.clone(), self.rel.clone(), self.dst.clone(), self.evidence_event.clone())
    }
}

#[derive(Default, Debug)]
pub struct Graph {
    pub version: u64,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

pub fn node_id(kind: &str, name: &str) -> String {
    format!("{kind}:{name}")
}

pub fn dir(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("kg")
}

fn vfile(owner: &str, v: u64, t: &str) -> PathBuf {
    dir(owner).join(format!("v{v:06}_{t}.kore"))
}

fn s(r: &Value, k: &str) -> String {
    r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

fn f(r: &Value, k: &str) -> f64 {
    r.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0)
}

/// Manifest rows (version, recorded_at, log_version, nodes_added, edges_added), sorted by version.
pub fn versions(owner: &str) -> Result<Vec<Value>, String> {
    let mut v = crate::kore_rows::read(&dir(owner).join("versions.kore"))?;
    v.sort_by_key(|r| r["version"].as_u64().unwrap_or(0));
    Ok(v)
}

/// The graph as of `as_of` (None: latest).
pub fn load(owner: &str, as_of: Option<u64>) -> Result<Graph, String> {
    let vs = versions(owner)?;
    let latest = vs.last().and_then(|r| r["version"].as_u64()).unwrap_or(0);
    let upto = as_of.unwrap_or(latest);
    if upto > latest {
        return Err(format!("as_of_version {upto} does not exist (latest KG version is {latest})"));
    }
    let mut g = Graph { version: upto, ..Default::default() };
    for r in &vs {
        let v = r["version"].as_u64().unwrap_or(0);
        if v == 0 || v > upto {
            continue;
        }
        for n in crate::kore_rows::read(&vfile(owner, v, "nodes"))? {
            g.nodes.push(Node {
                node_id: s(&n, "node_id"), kind: s(&n, "kind"), name: s(&n, "name"), attrs: s(&n, "attrs"),
                first_seen: s(&n, "first_seen"), last_seen: s(&n, "last_seen"), source_event: s(&n, "source_event"),
            });
        }
        for e in crate::kore_rows::read(&vfile(owner, v, "edges"))? {
            g.edges.push(Edge {
                src: s(&e, "src"), rel: s(&e, "rel"), dst: s(&e, "dst"), weight: f(&e, "weight"), confidence: f(&e, "confidence"),
                evidence_event: s(&e, "evidence_event"), valid_from: s(&e, "valid_from"), valid_to: s(&e, "valid_to"),
            });
        }
    }
    Ok(g)
}

/// Write one new version (rows first, manifest row last). Returns the version, or None when there is nothing to add.
pub fn commit(owner: &str, nodes: &[Node], edges: &[Edge], log_version: u64) -> Result<Option<u64>, String> {
    if nodes.is_empty() && edges.is_empty() {
        return Ok(None);
    }
    std::fs::create_dir_all(dir(owner)).map_err(|e| e.to_string())?;
    let mut vs = versions(owner)?;
    let v = vs.last().and_then(|r| r["version"].as_u64()).unwrap_or(0) + 1;
    if !nodes.is_empty() {
        let rows: Vec<Value> = nodes
            .iter()
            .map(|n| json!({"node_id": n.node_id, "kind": n.kind, "name": n.name, "attrs": n.attrs, "first_seen": n.first_seen, "last_seen": n.last_seen, "source_event": n.source_event}))
            .collect();
        crate::kore_rows::write(&vfile(owner, v, "nodes"), &rows)?;
    }
    if !edges.is_empty() {
        let rows: Vec<Value> = edges
            .iter()
            .map(|e| json!({"src": e.src, "rel": e.rel, "dst": e.dst, "weight": e.weight, "confidence": e.confidence, "evidence_event": e.evidence_event, "valid_from": e.valid_from, "valid_to": e.valid_to}))
            .collect();
        crate::kore_rows::write(&vfile(owner, v, "edges"), &rows)?;
    }
    vs.push(json!({"version": v, "recorded_at": crate::versioned::now_iso(), "log_version": log_version, "nodes_added": nodes.len(), "edges_added": edges.len()}));
    crate::kore_rows::write(&dir(owner).join("versions.kore"), &vs)?;
    Ok(Some(v))
}

/// `kg_nodes` / `kg_edges` as DataBlocks (fixed schema, also when empty).
pub fn blocks(g: &Graph) -> (kore_core::DataBlock, kore_core::DataBlock) {
    use kore_core::{Column, DataBlock};
    let ns = |f: fn(&Node) -> &String| -> Vec<Option<String>> { g.nodes.iter().map(|n| Some(f(n).clone())).collect() };
    let es = |f: fn(&Edge) -> &String| -> Vec<Option<String>> { g.edges.iter().map(|e| Some(f(e).clone())).collect() };
    let nodes = DataBlock::new(vec![
        Column::str_col("node_id", ns(|n| &n.node_id)),
        Column::str_col("kind", ns(|n| &n.kind)),
        Column::str_col("name", ns(|n| &n.name)),
        Column::str_col("attrs", ns(|n| &n.attrs)),
        Column::str_col("first_seen", ns(|n| &n.first_seen)),
        Column::str_col("last_seen", ns(|n| &n.last_seen)),
        Column::str_col("source_event", ns(|n| &n.source_event)),
    ])
    .expect("equal-length columns");
    let edges = DataBlock::new(vec![
        Column::str_col("src", es(|e| &e.src)),
        Column::str_col("rel", es(|e| &e.rel)),
        Column::str_col("dst", es(|e| &e.dst)),
        Column::float64("weight", g.edges.iter().map(|e| Some(e.weight)).collect()),
        Column::float64("confidence", g.edges.iter().map(|e| Some(e.confidence)).collect()),
        Column::str_col("evidence_event", es(|e| &e.evidence_event)),
        Column::str_col("valid_from", es(|e| &e.valid_from)),
        Column::str_col("valid_to", es(|e| &e.valid_to)),
    ])
    .expect("equal-length columns");
    (nodes, edges)
}
