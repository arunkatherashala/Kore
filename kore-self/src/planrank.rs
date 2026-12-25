//! L2.3 learned prioritisation (docs/L2_STREAM_B.md, pre-registered).
//!
//! Inside a plan class, `self_plan_next` ranks by `base * p_type`: `base` is the recall_v2 score
//! (relevance + importance + 0.2 recency) and `p_type` is the posterior mean of a Beta(1,1)-prior
//! posterior (`bayes::Beta`) of success for the item's type. Evidence is read from the log on every
//! call (closed items and action outcomes); nothing extra is stored. No history: every `p_type` is
//! 0.5 and the order equals the old order.

use crate::bayes::Beta;
use crate::versioned::{EventRow, OutcomeRow, PredictionRow};
use std::cmp::Ordering;
use std::collections::HashMap;

/// Type of an item: the first tag `action:<kind>`, else the lower-cased kind.
pub fn item_type(kind: &str, tags: &[String]) -> String {
    tags.iter().find(|t| t.starts_with("action:")).cloned().unwrap_or_else(|| kind.to_lowercase())
}

/// Closed with a failure marker: tag fail/failed/abandoned, or text starting failed/abandoned/wontfix.
pub fn close_is_failure(tags: &[String], text: &str) -> bool {
    let low = text.trim_start().to_lowercase();
    tags.iter().any(|t| matches!(t.as_str(), "fail" | "failed" | "abandoned"))
        || ["failed", "abandoned", "wontfix"].iter().any(|p| low.starts_with(p))
}

#[derive(Default, Clone)]
pub struct Posteriors {
    map: HashMap<String, Beta>,
}

impl Posteriors {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn update(&mut self, ty: &str, success: bool) {
        self.map.entry(ty.to_string()).or_insert_with(|| Beta::new(1.0, 1.0)).update(success, 1.0);
    }
    /// Posterior mean; 0.5 (the Beta(1,1) mean) for an unseen type.
    pub fn mean(&self, ty: &str) -> f64 {
        self.map.get(ty).map_or(0.5, |b| b.mean())
    }
    pub fn n(&self, ty: &str) -> u64 {
        self.map.get(ty).map_or(0, |b| b.n)
    }
    pub fn types(&self) -> Vec<String> {
        let mut v: Vec<String> = self.map.keys().cloned().collect();
        v.sort();
        v
    }
    /// Evidence from the owner's log: closed items and resolved action predictions.
    pub fn from_log(owner: &str) -> Posteriors {
        let mut p = Posteriors::new();
        let Ok(log) = crate::log_tools::open(owner) else { return p };
        let snap = log.open_latest();
        let evs: HashMap<String, EventRow> = snap.rows::<EventRow>().into_iter().map(|e| (e.event_id.clone(), e)).collect();
        let tags_of = |e: &EventRow| -> Vec<String> { e.tags.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect() };
        let mut closers: Vec<&EventRow> = evs.values().collect();
        closers.sort_by(|a, b| a.occurred_at.cmp(&b.occurred_at).then(a.event_id.cmp(&b.event_id)));
        for c in closers {
            let ct = tags_of(c);
            for id in ct.iter().filter_map(|t| t.strip_prefix("done:")) {
                if let Some(item) = evs.get(id) {
                    p.update(&item_type(&item.kind, &tags_of(item)), !close_is_failure(&ct, &c.text));
                }
            }
        }
        let outs: HashMap<String, OutcomeRow> = snap.rows::<OutcomeRow>().into_iter().map(|o| (o.pred_id.clone(), o)).collect();
        let mut preds: Vec<PredictionRow> = snap.rows::<PredictionRow>().into_iter().filter(|q| q.model_id == crate::round_ledger::MODEL_ID).collect();
        preds.sort_by(|a, b| a.made_at.cmp(&b.made_at).then(a.pred_id.cmp(&b.pred_id)));
        for q in preds {
            if !q.question_id.starts_with("round:action-") {
                continue;
            }
            if let Some(o) = outs.get(&q.pred_id) {
                p.update(&format!("action:{}", q.target), o.actual == "won");
            }
        }
        p
    }
}

