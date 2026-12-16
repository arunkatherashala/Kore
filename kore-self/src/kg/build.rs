//! Deterministic graph builders: commit summary file, loop facts, round ledger, vpr claims, decision events.
//! Inputs are read in a fixed order; node and edge identities are content keys, so a second build adds nothing.

use super::{node_id, Edge, Graph, Node};
use crate::versioned::{self as vl, EventRow, NewEvent, PredictionRow, VersionedLog};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const GIT_SOURCE: &str = "kg_git";

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Commit {
    pub id: String,
    pub date: String,
    pub subject: String,
    /// (path, crate)
    pub files: Vec<(String, String)>,
    pub switches: Vec<String>,
    /// (test, "fail" | "fixed")
    pub tests: Vec<(String, String)>,
    /// (benchmark, ratio new/old time)
    pub benches: Vec<(String, f64)>,
}

impl Commit {
    pub fn crates(&self) -> Vec<String> {
        let mut c: Vec<String> = self.files.iter().map(|f| f.1.clone()).collect();
        c.sort();
        c.dedup();
        c
    }
    fn event_text(&self) -> String {
        let files: Vec<String> = self.files.iter().map(|(p, c)| format!("{p} ({c})")).collect();
        let tests: Vec<String> = self.tests.iter().map(|(t, s)| format!("{t} {s}")).collect();
        let benches: Vec<String> = self.benches.iter().map(|(b, r)| format!("{b} x{r}")).collect();
        format!(
            "commit {} {} | files: {} | switches: {} | tests: {} | benches: {}",
            self.id, self.subject, files.join(", "), self.switches.join(", "), tests.join(", "), benches.join(", ")
        )
    }
}

/// Parse the commit summary format of docs/KG_WORLD.md. Blank lines and `#` comments are skipped.
pub fn parse_git_log(text: &str) -> Result<Vec<Commit>, String> {
    let mut out: Vec<Commit> = vec![];
    for (i, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let bad = |m: &str| format!("line {}: {m}: '{l}'", i + 1);
        let w: Vec<&str> = l.split_whitespace().collect();
        if w[0] == "commit" {
            if w.len() < 3 {
                return Err(bad("want 'commit <id> <YYYY-MM-DD> <subject>'"));
            }
            let date = vl::normalize_ts(w[2]).map_err(|e| bad(&e))?;
            out.push(Commit { id: w[1].into(), date, subject: w[3..].join(" "), ..Default::default() });
            continue;
        }
        let c = out.last_mut().ok_or_else(|| bad("record before the first 'commit' line"))?;
        match (w[0], w.len()) {
            ("file", 3) => c.files.push((w[1].into(), w[2].into())),
            ("switch", 2) => c.switches.push(w[1].into()),
            ("test", 3) if w[2] == "fail" || w[2] == "fixed" => c.tests.push((w[1].into(), w[2].into())),
            ("bench", 3) => {
                let r: f64 = w[2].parse().ok().filter(|r: &f64| r.is_finite() && *r > 0.0).ok_or_else(|| bad("ratio must be a positive number"))?;
                c.benches.push((w[1].into(), r));
            }
            _ => return Err(bad("unknown record (commit / file / switch / test / bench)")),
        }
    }
    Ok(out)
}

/// Collects new rows against the existing graph; edges are kept only when their evidence event exists.
pub struct Builder {
    have_nodes: HashSet<String>,
    have_edges: HashSet<(String, String, String, String)>,
    events: HashMap<String, String>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub rejected: usize,
}

impl Builder {
    pub fn new(g: &Graph, events: &[EventRow]) -> Builder {
        Builder {
            have_nodes: g.nodes.iter().map(|n| n.node_id.clone()).collect(),
            have_edges: g.edges.iter().map(|e| e.key()).collect(),
            events: events.iter().map(|e| (e.event_id.clone(), e.occurred_at.clone())).collect(),
            nodes: vec![],
            edges: vec![],
            rejected: 0,
        }
    }

    pub fn node(&mut self, kind: &str, name: &str, attrs: Value, ev: &str) -> String {
        let id = node_id(kind, name);
        if self.have_nodes.insert(id.clone()) {
            let at = self.events.get(ev).cloned().unwrap_or_default();
            self.nodes.push(Node {
                node_id: id.clone(), kind: kind.into(), name: name.into(), attrs: attrs.to_string(),
                first_seen: at.clone(), last_seen: at, source_event: ev.into(),
            });
        }
        id
    }

    pub fn edge(&mut self, src: &str, rel: &str, dst: &str, weight: f64, confidence: f64, ev: &str) {
        let Some(at) = self.events.get(ev).cloned() else {
            self.rejected += 1;
            return;
        };
        let e = Edge {
            src: src.into(), rel: rel.into(), dst: dst.into(), weight, confidence, evidence_event: ev.into(), valid_from: at, valid_to: String::new(),
        };
        if self.have_edges.insert(e.key()) {
            self.edges.push(e);
        }
    }
}

/// Append commit events that are not in the log yet (content-addressed: a re-run adds none).
fn commit_events(log: &mut VersionedLog, owner: &str, commits: &[Commit]) -> Result<Vec<String>, String> {
    let red = crate::redact::Redactor::load(&crate::safety::owner_dir(owner));
    let mut ids = vec![];
    let mut new = vec![];
    for c in commits {
        let r = red.redact(&c.event_text());
        let id = vl::event_id(GIT_SOURCE, &c.date, &r.text);
        if !log.has_event(&id) && !log.is_forgotten(&id) {
            new.push(NewEvent { source: GIT_SOURCE.into(), occurred_at: c.date.clone(), kind: "note".into(), text: r.text.clone(), tags: vec!["kg".into(), format!("commit:{}", c.id)], redacted: r.changed() });
        }
        ids.push(id);
    }
    if !new.is_empty() {
        log.append_events(&new).map_err(|e| e.to_string())?;
    }
    Ok(ids)
}

