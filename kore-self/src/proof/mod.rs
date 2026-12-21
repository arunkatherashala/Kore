//! L2.5 `self_proof_report` and the round logging it needs (docs/L2_STREAM_B.md, docs/BRAIN_PROOF.md).
//! Tools: `self_round_open`, `self_round_close`, `self_proof_report`. Events are source `round_proof`,
//! kind `statement`, JSON text, tags `round_open|round_close`, `round:<r>`, `mode:<B|C>`.

pub mod metrics;
#[cfg(test)]
mod tests;

use crate::log_tools::{err, log_err, open, req_str, text};
use crate::versioned::{normalize_ts, now_iso, EventRow, NewEvent, OutcomeRow, PredictionRow};
use metrics::{Ask, Close, Data, Open, Pred};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const TOOLS: [&str; 3] = ["self_round_open", "self_round_close", "self_proof_report"];
const SOURCE: &str = "round_proof";

pub fn handle(name: &str, args: &Value, owner: &str) -> Result<Value, Value> {
    match name {
        "self_round_open" => round_open(args, owner),
        "self_round_close" => round_close(args, owner),
        "self_proof_report" => proof_report(owner),
        _ => Err(err("unknown tool")),
    }
}

fn round_arg(args: &Value) -> Result<String, Value> {
    match args.get("round") {
        Some(Value::String(s)) if !s.trim().is_empty() && !s.contains(':') => Ok(s.trim().to_string()),
        Some(Value::Number(n)) => Ok(n.to_string()),
        _ => Err(err("'round' is required (string without ':' or number)")),
    }
}

fn at_arg(args: &Value, key: &str) -> Result<Option<String>, Value> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().ok_or_else(|| err(format!("'{key}' must be an ISO-8601 UTC string"))).and_then(|s| normalize_ts(s).map(Some).map_err(err)),
    }
}

fn load(owner: &str) -> Result<Data, Value> {
    let log = open(owner)?;
    let snap = log.open_latest();
    let mut d = Data::default();
    let mut evs: Vec<EventRow> = snap.rows::<EventRow>();
    evs.sort_by(|a, b| a.occurred_at.cmp(&b.occurred_at).then(a.event_id.cmp(&b.event_id)));
    for e in &evs {
        let tags: Vec<String> = e.tags.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
        let j: Option<Value> = serde_json::from_str(&e.text).ok();
        if e.source == SOURCE {
            let Some(j) = j else { continue };
            let s = |k: &str| j[k].as_str().unwrap_or("").to_string();
            if tags.iter().any(|t| t == "round_open") {
                d.opens.push(Open { round: s("round"), mode: s("mode"), goal: s("goal"), at: e.occurred_at.clone() });
            } else if tags.iter().any(|t| t == "round_close") {
                d.closes.push(Close {
                    round: s("round"),
                    followup_fix: j["followup_fix"].as_bool().unwrap_or(false),
                    abandoned: j["abandoned"].as_bool().unwrap_or(false),
                    all_green_at: j["all_green_at"].as_str().map(String::from),
                    failures: j["failures"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
                    offered: j["plan_steps_offered"].as_u64().unwrap_or(0),
                    accepted: j["plan_steps_accepted"].as_u64().unwrap_or(0),
                });
            }
            continue;
        }
        if tags.iter().any(|t| t == "ask_data") {
            if let Some(j) = &j {
                let c = &j["confirm"];
                let confirmed = if c.is_object() && c.get("reason").is_none() { c["confirmed"].as_bool() } else { None };
                d.asks.push(Ask { event_id: e.event_id.clone(), proposer: j["proposer"].as_str().unwrap_or("").to_string(), confirmed });
            }
        }
        d.docs.push(crate::recall_v2::Doc { event_id: e.event_id.clone(), kind: e.kind.clone(), tags, recorded_at: e.occurred_at.clone(), text: e.text.clone() });
    }
    let outs: HashMap<String, OutcomeRow> = snap.rows::<OutcomeRow>().into_iter().map(|o| (o.pred_id.clone(), o)).collect();
    let mut preds: Vec<PredictionRow> = snap.rows::<PredictionRow>().into_iter().filter(|p| p.model_id == crate::round_ledger::MODEL_ID).collect();
    preds.sort_by(|a, b| a.made_at.cmp(&b.made_at).then(a.pred_id.cmp(&b.pred_id)));
    for p in preds {
        let round = p.question_id.splitn(3, ':').nth(1).unwrap_or("").to_string();
        let conf = serde_json::from_str::<Vec<f64>>(&p.probs).ok().and_then(|v| v.first().copied()).unwrap_or(0.5);
        d.preds.push(Pred { round, target: p.target.clone(), model_version: p.model_version.clone(), conf, won: outs.get(&p.pred_id).map(|o| o.actual == "won"), pred_id: p.pred_id.clone() });
    }
    Ok(d)
}

fn append(owner: &str, at: String, tags: Vec<String>, body: Value) -> Result<Value, Value> {
    let mut log = open(owner)?;
    let ev = NewEvent { source: SOURCE.into(), occurred_at: at.clone(), kind: "statement".into(), text: body.to_string(), tags, redacted: false };
    let info = log.append_events(&[ev]).map_err(log_err)?;
    Ok(json!({ "event_id": info.event_ids.first(), "version": info.version, "occurred_at": at }))
}

fn round_open(args: &Value, owner: &str) -> Result<Value, Value> {
    let round = round_arg(args)?;
    let mode = req_str(args, "mode")?.trim().to_uppercase();
    if mode != "B" && mode != "C" {
        return Err(err("'mode' must be \"B\" (brain-led) or \"C\" (control)"));
    }
    let goal = args.get("goal").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let at = at_arg(args, "at")?.unwrap_or_else(now_iso);
    if load(owner)?.opens.iter().any(|o| o.round == round) {
        return Err(err(format!("round {round} is already open (one round_open per round)")));
    }
    let mut out = append(owner, at, vec!["round_open".into(), format!("round:{round}"), format!("mode:{mode}")], json!({ "event": "round_open", "round": round, "mode": mode, "goal": goal }))?;
    out["round"] = json!(round);
    out["mode"] = json!(mode);
    Ok(text(out))
}

fn round_close(args: &Value, owner: &str) -> Result<Value, Value> {
    let round = round_arg(args)?;
    let followup = args.get("followup_fix").and_then(|v| v.as_bool()).ok_or_else(|| err("'followup_fix' is required (boolean)"))?;
    let abandoned = args.get("abandoned").and_then(|v| v.as_bool()).unwrap_or(false);
    let green = at_arg(args, "all_green_at")?;
    let at = at_arg(args, "at")?.unwrap_or_else(now_iso);
    let failures: Vec<String> = match args.get("failures") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| x.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or_else(|| err("'failures' must be non-empty strings")))
            .collect::<Result<_, _>>()?,
        _ => return Err(err("'failures' must be an array of strings")),
    };
    let cnt = |k: &str| -> Result<u64, Value> {
        match args.get(k) {
            None | Some(Value::Null) => Ok(0),
            Some(v) => v.as_u64().ok_or_else(|| err(format!("'{k}' must be a non-negative integer"))),
        }
    };
    let (offered, accepted) = (cnt("plan_steps_offered")?, cnt("plan_steps_accepted")?);
    if accepted > offered {
        return Err(err("'plan_steps_accepted' cannot exceed 'plan_steps_offered'"));
    }
    let d = load(owner)?;
    let Some(o) = d.opens.iter().find(|o| o.round == round) else {
        return Err(err(format!("round {round} was never opened: record it with self_round_open first")));
    };
    if d.closes.iter().any(|c| c.round == round) {
        return Err(err(format!("round {round} is already closed")));
    }
    if let Some(g) = &green {
        if abandoned {
            return Err(err("an abandoned round has no all_green_at"));
        }
        if g.as_str() < o.at.as_str() {
            return Err(err("'all_green_at' is before the round was opened"));
        }
    }
    let mut out = append(
        owner,
        at,
        vec!["round_close".into(), format!("round:{round}"), format!("mode:{}", o.mode)],
        json!({ "event": "round_close", "round": round, "followup_fix": followup, "abandoned": abandoned, "all_green_at": green, "failures": failures,
            "plan_steps_offered": offered, "plan_steps_accepted": accepted }),
    )?;
    out["round"] = json!(round);
    Ok(text(out))
}

