//! Recall v2 (`self_recall_v2`): ranked recall over the versioned event log.
//!
//! The events table of the latest log version is read through the read-only
//! SQL path (tables registered in a `KqlContext`), then ranked by
//! `w_rel * bm25_norm + w_rec * recency + w_imp * importance`. Deterministic:
//! the clock is the newest `recorded_at` in the log (or `as_of`), ties break by
//! event id. See docs/RECALL_V2.md. `self_recall` (memories) is unchanged.

use crate::log_tools::{err, log_err, open, req_str, text};
use crate::versioned as vl;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const TOOLS: [&str; 1] = ["self_recall_v2"];

const K1: f64 = 1.2;
const B: f64 = 0.75;
const LESSON_KINDS: [&str; 5] = ["benchmark", "lesson", "decision", "outcome", "goal"];

#[derive(Debug, Clone)]
pub struct Doc {
    pub event_id: String,
    pub kind: String,
    pub tags: Vec<String>,
    pub recorded_at: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Params {
    pub top_k: usize,
    pub kind: Option<String>,
    pub half_life_days: f64,
    pub as_of: Option<String>,
    pub w_rel: f64,
    pub w_rec: f64,
    pub w_imp: f64,
}

impl Default for Params {
    fn default() -> Self {
        Params { top_k: 5, kind: None, half_life_days: 7.0, as_of: None, w_rel: 1.0, w_rec: 0.3, w_imp: 0.2 }
    }
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub doc: Doc,
    pub bm25: f64,
    pub relevance: f64,
    pub recency: f64,
    pub importance: f64,
    pub score: f64,
}

pub fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_lowercase())
        .collect()
}

pub fn importance(d: &Doc) -> f64 {
    for t in &d.tags {
        if let Some(x) = t.strip_prefix("importance:").and_then(|x| x.trim().parse::<f64>().ok()) {
            return x.clamp(0.0, 1.0);
        }
    }
    let lk = |s: &str| LESSON_KINDS.contains(&s.to_lowercase().as_str());
    if lk(&d.kind) || d.tags.iter().any(|t| lk(t)) { 0.8 } else { 0.5 }
}

fn matches_kind(d: &Doc, k: &str) -> bool {
    let k = k.to_lowercase();
    d.kind.to_lowercase() == k || d.tags.iter().any(|t| t.to_lowercase() == k)
}

/// Days between two ISO-8601 UTC timestamps (b - a); 0 when either does not parse.
fn days_between(a: &str, b: &str) -> f64 {
    match (epoch_secs(a), epoch_secs(b)) {
        (Some(x), Some(y)) => ((y - x) / 86_400.0).max(0.0),
        _ => 0.0,
    }
}

/// Seconds since 1970 for `YYYY-MM-DD[THH:MM[:SS[.fff]]][Z]` (UTC); None otherwise.
fn epoch_secs(s: &str) -> Option<f64> {
    let s = s.trim().trim_end_matches('Z');
    let (date, time) = s.split_once('T').unwrap_or((s, "00:00:00"));
    let mut dp = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, d) = (dp.next()??, dp.next()??, dp.next()??);
    let mut tp = time.split(':');
    let h: f64 = tp.next().unwrap_or("0").parse().ok()?;
    let mi: f64 = tp.next().unwrap_or("0").parse().ok()?;
    let se: f64 = tp.next().unwrap_or("0").parse().ok()?;
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days as f64 * 86_400.0 + h * 3600.0 + mi * 60.0 + se)
}

