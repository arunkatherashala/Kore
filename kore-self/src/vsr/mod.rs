//! Verified Search Reasoner (docs/VSR.md, pre-registered): question -> SQL by SEARCH over the plans the typed rule
//! grammar can build, never by text generation. Candidate links come from the Reasoner linker and the task model B1
//! ranker; every candidate plan is executed with KORE and sanity-checked; candidates that agree on the result add
//! their mass; the answer is accepted only when the top result group dominates the runner-up and the best candidate
//! clears the score floor. Otherwise it refuses. No LLM, no network, no retraining.

#[cfg(test)]
mod tests;

use crate::reasoner::{raw_tokens, stem, Ln, Out, Reasoner, Refuse, World};
use crate::taskm::{all_cands, evidence, shape_class, Ctx, Models};
use serde_json::json;
use std::collections::BTreeMap;

pub const CTL_KEY: &str = "vsr";
/// top candidates per branched word, and max branched words (fixed, docs/VSR.md)
pub const K: usize = 3;
pub const D: usize = 3;

#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// top result group must hold at least this share of the verified mass
    pub m: f64,
    /// best candidate score floor
    pub s_min: f64,
    /// lexical evidence an unseen word's pick needs ...
    pub e_min: f64,
    /// ... unless its branch probability is at least this
    pub p_oov: f64,
}

/// Chosen on train S1-S3 + dev S4 (docs/VSR.md, Results).
pub const CHOSEN: Params = Params { m: 0.9, s_min: 0.2, e_min: 0.5, p_oov: 0.9 };

pub struct Cand {
    pub out: Out,
    pub score: f64,
    pub picks: Vec<(String, Ln, f64)>,
    pub rows: Option<Vec<Vec<String>>>,
}

pub struct Vsr {
    pub cands: usize,
    pub verified: usize,
    pub agree: usize,
    pub conf: f64,
}

pub type Run<'a> = &'a dyn Fn(&str) -> Option<Vec<Vec<String>>>;

fn is_null(c: &str) -> bool { c.is_empty() || c.eq_ignore_ascii_case("null") }

/// Sanity of an executed result: at least one row, no all-NULL row, no all-NULL column.
pub fn sane(rows: &[Vec<String>]) -> bool {
    if rows.is_empty() { return false; }
    if rows.iter().any(|r| r.iter().all(|c| is_null(c))) { return false; }
    let w = rows[0].len();
    w > 0 && (0..w).all(|j| rows.iter().any(|r| r.get(j).map_or(false, |c| !is_null(c))))
}

fn signature(rows: &[Vec<String>]) -> String {
    let mut v: Vec<String> = rows.iter().map(|r| r.join("\u{1f}")).collect();
    v.sort();
    v.join("\u{1e}")
}

/// Enumerate candidate plans: depth-first over link overrides for the words the rules refuse.
pub fn enumerate(r: &Reasoner, mut m: Option<&mut Models>, q: &str, world: &World, p: &Params) -> Vec<Cand> {
    let raw = raw_tokens(q);
    let b2 = match m.as_deref_mut() { Some(m) => m.intent(q), None => vec![] };
    let ctx = Ctx { raw: raw.clone(), b2: b2.clone() };
    let mut out = Vec::new();
    let mut stack: Vec<(BTreeMap<String, Ln>, Vec<(String, Ln, f64)>, f64)> = vec![(BTreeMap::new(), vec![], 1.0)];
    let mut calls = 0;
    while let Some((ov, picks, pr)) = stack.pop() {
        calls += 1;
        if calls > 64 { break; }
        match r.reason(q, world, &ov) {
            Ok(o) => {
                let shape = o.plan["shape"].as_str().unwrap_or("");
                let sh = shape_class(shape, &o.sql).and_then(|s| b2.get(s).copied()).unwrap_or(0.5);
                out.push(Cand { score: pr * (0.2 + 0.8 * sh), out: o, picks, rows: None });
            }
            Err(Refuse::Other(_)) => {}
            Err(e) => {
                if picks.len() >= D { continue; }
                let (w, cands) = match &e {
                    Refuse::Unknown(w) => (w.clone(), all_cands(world)),
                    Refuse::Tie(w, o) if o.len() > 1 => (w.clone(), o.clone()),
                    _ => continue,
                };
                let Some(pos) = raw.iter().position(|x| *x == w) else { continue };
                if ov.contains_key(&stem(&w)) { continue; }
                let probs = match m.as_deref_mut() {
                    Some(m) => m.rank(&w, pos, &ctx, &cands, world),
                    None => {
                        let mut z: Vec<f64> = cands.iter().map(|l| evidence(&w, l) * 5.0).collect();
                        crate::learners::softmax(&mut z);
                        z
                    }
                };
                let mut idx: Vec<usize> = (0..cands.len()).collect();
                idx.sort_by(|a, b| probs[*b].total_cmp(&probs[*a]));
                for &i in idx.iter().take(K) {
                    let pk = probs[i];
                    let unseen = m.as_deref().map_or(true, |m| m.alias.get(&w, &cands[i]).1 == 0.0);
                    if unseen && evidence(&w, &cands[i]) < p.e_min && pk < p.p_oov { continue; }
                    let mut ov2 = ov.clone();
                    ov2.insert(stem(&w), cands[i].clone());
                    let mut picks2 = picks.clone();
                    picks2.push((w.clone(), cands[i].clone(), pk));
                    stack.push((ov2, picks2, pr * pk));
                }
            }
        }
    }
    out
}

