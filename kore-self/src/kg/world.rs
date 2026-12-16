//! Consequence prediction from the graph (docs/KG_WORLD.md, "World model").
//!
//! For a changed component X: F = fixes with `changes X`, n = |F|. For a target Y and effect r (breaks,
//! speeds_up, slows_down): k = fixes in F with `r Y`, c = mean confidence of the cited edges,
//! `p_X(Y) = c * (k + 0.5) / (n + 1)`. Several components combine by noisy-OR (independent causes):
//! `P(Y) = 1 - prod_X (1 - p_X(Y))`. Only targets with k >= 1 are listed; no support means no item.

use super::Graph;
use std::collections::{BTreeMap, BTreeSet};

pub const EFFECTS: [&str; 3] = ["breaks", "speeds_up", "slows_down"];

#[derive(Debug, Clone)]
pub struct Item {
    pub target: String,
    pub effect: String,
    pub probability: f64,
    /// (component node, k, n) per component that supports the item
    pub support: Vec<(String, usize, usize)>,
    pub evidence: Vec<String>,
    /// mean edge weight (speed ratio for speeds_up / slows_down)
    pub mean_weight: f64,
    /// 90% credible interval (docs/BAYES_RL.md): each component is c * Beta(k + 0.5, n - k + 0.5), whose mean is the
    /// point estimate; several components combine by noisy-OR over seeded posterior draws
    pub interval: (f64, f64),
}

/// Fixes that changed `node` (sorted, distinct).
pub fn fixes_changing(g: &Graph, node: &str) -> BTreeSet<String> {
    g.edges.iter().filter(|e| e.rel == "changes" && e.dst == node && e.src.starts_with("fix:")).map(|e| e.src.clone()).collect()
}

/// The component node used for `node`: itself when it has history, else (files only) its crate.
pub fn resolve(g: &Graph, node: &str) -> Option<String> {
    if !fixes_changing(g, node).is_empty() {
        return Some(node.to_string());
    }
    if node.starts_with("file:") {
        let cr = g.edges.iter().find(|e| e.src == node && e.rel == "depends_on").map(|e| e.dst.clone())?;
        if !fixes_changing(g, &cr).is_empty() {
            return Some(cr);
        }
    }
    None
}

/// Items for the changed components (node ids). Components without history are returned in the second value.
pub fn predict(g: &Graph, comps: &[String]) -> (Vec<Item>, Vec<String>) {
    let mut unknown = vec![];
    // (effect, target) -> (prod of 1-p, support, evidence, weights)
    let mut acc: BTreeMap<(String, String), (f64, Vec<(String, usize, usize)>, BTreeSet<String>, Vec<f64>)> = BTreeMap::new();
    // (effect, target) -> posterior parts (c, a, b)
    let mut parts: BTreeMap<(String, String), Vec<(f64, f64, f64)>> = BTreeMap::new();
    let mut used = BTreeSet::new();
    for c in comps {
        let Some(x) = resolve(g, c) else {
            unknown.push(c.clone());
            continue;
        };
        if !used.insert(x.clone()) {
            continue;
        }
        let fixes = fixes_changing(g, &x);
        let n = fixes.len();
        // (effect, target) -> (fixes, confidences, evidence, weights)
        let mut per: BTreeMap<(String, String), (BTreeSet<String>, Vec<f64>, BTreeSet<String>, Vec<f64>)> = BTreeMap::new();
        for e in g.edges.iter().filter(|e| EFFECTS.contains(&e.rel.as_str()) && fixes.contains(&e.src)) {
            let s = per.entry((e.rel.clone(), e.dst.clone())).or_default();
            s.0.insert(e.src.clone());
            s.1.push(e.confidence);
            s.2.insert(e.evidence_event.clone());
            s.3.push(e.weight);
        }
        for (key, (fx, conf, ev, w)) in per {
            let k = fx.len();
            let cbar = conf.iter().sum::<f64>() / conf.len() as f64;
            let p = (cbar * (k as f64 + 0.5) / (n as f64 + 1.0)).clamp(0.0, 1.0);
            parts.entry(key.clone()).or_default().push((cbar.clamp(0.0, 1.0), k as f64 + 0.5, (n as f64 - k as f64).max(0.0) + 0.5));
            let a = acc.entry(key).or_insert((1.0, vec![], BTreeSet::new(), vec![]));
            a.0 *= 1.0 - p;
            a.1.push((x.clone(), k, n));
            a.2.extend(ev);
            a.3.extend(w);
        }
    }
    let mut items: Vec<Item> = acc
        .into_iter()
        .map(|((effect, target), (q, support, ev, w))| Item {
            interval: crate::bayes::noisy_or_interval(&parts[&(effect.clone(), target.clone())], crate::bayes::fnv(&format!("{effect}|{target}")), 4000),
            target,
            effect,
            probability: 1.0 - q,
            support,
            evidence: ev.into_iter().collect(),
            mean_weight: w.iter().sum::<f64>() / w.len().max(1) as f64,
        })
        .collect();
    items.sort_by(|a, b| b.probability.partial_cmp(&a.probability).unwrap_or(std::cmp::Ordering::Equal).then(a.target.cmp(&b.target)).then(a.effect.cmp(&b.effect)));
    (items, unknown)
}