/// Rank documents for a query. Pure and deterministic.
pub fn rank(docs: &[Doc], query: &str, p: &Params) -> Vec<Hit> {
    let pool: Vec<&Doc> = docs.iter().filter(|d| p.kind.as_deref().map_or(true, |k| matches_kind(d, k))).collect();
    let q: BTreeSet<String> = tokens(query).into_iter().collect();
    if pool.is_empty() || q.is_empty() {
        return vec![];
    }
    let toks: Vec<Vec<String>> = pool.iter().map(|d| tokens(&format!("{} {}", d.text, d.tags.join(" ")))).collect();
    let n = pool.len() as f64;
    let avgdl = (toks.iter().map(|t| t.len()).sum::<usize>() as f64 / n).max(1.0);
    let mut df: BTreeMap<&str, f64> = BTreeMap::new();
    for t in &toks {
        let uniq: BTreeSet<&str> = t.iter().map(|s| s.as_str()).collect();
        for w in uniq {
            if q.contains(w) {
                *df.entry(w).or_default() += 1.0;
            }
        }
    }
    let now = p.as_of.clone().unwrap_or_else(|| pool.iter().map(|d| d.recorded_at.clone()).max().unwrap_or_default());
    let hl = if p.half_life_days > 0.0 { p.half_life_days } else { 7.0 };
    let mut hits: Vec<Hit> = Vec::new();
    for (d, t) in pool.iter().zip(toks.iter()) {
        let dl = t.len() as f64;
        let mut tf: BTreeMap<&str, f64> = BTreeMap::new();
        for w in t {
            if q.contains(w.as_str()) {
                *tf.entry(w.as_str()).or_default() += 1.0;
            }
        }
        let bm25: f64 = tf
            .iter()
            .map(|(w, f)| {
                let dfw = df.get(w).copied().unwrap_or(0.0);
                let idf = ((n - dfw + 0.5) / (dfw + 0.5) + 1.0).ln();
                idf * f * (K1 + 1.0) / (f + K1 * (1.0 - B + B * dl / avgdl))
            })
            .sum();
        if bm25 <= 0.0 {
            continue;
        }
        let recency = 0.5f64.powf(days_between(&d.recorded_at, &now) / hl);
        hits.push(Hit { doc: (*d).clone(), bm25, relevance: 0.0, recency, importance: importance(d), score: 0.0 });
    }
    let max = hits.iter().map(|h| h.bm25).fold(0.0, f64::max);
    for h in &mut hits {
        h.relevance = if max > 0.0 { h.bm25 / max } else { 0.0 };
        h.score = p.w_rel * h.relevance + p.w_rec * h.recency + p.w_imp * h.importance;
    }
    hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.doc.event_id.cmp(&b.doc.event_id)));
    hits.truncate(p.top_k);
    hits
}

pub(crate) fn parse_tags(s: &str) -> Vec<String> {
    match serde_json::from_str::<Vec<String>>(s) {
        Ok(v) => v,
        Err(_) => s.split(|c| c == ',' || c == ';').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect(),
    }
}

/// The events of the owner's latest log version, read through the read-only SQL path.
pub fn load_docs(owner: &str) -> Result<Vec<Doc>, Value> {
    let log = open(owner)?;
    let snap = log.open_latest();
    let block = vl::run_readonly_sql(&snap, "SELECT event_id, kind, tags, recorded_at, text FROM events").map_err(log_err)?;
    Ok(crate::kore_query::block_to_rows(&block)
        .into_iter()
        .filter(|r| r.len() == 5)
        .map(|r| Doc { event_id: r[0].clone(), kind: r[1].clone(), tags: parse_tags(&r[2]), recorded_at: r[3].clone(), text: r[4].clone() })
        .collect())
}

fn r4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

fn num(args: &Value, k: &str, lo: f64, hi: f64, d: f64) -> Result<f64, Value> {
    match args.get(k) {
        None | Some(Value::Null) => Ok(d),
        Some(v) => v.as_f64().filter(|x| x.is_finite() && *x >= lo && *x <= hi).ok_or_else(|| err(format!("'{k}' must be a number {lo}..{hi}"))),
    }
}