fn proof_report(owner: &str) -> Result<Value, Value> {
    Ok(text(metrics::report(&load(owner)?)))
}

pub fn tool_defs() -> Vec<Value> {
    vec![
        json!({ "name": "self_round_open",
          "description": "Record that an engine round started, with its mode (B brain-led, C control) and an optional goal text; one open per round. Needed by self_proof_report (M3-M6)",
          "inputSchema": { "type": "object", "properties": {
            "round": { "type": ["string", "integer"] }, "mode": { "type": "string", "enum": ["B", "C"] },
            "goal": { "type": "string" }, "at": { "type": "string", "description": "ISO-8601 UTC start time (default: now)" }
          }, "required": ["round", "mode"] } }),
        json!({ "name": "self_round_close",
          "description": "Record that an opened round ended: whether a follow-up fix was needed, when all tests and guard were green, abandoned or not, actual failing targets, and plan steps offered/accepted. One close per round",
          "inputSchema": { "type": "object", "properties": {
            "round": { "type": ["string", "integer"] }, "followup_fix": { "type": "boolean" },
            "all_green_at": { "type": "string" }, "abandoned": { "type": "boolean" },
            "failures": { "type": "array", "items": { "type": "string" }, "description": "actual failed or slowed targets, as effect:target (e.g. breaks:test_x)" },
            "plan_steps_offered": { "type": "integer", "minimum": 0 }, "plan_steps_accepted": { "type": "integer", "minimum": 0 },
            "at": { "type": "string" }
          }, "required": ["round", "followup_fix"] } }),
        json!({ "name": "self_proof_report",
          "description": "Read-only: compute the BRAIN_PROOF metrics M1-M7 from the log (Brier, world_predict top-3 recall, rework and time-to-green by mode, plan acceptance, lesson recall, wrong confident answers); a metric without enough data says insufficient data",
          "inputSchema": { "type": "object", "properties": {} } }),
    ]
}
