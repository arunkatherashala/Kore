//! L3.2 alias learning (docs/L3_2.md): refusals and confirmed corrections become aliases, behind one gate.
//!
//! A proposal (question + SQL, optionally an expected result, optionally owner confirmation) is applied ONLY when
//! the SQL runs on the schema with KORE and its result equals the expectation (or the owner confirmed). Anything
//! else stays pending for the owner or is rejected. The alias is extracted by `Reasoner::search` (a reading of the
//! question whose result equals the SQL result). Every applied alias is a typed row in `aliaslearn/aliases.kore`
//! with its evidence event and source, and can be disabled or reverted to an earlier version.

#[cfg(test)]
pub mod pool;
#[cfg(test)]
mod tests;

use crate::reasoner::{self, Ln, Reasoner, ReasonerProposer, World};
use crate::versioned as vl;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn dir(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("aliaslearn")
}
fn rows(owner: &str, f: &str) -> Vec<Value> {
    crate::kore_rows::read(&dir(owner).join(f)).unwrap_or_default()
}
fn put(owner: &str, f: &str, r: &[Value]) -> Result<(), String> {
    std::fs::create_dir_all(dir(owner)).map_err(|e| e.to_string())?;
    crate::kore_rows::write(&dir(owner).join(f), r)
}
fn gs<'a>(r: &'a Value, k: &str) -> &'a str {
    r[k].as_str().unwrap_or("")
}
fn hash8(s: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(s.as_bytes()).iter().take(4).map(|b| format!("{b:02x}")).collect()
}
fn evidence(owner: &str, body: Value, step: &str) -> Result<String, String> {
    crate::authorize::append_event_locked(owner, "aliaslearn", "statement", &body.to_string(), vec!["aliaslearn".into(), format!("step:{step}")]).map(|r| r.0)
}
fn next_version(all: &[Value]) -> i64 {
    all.iter().filter_map(|r| r["version"].as_i64()).max().unwrap_or(0) + 1
}

/// A refusal on an unknown word is a learning opportunity: logged once per question.
pub fn log_opportunity(owner: &str, question: &str, reason: &str) {
    if !reason.contains("unknown word") {
        return;
    }
    let id = format!("op-{}", hash8(question));
    let mut all = rows(owner, "opportunities.kore");
    if all.iter().any(|r| gs(r, "id") == id) {
        return;
    }
    all.push(json!({"id": id, "question": crate::safety::trunc(question, 300), "reason": crate::safety::trunc(reason, 200), "status": "open", "at": vl::now_iso()}));
    let _ = put(owner, "opportunities.kore", &all);
}

/// True when a refusal of this question was logged as an open learning opportunity.
pub fn has_opportunity(owner: &str, question: &str) -> bool {
    let id = format!("op-{}", hash8(question));
    rows(owner, "opportunities.kore").iter().any(|r| gs(r, "id") == id)
}

pub struct Req<'a> {
    pub owner: &'a str,
    pub question: &'a str,
    pub tables: &'a [(String, String)],
    pub sql: &'a str,
    pub expect: Option<Vec<Vec<String>>>,
    pub confirmed: bool,
    pub source: &'a str,
}

fn queue(owner: &str, r: &Req, status: &str, reason: &str) -> Result<Value, String> {
    let id = format!("pa-{}", hash8(&format!("{}\n{}", r.question, r.sql)));
    let mut all = rows(owner, "pending.kore");
    let row = json!({"id": id, "question": crate::safety::trunc(r.question, 300), "sql": crate::safety::trunc(r.sql, 1000),
        "tables": json!(r.tables.iter().map(|(n, p)| json!({"name": n, "path": p})).collect::<Vec<_>>()).to_string(),
        "reason": crate::safety::trunc(reason, 300), "source": r.source, "status": status, "at": vl::now_iso()});
    match all.iter().position(|x| gs(x, "id") == id) {
        Some(i) => all[i] = row,
        None => all.push(row),
    }
    put(owner, "pending.kore", &all)?;
    Ok(json!({"status": status, "id": id, "reason": reason}))
}

