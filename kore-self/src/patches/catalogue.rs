//! The closed catalogue of L3.5 patch types: strict per-type request schema, path rules and the template that builds
//! the new file content. Pure except for reading the target file (and the read-only alias gate of `alias_row`).

use crate::aru_writer::{self, Case, Obs};
use crate::kore_rows;
use crate::reasoner::{self, Reasoner, ReasonerProposer, World};
use crate::rollback::config;
use crate::safety;
use crate::versioned as vl;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub const TYPES: [&str; 5] = ["doc_section", "probe_row", "tune_constant", "aru_case", "alias_row"];
pub const MAX_BODY: usize = 4000;
pub const MAX_DIFF: usize = 8192;
pub const MAX_FILE: u64 = 1 << 20;
const COMMON: [&str; 5] = ["type", "worktree", "crate", "filter", "file"];

/// A validated patch: nothing has been written yet.
pub struct Plan {
    pub ty: String,
    pub rel: String,
    pub path: PathBuf,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
    pub diff: String,
    pub removed: usize,
    pub added: usize,
}

fn fields(req: &Value, extra: &[&str]) -> Result<(), String> {
    let m = req.as_object().ok_or("the request must be an object")?;
    match m.keys().find(|k| !COMMON.contains(&k.as_str()) && !extra.contains(&k.as_str())) {
        Some(k) => Err(format!("field '{}' is not part of this patch type", safety::trunc(k, 40))),
        None => Ok(()),
    }
}

fn st<'a>(req: &'a Value, k: &str) -> Result<&'a str, String> {
    req.get(k).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("'{k}' (a non-empty string) is required"))
}

fn bounded<'a>(req: &'a Value, k: &str, max: usize) -> Result<&'a str, String> {
    let s = st(req, k)?;
    if s.len() > max {
        return Err(format!("'{k}' is {} bytes, the cap is {max}", s.len()));
    }
    Ok(s)
}

fn token(s: &str, what: &str) -> Result<(), String> {
    if s.is_empty() || s.len() > 60 || !s.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)) {
        return Err(format!("{what} must be 1..60 characters of [A-Za-z0-9_.-]"));
    }
    Ok(())
}

/// Relative path of normal components, matching the type's pattern, an existing file whose canonical path is inside the worktree.
fn target(wt: &Path, rel: &str, ok: &dyn Fn(&[&str]) -> bool) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.len() > 200 || rel.contains('\\') {
        return Err("path must be a short relative path with '/' separators".into());
    }
    let p = Path::new(rel);
    if p.is_absolute() || p.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(format!("path '{}' must be relative without '..' or '.'", safety::trunc(rel, 80)));
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if !ok(&parts) {
        return Err(format!("path '{}' is outside the catalogue of this patch type", safety::trunc(rel, 80)));
    }
    let c = wt.join(p).canonicalize().map_err(|_| format!("target '{rel}' does not exist in the sandbox (patches never create files)"))?;
    if !c.starts_with(wt) || !c.is_file() {
        return Err(format!("target '{rel}' is not a file inside the sandbox"));
    }
    if std::fs::metadata(&c).map_err(|e| e.to_string())?.len() > MAX_FILE {
        return Err("target file is larger than 1 MiB".into());
    }
    Ok(c)
}

/// Unified diff by common prefix/suffix (our templates change one contiguous block). Returns (diff, removed, added).
pub fn unified(rel: &str, before: &str, after: &str) -> (String, usize, usize) {
    let b: Vec<&str> = before.lines().collect();
    let a: Vec<&str> = after.lines().collect();
    let mut p = 0;
    while p < b.len() && p < a.len() && b[p] == a[p] {
        p += 1;
    }
    let mut s = 0;
    while s < b.len() - p && s < a.len() - p && b[b.len() - 1 - s] == a[a.len() - 1 - s] {
        s += 1;
    }
    let (rem, add) = (&b[p..b.len() - s], &a[p..a.len() - s]);
    let c0 = p.saturating_sub(3);
    let c1 = (b.len() - s + 3).min(b.len());
    let mut out = format!("--- a/{rel}\n+++ b/{rel}\n@@ -{},{} +{},{} @@\n", c0 + 1, c1 - c0, c0 + 1, (c1 - c0) - rem.len() + add.len());
    for l in &b[c0..p] {
        out.push_str(&format!(" {l}\n"));
    }
    for l in rem {
        out.push_str(&format!("-{l}\n"));
    }
    for l in add {
        out.push_str(&format!("+{l}\n"));
    }
    for l in &b[b.len() - s..c1] {
        out.push_str(&format!(" {l}\n"));
    }
    (out, rem.len(), add.len())
}

