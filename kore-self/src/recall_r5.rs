//! Recall r5: the default ranking of `self_recall_v3` (docs/RECALL_R5.md). `ranking: "v3"` keeps the old output.
//!
//! - Ranking: BM25 + query-term coverage (idf weighted) + row-key match + the v3 embeddings.
//! - Dates: `fact_date` (the event's own time, with its basis) and `ingested_at` (when the brain stored it).
//! - Supersession, computed at read time over the append-only log: events that state the same fact form a chain; the
//!   latest is returned, the earlier ones are listed under it. Nothing is changed or deleted.
//! - Abstention: a calibrated confidence that the top result answers the query, and a frozen threshold.

use crate::log_tools::{err, log_err, open, req_str, text};
use crate::recall_v2::{self, Doc};
use crate::recall_v3::{self as v3, Weights};
use crate::safety;
use crate::versioned as vl;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const BASIS_TAG: &str = "date_basis:";
pub const SNAPSHOT_TAG: &str = "snapshot:";
pub const KEY_TAG: &str = "fact_key:";
pub const SUPERSEDES_TAG: &str = "supersedes:";
const MAX_HISTORY: usize = 10;

/// Default weights and abstention model: fitted on the DEV pair only (docs/RECALL_R5.md).
pub const DEFAULT_W: R5Weights = R5Weights { base: Weights { bm25: 0.0, e1: 2.0, e2: 0.5, rec: 0.0, imp: 0.0 }, bm25: 0.5, cov: 2.0, key: 0.5 };
/// Logistic model over (coverage, largest missing idf share, row-key match) of the top result.
pub const ABSTAIN: Abstain = Abstain { bias: -2.17, cov: 2.94, miss: -6.05, key: 1.5, threshold: 0.6 };

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct R5Weights {
    /// Weights of the v3 parts (its BM25 counts function words, so the fact ranking uses `bm25` below instead).
    pub base: Weights,
    /// BM25 over content words.
    pub bm25: f64,
    pub cov: f64,
    pub key: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Abstain {
    pub bias: f64,
    pub cov: f64,
    pub miss: f64,
    pub key: f64,
    pub threshold: f64,
}

impl Abstain {
    pub fn confidence(&self, f: &Lex) -> f64 {
        let z = self.bias + self.cov * f.cov + self.miss * f.miss + self.key * f.key;
        1.0 / (1.0 + (-z).exp())
    }
}

/// One event with the fields recall v2 does not load.
#[derive(Debug, Clone)]
pub struct Rec {
    pub doc: Doc,
    pub occurred_at: String,
    pub source: String,
}

pub fn load(owner: &str) -> Result<Vec<Rec>, Value> {
    let snap = open(owner)?.open_latest();
    let block = vl::run_readonly_sql(&snap, "SELECT event_id, kind, tags, recorded_at, text, occurred_at, source FROM events").map_err(log_err)?;
    Ok(crate::kore_query::block_to_rows(&block)
        .into_iter()
        .filter(|r| r.len() == 7)
        .map(|r| Rec {
            doc: Doc { event_id: r[0].clone(), kind: r[1].clone(), tags: recall_v2::parse_tags(&r[2]), recorded_at: r[3].clone(), text: r[4].clone() },
            occurred_at: r[5].clone(),
            source: r[6].clone(),
        })
        .collect())
}

fn tag<'a>(d: &'a Doc, prefix: &str) -> Option<&'a str> {
    d.tags.iter().find_map(|t| t.strip_prefix(prefix)).map(str::trim).filter(|s| !s.is_empty())
}

// ── Facts and supersession ───────────────────────────────────────────────────

/// `Header: cell` pairs of a table-row unit (`DOC :: Heading :: H1: c1 | H2: c2`), None for other lines.
fn row_cells(body: &str) -> Option<Vec<(&str, &str)>> {
    let cells: Option<Vec<(&str, &str)>> = body.split(" | ").map(|c| c.split_once(':').map(|(h, v)| (h.trim(), v.trim()))).collect();
    cells.filter(|c| c.len() >= 2)
}

