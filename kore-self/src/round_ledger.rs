//! Prediction ledger for engine rounds: `self_round_predict`, `self_round_outcome`,
//! `self_round_score`. Stored only in the typed predictions / outcomes / events
//! tables of the versioned log (model id `round_ledger`, question id
//! `round:<round>:<target>`, options won/lost, probs [confidence, 1-confidence]).
//! A prediction must exist before its outcome; a resolved round/target takes no
//! new prediction. See docs/RECALL_V2.md.

use crate::log_tools::{err, log_err, open, req_str, text};
use crate::versioned::{now_iso, Batch, NewEvent, NewOutcome, NewPrediction, OutcomeRow, PredictionRow};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const TOOLS: [&str; 3] = ["self_round_predict", "self_round_outcome", "self_round_score"];
pub const MODEL_ID: &str = "round_ledger";
const SOURCE: &str = "round_ledger";

pub fn handle(name: &str, args: &Value, owner: &str) -> Result<Value, Value> {
    match name {
        "self_round_predict" => predict(args, owner),
        "self_round_outcome" => outcome(args, owner),
        "self_round_score" => score(owner),
        _ => Err(err("unknown tool")),
    }
}

fn round_arg(args: &Value) -> Result<String, Value> {
    match args.get("round") {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        Some(Value::Number(n)) => Ok(n.to_string()),
        _ => Err(err("'round' is required (string or number)")),
    }
}

fn qid(round: &str, target: &str) -> String {
    format!("round:{round}:{target}")
}

fn predict(args: &Value, owner: &str) -> Result<Value, Value> {
    let round = round_arg(args)?;
    let target = req_str(args, "target")?.trim().to_string();
    let prediction = req_str(args, "prediction")?.to_string();
    let confidence = args
        .get("confidence")
        .and_then(|v| v.as_f64())
        .filter(|c| c.is_finite() && (0.0..=1.0).contains(c))
        .ok_or_else(|| err("'confidence' is required: probability 0..1 that the round wins on this target"))?;
    let q = qid(&round, &target);
    let mut log = open(owner)?;
    let snap = log.open_latest();
    let mine: Vec<PredictionRow> = snap.rows::<PredictionRow>().into_iter().filter(|p| p.model_id == MODEL_ID && p.question_id == q).collect();
    let resolved: Vec<String> = snap.rows::<OutcomeRow>().into_iter().map(|o| o.pred_id).collect();
    if mine.iter().any(|p| resolved.contains(&p.pred_id)) {
        return Err(err(format!("round {round} / {target} is already resolved: a prediction after the outcome is refused")));
    }
    if let Some(p) = mine.first() {
        return Err(err(format!("round {round} / {target} already has prediction {} (one per round/target)", p.pred_id)));
    }
    let at = now_iso();
    let mut batch = Batch::default();
    batch.events.push(NewEvent {
        source: SOURCE.into(),
        occurred_at: at.clone(),
        kind: "statement".into(),
        text: format!("{q} prediction (confidence {confidence}): {prediction}"),
        tags: vec![SOURCE.into(), q.clone()],
        redacted: false,
    });
    let ev_id = crate::versioned::event_id(SOURCE, &at, &batch.events[0].text);
    batch.predictions.push(NewPrediction {
        made_at: at.clone(),
        question_id: q.clone(),
        target: target.clone(),
        options: vec!["won".into(), "lost".into()],
        probs: vec![confidence, 1.0 - confidence],
        model_id: MODEL_ID.into(),
        model_version: "v1".into(),
        features_cite: vec![ev_id.clone()],
        resolves_by: None,
    });
    let info = log.commit_batch(batch).map_err(log_err)?;
    Ok(text(json!({ "round": round, "target": target, "question_id": q, "pred_id": info.pred_ids.first(), "prediction_event_id": ev_id, "confidence": confidence, "made_at": at, "version": info.version })))
}

