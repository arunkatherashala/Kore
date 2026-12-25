//! L3.3 (docs/L3_3.md): the two failure kinds beyond contradicted facts. Data only, like the rest of the ARU
//! writer: `action_failed` and `question_corrected` cases live in the same `_aru.kore` table; the fixed
//! harness runs them through `Subjects` (real ones in `cargo test`, "before" fixtures in the exit tests).

use crate::aru_writer::{case_hash_of, Case, Obs, KIND_ACTION, KIND_QUESTION};
use crate::reasoner::{self, Ln, Reasoner, World};
use crate::versioned as vl;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const SAMPLE_ROWS: usize = 200;

/// A question case as the subject sees it.
pub struct QCase {
    pub question: String,
    /// (table name, csv text)
    pub tables: Vec<(String, String)>,
    /// (token, encoded target) applied by the correction
    pub aliases: Vec<(String, String)>,
    pub today: i64,
}

pub type Rows = Vec<Vec<String>>;

/// The things a case is checked against: the fact resolver, the action outcome classifier and the question
/// answerer (it gets the case with its aliases). Swapping one yields the "before" fixture of its kind.
pub struct Subjects<'a> {
    pub fact: &'a dyn Fn(&[Obs]) -> Option<String>,
    /// (expected text, exit code, timed out, summary) -> passed?
    pub judge: &'a dyn Fn(&str, Option<i32>, bool, &str) -> bool,
    pub ask: &'a dyn Fn(&QCase) -> Result<Rows, String>,
}

pub fn real_judge(expected: &str, code: Option<i32>, timed_out: bool, summary: &str) -> bool {
    crate::autonomy::outcome::judge(expected, code, timed_out, summary).passed
}

/// Answer on an in-memory copy of the tables; `apply` = with the correction's aliases.
pub fn ask_with(c: &QCase, apply: bool) -> Result<Rows, String> {
    let mut ctx = kore_sql::KqlContext::new();
    ctx.set_dquote_strings(false);
    let (mut schemas, mut blocks) = (Vec::new(), Vec::new());
    for (n, csv) in &c.tables {
        let b = crate::ask::csv_block(csv)?;
        ctx.register(n, b.clone());
        schemas.push(crate::ask::schema_of(n, &b));
        blocks.push(b);
    }
    let mut r = Reasoner::new(c.today);
    if apply {
        for (t, e) in &c.aliases {
            r.aliases.push((t.clone(), Ln::dec(e).ok_or("bad alias target")?, 1));
        }
    }
    let world = World::new(&schemas, &blocks);
    let o = r.answer(&c.question, &world).map_err(|e| e.msg())?;
    let named = || schemas.iter().map(|s| s.name.clone()).zip(blocks.iter().cloned()).collect();
    crate::ties::run(&ctx, &named, &o).map(|b| crate::kore_query::block_to_rows(&b))
}

pub fn real_ask(c: &QCase) -> Result<Rows, String> {
    ask_with(c, true)
}

pub fn real() -> Subjects<'static> {
    Subjects { fact: &crate::aru_writer::resolve, judge: &real_judge, ask: &real_ask }
}

// ─── harness side ───────────────────────────────────────────────────────────

pub fn check_action(c: &Case, judge: &dyn Fn(&str, Option<i32>, bool, &str) -> bool) -> Result<(), String> {
    let p: Value = serde_json::from_str(&c.payload).map_err(|e| format!("case {}: bad payload ({e})", c.case_id))?;
    let params: BTreeMap<String, String> = p["params"].as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect()).unwrap_or_default();
    crate::actions::param_keys_ok(&c.key, &params).map_err(|e| format!("case {} ({}): {e}", c.case_id, c.key))?;
    if p["claim"].as_str() != Some(format!("action_success:{}", c.key).as_str()) {
        return Err(format!("case {}: wrong belief claim {}", c.case_id, p["claim"]));
    }
    let passed = judge(p["expected"].as_str().unwrap_or(""), p["exit"].as_i64().map(|x| x as i32), p["timed_out"].as_bool().unwrap_or(false), p["summary"].as_str().unwrap_or(""));
    if passed {
        return Err(format!("case {} ({}): a failed run (exit {}) is classified as passed; a failure update on action_success:{} is expected", c.case_id, c.key, p["exit"], c.key));
    }
    Ok(())
}

pub fn qcase_of(c: &Case) -> Result<QCase, String> {
    let p: Value = serde_json::from_str(&c.payload).map_err(|e| format!("case {}: bad payload ({e})", c.case_id))?;
    let strs = |v: &Value| -> Vec<(String, String)> { v.as_array().map(|a| a.iter().filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_str()?.to_string()))).collect()).unwrap_or_default() };
    Ok(QCase { question: c.key.clone(), tables: strs(&p["tables"]), aliases: strs(&p["aliases"]), today: p["today"].as_i64().unwrap_or(0) })
}

pub fn check_question(c: &Case, ask: &dyn Fn(&QCase) -> Result<Rows, String>) -> Result<(), String> {
    let q = qcase_of(c)?;
    let want: Rows = serde_json::from_str(&c.expected).map_err(|e| format!("case {}: bad expected ({e})", c.case_id))?;
    match ask(&q) {
        Ok(got) if reasoner::rows_equal(&got, &want) => Ok(()),
        Ok(got) => Err(format!("case {} ('{}'): wrong answer {:?}, expected {:?}", c.case_id, c.key, got, want)),
        Err(e) => Err(format!("case {} ('{}'): still refused or failing ({e}); the correction ({}) is missing", c.case_id, c.key, c.old)),
    }
}

