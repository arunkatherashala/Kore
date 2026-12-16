//! (B) `self_plan_next {goal}`: ordered steps built only from the log. Each step cites the
//! events it comes from, names a measurable exit test and a risk. Nothing is invented: step
//! titles quote the cited event text. No usable log items -> "insufficient evidence".
//!
//! Sources, in priority order: failed tests (outcome events tagged `fail`/`failed` or whose
//! text says "fail"), claims that no longer verify, open items (tag `open`, or text starting
//! `todo`/`open:`), recent decisions (kind `decision`, newest 5). An item is closed once an
//! event carries the tag `done:<event_id>`. Items sharing more goal words rank first.

use super::{check, load_claims, open_verified};
use crate::safety;
use serde_json::{json, Value};
use std::collections::HashSet;

const MAX_STEPS: usize = 10;
const MAX_DECISIONS: usize = 5;

fn words(s: &str) -> HashSet<String> {
    s.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() >= 3).map(|w| w.to_string()).collect()
}

struct Item {
    class: u8,
    score: usize,
    occurred: String,
    id: String,
    step: Value,
}

pub fn plan_next(owner: &str, goal: &str, now: &str) -> Value {
    let view = match open_verified(owner) {
        Ok(v) => v,
        Err(e) => return json!({ "goal": goal, "status": "insufficient evidence", "reason": e, "steps": [] }),
    };
    let gw = words(goal);
    let score = |t: &str| words(t).intersection(&gw).count();
    let mut evs: Vec<&crate::versioned::EventRow> = view.events.values().collect();
    evs.sort_by(|a, b| b.occurred_at.cmp(&a.occurred_at).then(a.event_id.cmp(&b.event_id)));
    let done: HashSet<String> = evs
        .iter()
        .flat_map(|e| e.tags.split(',').filter_map(|t| t.strip_prefix("done:")).map(|s| s.to_string()).collect::<Vec<_>>())
        .collect();
    let mut items: Vec<Item> = Vec::new();
    let mut decisions = 0usize;
    for e in &evs {
        if done.contains(&e.event_id) {
            continue;
        }
        let tags: Vec<&str> = e.tags.split(',').collect();
        let low = e.text.to_lowercase();
        let q = safety::trunc(&e.text, 80);
        let done_test = format!("an event tagged done:{} exists (self_sql: SELECT COUNT(*) FROM events WHERE tags LIKE '%done:{}%' returns >= 1)", e.event_id, e.event_id);
        let (class, title, exit, risk) = if e.kind == "outcome" && (tags.iter().any(|t| *t == "fail" || *t == "failed") || low.contains("fail")) {
            (0u8, format!("fix failing: {q}"), format!("the re-run passes and {done_test}"), "high: a recorded failure is still open")
        } else if tags.contains(&"open") || low.starts_with("todo") || low.starts_with("open:") {
            (2, format!("close open item: {q}"), done_test, "medium: open work item")
        } else if e.kind == "decision" && decisions < MAX_DECISIONS {
            decisions += 1;
            (3, format!("carry out decision: {q}"), format!("an outcome event recorded after {} and {done_test}", e.occurred_at), "low: decided, not yet confirmed done")
        } else {
            continue;
        };
        items.push(Item {
            class,
            score: score(&e.text),
            occurred: e.occurred_at.clone(),
            id: e.event_id.clone(),
            step: json!({ "title": title, "why": [e.event_id], "exit_test": exit, "risk": risk }),
        });
    }
    // claims that no longer verify (cites filtered to events that exist; none -> no step)
    if let Ok(claims) = load_claims(owner) {
        let ids: HashSet<String> = evs.iter().map(|e| e.event_id.clone()).collect();
        for c in claims {
            let r = check(owner, &c, now);
            let st = r["status"].as_str().unwrap_or("");
            if st == "verified" {
                continue;
            }
            let why: Vec<&String> = c.cites.iter().filter(|i| ids.contains(*i)).collect();
            if why.is_empty() {
                continue;
            }
            items.push(Item {
                class: 1,
                score: score(&c.text),
                occurred: c.recorded_at.clone(),
                id: c.claim_id.clone(),
                step: json!({ "title": format!("re-check claim {} ({st}): {}", c.claim_id, safety::trunc(&c.text, 80)), "why": why,
                    "exit_test": format!("self_fact_check {{claim_id: {}}} returns verified", c.claim_id), "risk": "medium: a stored claim no longer holds" }),
            });
        }
    }
    if items.is_empty() {
        return json!({ "goal": goal, "status": "insufficient evidence", "reason": "the log has no failed tests, open items, decisions or unverified claims to plan from", "steps": [] });
    }
    items.sort_by(|a, b| b.score.cmp(&a.score).then(a.class.cmp(&b.class)).then(b.occurred.cmp(&a.occurred)).then(a.id.cmp(&b.id)));
    let matched = items.iter().filter(|i| i.score > 0).count();
    let steps: Vec<Value> = items
        .into_iter()
        .take(MAX_STEPS)
        .enumerate()
        .map(|(n, mut i)| {
            i.step["order"] = json!(n + 1);
            i.step
        })
        .collect();
    let mut out = json!({ "goal": goal, "status": "ok", "steps": steps, "goal_matched_items": matched });
    if matched == 0 && !gw.is_empty() {
        out["evidence"] = json!("thin: no log item mentions the goal words; steps are the open work in the log");
    }
    out
}