/// Confidence bounds of an auto prediction (docs/CALIB_FIX.md).
pub const CONF_MIN: f64 = 0.05;
pub const CONF_MAX: f64 = 0.95;

/// Posterior-mean confidence from `wins` of `n` resolved predictions: Beta(1,1) prior, clamped.
/// No history gives 0.5.
pub fn confidence_from(wins: u64, n: u64) -> f64 {
    ((wins as f64 + 1.0) / (n as f64 + 2.0)).clamp(CONF_MIN, CONF_MAX)
}

/// Confidence for the next auto prediction of action `kind`: from the resolved
/// `round:action-*` predictions of that kind already in the ledger (history before the outcome is known).
pub fn calibrated_confidence(owner: &str, kind: &str) -> f64 {
    let Ok(log) = crate::log_tools::open(owner) else { return 0.5 };
    let snap = log.open_latest();
    let outs: HashMap<String, OutcomeRow> = snap.rows::<OutcomeRow>().into_iter().map(|o| (o.pred_id.clone(), o)).collect();
    let (mut wins, mut n) = (0u64, 0u64);
    for q in snap.rows::<PredictionRow>() {
        if q.model_id != crate::round_ledger::MODEL_ID || !q.question_id.starts_with("round:action-") || q.target != kind {
            continue;
        }
        if let Some(o) = outs.get(&q.pred_id) {
            n += 1;
            wins += (o.actual == "won") as u64;
        }
    }
    confidence_from(wins, n)
}

/// What the planner knows about one candidate step.
pub struct Key {
    pub class: u8,
    pub base: f64,
    pub occurred: String,
    pub id: String,
    pub ty: String,
}

pub fn learned_score(base: f64, p_type: f64) -> f64 {
    base * p_type
}

pub fn cmp_keys(post: &Posteriors, a: &Key, b: &Key) -> Ordering {
    a.class
        .cmp(&b.class)
        .then(learned_score(b.base, post.mean(&b.ty)).partial_cmp(&learned_score(a.base, post.mean(&a.ty))).unwrap_or(Ordering::Equal))
        .then(b.occurred.cmp(&a.occurred))
        .then(a.id.cmp(&b.id))
}

