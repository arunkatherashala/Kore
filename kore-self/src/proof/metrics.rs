//! Pure computation of BRAIN_PROOF metrics M1-M7 (formulas: docs/L2_STREAM_B.md).

use crate::recall_v2::{self, Doc, Params};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const INSUFFICIENT: &str = "insufficient data";

#[derive(Debug, Clone)]
pub struct Open {
    pub round: String,
    pub mode: String,
    pub goal: String,
    pub at: String,
}

#[derive(Debug, Clone)]
pub struct Close {
    pub round: String,
    pub followup_fix: bool,
    pub abandoned: bool,
    pub all_green_at: Option<String>,
    pub failures: Vec<String>,
    pub offered: u64,
    pub accepted: u64,
}

#[derive(Debug, Clone)]
pub struct Pred {
    pub round: String,
    pub target: String,
    pub model_version: String,
    pub conf: f64,
    pub won: Option<bool>,
    pub pred_id: String,
}

#[derive(Debug, Clone)]
pub struct Ask {
    pub event_id: String,
    pub proposer: String,
    pub confirmed: Option<bool>,
}

#[derive(Debug, Default)]
pub struct Data {
    pub opens: Vec<Open>,
    pub closes: Vec<Close>,
    pub preds: Vec<Pred>,
    pub asks: Vec<Ask>,
    /// every non-proof event (for M6); lesson events carry the tag `relevant_to:<round>`
    pub docs: Vec<Doc>,
}

/// Seconds since 1970-01-01 of a normalized `YYYY-MM-DDTHH:MM:SSZ`.
pub fn secs(iso: &str) -> Option<f64> {
    let n = |r: std::ops::Range<usize>| -> Option<i64> { iso.get(r)?.parse().ok() };
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = if iso.len() >= 19 { (n(11..13)?, n(14..16)?, n(17..19)?) } else { (0, 0, 0) };
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + hh * 3600 + mm * 60 + ss) as f64)
}

fn r4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

fn insufficient(n: usize, why: &str) -> Value {
    json!({ "status": INSUFFICIENT, "n": n, "why": why })
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn opt(x: f64) -> Value {
    if x.is_finite() {
        json!(r4(x))
    } else {
        Value::Null
    }
}

fn m1(d: &Data) -> Value {
    let sq: Vec<(f64, &Pred)> = d
        .preds
        .iter()
        .filter(|p| p.model_version == "v1" && !p.round.starts_with("action-"))
        .filter_map(|p| p.won.map(|w| ((p.conf - if w { 1.0 } else { 0.0 }).powi(2), p)))
        .collect();
    let n = sq.len();
    if n < 2 {
        return insufficient(n, "need at least 2 resolved round predictions");
    }
    let nf = n as f64;
    let brier = sq.iter().map(|x| x.0).sum::<f64>() / nf;
    let sd = (sq.iter().map(|x| (x.0 - brier).powi(2)).sum::<f64>() / (nf - 1.0)).sqrt();
    let h = 1.96 * sd / nf.sqrt();
    let pass = brier < 0.20 && brier + h < 0.25;
    json!({ "status": "ok", "n": n, "brier": r4(brier), "ci95": [r4(brier - h), r4(brier + h)], "constant_0_5": 0.25, "pass": pass,
        "evidence": sq.iter().take(50).map(|x| x.1.pred_id.clone()).collect::<Vec<_>>() })
}

fn m2(d: &Data) -> Value {
    let fail_effect = |t: &str| t.starts_with("breaks:") || t.starts_with("slows_down:");
    let mut top3: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut actual: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut by_round: BTreeMap<String, Vec<&Pred>> = BTreeMap::new();
    for p in d.preds.iter().filter(|p| p.model_version == "kg_world_v1" && fail_effect(&p.target)) {
        by_round.entry(p.round.clone()).or_default().push(p);
        if p.won == Some(true) {
            actual.entry(p.round.clone()).or_default().insert(p.target.clone());
        }
    }
    for (r, mut v) in by_round {
        v.sort_by(|a, b| b.conf.partial_cmp(&a.conf).unwrap_or(std::cmp::Ordering::Equal).then(a.target.cmp(&b.target)));
        top3.insert(r, v.iter().take(3).map(|p| p.target.clone()).collect());
    }
    for c in &d.closes {
        for f in c.failures.iter().filter(|f| fail_effect(f)) {
            actual.entry(c.round.clone()).or_default().insert(f.clone());
        }
    }
    let total: usize = actual.values().map(|s| s.len()).sum();
    if total == 0 {
        return insufficient(0, "no actual failure or slowdown recorded");
    }
    let hit: usize = actual.iter().map(|(r, s)| s.iter().filter(|t| top3.get(r).map_or(false, |v| v.contains(t))).count()).sum();
    let mut freq: HashMap<&String, usize> = HashMap::new();
    for s in actual.values() {
        for t in s {
            *freq.entry(t).or_default() += 1;
        }
    }
    let mut fv: Vec<(&String, usize)> = freq.into_iter().collect();
    fv.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let base_top: Vec<&String> = fv.iter().take(3).map(|x| x.0).collect();
    let base_hit: usize = actual.values().map(|s| s.iter().filter(|t| base_top.contains(t)).count()).sum();
    let recall = hit as f64 / total as f64;
    let base = base_hit as f64 / total as f64;
    json!({ "status": "ok", "n": total, "recall_top3": r4(recall), "frequency_baseline": r4(base), "hits": hit, "pass": recall >= 0.6 && recall > base,
        "rounds": actual.keys().collect::<Vec<_>>() })
}

fn mode_of<'a>(d: &'a Data, round: &str) -> Option<&'a Open> {
    d.opens.iter().find(|o| o.round == round)
}