fn finish(ty: &str, rel: &str, path: PathBuf, before: Vec<u8>, after: Vec<u8>, rb: &str, ra: &str) -> Result<Plan, String> {
    let (diff, removed, added) = unified(rel, rb, ra);
    if removed > 0 && ty != "tune_constant" {
        return Err(format!("deletes are not allowed ({removed} removed line(s))"));
    }
    if ty == "tune_constant" && (removed != 1 || added != 1) {
        return Err("a constant tune changes exactly one line".into());
    }
    if added == 0 && removed == 0 {
        return Err("the patch changes nothing".into());
    }
    if diff.len() > MAX_DIFF {
        return Err(format!("the diff is {} bytes, the cap is {MAX_DIFF}", diff.len()));
    }
    Ok(Plan { ty: ty.into(), rel: rel.into(), path, before, after, diff, removed, added })
}

fn text_of(b: &[u8]) -> Result<String, String> {
    String::from_utf8(b.to_vec()).map_err(|_| "target is not UTF-8 text".to_string())
}

fn append_text(before: &str, add: &str) -> String {
    let mut s = before.to_string();
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    s.push_str(add);
    s
}

fn kore_bytes(tmp_dir: &Path, f: impl FnOnce(&Path) -> Result<(), String>) -> Result<Vec<u8>, String> {
    std::fs::create_dir_all(tmp_dir).map_err(|e| e.to_string())?;
    let t = tmp_dir.join(format!("tmp_{}.kore", &vl::sha256_hex(&[vl::now_iso().as_bytes()])[..8]));
    let r = f(&t).and_then(|_| std::fs::read(&t).map_err(|e| e.to_string()));
    let _ = std::fs::remove_file(&t);
    r
}

fn case_line(c: &Case) -> String {
    format!("{} {} {} expected={} obs={}", c.case_id, c.kind, c.key, c.expected, c.obs.iter().map(|o| format!("{}|{}|{}", o.at, o.value, o.evidenced as u8)).collect::<Vec<_>>().join(";"))
}