fn add_commit(b: &mut Builder, c: &Commit, ev: &str) {
    let fix = b.node("fix", &c.id, json!({"subject": c.subject}), ev);
    for (p, cr) in &c.files {
        let crate_id = b.node("crate", cr, json!({}), ev);
        let file = b.node("file", p, json!({"crate": cr}), ev);
        b.edge(&fix, "changes", &file, 1.0, 1.0, ev);
        b.edge(&fix, "changes", &crate_id, 1.0, 1.0, ev);
        b.edge(&file, "depends_on", &crate_id, 1.0, 1.0, ev);
    }
    for sw in &c.switches {
        let s = b.node("switch", sw, json!({}), ev);
        b.edge(&fix, "changes", &s, 1.0, 1.0, ev);
    }
    for (t, st) in &c.tests {
        let tn = b.node("test", t, json!({}), ev);
        b.edge(&fix, if st == "fail" { "breaks" } else { "fixes" }, &tn, 1.0, 1.0, ev);
    }
    for (bn, r) in &c.benches {
        let n = b.node("benchmark_result", bn, json!({}), ev);
        if *r < 0.95 {
            b.edge(&fix, "speeds_up", &n, 1.0 / r, 1.0, ev);
        } else if *r > 1.05 {
            b.edge(&fix, "slows_down", &n, *r, 1.0, ev);
        }
    }
}

fn str_list(s: &str) -> Vec<String> {
    match serde_json::from_str::<Vec<String>>(s) {
        Ok(v) => v,
        Err(_) => s.split(|c| c == ',' || c == ';' || c == ' ').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
    }
}

/// Run every builder and commit one KG version. `git_log`: commit summary text (already read).
pub fn build(owner: &str, git_log: Option<&str>) -> Result<Value, String> {
    let commits = match git_log {
        Some(t) => parse_git_log(t)?,
        None => vec![],
    };
    let mut log = crate::log_tools::open(owner).map_err(|v| v.to_string())?;
    let commit_ids = commit_events(&mut log, owner, &commits)?;
    let snap = log.open_latest();
    let events: Vec<EventRow> = snap.rows();
    let g = super::load(owner, None)?;
    let mut b = Builder::new(&g, &events);
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();

    // 1. commit summary file
    for (c, ev) in commits.iter().zip(&commit_ids) {
        add_commit(&mut b, c, ev);
    }
    counts.insert("commits", commits.len());

    // 2. loop facts (daily/): fact measured_by its source file
    let facts = crate::kore_rows::read(&crate::safety::owner_dir(owner).join("loop_facts.kore"))?;
    for r in &facts {
        let (key, file, ev) = (super::s(r, "key"), super::s(r, "file"), super::s(r, "event_id"));
        if key.is_empty() || ev.is_empty() {
            continue;
        }
        let fact = b.node("fact", &key, json!({"value": super::s(r, "value"), "date": super::s(r, "date")}), &ev);
        if !file.is_empty() {
            let fl = b.node("file", &file, json!({}), &ev);
            b.edge(&fact, "measured_by", &fl, 1.0, 1.0, &ev);
        }
    }
    counts.insert("loop_facts", facts.len());

    // 3. round ledger: round predicted prediction
    let preds: Vec<PredictionRow> = snap.rows::<PredictionRow>().into_iter().filter(|p| p.model_id == crate::round_ledger::MODEL_ID).collect();
    for p in &preds {
        let Some(ev) = str_list(&p.features_cite).into_iter().next() else { continue };
        let round = p.question_id.strip_prefix("round:").and_then(|r| r.strip_suffix(&format!(":{}", p.target))).unwrap_or(&p.question_id).to_string();
        let rn = b.node("round", &round, json!({}), &ev);
        let pn = b.node("prediction", &p.pred_id, json!({"target": p.target, "probs": p.probs}), &ev);
        b.edge(&rn, "predicted", &pn, 1.0, 1.0, &ev);
    }
    counts.insert("round_predictions", preds.len());

    // 4. decision events of the log (recall corpus)
    let mut decisions = 0;
    for e in events.iter().filter(|e| e.kind == "decision") {
        b.node("decision", &e.event_id, json!({}), &e.event_id);
        decisions += 1;
    }
    counts.insert("decision_events", decisions);

    // 5. vpr claims: claim cites the nodes whose source event it cites
    let claims = crate::vpr::load_claims(owner)?;
    let mut by_event: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in g.nodes.iter().chain(b.nodes.iter()) {
        by_event.entry(n.source_event.clone()).or_default().push(n.node_id.clone());
    }
    for c in &claims {
        let Some(first) = c.cites.first() else { continue };
        let cn = b.node("fact", &format!("claim:{}", c.claim_id), json!({"origin": c.origin}), first);
        for ev in &c.cites {
            for dst in by_event.get(ev).cloned().unwrap_or_default() {
                if dst != cn {
                    b.edge(&cn, "cites", &dst, 1.0, 1.0, ev);
                }
            }
        }
    }
    counts.insert("vpr_claims", claims.len());

    let (nn, ne, rejected) = (b.nodes.len(), b.edges.len(), b.rejected);
    let v = super::commit(owner, &b.nodes, &b.edges, snap.version)?;
    let after = super::load(owner, None)?;
    Ok(json!({
        "kg_version": v.unwrap_or(after.version), "created_version": v.is_some(), "nodes_added": nn, "edges_added": ne,
        "edges_rejected_no_evidence": rejected, "nodes_total": after.nodes.len(), "edges_total": after.edges.len(),
        "log_version": snap.version, "inputs": counts,
    }))
}