fn m3(d: &Data) -> Value {
    let mut cnt: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for c in &d.closes {
        if let Some(o) = mode_of(d, &c.round) {
            let e = cnt.entry(o.mode.as_str()).or_default();
            e.0 += 1;
            if c.followup_fix || c.abandoned {
                e.1 += 1;
            }
        }
    }
    let (b, cc) = (cnt.get("B").copied().unwrap_or((0, 0)), cnt.get("C").copied().unwrap_or((0, 0)));
    if b.0 == 0 || cc.0 == 0 {
        return insufficient(b.0 + cc.0, "need at least one closed round in each mode");
    }
    let (rb, rc) = (b.1 as f64 / b.0 as f64, cc.1 as f64 / cc.0 as f64);
    json!({ "status": "ok", "n_B": b.0, "n_C": cc.0, "rework_B": r4(rb), "rework_C": r4(rc), "pass": rb < rc })
}

fn m4(d: &Data) -> Value {
    let mut t: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for c in &d.closes {
        let Some(o) = mode_of(d, &c.round) else { continue };
        let v = match (&c.all_green_at, c.abandoned) {
            (Some(g), false) => match (secs(g), secs(&o.at)) {
                (Some(g), Some(s)) => g - s,
                _ => f64::INFINITY,
            },
            _ => f64::INFINITY,
        };
        t.entry(o.mode.as_str()).or_default().push(v);
    }
    let (mut b, mut c) = (t.remove("B").unwrap_or_default(), t.remove("C").unwrap_or_default());
    if b.is_empty() || c.is_empty() {
        return insufficient(b.len() + c.len(), "need at least one closed round in each mode");
    }
    let (nb, nc) = (b.len(), c.len());
    let (mb, mc) = (median(&mut b), median(&mut c));
    json!({ "status": "ok", "n_B": nb, "n_C": nc, "median_seconds_B": opt(mb), "median_seconds_C": opt(mc),
        "note": "null = unbounded (abandoned or never green rounds count as infinite)", "pass": mb.is_finite() && mb < mc })
}