/// Search, execute, verify, group by result, accept or refuse.
pub fn answer(r: &Reasoner, mut m: Option<&mut Models>, q: &str, world: &World, run: Run, p: &Params) -> Result<(Out, Vsr), Refuse> {
    if let Some(w) = m.as_deref().and_then(|m| m.weak_fuzzy(q, world)) {
        return Err(Refuse::Other(format!("vsr: '{w}' only matches a column by a one-letter change of a 4-letter word")));
    }
    let mut cands = enumerate(r, m.as_deref_mut(), q, world, p);
    let n = cands.len();
    if n == 0 { return Err(Refuse::Other("vsr: no candidate plan".into())); }
    for c in cands.iter_mut() {
        c.rows = run(&c.out.sql).filter(|rows| sane(rows));
    }
    cands.retain(|c| c.rows.is_some());
    if cands.is_empty() { return Err(Refuse::Other("vsr: no candidate passed verification".into())); }
    let mut groups: BTreeMap<String, (f64, usize, usize)> = BTreeMap::new(); // sig -> (mass, best idx, size)
    let mut best_of: BTreeMap<String, f64> = BTreeMap::new();
    for (i, c) in cands.iter().enumerate() {
        let sig = signature(c.rows.as_ref().unwrap());
        let e = groups.entry(sig.clone()).or_insert((0.0, i, 0));
        e.0 += c.score;
        e.2 += 1;
        let b = best_of.entry(sig.clone()).or_insert(0.0);
        if c.score > *b { *b = c.score; e.1 = i; }
    }
    let total: f64 = groups.values().map(|g| g.0).sum();
    let (_, &(mass, bi, size)) = groups.iter().max_by(|a, b| a.1 .0.total_cmp(&b.1 .0)).unwrap();
    let conf = mass / total.max(1e-12);
    let best = &cands[bi];
    if conf < p.m { return Err(Refuse::Other(format!("vsr: top result holds {conf:.2} of the mass < {:.2}", p.m))); }
    if best.score < p.s_min { return Err(Refuse::Other(format!("vsr: best score {:.2} < {:.2}", best.score, p.s_min))); }
    let info = Vsr { cands: n, verified: cands.len(), agree: size, conf };
    let c = cands.swap_remove(bi);
    let mut o = c.out;
    o.plan["vsr"] = json!({
        "candidates": n, "verified": info.verified, "agree": size, "confidence": (conf * 1000.0).round() / 1000.0,
        "score": (c.score * 1000.0).round() / 1000.0,
        "picks": c.picks.iter().map(|x| json!({"token": x.0, "matched": x.1.enc(), "p": (x.2 * 1000.0).round() / 1000.0})).collect::<Vec<_>>(),
    });
    Ok((o, info))
}

/// True only when the owner's controller.txt parses and sets `vsr = on` (fail closed, default off).
pub fn enabled_from_text(text: Option<&str>) -> bool {
    let Some(text) = text else { return false };
    if crate::being::controller::Controller::parse(text).is_err() { return false; }
    text.lines().filter_map(|l| l.split('#').next().unwrap_or("").split_once('=')).find(|(k, _)| k.trim() == CTL_KEY).map_or(false, |(_, v)| v.trim() == "on")
}

pub fn enabled(owner: &str) -> bool {
    enabled_from_text(crate::being_v2_tools::load_controller_text(owner).as_deref())
}