/// Validate a request against its type's schema and build the plan. `wt` is the canonical allow-listed worktree.
pub fn plan(owner: &str, wt: &Path, req: &Value, tmp_dir: &Path) -> Result<Plan, String> {
    let ty = st(req, "type").map_err(|_| format!("'type' is required (one of {})", TYPES.join(", ")))?;
    let rel = st(req, "file")?;
    match ty {
        "doc_section" => {
            fields(req, &["title", "body"])?;
            let (title, body) = (bounded(req, "title", 80)?, bounded(req, "body", MAX_BODY)?);
            if title.contains('\n') || title.contains('\r') {
                return Err("title must be one line".into());
            }
            let path = target(wt, rel, &|p| p.len() == 2 && p[0] == "docs" && p[1].ends_with(".md") && p[1].len() > 3)?;
            let before = std::fs::read(&path).map_err(|e| e.to_string())?;
            let bt = text_of(&before)?;
            let after = append_text(&bt, &format!("\n## {title}\n\n{}\n", body.trim_end()));
            finish(ty, rel, path, before, after.clone().into_bytes(), &bt, &after)
        }
        "probe_row" => {
            fields(req, &["id", "sql"])?;
            let (id, sql) = (st(req, "id")?, bounded(req, "sql", 400)?.trim());
            token(id, "id")?;
            if sql.contains(';') || sql.contains('\n') || sql.contains('\r') || sql.contains('|') || !sql.to_lowercase().starts_with("select ") {
                return Err("a probe is one SELECT statement without ';', '|' or line breaks".into());
            }
            let path = target(wt, rel, &|p| p.len() == 2 && p[0] == "data" && p[1].ends_with("_aru.sql"))?;
            let before = std::fs::read(&path).map_err(|e| e.to_string())?;
            let bt = text_of(&before)?;
            if bt.lines().any(|l| l.split_once('|').map_or(false, |(i, _)| i.trim() == id)) {
                return Err(format!("probe id '{id}' already exists"));
            }
            let after = append_text(&bt, &format!("{id} | {sql}\n"));
            finish(ty, rel, path, before, after.clone().into_bytes(), &bt, &after)
        }
        "tune_constant" => {
            fields(req, &["key", "value"])?;
            let (key, value) = (st(req, "key")?, st(req, "value")?.trim());
            config::check_value(key, value)?;
            let path = target(wt, rel, &|p| p == ["config", "tunables.txt"])?;
            let before = std::fs::read(&path).map_err(|e| e.to_string())?;
            let bt = text_of(&before)?;
            let hits: Vec<usize> = bt.lines().enumerate().filter(|(_, l)| l.split('#').next().unwrap_or("").split_once('=').map_or(false, |(k, _)| k.trim() == key)).map(|(i, _)| i).collect();
            if hits.len() != 1 {
                return Err(format!("key '{key}' must appear on exactly one line of the file (found {})", hits.len()));
            }
            let mut lines: Vec<String> = bt.lines().map(str::to_string).collect();
            let comment = lines[hits[0]].split_once('#').map(|(_, c)| format!("  #{c}")).unwrap_or_default();
            lines[hits[0]] = format!("{key} = {value}{comment}");
            let after = lines.join("\n") + "\n";
            finish(ty, rel, path, before, after.clone().into_bytes(), &bt, &after)
        }
        "aru_case" => {
            fields(req, &["key", "expected", "obs"])?;
            let (key, expected) = (st(req, "key")?, st(req, "expected")?.trim());
            token(key, "key")?;
            expected.parse::<f64>().ok().filter(|n| n.is_finite()).ok_or("expected must be a finite number")?;
            let list = req.get("obs").and_then(|v| v.as_array()).filter(|a| !a.is_empty() && a.len() <= 20).ok_or("obs must list 1..20 observations")?;
            let mut obs = Vec::new();
            for o in list {
                let m = o.as_object().filter(|m| m.keys().all(|k| ["at", "value", "evidenced"].contains(&k.as_str()))).ok_or("an observation has only at, value, evidenced")?;
                let at = m.get("at").and_then(|v| v.as_str()).filter(|s| !s.is_empty() && s.len() <= 40 && !s.contains(['|', '\n'])).ok_or("observation 'at' is a short string")?;
                let value = m.get("value").and_then(|v| v.as_str()).filter(|s| s.parse::<f64>().map_or(false, |n| n.is_finite())).ok_or("observation 'value' is a number string")?;
                obs.push(Obs { at: at.into(), value: value.into(), evidenced: m.get("evidenced").and_then(|v| v.as_bool()).unwrap_or(false) });
            }
            let old = obs.iter().rev().find(|o| o.value != expected).map(|o| o.value.clone()).unwrap_or_default();
            let mut c = Case { case_id: String::new(), key: key.into(), expected: expected.into(), old, obs: obs.clone(), cites: vec![], kind: aru_writer::KIND_FACT.into(), payload: String::new() };
            c.case_id = aru_writer::case_hash(key, &obs, expected);
            aru_writer::check_case(&c, aru_writer::resolve).map_err(|e| format!("the case does not pass the real resolver: {e}"))?;
            let path = target(wt, rel, &|p| p.len() == 4 && p[..3] == ["kore-self", "tests", "generated"] && p[3].ends_with("_aru.kore"))?;
            let before = std::fs::read(&path).map_err(|e| e.to_string())?;
            let mut cases = aru_writer::read_table(&path)?;
            if cases.iter().any(|x| x.case_id == c.case_id) {
                return Err("this case is already in the table".into());
            }
            let rb: String = cases.iter().map(|x| case_line(x) + "\n").collect();
            cases.push(c);
            let after = kore_bytes(tmp_dir, |t| aru_writer::write_table(t, &cases))?;
            let ra: String = cases.iter().map(|x| case_line(x) + "\n").collect();
            finish(ty, rel, path, before, after, &rb, &ra)
        }
        "alias_row" => {
            fields(req, &["token", "question", "sql", "tables", "expect"])?;
            let tok = st(req, "token")?.to_lowercase();
            token(&tok, "token")?;
            let (question, sql) = (bounded(req, "question", 300)?, bounded(req, "sql", 600)?);
            let tables: Vec<(String, String)> = req.get("tables").and_then(|v| v.as_array()).filter(|a| !a.is_empty() && a.len() <= 8).ok_or("tables must list 1..8 {name, path}")?
                .iter().map(|t| Some((t["name"].as_str()?.to_string(), t["path"].as_str()?.to_string()))).collect::<Option<_>>().ok_or("each table needs name and path")?;
            let expect: Vec<Vec<String>> = req.get("expect").and_then(|v| v.as_array()).ok_or("expect (the expected result rows) is required: an alias is never applied on trust")?
                .iter().map(|r| r.as_array().map(|c| c.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect())).collect::<Option<_>>().ok_or("expect is a list of rows")?;
            let path = target(wt, rel, &|p| p == ["data", "reasoner_aliases.kore"])?;
            let tgt = alias_gate(owner, &tok, question, sql, &tables, &expect)?;
            let before = std::fs::read(&path).map_err(|e| e.to_string())?;
            let mut rows = kore_rows::read(&path)?;
            if rows.iter().any(|r| r["token"] == json!(tok) && r["target"] == json!(tgt)) {
                return Err("this alias row is already in the table".into());
            }
            let rb: String = rows.iter().map(|r| r.to_string() + "\n").collect();
            rows.push(json!({"token": tok, "target": tgt, "question": question, "sql": sql, "status": "proposed"}));
            let after = kore_bytes(tmp_dir, |t| kore_rows::write(t, &rows))?;
            let ra: String = rows.iter().map(|r| r.to_string() + "\n").collect();
            finish(ty, rel, path, before, after, &rb, &ra)
        }
        other => Err(format!("patch type '{}' is not in the catalogue ({})", safety::trunc(other, 40), TYPES.join(", "))),
    }
}

