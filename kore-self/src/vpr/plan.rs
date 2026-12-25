//! (B) `self_plan_next {goal}`: ordered steps built only from the log. Each step cites the
//! events it comes from, names an exit test and a risk. Nothing is invented: step titles quote
//! the cited event text. No usable log items, or a goal no stored item matches -> "insufficient
//! evidence". See docs/PLANNER_FIX.md.
//!
//! An item's kind is its log kind or a kind tag (`self_ingest` logs kind `note` + the caller's
//! kind as a tag). Sources: failed tests (outcome events tagged `fail`/`failed` or whose text says
//! "fail"), claims that no longer verify, open work (tag `open`, kind `decision`, text starting
//! `Open work:` / `todo` / `open:`). Goals (kind `goal` or text `Goal:`) are context, listed under
//! `goals`. Decision records whose text is JSON (loop / controller / authorize) are never steps;
//! they are listed under `internal`. An item is closed once an event carries the tag
//! `done:<event_id>` (see `self_work_done`). Rank: failures, then claims, then BM25 relevance to
//! the goal (recall_v2) + importance + recency.

use super::{check, load_claims, open_verified};
use crate::recall_v2::{self, Doc, Params};
use crate::safety;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// Class of auto-generated re-check items: below failures (0) and open work (2), by a fixed rule.
pub const CLAIM_CLASS: u8 = 3;
const MAX_STEPS: usize = 10;
const MAX_INTERNAL: usize = 10;
const STOP: [&str; 10] = ["and", "the", "for", "with", "from", "into", "this", "that", "are", "was"];

fn words(s: &str) -> HashSet<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 3 && !STOP.contains(w))
        .map(|w| w.to_string())
        .collect()
}

fn strip_prefix_ci<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    let t = s.trim_start();
    if t.len() >= p.len() && t.is_char_boundary(p.len()) && t[..p.len()].eq_ignore_ascii_case(p) {
        Some(t[p.len()..].trim_start())
    } else {
        None
    }
}

fn find_exit(text: &str) -> Option<usize> {
    let pat = b"exit test:";
    text.as_bytes().windows(pat.len()).position(|w| w.eq_ignore_ascii_case(pat))
}