fn outcome(args: &Value, owner: &str) -> Result<Value, Value> {
    let round = round_arg(args)?;
    let target = req_str(args, "target")?.trim().to_string();
    let outcome = req_str(args, "outcome")?.to_string();
    let won = args.get("won").and_then(|v| v.as_bool()).ok_or_else(|| err("'won' is required (boolean)"))?;
    let q = qid(&round, &target);
    let mut log = open(owner)?;
    let snap = log.open_latest();
    let Some(p) = snap.rows::<PredictionRow>().into_iter().find(|p| p.model_id == MODEL_ID && p.question_id == q) else {
        return Err(err(format!("no prediction for round {round} / {target}: record it with self_round_predict before the outcome")));
    };
    if snap.rows::<OutcomeRow>().iter().any(|o| o.pred_id == p.pred_id) {
        return Err(err(format!("round {round} / {target} is already resolved")));
    }
    let at = now_iso();
    let mut batch = Batch::default();
    let ev_text = format!("{q} outcome ({}): {outcome}", if won { "won" } else { "lost" });
    let ev_id = crate::versioned::event_id(SOURCE, &at, &ev_text);
    batch.events.push(NewEvent { source: SOURCE.into(), occurred_at: at.clone(), kind: "outcome".into(), text: ev_text, tags: vec![SOURCE.into(), q.clone()], redacted: false });
    batch.outcomes.push(NewOutcome { pred_id: p.pred_id.clone(), resolved_at: at.clone(), actual: if won { "won" } else { "lost" }.into(), outcome_event_id: Some(ev_id.clone()) });
    let info = log.commit_batch(batch).map_err(log_err)?;
    Ok(text(json!({ "round": round, "target": target, "pred_id": p.pred_id, "won": won, "outcome_event_id": ev_id, "resolved_at": at, "version": info.version })))
}

/// (confidence, won) pairs -> (hit rate, Brier). A hit: confidence >= 0.5 and won, or < 0.5 and lost.
pub fn hit_rate_brier(pairs: &[(f64, bool)]) -> Option<(f64, f64)> {
    if pairs.is_empty() {
        return None;
    }
    let n = pairs.len() as f64;
    let hits = pairs.iter().filter(|(c, w)| (*c >= 0.5) == *w).count() as f64;
    let brier = pairs.iter().map(|(c, w)| (c - if *w { 1.0 } else { 0.0 }).powi(2)).sum::<f64>() / n;
    Some((hits / n, brier))
}

fn score(owner: &str) -> Result<Value, Value> {
    let log = open(owner)?;
    let snap = log.open_latest();
    let outs: HashMap<String, OutcomeRow> = snap.rows::<OutcomeRow>().into_iter().map(|o| (o.pred_id.clone(), o)).collect();
    let mut pairs = Vec::new();
    let mut rows = Vec::new();
    let mut pending = 0usize;
    for p in snap.rows::<PredictionRow>().into_iter().filter(|p| p.model_id == MODEL_ID) {
        let conf = serde_json::from_str::<Vec<f64>>(&p.probs).ok().and_then(|v| v.first().copied()).unwrap_or(0.5);
        match outs.get(&p.pred_id) {
            Some(o) => {
                let won = o.actual == "won";
                pairs.push((conf, won));
                rows.push(json!({ "question_id": p.question_id, "confidence": conf, "won": won, "made_at": p.made_at, "resolved_at": o.resolved_at }));
            }
            None => pending += 1,
        }
    }
    let (hit, brier) = match hit_rate_brier(&pairs) {
        Some((h, b)) => (json!(h), json!(b)),
        None => (Value::Null, Value::Null),
    };
    Ok(text(json!({ "resolved": pairs.len(), "pending": pending, "hit_rate": hit, "brier": brier, "rows": rows,
        "note": "hit = confidence >= 0.5 and won, or < 0.5 and lost; Brier = mean (confidence - won)^2 over resolved predictions" })))
}

pub fn tool_defs() -> Vec<Value> {
    vec![
        json!({ "name": "self_round_predict",
          "description": "Record a prediction for an engine round before its outcome: what will happen on a target and the confidence (0..1) that the round wins. Stored in the typed predictions table of the versioned log. Refused if the round/target already has a prediction or is already resolved",
          "inputSchema": { "type": "object", "properties": {
            "round": { "type": ["string", "integer"] }, "target": { "type": "string" },
            "prediction": { "type": "string" }, "confidence": { "type": "number", "minimum": 0, "maximum": 1 }
          }, "required": ["round", "target", "prediction", "confidence"] } }),
        json!({ "name": "self_round_outcome",
          "description": "Record the outcome of an engine round on a target (won true/false). Refused unless a prediction for that round/target was recorded first, and refused if it is already resolved",
          "inputSchema": { "type": "object", "properties": {
            "round": { "type": ["string", "integer"] }, "target": { "type": "string" },
            "outcome": { "type": "string" }, "won": { "type": "boolean" }
          }, "required": ["round", "target", "outcome", "won"] } }),
        json!({ "name": "self_round_score",
          "description": "Read-only score of resolved round predictions: hit rate and Brier score, with pending count and each resolved row",
          "inputSchema": { "type": "object", "properties": {} } }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brier_known_example() {
        let (h, b) = hit_rate_brier(&[(0.9, true), (0.2, false), (0.6, false)]).unwrap();
        assert!((h - 2.0 / 3.0).abs() < 1e-12);
        assert!((b - 0.41 / 3.0).abs() < 1e-12);
        assert!(hit_rate_brier(&[]).is_none());
    }
}