/// The alias gate, read-only: the same checks as `aliaslearn::submit` (SQL runs, equals the expectation, the Reasoner
/// search finds the token, no ambiguity, no conflicting active alias). Returns the encoded target.
fn alias_gate(owner: &str, tok: &str, question: &str, sql: &str, tables: &[(String, String)], expect: &[Vec<String>]) -> Result<String, String> {
    let today = reasoner::today_days(&vl::now_iso());
    let (ctx, schemas, blocks) = crate::ask::load_tables(owner, tables)?;
    let run = |s: &str| kore_sql::execute(s, &ctx).ok().map(|b| crate::kore_query::block_to_rows(&b));
    let target = run(sql).ok_or("alias gate: the SQL does not execute on the schema")?;
    if !reasoner::rows_equal(&target, expect) {
        return Err("alias gate: the SQL result differs from the expectation".into());
    }
    let p = ReasonerProposer::load(owner, today);
    let world = World::new(&schemas, &blocks);
    let fit = p.r.search(question, &world, sql, &mut |s| run(s), &target).map_err(|e| format!("alias gate: {e}"))?;
    if fit.is_empty() {
        return Err("alias gate: the Reasoner already answers this question with the same result".into());
    }
    let l = fit.get(tok).ok_or_else(|| format!("alias gate: '{tok}' is not a word the Reasoner needs for this question"))?;
    if !Reasoner::new(today).link(tok, &world, &BTreeMap::new(), &mut Vec::new()).is_empty() {
        return Err(format!("alias gate: '{tok}' already links to a column, table or value (ambiguous)"));
    }
    let tg = match l {
        reasoner::Ln::Col(_, c) => reasoner::Ln::Col("*".into(), c.clone()),
        x => x.clone(),
    };
    if p.r.aliases.iter().any(|a| a.0 == tok && a.2 > 0 && a.1 != tg) {
        return Err(format!("alias gate: '{tok}' already has a different active alias"));
    }
    Ok(tg.enc())
}