/// Identity of one statement line, None when it states no recognisable fact.
/// Digit form: the line with every token that contains a digit masked, if at least one is masked and three words
/// remain ("I have 3 plants at home" -> "I have # plants at home").
/// Value form: `<subject> is|:|= <value>` with at least two subject words and a short value, the value masked, so a
/// word-value change chains too ("my editor is vim" and "my editor is helix" share a key).
fn line_key(body: &str) -> Option<String> {
    let (mut masked, mut words) = (0, 0);
    let t: Vec<&str> = body
        .split_whitespace()
        .map(|w| {
            if w.chars().any(|c| c.is_ascii_digit()) {
                masked += 1;
                "#"
            } else {
                words += usize::from(w.chars().any(char::is_alphabetic));
                w
            }
        })
        .collect();
    if masked > 0 && words >= 3 {
        return Some(format!("line\u{1}{}", t.join(" ")));
    }
    // No ": " form: "Notes about the backup: faster before lunch" is a note heading, not a value statement, and
    // chaining those by subject falsely superseded distinct notes in the meaning-recall benchmark.
    for sep in [" is ", " = "] {
        if let Some((subject, value)) = body.rsplit_once(sep) {
            let subject = subject.trim();
            let value = value.trim().trim_end_matches(['.', '!']);
            let subject_words = subject.split_whitespace().filter(|w| w.chars().any(char::is_alphabetic)).count();
            let value_words = value.split_whitespace().count();
            if subject_words >= 2 && (1..=3).contains(&value_words) && !value.is_empty() {
                return Some(format!("value\u{1}{subject}{sep}#"));
            }
        }
    }
    None
}

/// Identity of the fact a text states, None when it has none.
/// Row: source, document, section, first column with its cell, and the column names. Other structured line and free
/// notes alike: `line_key` of the body, scoped by source (and document/section when structured), so a free note that
/// restates the same fact with a new number or word value supersedes the earlier one instead of both staying current.
pub fn fact_key(r: &Rec) -> Option<String> {
    if let Some(k) = tag(&r.doc, KEY_TAG) {
        return Some(format!("tag\u{1}{k}"));
    }
    let mut p = r.doc.text.splitn(3, " :: ");
    let (doc, head, body) = match (p.next(), p.next(), p.next()) {
        (Some(doc), Some(head), Some(body)) => (doc, head, body),
        _ => ("", "", r.doc.text.as_str()),
    };
    let id = if let Some(cells) = row_cells(body) {
        let heads: Vec<&str> = cells.iter().map(|c| c.0).collect();
        format!("row\u{1}{}\u{1}{}", cells[0].1, heads.join("\u{2}"))
    } else {
        line_key(body)?
    };
    Some([r.source.as_str(), doc, head, &id].join("\u{1}"))
}

/// Chains of events that state the same fact.
pub struct Chains {
    /// For every event, the index of a current (latest) event of its fact; itself when it is current or has no key.
    /// When the newest batch is ambiguous (several current events), a superseded event points at the newest of them.
    pub current: Vec<usize>,
    /// Earlier events of a current event, newest first. The shared history of an ambiguous newest batch is listed
    /// under every one of its current members, so no superseded fact is hidden behind a member that does not surface.
    pub history: HashMap<usize, Vec<usize>>,
}

/// Order: snapshot date when the ingest recorded one, else the fact date; then the time the brain stored it.
/// Events of one key are grouped by ingest batch (snapshot tag, else the stored-at time). Two different texts inside
/// one batch name several facts, so that batch alone never supersedes itself — but it no longer disables the whole
/// chain: a batch is superseded only by a batch whose every event is strictly newer than its every event, and the
/// members of a batch nothing is strictly newer than all stay current. Batches that interleave in time therefore
/// stay current together, and no fact is silently dropped.
pub fn chains(recs: &[Rec]) -> Chains {
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in recs.iter().enumerate() {
        if let Some(k) = fact_key(r) {
            groups.entry(k).or_default().push(i);
        }
    }
    let at = |i: usize| (tag(&recs[i].doc, SNAPSHOT_TAG).unwrap_or(&recs[i].occurred_at), &recs[i].doc.recorded_at, &recs[i].doc.event_id);
    let mut out = Chains { current: (0..recs.len()).collect(), history: HashMap::new() };
    for (_, g) in groups {
        if g.len() < 2 {
            continue;
        }
        let mut batches: Vec<Vec<usize>> = Vec::new();
        let mut batch_of: HashMap<&str, usize> = HashMap::new();
        for i in g {
            let b = tag(&recs[i].doc, SNAPSHOT_TAG).unwrap_or(&recs[i].doc.recorded_at);
            match batch_of.get(b) {
                Some(&n) => batches[n].push(i),
                None => {
                    batch_of.insert(b, batches.len());
                    batches.push(vec![i]);
                }
            }
        }
        // A batch is current when no other batch is strictly newer than all of it.
        let strictly_newer = |a: &[usize], b: &[usize]| a.iter().map(|&i| at(i)).min() > b.iter().map(|&i| at(i)).max();
        let current_batch: Vec<bool> = (0..batches.len()).map(|n| !(0..batches.len()).any(|m| m != n && strictly_newer(&batches[m], &batches[n]))).collect();
        let superseded: Vec<usize> = (0..batches.len()).filter(|&n| !current_batch[n]).collect();
        if superseded.is_empty() {
            continue;
        }
        let representative = batches
            .iter()
            .zip(&current_batch)
            .filter(|(_, &c)| c)
            .flat_map(|(b, _)| b.iter().copied())
            .max_by(|&a, &b| at(a).cmp(&at(b)))
            .expect("a finite set of batches has a current one");
        for &n in &superseded {
            for &i in &batches[n] {
                out.current[i] = representative;
            }
            // List this batch under every current member of each current batch that supersedes it.
            for (m, batch) in batches.iter().enumerate() {
                if current_batch[m] && strictly_newer(batch, &batches[n]) {
                    for &i in batch {
                        out.history.entry(i).or_default().extend_from_slice(&batches[n]);
                    }
                }
            }
        }
        for h in out.history.values_mut() {
            h.sort_by(|&a, &b| at(b).cmp(&at(a)));
            h.dedup();
        }
    }
    // Explicit ingest marker: an event tagged `supersedes:<event_id>` supersedes that event directly, whatever the
    // heuristic keys say, as long as it is strictly newer. The target stays stored and listed as history.
    let by_id: HashMap<&str, usize> = recs.iter().enumerate().map(|(i, r)| (r.doc.event_id.as_str(), i)).collect();
    for (i, r) in recs.iter().enumerate() {
        if let Some(&j) = tag(&r.doc, SUPERSEDES_TAG).and_then(|id| by_id.get(id)) {
            if j != i && at(i) > at(j) {
                let rep = out.current[i];
                out.current[j] = rep;
                let h = out.history.entry(rep).or_default();
                if !h.contains(&j) {
                    h.push(j);
                    h.sort_by(|&a, &b| at(b).cmp(&at(a)));
                }
            }
        }
    }
    out
}