/// The one gate. Returns {status: applied | noop | pending | rejected, ...}.
pub fn submit(r: &Req) -> Result<Value, String> {
    let owner = r.owner;
    let today = reasoner::today_days(&vl::now_iso());
    let (ctx, schemas, blocks) = crate::ask::load_tables(owner, r.tables)?;
    let run = |s: &str| kore_sql::execute(s, &ctx).ok().map(|b| crate::kore_query::block_to_rows(&b));
    let Some(target) = run(r.sql) else { return queue(owner, r, "rejected", "the SQL does not execute on the schema") };
    match (&r.expect, r.confirmed) {
        (Some(w), _) if !reasoner::rows_equal(&target, w) => return queue(owner, r, "rejected", "the SQL result differs from the expectation"),
        (None, false) => return queue(owner, r, "pending", "no expectation and no owner confirmation"),
        _ => {}
    }
    let mut p = ReasonerProposer::load(owner, today);
    let world = World::new(&schemas, &blocks);
    let fit = match p.r.search(r.question, &world, r.sql, &mut |s| run(s), &target) {
        Ok(f) => f,
        Err(e) => return queue(owner, r, "pending", &e),
    };
    if fit.is_empty() {
        return Ok(json!({"status": "noop", "reason": "the Reasoner already answers this question with the same result"}));
    }
    let owner_src = r.source == "owner";
    let bare = Reasoner::new(today);
    let mut all = rows(owner, "aliases.kore");
    let mut todo: Vec<(String, Ln)> = Vec::new();
    for (tok, l) in &fit {
        if !owner_src && !bare.link(tok, &world, &BTreeMap::new(), &mut Vec::new()).is_empty() {
            return queue(owner, r, "pending", &format!("'{tok}' already links to an existing column, table or value: an alias would make it ambiguous"));
        }
        let target = match l { Ln::Col(_, c) => Ln::Col("*".into(), c.clone()), x => x.clone() };
        if let Some(a) = p.r.aliases.iter().find(|a| &a.0 == tok && a.2 > 0 && a.1 != target) {
            return queue(owner, r, "pending", &format!("'{tok}' already has the active alias {}", a.1.enc()));
        }
        if !all.iter().any(|a| gs(a, "token") == tok && gs(a, "target") == target.enc() && gs(a, "status") == "active") {
            todo.push((tok.clone(), target));
        }
    }
    if todo.is_empty() {
        return Ok(json!({"status": "noop", "reason": "the aliases are already stored"}));
    }
    let eid = evidence(owner, json!({"event": "alias_apply", "question": crate::safety::trunc(r.question, 200), "sql": crate::safety::trunc(r.sql, 400), "source": r.source,
        "tables": r.tables.iter().map(|(n, p)| json!({"name": n, "path": p})).collect::<Vec<_>>(),
        "aliases": todo.iter().map(|(t, l)| json!({"token": t, "target": l.enc()})).collect::<Vec<_>>()}), "apply")?;
    let version = next_version(&all);
    let mut out = Vec::new();
    for (i, (tok, l)) in todo.iter().enumerate() {
        let id = format!("al-{version}-{i}");
        match p.r.aliases.iter_mut().find(|a| &a.0 == tok && &a.1 == l) {
            Some(a) => a.2 = a.2.max(0) + 1,
            None => p.r.aliases.push((tok.clone(), l.clone(), 1)),
        }
        all.push(alias_row(&id, version, tok, l, &eid, r.source, r.question, r.sql));
        out.push(json!({"id": id, "token": tok, "target": l.enc()}));
    }
    reasoner::save(owner, &p.r)?;
    put(owner, "aliases.kore", &all)?;
    Ok(json!({"status": "applied", "version": version, "evidence": eid, "aliases": out}))
}