/// Check one case of any kind.
pub fn check(c: &Case, s: &Subjects) -> Result<(), String> {
    if case_hash_of(c) != c.case_id {
        return Err(format!("case {}: content hash mismatch", c.case_id));
    }
    match c.kind.as_str() {
        KIND_ACTION => check_action(c, s.judge),
        KIND_QUESTION => check_question(c, s.ask),
        _ => match (s.fact)(&c.obs) {
            Some(v) if v == c.expected => Ok(()),
            got => Err(format!("case {} ({}): expected {}, got {:?} (old value was {})", c.case_id, c.key, c.expected, got, c.old)),
        },
    }
}

// ─── writer side ────────────────────────────────────────────────────────────

fn mk(kind: &str, key: String, expected: String, old: String, payload: String, cites: Vec<String>) -> Case {
    let mut c = Case { case_id: String::new(), kind: kind.into(), key, expected, old, obs: vec![], cites, payload };
    c.case_id = case_hash_of(&c);
    c
}

/// Failed actions (replayed status `failed`) -> cases.
pub fn action_cases(events: &BTreeMap<String, vl::EventRow>) -> Vec<Case> {
    let map = events.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut out = Vec::new();
    for a in crate::actions::replay(&map).values().filter(|a| a.status == "failed") {
        let r = &a.result;
        let exit = r["exit_code"].as_i64();
        let payload = json!({"params": a.params, "expected": crate::safety::trunc(&a.expected, 300), "exit": exit,
            "timed_out": r["timed_out"].as_bool().unwrap_or(false), "summary": crate::safety::trunc(r["summary"].as_str().unwrap_or(""), 600),
            "claim": format!("action_success:{}", a.kind)}).to_string();
        let mut cites: Vec<String> = a.trail.iter().map(|t| t.1.clone()).collect();
        cites.sort();
        cites.dedup();
        out.push(mk(KIND_ACTION, a.kind.clone(), "failed".into(), format!("exit {}", exit.map_or("none".into(), |x| x.to_string())), payload, cites));
    }
    out
}

fn sample_csv(b: &kore_core::DataBlock, s: &crate::ask::TableSchema) -> String {
    let mut out = String::new();
    crate::csvio::write_record(&mut out, &s.columns.iter().map(|c| c.0.clone()).collect::<Vec<_>>());
    for row in crate::kore_query::block_to_rows(b).into_iter().take(SAMPLE_ROWS) {
        let row: Vec<String> = row.into_iter().map(|v| if v == "NULL" { String::new() } else { v }).collect();
        crate::csvio::write_record(&mut out, &row);
    }
    out
}

/// A refused question answered by an applied alias (the `alias_apply` evidence events of the alias gate).
pub fn question_cases(owner: &str, events: &BTreeMap<String, vl::EventRow>) -> Vec<Case> {
    let mut out = Vec::new();
    for e in events.values().filter(|e| e.source == "aliaslearn" && e.tags.split(',').any(|t| t.trim() == "step:apply")) {
        let Ok(js) = serde_json::from_str::<Value>(&e.text) else { continue };
        if js["event"] != "alias_apply" {
            continue;
        }
        let (Some(q), Some(sql)) = (js["question"].as_str(), js["sql"].as_str()) else { continue };
        let tables: Vec<(String, String)> = js["tables"].as_array().map(|a| a.iter().filter_map(|x| Some((x["name"].as_str()?.to_string(), x["path"].as_str()?.to_string()))).collect()).unwrap_or_default();
        let aliases: Vec<(String, String)> = js["aliases"].as_array().map(|a| a.iter().filter_map(|x| Some((x["token"].as_str()?.to_string(), x["target"].as_str()?.to_string()))).collect()).unwrap_or_default();
        if tables.is_empty() || aliases.is_empty() || !crate::aliaslearn::has_opportunity(owner, q) {
            continue; // not a refusal that was later corrected
        }
        let Ok((_, schemas, blocks)) = crate::ask::load_tables(owner, &tables) else { continue };
        let samples: Vec<(String, String)> = schemas.iter().zip(&blocks).map(|(s, b)| (s.name.clone(), sample_csv(b, s))).collect();
        let mut qc = QCase { question: q.to_string(), tables: samples, aliases, today: reasoner::today_days(&e.occurred_at) };
        let mut ctx = kore_sql::KqlContext::new();
        for (n, csv) in &qc.tables {
            let Ok(b) = crate::ask::csv_block(csv) else { continue };
            ctx.register(n, b);
        }
        let Some(want) = kore_sql::execute(sql, &ctx).ok().map(|b| crate::kore_query::block_to_rows(&b)) else { continue };
        let before = ask_with(&qc, false);
        if before.as_ref().map_or(false, |r| reasoner::rows_equal(r, &want)) {
            continue; // the Reasoner answers it without the alias: no failure to pin
        }
        if !ask_with(&qc, true).map_or(false, |r| reasoner::rows_equal(&r, &want)) {
            continue; // the correction does not reproduce on the sample: do not write a case that cannot pass
        }
        qc.tables.sort();
        let pair = |v: &[(String, String)]| v.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>();
        let payload = json!({"tables": pair(&qc.tables), "aliases": pair(&qc.aliases), "today": qc.today}).to_string();
        let old = before.err().unwrap_or_else(|| "wrong answer".into());
        out.push(mk(KIND_QUESTION, q.to_string(), serde_json::to_string(&want).unwrap_or_default(), crate::safety::trunc(&old, 120).to_string(), payload, vec![e.event_id.clone()]));
    }
    out
}