/// Sort plan candidates: class, then learned score descending, newer first, id.
pub fn sort<T>(owner: &str, items: &mut [T], key: impl Fn(&T) -> Key) {
    let post = Posteriors::from_log(owner);
    items.sort_by(|a, b| cmp_keys(&post, &key(a), &key(b)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learners::Rng;

    fn k(class: u8, base: f64, occ: &str, id: &str, ty: &str) -> Key {
        Key { class, base, occurred: occ.into(), id: id.into(), ty: ty.into() }
    }

    #[test]
    fn l23_untrained_equals_base_order() {
        let post = Posteriors::new();
        let mut v = vec![k(2, 0.4, "2026-01-02", "b", "note"), k(2, 0.9, "2026-01-01", "a", "decision"), k(0, 0.1, "2026-01-01", "c", "outcome"), k(2, 0.4, "2026-01-03", "d", "note")];
        v.sort_by(|a, b| cmp_keys(&post, a, b));
        let ids: Vec<&str> = v.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["c", "a", "d", "b"]);
    }

    #[test]
    fn l23_posteriors_from_closed_items_and_actions() {
        crate::safety::test_support::init();
        let o = "planrank-post";
        let call = |n: &str, a: serde_json::Value| crate::log_tools::handle(n, &a, o).expect("handled");
        let add = |text: &str, kind: &str, tags: Vec<&str>| -> String {
            let r = call("self_event_add", serde_json::json!({"text": text, "occurred_at": "2026-01-01", "kind": kind, "tags": tags}));
            let t: serde_json::Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
            t["event_id"].as_str().unwrap_or_else(|| panic!("{t}")).to_string()
        };
        let a = add("Open work: item a", "decision", vec!["open"]);
        let b = add("Open work: item b", "decision", vec!["open"]);
        let c = add("Open work: item c", "note", vec!["open", "action:bench"]);
        for (id, out, tags) in [(&a, "shipped", vec![]), (&b, "failed: could not reproduce", vec![]), (&c, "done", vec![])] {
            let mut t = vec![format!("done:{id}")];
            t.extend(tags);
            call("self_event_add", serde_json::json!({"text": out, "occurred_at": "2026-01-02", "kind": "outcome", "tags": t}));
        }
        call("self_round_predict", serde_json::json!({"round": "action-1", "target": "bench", "prediction": "p", "confidence": 0.7}));
        call("self_round_outcome", serde_json::json!({"round": "action-1", "target": "bench", "outcome": "ok", "won": true}));
        let p = Posteriors::from_log(o);
        // decision: 1 success + 1 failure -> Beta(2,2) mean 0.5; action:bench: closed success + action won -> Beta(3,1) mean 0.75
        assert_eq!(p.n("decision"), 2);
        assert!((p.mean("decision") - 0.5).abs() < 1e-12);
        assert_eq!(p.n("action:bench"), 2);
        assert!((p.mean("action:bench") - 0.75).abs() < 1e-12);
        assert_eq!(p.mean("never-seen"), 0.5);
    }

    const P_TRUE: [f64; 4] = [0.9, 0.7, 0.3, 0.1];

    struct It {
        imp: f64,
        b: f64,
        ty: usize,
        done: f64,
    }

    /// One trial of the pre-registered simulation: (learned, importance-only, base) completed high-value counts.
    fn trial(seed: u64) -> (f64, f64, f64) {
        let mut rng = Rng::new(seed);
        let mut post = Posteriors::new();
        for _ in 0..150 {
            let t = rng.below(4);
            post.update(&format!("t{t}"), rng.f() < P_TRUE[t]);
        }
        let items: Vec<It> = (0..200)
            .map(|_| {
                let ty = rng.below(4);
                let (imp, rec, rel) = (rng.f(), rng.f(), rng.f());
                It { imp, b: 0.6 * imp + 0.2 * rec + 0.2 * rel, ty, done: rng.f() }
            })
            .collect();
        let score = |order: Vec<usize>| -> f64 { order.into_iter().take(40).filter(|&i| items[i].b >= 0.6 && items[i].done < P_TRUE[items[i].ty]).count() as f64 };
        let idx: Vec<usize> = (0..200).collect();
        let by = |f: &dyn Fn(&It) -> f64| {
            let mut v = idx.clone();
            v.sort_by(|&x, &y| f(&items[y]).partial_cmp(&f(&items[x])).unwrap().then(x.cmp(&y)));
            v
        };
        let learned = by(&|i| learned_score(i.b, post.mean(&format!("t{}", i.ty))));
        (score(learned), score(by(&|i| i.imp)), score(by(&|i| i.b)))
    }

    fn ci(v: &[f64]) -> (f64, f64, f64) {
        let n = v.len() as f64;
        let m = v.iter().sum::<f64>() / n;
        let sd = (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (n - 1.0)).sqrt();
        let h = 1.96 * sd / n.sqrt();
        (m, m - h, m + h)
    }

    #[test]
    fn l23_sim_deterministic() {
        assert_eq!(trial(7), trial(7));
    }

    #[test]
    fn l23_sim_learned_beats_importance_only() {
        let r: Vec<(f64, f64, f64)> = (1..=100).map(trial).collect();
        let l: Vec<f64> = r.iter().map(|x| x.0).collect();
        let i: Vec<f64> = r.iter().map(|x| x.1).collect();
        let b: Vec<f64> = r.iter().map(|x| x.2).collect();
        let (cl, ci_, cb) = (ci(&l), ci(&i), ci(&b));
        let d: Vec<f64> = r.iter().map(|x| x.0 - x.1).collect();
        let cd = ci(&d);
        eprintln!("L2.3 SIM learned {:.2} [{:.2},{:.2}] importance-only {:.2} [{:.2},{:.2}] base {:.2} [{:.2},{:.2}] paired diff vs importance {:.2} [{:.2},{:.2}]",
            cl.0, cl.1, cl.2, ci_.0, ci_.1, ci_.2, cb.0, cb.1, cb.2, cd.0, cd.1, cd.2);
        assert!(cl.0 > ci_.0 && cl.1 > ci_.2, "learned vs importance-only not separated");
        assert!(cl.0 > cb.0 && cl.1 > cb.2, "learned vs base not separated");
        assert!(cd.1 > 0.0, "paired difference CI includes 0");
    }
}