pub fn handle(_name: &str, args: &Value, owner: &str) -> Result<Value, Value> {
    let query = req_str(args, "query")?;
    let mut p = Params::default();
    p.top_k = num(args, "top_k", 1.0, 100.0, 5.0)? as usize;
    p.half_life_days = num(args, "half_life_days", 0.001, 36_500.0, 7.0)?;
    p.w_rel = num(args, "w_relevance", 0.0, 10.0, p.w_rel)?;
    p.w_rec = num(args, "w_recency", 0.0, 10.0, p.w_rec)?;
    p.w_imp = num(args, "w_importance", 0.0, 10.0, p.w_imp)?;
    p.kind = args.get("kind").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).map(|s| s.to_string());
    if let Some(a) = args.get("as_of").and_then(|v| v.as_str()) {
        p.as_of = Some(vl::normalize_ts(a).map_err(err)?);
    }
    let docs = load_docs(owner)?;
    let hits = rank(&docs, query, &p);
    Ok(text(json!({
        "query": query,
        "kind": p.kind,
        "half_life_days": p.half_life_days,
        "events_considered": docs.len(),
        "found": hits.len(),
        "results": hits.iter().map(|h| json!({
            "event_id": h.doc.event_id, "kind": h.doc.kind, "tags": h.doc.tags, "recorded_at": h.doc.recorded_at,
            "text": crate::safety::trunc(&h.doc.text, 400),
            "score": r4(h.score),
            "parts": { "bm25": r4(h.bm25), "relevance": r4(h.relevance), "recency": r4(h.recency), "importance": r4(h.importance) },
        })).collect::<Vec<_>>(),
    })))
}

pub fn tool_defs() -> Vec<Value> {
    vec![json!({ "name": "self_recall_v2",
      "description": "Ranked recall over the versioned event log: BM25 keyword relevance plus a recency boost (half-life) and importance, optional kind filter (event kind or tag, so self_ingest kinds like benchmark work). Returns top_k events with event id, kind, recorded_at and every score part. Deterministic; read-only",
      "inputSchema": { "type": "object", "properties": {
        "query": { "type": "string" },
        "top_k": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Default 5" },
        "kind": { "type": "string", "description": "Only events with this kind or tag" },
        "half_life_days": { "type": "number", "description": "Recency half-life in days. Default 7" },
        "as_of": { "type": "string", "description": "ISO-8601 UTC clock for recency. Default: newest recorded_at in the log" },
        "w_relevance": { "type": "number", "description": "Default 1.0" },
        "w_recency": { "type": "number", "description": "Default 0.3" },
        "w_importance": { "type": "number", "description": "Default 0.2" }
      }, "required": ["query"] } })]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(id: &str, kind: &str, tags: &[&str], at: &str, text: &str) -> Doc {
        Doc { event_id: id.into(), kind: kind.into(), tags: tags.iter().map(|s| s.to_string()).collect(), recorded_at: at.into(), text: text.into() }
    }

    #[test]
    fn bm25_beats_raw_counts_and_is_deterministic() {
        let docs = vec![
            d("a", "note", &[], "2026-12-01T00:00:00Z", "the the the the round round round"),
            d("b", "note", &["benchmark"], "2026-12-01T00:00:00Z", "duckdb join round lesson"),
            d("c", "note", &[], "2026-12-01T00:00:00Z", "unrelated prose about the weather"),
        ];
        let p = Params::default();
        let h1 = rank(&docs, "duckdb round lesson", &p);
        assert_eq!(h1[0].doc.event_id, "b");
        assert!(h1.iter().all(|h| h.doc.event_id != "c"));
        let h2 = rank(&docs, "duckdb round lesson", &p);
        assert_eq!(h1.iter().map(|h| &h.doc.event_id).collect::<Vec<_>>(), h2.iter().map(|h| &h.doc.event_id).collect::<Vec<_>>());
        let only = rank(&docs, "round", &Params { kind: Some("benchmark".into()), ..Params::default() });
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].doc.event_id, "b");
    }

    #[test]
    fn recency_half_life() {
        let docs = vec![d("old", "note", &[], "2026-11-24T00:00:00Z", "alpha"), d("new", "note", &[], "2026-12-01T00:00:00Z", "alpha")];
        let h = rank(&docs, "alpha", &Params::default());
        assert_eq!(h[0].doc.event_id, "new");
        assert!((h[1].recency - 0.5).abs() < 1e-9);
        assert!((h[0].recency - 1.0).abs() < 1e-9);
    }
}