/// `Exit test: ...` text inside an item, if any (rest of the text after the marker).
pub fn extract_exit_test(text: &str) -> Option<String> {
    let i = find_exit(text)?;
    let t = text[i + "exit test:".len()..].trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn without_exit_test(text: &str) -> &str {
    match find_exit(text) {
        Some(i) => text[..i].trim_end(),
        None => text,
    }
}

/// Group key of an open work item: its body with `Open work:` / `open:` and repeated
/// `do: ` / `carry out decision: ` prefixes (added by brain actions) stripped, lowercased,
/// whitespace collapsed. Copies of one item share a key.
pub fn group_key(text: &str) -> String {
    let t = without_exit_test(text);
    let mut cur = strip_prefix_ci(t, "open work:").or_else(|| strip_prefix_ci(t, "open:")).unwrap_or(t.trim());
    while let Some(r) = strip_prefix_ci(cur, "do:").or_else(|| strip_prefix_ci(cur, "carry out decision:")).or_else(|| strip_prefix_ci(cur, "open:")) {
        cur = r;
    }
    cur.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Item {
    class: u8,
    key: String,
    occurred: String,
    id: String,
    doc: Option<Doc>,
    step: Value,
}

pub fn plan_next(owner: &str, goal: &str, now: &str) -> Value {
    let view = match open_verified(owner) {
        Ok(v) => v,
        Err(e) => return json!({ "goal": goal, "status": "insufficient evidence", "reason": e, "steps": [] }),
    };
    let gw = words(goal);
    let mut gq: Vec<&String> = gw.iter().collect();
    gq.sort();
    let query = gq.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ");
    let mut evs: Vec<&crate::versioned::EventRow> = view.events.values().collect();
    evs.sort_by(|a, b| b.occurred_at.cmp(&a.occurred_at).then(a.event_id.cmp(&b.event_id)));
    let done: HashSet<String> = evs
        .iter()
        .flat_map(|e| e.tags.split(',').filter_map(|t| t.trim().strip_prefix("done:")).map(|s| s.to_string()).collect::<Vec<_>>())
        .collect();
    // closing any copy of an item closes the whole group
    let done_keys: HashSet<String> = done.iter().filter_map(|id| view.events.get(id)).map(|e| group_key(&e.text)).filter(|k| !k.is_empty()).collect();
    let mut items: Vec<Item> = Vec::new();
    let mut goals: Vec<Doc> = Vec::new();
    let mut internal: Vec<Value> = Vec::new();
    for e in &evs {
        if done.contains(&e.event_id) {
            continue;
        }
        let tags: Vec<&str> = e.tags.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
        let is = |k: &str| e.kind.eq_ignore_ascii_case(k) || tags.iter().any(|t| t.eq_ignore_ascii_case(k));
        let closes_other = tags.iter().any(|t| t.starts_with("done:"));
        let low = e.text.trim_start().to_lowercase();
        let doc = Doc {
            event_id: e.event_id.clone(),
            kind: e.kind.clone(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            recorded_at: e.occurred_at.clone(),
            // relevance is judged on the work text, not on its acceptance criterion
            text: without_exit_test(&e.text).to_string(),
        };
        let open_text = strip_prefix_ci(&e.text, "open work:").or_else(|| strip_prefix_ci(&e.text, "open:"));
        if (is("goal") || low.starts_with("goal:")) && !closes_other {
            goals.push(doc);
            continue;
        }
        let blob = low.starts_with('{') || low.starts_with('[');
        if is("decision") && blob {
            if internal.len() < MAX_INTERNAL {
                internal.push(json!({ "event_id": e.event_id, "source": e.source, "text": safety::trunc(&e.text, 80) }));
            }
            continue;
        }
        let imp = recall_v2::importance(&doc);
        let failed = is("outcome") && (tags.iter().any(|t| *t == "fail" || *t == "failed") || low.contains("fail"));
        let open = tags.contains(&"open") || is("todo") || is("decision") || open_text.is_some() || low.starts_with("todo");
        let (class, title, exit, risk) = if closes_other {
            continue;
        } else if failed {
            let done_test = format!("an event tagged done:{} exists (self_work_done {{event_id: {}}})", e.event_id, e.event_id);
            let q = safety::trunc(&e.text, 80);
            (0u8, format!("fix failing: {q}"), extract_exit_test(&e.text).unwrap_or(format!("the re-run passes and {done_test}")), "high: a recorded failure is still open".to_string())
        } else if open {
            if done_keys.contains(&group_key(&e.text)) {
                continue;
            }
            let body = without_exit_test(open_text.unwrap_or(&e.text));
            let q = safety::trunc(body, 100);
            let title = if is("decision") && open_text.is_none() { format!("carry out decision: {q}") } else { format!("do: {q}") };
            let risk = if imp >= 0.85 { format!("high: important open work (importance {imp:.2})") } else { format!("medium: open work item (importance {imp:.2})") };
            (2, title, extract_exit_test(&e.text).unwrap_or_else(|| "define exit test".to_string()), risk)
        } else {
            continue;
        };
        items.push(Item {
            class,
            key: if class == 2 { group_key(&e.text) } else { String::new() },
            occurred: e.occurred_at.clone(),
            id: e.event_id.clone(),
            doc: Some(doc),
            step: json!({ "title": title, "why": [e.event_id], "exit_test": exit, "risk": risk, "importance": (imp * 100.0).round() / 100.0 }),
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
                class: CLAIM_CLASS,
                key: c.text.clone(),
                occurred: c.recorded_at.clone(),
                id: c.claim_id.clone(),
                doc: None,
                step: json!({ "title": format!("re-check claim {} ({st}): {}", c.claim_id, safety::trunc(&c.text, 80)), "why": why,
                    "exit_test": format!("self_fact_check {{claim_id: {}}} returns verified", c.claim_id), "risk": "medium: a stored claim no longer holds" }),
            });
        }
    }
    // show each real open item once: keep the oldest copy of a group
    {
        let mut best: HashMap<String, usize> = HashMap::new();
        for (n, i) in items.iter().enumerate() {
            if i.class == 2 && !i.key.is_empty() {
                let e = best.entry(i.key.clone()).or_insert(n);
                if (&i.occurred, &i.id) < (&items[*e].occurred, &items[*e].id) {
                    *e = n;
                }
            }
        }
        let mut n = 0;
        items.retain(|i| {
            n += 1;
            !(i.class == 2 && !i.key.is_empty() && best[&i.key] != n - 1)
        });
    }
    if items.is_empty() {
        return json!({ "goal": goal, "status": "insufficient evidence", "reason": "the log has no failed tests, open work, decisions or unverified claims to plan from", "steps": [], "internal": internal });
    }
    // score = relevance (BM25 over open work + goals, recall_v2) + importance + 0.2 * recency;
    // claims by goal-word overlap
    let mut pool: Vec<Doc> = items.iter().filter_map(|i| i.doc.clone()).collect();
    pool.extend(goals.iter().cloned());
    let p = Params { top_k: pool.len().max(1), as_of: Some(now.to_string()), w_rel: 1.0, w_rec: 0.2, w_imp: 1.0, ..Params::default() };
    let hits: HashMap<String, f64> = recall_v2::rank(&pool, &query, &p).into_iter().map(|h| (h.doc.event_id.clone(), h.score)).collect();
    let matched_goals: Vec<Value> = goals
        .iter()
        .filter(|g| hits.contains_key(&g.event_id))
        .map(|g| json!({ "event_id": g.event_id, "text": safety::trunc(&g.text, 100) }))
        .collect();
    let mut scored: Vec<(f64, bool, Item)> = items
        .into_iter()
        .map(|i| {
            let (s, m) = match &i.doc {
                Some(d) => match hits.get(&d.event_id) {
                    Some(s) => (*s, true),
                    None => (p.w_imp * recall_v2::importance(d), false),
                },
                None => {
                    let n = words(&i.key).intersection(&gw).count();
                    (n as f64, n > 0)
                }
            };
            (s, m, i)
        })
        .collect();
    let matched = scored.iter().filter(|x| x.1).count() + matched_goals.len();
    if !gw.is_empty() && matched == 0 {
        return json!({ "goal": goal, "status": "insufficient evidence", "reason": "no log item (goal, open work, failure or claim) mentions the goal words", "steps": [], "internal": internal });
    }
    crate::planrank::sort(owner, &mut scored, |x| crate::planrank::Key { class: x.2.class, base: x.0, occurred: x.2.occurred.clone(), id: x.2.id.clone(), ty: x.2.doc.as_ref().map_or("claim".to_string(), |d| crate::planrank::item_type(&d.kind, &d.tags)) });
    // auto-generated re-check items rank below owner-provided work (class CLAIM_CLASS) and collapse into one step
    let (claims, mut scored): (Vec<_>, Vec<_>) = scored.into_iter().partition(|x| x.2.class == CLAIM_CLASS);
    if !claims.is_empty() {
        let n = claims.len();
        let mut why: Vec<Value> = Vec::new();
        for (_, _, i) in &claims {
            for w in i.step["why"].as_array().cloned().unwrap_or_default() {
                if !why.contains(&w) && why.len() < 20 {
                    why.push(w);
                }
            }
        }
        let ids: Vec<String> = claims.iter().take(5).map(|x| x.2.id.clone()).collect();
        let first = claims[0].2.occurred.clone();
        scored.push((
            0.0,
            false,
            Item {
                class: CLAIM_CLASS,
                key: String::new(),
                occurred: first,
                id: "claims-summary".into(),
                doc: None,
                step: json!({ "title": format!("{n} stale claims awaiting re-check"), "why": why, "claims": ids,
                    "exit_test": "self_fact_check on each listed claim returns verified (the loop tick re-verifies them when their source file is available)",
                    "risk": "low: auto-generated re-check items" }),
            },
        ));
    }
    let steps: Vec<Value> = scored
        .into_iter()
        .take(MAX_STEPS)
        .enumerate()
        .map(|(n, (s, m, mut i))| {
            i.step["order"] = json!(n + 1);
            i.step["score"] = json!((s * 1000.0).round() / 1000.0);
            i.step["goal_match"] = json!(m);
            i.step
        })
        .collect();
    json!({ "goal": goal, "status": "ok", "steps": steps, "goal_matched_items": matched, "goals": matched_goals, "internal": internal })
}

/// `self_work_done {event_id, outcome, evidence_event?}`: append an outcome event tagged
/// `done:<event_id>` (and `evidence:<id>`). Both ids must exist. Caller holds `LOG_LOCK`.
pub fn work_done(owner: &str, event_id: &str, outcome: &str, evidence: Option<&str>) -> Result<Value, String> {
    if outcome.trim().is_empty() {
        return Err("'outcome' must not be empty".into());
    }
    let view = open_verified(owner)?;
    if !view.events.contains_key(event_id) {
        return Err(format!("no event '{event_id}' in the log"));
    }
    if let Some(ev) = evidence {
        if !view.events.contains_key(ev) {
            return Err(format!("no evidence event '{ev}' in the log"));
        }
    }
    let mut tags = vec![format!("done:{event_id}")];
    if let Some(ev) = evidence {
        tags.push(format!("evidence:{ev}"));
    }
    let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log open failed").to_string())?;
    let red = crate::redact::Redactor::load(&safety::owner_dir(owner)).redact(outcome.trim());
    let ev = crate::versioned::NewEvent {
        source: "self_work_done".into(),
        occurred_at: crate::versioned::now_iso(),
        kind: "outcome".into(),
        text: red.text.clone(),
        tags,
        redacted: red.changed(),
    };
    let info = log.append_events(&[ev]).map_err(|e| e.to_string())?;
    Ok(json!({ "closed": event_id, "event_id": info.event_ids.first().cloned().unwrap_or_default(), "evidence": evidence }))
}