fn m5(d: &Data) -> Value {
    let (mut off, mut acc) = (0u64, 0u64);
    for c in &d.closes {
        if mode_of(d, &c.round).map_or(false, |o| o.mode == "B") {
            off += c.offered;
            acc += c.accepted;
        }
    }
    if off == 0 {
        return insufficient(0, "no plan steps offered in a closed B round");
    }
    let r = acc as f64 / off as f64;
    json!({ "status": "ok", "n": off, "accepted": acc, "acceptance": r4(r), "pass": r >= 0.6 })
}

fn m6(d: &Data) -> Value {
    let (mut lessons, mut hits) = (0usize, 0usize);
    let mut detail = Vec::new();
    for l in &d.docs {
        for round in l.tags.iter().filter_map(|t| t.strip_prefix("relevant_to:")) {
            let Some(o) = mode_of(d, round) else { continue };
            if o.goal.trim().is_empty() || l.recorded_at >= o.at {
                continue;
            }
            let pool: Vec<Doc> = d.docs.iter().filter(|x| x.recorded_at < o.at).cloned().collect();
            let p = Params { top_k: 3, as_of: Some(o.at.clone()), ..Params::default() };
            let top = recall_v2::rank(&pool, &o.goal, &p);
            let hit = top.iter().take(3).any(|h| h.doc.event_id == l.event_id);
            lessons += 1;
            hits += hit as usize;
            detail.push(json!({ "lesson": l.event_id, "round": round, "hit": hit }));
        }
    }
    if lessons == 0 {
        return insufficient(0, "no lesson tagged relevant_to:<round> recorded before an opened round with a goal");
    }
    let r = hits as f64 / lessons as f64;
    json!({ "status": "ok", "n": lessons, "hits": hits, "recall_top3": r4(r), "pass": r >= 0.8, "lessons": detail })
}

fn m7(d: &Data) -> Value {
    let conf: Vec<&Ask> = d.asks.iter().filter(|a| a.proposer == "reasoner" && a.confirmed.is_some()).collect();
    if conf.is_empty() {
        return insufficient(0, "no confirmed reasoner answer");
    }
    let wrong: Vec<&&Ask> = conf.iter().filter(|a| a.confirmed == Some(false)).collect();
    json!({ "status": "ok", "n": conf.len(), "wrong_confident": wrong.len(), "pass": wrong.is_empty(),
        "evidence": wrong.iter().take(50).map(|a| a.event_id.clone()).collect::<Vec<_>>() })
}

pub fn report(d: &Data) -> Value {
    let ms = [("M1", m1(d)), ("M2", m2(d)), ("M3", m3(d)), ("M4", m4(d)), ("M5", m5(d)), ("M6", m6(d)), ("M7", m7(d))];
    let ok = |k: usize| ms[k].1["status"] == "ok";
    let pass = |k: usize| ms[k].1["pass"] == true;
    let closed = d.closes.iter().filter(|c| mode_of(d, &c.round).is_some()).count();
    let n_b = d.closes.iter().filter(|c| mode_of(d, &c.round).map_or(false, |o| o.mode == "B")).count();
    let interim = closed < 20 || n_b < 10 || closed - n_b < 10;
    let verdict = if (0..7).any(|k| !ok(k)) {
        json!("insufficient data: at least one metric has no data, no verdict")
    } else {
        let extra = [2, 3, 4, 5].iter().filter(|k| pass(**k)).count();
        json!(if pass(0) && pass(1) && pass(6) && extra >= 2 { "special: M1, M2, M7 pass and at least two of M3-M6 pass" } else { "not shown: the pre-registered rule is not met" })
    };
    let mut metrics = serde_json::Map::new();
    for (k, v) in ms {
        metrics.insert(k.to_string(), v);
    }
    json!({ "metrics": metrics, "rounds_opened": d.opens.len(), "rounds_closed": closed, "interim": interim, "verdict": verdict,
        "note": "formulas in docs/L2_STREAM_B.md; a metric without enough input says 'insufficient data' and no number is invented" })
}