// ── Lexical evidence ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default)]
pub struct Lex {
    /// BM25 over content words, divided by the best value for this query.
    pub bm25: f64,
    /// Share of the query's idf mass whose terms are in the text.
    pub cov: f64,
    /// 1 when the first cell of the table row is named in the query as a phrase.
    pub key: f64,
    /// idf of the rarest query term that is NOT in the text, over the largest possible idf.
    pub miss: f64,
}

/// Question words and prepositions that the v3 stop list lacks: in a corpus of table rows they are rare, so their idf
/// would outweigh the names and numbers a question is about.
const QUESTION_WORDS: [&str; 14] = ["what", "which", "who", "whose", "when", "where", "why", "how", "many", "much", "under", "over", "between", "there"];

fn content(s: &str) -> Vec<String> {
    v3::content_tokens(s).into_iter().filter(|t| !QUESTION_WORDS.contains(&t.as_str())).collect()
}

fn contains_seq(hay: &[String], needle: &[String]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Lexical features of every event, and the idf of each distinct query term.
pub fn lexical(recs: &[Rec], query: &str) -> (Vec<Lex>, Vec<(String, f64)>) {
    let mut terms = content(query);
    terms.sort();
    terms.dedup();
    let toks: Vec<Vec<String>> = recs.iter().map(|r| content(&r.doc.text)).collect();
    let avg = (toks.iter().map(Vec::len).sum::<usize>() as f64 / (recs.len() as f64).max(1.0)).max(1.0);
    let sets: Vec<HashSet<&str>> = toks.iter().map(|t| t.iter().map(String::as_str).collect()).collect();
    let n = recs.len() as f64;
    let idf = |df: f64| ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
    let idfs: Vec<(String, f64)> = terms.iter().map(|t| (t.clone(), idf(sets.iter().filter(|s| s.contains(t.as_str())).count() as f64))).collect();
    let total: f64 = idfs.iter().map(|x| x.1).sum::<f64>().max(1e-9);
    let top = idf(0.0).max(1e-9);
    let full = recall_v2::tokens(query);
    let mut lex: Vec<Lex> = (0..recs.len())
        .map(|i| {
            let (mut hit, mut miss, mut bm25) = (0.0, 0.0f64, 0.0);
            let norm = 1.2 * (0.25 + 0.75 * toks[i].len() as f64 / avg);
            for (t, w) in &idfs {
                if sets[i].contains(t.as_str()) {
                    hit += w;
                    let f = toks[i].iter().filter(|x| *x == t).count() as f64;
                    bm25 += w * f * 2.2 / (f + norm);
                } else {
                    miss = miss.max(*w);
                }
            }
            let key = recs[i].doc.text.splitn(3, " :: ").nth(2).and_then(row_cells).map_or(false, |c| contains_seq(&full, &recall_v2::tokens(c[0].1)));
            Lex { bm25, cov: hit / total, key: f64::from(u8::from(key)), miss: miss / top }
        })
        .collect();
    let best = lex.iter().map(|l| l.bm25).fold(0.0, f64::max).max(1e-9);
    lex.iter_mut().for_each(|l| l.bm25 /= best);
    (lex, idfs)
}

pub fn score(p: &v3::Parts, l: &Lex, w: &R5Weights) -> f64 {
    p.score(&w.base) + w.bm25 * l.bm25 + w.cov * l.cov + w.key * l.key
}

// ── Tool ─────────────────────────────────────────────────────────────────────

fn r4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

fn dated(r: &Rec) -> Value {
    json!({
        "event_id": r.doc.event_id, "source": r.source, "text": safety::trunc(&r.doc.text, 400),
        "fact_date": r.occurred_at, "fact_date_basis": tag(&r.doc, BASIS_TAG).unwrap_or("event_time"), "ingested_at": r.doc.recorded_at,
    })
}

pub fn handle(args: &Value, owner: &str, k: usize, mode: &str) -> Result<Value, Value> {
    let query = req_str(args, "query")?;
    let recs = load(owner)?;
    let docs: Vec<Doc> = recs.iter().map(|r| r.doc.clone()).collect();
    let mut w = match mode {
        "hybrid" => DEFAULT_W,
        m => R5Weights { base: v3::mode_weights(m), bm25: 0.0, cov: 0.0, key: 0.0 },
    };
    let (parts, added, notes) = v3::all_parts(&docs, query, &mut w.base, mode, owner)?;
    let (lex, idfs) = lexical(&recs, query);
    let own: Vec<f64> = parts.iter().zip(&lex).map(|(p, l)| score(p, l, &w)).collect();
    // A chain is ranked by its best member and answered by its current one.
    let ch = chains(&recs);
    let mut best: HashMap<usize, usize> = HashMap::new();
    for i in v3::top_k(&docs, &own, docs.len()) {
        if mode != "bm25" || parts[i].bm25_norm > 0.0 {
            best.entry(ch.current[i]).or_insert(i);
        }
    }
    let mut chained = vec![f64::NEG_INFINITY; docs.len()];
    for (&c, &m) in &best {
        chained[c] = own[m];
    }
    let mut ix = v3::top_k(&docs, &chained, k);
    ix.retain(|&i| chained[i] > f64::NEG_INFINITY);

    let confidence = ix.first().map_or(0.0, |&i| ABSTAIN.confidence(&lex[i]));
    let missing: Vec<&str> = ix.first().map_or(vec![], |&i| {
        let have: HashSet<String> = content(&docs[i].text).into_iter().collect();
        idfs.iter().filter(|(t, _)| !have.contains(t)).map(|(t, _)| t.as_str()).collect()
    });
    let results: Vec<Value> = ix
        .iter()
        .map(|&i| {
            let (d, p, l) = (&docs[i], &parts[i], &lex[i]);
            let mut o = dated(&recs[i]);
            o["kind"] = json!(d.kind);
            o["tags"] = json!(d.tags);
            o["recorded_at"] = json!(d.recorded_at);
            o["score"] = json!(r4(chained[i]));
            o["parts"] = json!({ "bm25_norm": r4(if mode == "hybrid" { l.bm25 } else { p.bm25_norm }), "e1": r4(p.e1), "e2": r4(p.e2), "recency": r4(p.recency), "importance": r4(p.importance),
                "coverage": r4(l.cov), "row_key": l.key, "missing": r4(l.miss) });
            if best[&i] != i {
                o["matched_via"] = json!(docs[best[&i]].event_id);
            }
            if let Some(h) = ch.history.get(&i) {
                o["superseded_count"] = json!(h.len());
                o["superseded"] = h.iter().take(MAX_HISTORY).map(|&j| dated(&recs[j])).collect();
            }
            o
        })
        .collect();
    Ok(text(json!({
        "query": query, "mode": mode, "ranking": "r5",
        "weights": { "bm25": w.base.bm25 + w.bm25, "e1": w.base.e1, "e2": w.base.e2, "recency": w.base.rec, "importance": w.base.imp, "coverage": w.cov, "row_key": w.key },
        "events_considered": docs.len(),
        "vectors_added": { "e1": added.0, "e2": added.1 },
        "notes": notes,
        "abstention": { "abstain": confidence < ABSTAIN.threshold, "confidence": r4(confidence), "threshold": ABSTAIN.threshold, "missing_terms": missing },
        "results": results,
    })))
}