#[allow(clippy::too_many_arguments)]
fn alias_row(id: &str, version: i64, tok: &str, l: &Ln, eid: &str, source: &str, q: &str, sql: &str) -> Value {
    json!({"id": id, "version": version, "token": tok, "target": l.enc(), "status": "active", "evidence": eid, "source": source,
        "question": crate::safety::trunc(q, 300), "sql": crate::safety::trunc(sql, 600), "at": vl::now_iso()})
}

/// Provenance for aliases the owner taught through `learn` (`reasoner::learn` already stored them).
pub fn record_owner(owner: &str, question: &str, sql: &str, fit: &BTreeMap<String, Ln>, eid: &str) {
    let mut all = rows(owner, "aliases.kore");
    let version = next_version(&all);
    let mut n = 0;
    for (tok, l) in fit {
        if all.iter().any(|a| gs(a, "token") == tok && gs(a, "target") == l.enc() && gs(a, "status") == "active") { continue; }
        all.push(alias_row(&format!("al-{version}-{n}"), version, tok, l, eid, "owner", question, sql));
        n += 1;
    }
    if n > 0 { let _ = put(owner, "aliases.kore", &all); }
}

fn remove_from_reasoner(owner: &str, tok: &str, target: &str) -> Result<(), String> {
    let mut p = ReasonerProposer::load(owner, 0);
    p.r.aliases.retain(|a| !(a.0 == tok && a.1.enc() == target));
    reasoner::save(owner, &p.r)
}

/// Roll back one alias: it stops applying at once; the row stays with status `disabled`.
pub fn disable(owner: &str, id: &str) -> Result<Value, String> {
    let mut all = rows(owner, "aliases.kore");
    let i = all.iter().position(|r| gs(r, "id") == id).ok_or("unknown alias id")?;
    if gs(&all[i], "status") != "active" {
        return Ok(json!({"id": id, "status": gs(&all[i], "status"), "note": "not active"}));
    }
    remove_from_reasoner(owner, gs(&all[i], "token"), gs(&all[i], "target"))?;
    all[i]["status"] = json!("disabled");
    put(owner, "aliases.kore", &all)?;
    let eid = evidence(owner, json!({"event": "alias_disable", "id": id}), "disable")?;
    Ok(json!({"id": id, "status": "disabled", "evidence": eid}))
}

/// Roll back to a version: every active alias created after `version` is disabled.
pub fn revert_to(owner: &str, version: i64) -> Result<Value, String> {
    let ids: Vec<String> = rows(owner, "aliases.kore").iter().filter(|r| gs(r, "status") == "active" && r["version"].as_i64().unwrap_or(0) > version).map(|r| gs(r, "id").to_string()).collect();
    for id in &ids { disable(owner, id)?; }
    Ok(json!({"reverted_to": version, "disabled": ids}))
}

/// Owner confirms a pending proposal: it goes through the same gate with `confirmed = true`.
pub fn confirm_pending(owner: &str, id: &str) -> Result<Value, String> {
    let all = rows(owner, "pending.kore");
    let row = all.iter().find(|r| gs(r, "id") == id && gs(r, "status") == "pending").ok_or("no pending proposal with that id")?;
    let t: Vec<Value> = serde_json::from_str(gs(row, "tables")).map_err(|e| e.to_string())?;
    let tables: Vec<(String, String)> = t.iter().filter_map(|x| Some((x["name"].as_str()?.to_string(), x["path"].as_str()?.to_string()))).collect();
    let out = submit(&Req { owner, question: gs(row, "question"), tables: &tables, sql: gs(row, "sql"), expect: None, confirmed: true, source: "owner" })?;
    if out["status"] == "applied" || out["status"] == "noop" {
        let mut all = all.clone();
        if let Some(r) = all.iter_mut().find(|r| gs(r, "id") == id) { r["status"] = json!("done"); }
        put(owner, "pending.kore", &all)?;
    }
    Ok(out)
}

pub fn list(owner: &str) -> Vec<Value> {
    rows(owner, "aliases.kore")
}
