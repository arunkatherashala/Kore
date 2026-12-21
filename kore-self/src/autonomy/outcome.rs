//! L2.2 auto-close and L2.4 outcome capture.
//!
//! `judge` maps a finished run (exit code, timeout, output tail) to pass/fail: exit 0 within budget, no failed
//! tests in any `test result:` line, and, when the action's expected text holds `metric <name> <op> <number>`,
//! that metric parsed from the output must satisfy it. `after_run` closes the source item of a passing action
//! (with the done event as evidence) or records the failure and leaves the item open. `sweep` resolves every
//! round prediction of a finished or rejected action that is still open (belief update and KG edge included).

use crate::actions::{self, Action};
use crate::versioned::{self as vl, OutcomeRow, PredictionRow};
use crate::vpr::LogView;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub passed: bool,
    pub reason: String,
    /// (passed, failed) summed over `test result:` lines.
    pub totals: Option<(u64, u64)>,
    pub metric: Option<(String, f64)>,
}

fn num_before(line: &str, word: &str) -> Option<u64> {
    let i = line.find(word)?;
    line[..i].trim_end().rsplit(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// Sum of `N passed; M failed` over all `test result:` lines.
pub fn test_totals(out: &str) -> Option<(u64, u64)> {
    let mut t: Option<(u64, u64)> = None;
    for l in out.lines().filter(|l| l.contains("test result:")) {
        let (p, f) = (num_before(l, " passed").unwrap_or(0), num_before(l, " failed").unwrap_or(0));
        let x = t.get_or_insert((0, 0));
        x.0 += p;
        x.1 += f;
    }
    t
}

/// (name, op, bound) of `metric <name> <op> <number>` in an expected text.
pub fn expected_metric(expected: &str) -> Option<(String, String, f64)> {
    let w: Vec<&str> = expected.split_whitespace().collect();
    let i = w.iter().position(|x| x.trim_start_matches('(').eq_ignore_ascii_case("metric"))?;
    let name = w.get(i + 1)?.to_string();
    let op = w.get(i + 2)?;
    if !matches!(*op, ">=" | "<=" | ">" | "<" | "==") {
        return None;
    }
    let bound: f64 = w.get(i + 3)?.trim_end_matches([')', ',', ';']).parse().ok()?;
    Some((name, op.to_string(), bound))
}

/// The number that follows `name` (then `=`, `:` or spaces) in the output; the last occurrence wins.
pub fn parse_metric(out: &str, name: &str) -> Option<f64> {
    let mut found = None;
    for l in out.lines() {
        let mut from = 0;
        while let Some(i) = l[from..].find(name) {
            let after = l[from + i + name.len()..].trim_start_matches(|c: char| c == '=' || c == ':' || c.is_whitespace());
            let tok: String = after.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-').collect();
            if let Ok(v) = tok.parse::<f64>() {
                found = Some(v);
            }
            from += i + name.len();
        }
    }
    found
}

fn holds(op: &str, a: f64, b: f64) -> bool {
    match op {
        ">=" => a >= b,
        "<=" => a <= b,
        ">" => a > b,
        "<" => a < b,
        _ => (a - b).abs() < 1e-9,
    }
}

pub fn judge(expected: &str, code: Option<i32>, timed_out: bool, summary: &str) -> Verdict {
    let totals = test_totals(summary);
    let mut v = Verdict { passed: false, reason: String::new(), totals, metric: None };
    if timed_out {
        v.reason = "timed out".into();
    } else if code != Some(0) {
        v.reason = format!("exit code {}", code.map_or("none".to_string(), |c| c.to_string()));
    } else if totals.map_or(false, |t| t.1 > 0) {
        v.reason = format!("{} tests failed", totals.map_or(0, |t| t.1));
    } else if let Some((name, op, bound)) = expected_metric(expected) {
        match parse_metric(summary, &name) {
            None => v.reason = format!("metric {name} not found in the output"),
            Some(x) if !holds(&op, x, bound) => {
                v.metric = Some((name.clone(), x));
                v.reason = format!("metric {name} = {x} does not satisfy {op} {bound}");
            }
            Some(x) => {
                v.metric = Some((name.clone(), x));
                v.passed = true;
                v.reason = format!("exit 0, metric {name} = {x} {op} {bound}");
            }
        }
    } else {
        v.passed = true;
        v.reason = match totals {
            Some((p, _)) => format!("exit 0, {p} tests passed, 0 failed"),
            None => "exit 0".into(),
        };
    }
    v
}

/// Called by `actions::run` (caller holds `LOG_LOCK`) after the done/failed state event `done_ev`.
/// Passed: close the source item (`cites[0]`) with the done event as evidence. Failed: record the failure, keep it open.
pub fn after_run(owner: &str, a: &Action, passed: bool, reason: &str, done_ev: &str) {
    let Some(src) = a.cites.first() else { return };
    if passed {
        let _ = crate::vpr::plan::work_done(owner, src, &format!("action {} ({}) finished and its exit test passed: {reason}", a.id, a.kind), Some(done_ev));
    } else {
        let tags = vec!["autonomy".into(), format!("action_failure:{}", a.id), format!("evidence:{done_ev}"), format!("evidence:{src}")];
        let _ = actions::append(owner, "note", format!("action {} ({}) failed its exit test: {reason}; item {src} stays open", a.id, a.kind), tags);
    }
}

fn action_of(q: &str) -> Option<&str> {
    q.strip_prefix("round:action-").and_then(|r| r.split(':').next())
}

/// Resolve every open round prediction of an action that is done, failed or rejected. Returns how many.
/// Caller holds `LOG_LOCK`.
pub fn sweep(owner: &str, view: &LogView) -> Result<usize, String> {
    let acts = actions::replay(&view.events);
    let resolved: HashSet<String> = view.snap.rows::<OutcomeRow>().into_iter().map(|o| o.pred_id).collect();
    let mut n = 0;
    for p in view.snap.rows::<PredictionRow>() {
        if p.model_id != crate::round_ledger::MODEL_ID || resolved.contains(&p.pred_id) {
            continue;
        }
        let Some(a) = action_of(&p.question_id).and_then(|id| acts.get(id)) else { continue };
        let last = a.trail.last().map(|t| t.1.clone()).unwrap_or_default();
        let (won, text) = match a.status.as_str() {
            "done" | "failed" => {
                let v = judge(&a.expected, a.result["exit_code"].as_i64().map(|c| c as i32), a.result["timed_out"].as_bool().unwrap_or(false), a.result["summary"].as_str().unwrap_or(""));
                (v.passed && a.status == "done", format!("swept: action {} {}: {}", a.id, a.status, v.reason))
            }
            "rejected" => (false, format!("swept: action {} was rejected and never ran", a.id)),
            _ => continue,
        };
        let r = crate::round_ledger::handle("self_round_outcome", &json!({"round": format!("action-{}", a.id), "target": p.target, "outcome": text, "won": won}), owner);
        if r.is_err() {
            continue;
        }
        n += 1;
        if a.status == "rejected" {
            continue;
        }
        let _ = crate::bayes::append_update(owner, &format!("action_success:{}", a.kind), won, 1.0, &last, (1.0, 1.0));
        let at = vl::now_iso();
        let node = |kind: &str, name: String, attrs: Value| crate::kg::Node {
            node_id: crate::kg::node_id(kind, &name), kind: kind.into(), name, attrs: attrs.to_string(), first_seen: at.clone(), last_seen: at.clone(), source_event: last.clone(),
        };
        let src = node("decision", format!("action-{}", a.id), json!({"kind": a.kind}));
        let dst = node("test", format!("action-{}-result", a.id), json!({"status": a.status, "exit_code": a.result["exit_code"]}));
        let edge = crate::kg::Edge {
            src: src.node_id.clone(), rel: "measured_by".into(), dst: dst.node_id.clone(), weight: if won { 1.0 } else { 0.0 }, confidence: 1.0,
            evidence_event: last.clone(), valid_from: at.clone(), valid_to: String::new(),
        };
        let _ = crate::kg::commit(owner, &[src, dst], &[edge], view.version);
    }
    Ok(n)
}
