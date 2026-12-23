//! ARU code writer (docs/ARU_WRITER.md, BRAIN_PROOF round B1): turns contradicted numeric facts of
//! the versioned log into regression cases in a KORE table file `<name>_aru.kore`. Template only (no
//! LLM); it writes data, never Rust code. The one human-written harness (`aru_regress_harness.rs`)
//! checks every case against `resolve` during `cargo test -p kore-self`.
//! Safety: controller key `aru_writer = on` (fail closed), allow-listed out_dir, `_aru.kore` names
//! only, content-hash idempotent, every real write is recorded as a log event.

use crate::log_tools::{err, text, LOG_LOCK};
use crate::versioned as vl;
use kore_core::{Column, DataBlock};
use kore_store::{KoreReader, KoreWriter};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub const TOOLS: [&str; 1] = ["self_aru_write"];
pub const DEFAULT_FILE: &str = "regress_cases_aru.kore";
pub const CTL_KEY: &str = "aru_writer";
pub const KIND_FACT: &str = "fact_contradicted";
pub const KIND_ACTION: &str = "action_failed";
pub const KIND_QUESTION: &str = "question_corrected";
const COLS: [&str; 6] = ["case_id", "key", "expected", "old", "obs", "cites"];

/// One observation of a fact: when, which value, and whether it cites an existing evidence event.
#[derive(Clone, Debug, PartialEq)]
pub struct Obs {
    pub at: String,
    pub value: String,
    pub evidenced: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Case {
    pub case_id: String,
    pub key: String,
    pub expected: String,
    pub old: String,
    pub obs: Vec<Obs>,
    pub cites: Vec<String>,
    /// `fact_contradicted` (default for old tables), `action_failed` or `question_corrected` (docs/L3_3.md)
    pub kind: String,
    /// JSON detail of the new kinds (empty for facts)
    pub payload: String,
}

/// The brain's fact resolver: the latest evidenced observation wins; with no evidence, the latest.
pub fn resolve(obs: &[Obs]) -> Option<String> {
    obs.iter().rev().find(|o| o.evidenced).or_else(|| obs.last()).map(|o| o.value.clone())
}

/// Harness check of one case against a resolver (the subject under test).
pub fn check_case(c: &Case, subject: impl Fn(&[Obs]) -> Option<String>) -> Result<(), String> {
    if case_hash_of(c) != c.case_id {
        return Err(format!("case {}: content hash mismatch", c.case_id));
    }
    match subject(&c.obs) {
        Some(v) if v == c.expected => Ok(()),
        got => Err(format!("case {} ({}): expected {}, got {:?} (old value was {})", c.case_id, c.key, c.expected, got, c.old)),
    }
}

fn obs_text(obs: &[Obs]) -> String {
    obs.iter().map(|o| format!("{}|{}|{}", o.at, o.value, if o.evidenced { 1 } else { 0 })).collect::<Vec<_>>().join("\n")
}

/// Content hash of any case; facts keep the original hash so old tables stay valid.
pub fn case_hash_of(c: &Case) -> String {
    if c.kind == KIND_FACT || c.kind.is_empty() {
        return case_hash(&c.key, &c.obs, &c.expected);
    }
    vl::sha256_hex(&[format!("{}\u{1f}{}\u{1f}{}\u{1f}{}", c.kind, c.key, c.payload, c.expected).as_bytes()])[..16].to_string()
}

pub fn case_hash(key: &str, obs: &[Obs], expected: &str) -> String {
    let s = format!("{key}\u{1f}{}\u{1f}{expected}", obs_text(obs));
    vl::sha256_hex(&[s.as_bytes()])[..16].to_string()
}

/// `fact: <key> = <number>` -> (key, normalized number).
pub fn parse_fact(t: &str) -> Option<(String, String)> {
    let t = t.trim();
    if t.len() < 5 || !t[..5].eq_ignore_ascii_case("fact:") {
        return None;
    }
    let (k, v) = t[5..].split_once('=')?;
    let k = k.trim();
    if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)) {
        return None;
    }
    let n: f64 = v.trim().parse().ok().filter(|n: &f64| n.is_finite())?;
    Some((k.to_string(), format!("{n}")))
}

/// Contradicted facts of a set of events -> cases (sorted by key).
pub fn cases_from_events(events: &BTreeMap<String, vl::EventRow>) -> Vec<Case> {
    let mut by_key: BTreeMap<String, Vec<(&vl::EventRow, String, Option<String>)>> = BTreeMap::new();
    for e in events.values() {
        let Some((k, v)) = parse_fact(&e.text) else { continue };
        let ev = e.tags.split(',').filter_map(|t| t.trim().strip_prefix("evidence:")).find(|id| events.contains_key(*id)).map(str::to_string);
        by_key.entry(k).or_default().push((e, v, ev));
    }
    let mut out = Vec::new();
    for (key, mut rows) in by_key {
        rows.sort_by(|a, b| (&a.0.occurred_at, &a.0.event_id).cmp(&(&b.0.occurred_at, &b.0.event_id)));
        let last = rows.last().unwrap();
        if last.2.is_none() || rows.iter().all(|r| r.1 == last.1) {
            continue; // not contradicted, or the latest value has no evidence
        }
        let obs: Vec<Obs> = rows.iter().map(|r| Obs { at: r.0.occurred_at.clone(), value: r.1.clone(), evidenced: r.2.is_some() }).collect();
        let expected = last.1.clone();
        let old = rows.iter().rev().find(|r| r.1 != expected).map(|r| r.1.clone()).unwrap_or_default();
        let mut cites: Vec<String> = rows.iter().flat_map(|r| std::iter::once(r.0.event_id.clone()).chain(r.2.clone())).collect();
        cites.sort();
        cites.dedup();
        out.push(Case { case_id: case_hash(&key, &obs, &expected), key, expected, old, obs, cites, kind: KIND_FACT.into(), payload: String::new() });
    }
    out
}

pub fn read_table(path: &Path) -> Result<Vec<Case>, String> {
    let b = KoreReader::read_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let col = |n: &str| b.columns.iter().find(|c| c.name == n).ok_or_else(|| format!("{}: no column {n}", path.display()));
    let cs: Vec<_> = COLS.iter().map(|n| col(n)).collect::<Result<_, _>>()?;
    let rows = cs[0].data.len();
    let mut out = Vec::new();
    for i in 0..rows {
        let g = |j: usize| cs[j].data.get_str(i).unwrap_or("").to_string();
        let obs = g(4).lines().map(|l| {
            let p: Vec<&str> = l.split('|').collect();
            if p.len() != 3 { return Err(format!("{}: bad observation '{l}'", path.display())); }
            Ok(Obs { at: p[0].into(), value: p[1].into(), evidenced: p[2] == "1" })
        }).collect::<Result<Vec<_>, _>>()?;
        let opt = |n: &str| b.columns.iter().find(|c| c.name == n).and_then(|c| c.data.get_str(i)).unwrap_or("").to_string();
        let kind = Some(opt("kind")).filter(|k| !k.is_empty()).unwrap_or_else(|| KIND_FACT.to_string());
        out.push(Case { case_id: g(0), key: g(1), expected: g(2), old: g(3), obs, cites: g(5).split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(), kind, payload: opt("payload") });
    }
    Ok(out)
}

pub(crate) fn write_table(path: &Path, cases: &[Case]) -> Result<(), String> {
    let col = |n: &str, f: &dyn Fn(&Case) -> String| Column::str_col(n, cases.iter().map(|c| Some(f(c))).collect());
    let b = DataBlock::new(vec![
        col("case_id", &|c| c.case_id.clone()), col("key", &|c| c.key.clone()), col("expected", &|c| c.expected.clone()),
        col("old", &|c| c.old.clone()), col("obs", &|c| obs_text(&c.obs)), col("cites", &|c| c.cites.join(",")),
        col("kind", &|c| c.kind.clone()), col("payload", &|c| c.payload.clone()),
    ]).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("kore.tmp");
    KoreWriter::write_file(&tmp, &b).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// True only when the owner's controller.txt parses and sets `aru_writer = on` (fail closed).
pub fn enabled_from_text(text: Option<&str>) -> bool {
    let Some(text) = text else { return false };
    if crate::being::controller::Controller::parse(text).is_err() {
        return false;
    }
    text.lines().filter_map(|l| l.split('#').next().unwrap_or("").split_once('='))
        .find(|(k, _)| k.trim() == CTL_KEY).map_or(false, |(_, v)| v.trim() == "on")
}

pub fn default_dir(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("aru_out")
}

/// The file name must end in `_aru.kore`; the folder must be the owner's aru_out or end in
/// `kore-self/tests/generated`, with no `..` part.
pub fn check_target(owner: &str, dir: &Path, file: &str) -> Result<PathBuf, String> {
    let stem_ok = file.strip_suffix(".kore").map_or(false, |s| s.ends_with("_aru") && s.len() > 4);
    if !stem_ok || file.contains(['/', '\\']) || file.contains("..") {
        return Err(format!("refused: file '{file}' must be a plain name ending in _aru.kore"));
    }
    if dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("refused: out_dir must not contain '..'".into());
    }
    let parts: Vec<String> = dir.components().filter_map(|c| match c { Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()), _ => None }).collect();
    let repo_ok = parts.len() >= 3 && parts[parts.len() - 3..] == ["kore-self", "tests", "generated"];
    if !(repo_ok || dir == default_dir(owner)) {
        return Err(format!("refused: out_dir {} is outside the allow-list (owner aru_out or kore-self/tests/generated)", dir.display()));
    }
    Ok(dir.join(file))
}

pub fn write(owner: &str, out_dir: Option<&str>, file: Option<&str>, dry_run: bool) -> Result<Value, String> {
    if !enabled_from_text(crate::being_v2_tools::load_controller_text(owner).as_deref()) {
        return Err(format!("refused: {CTL_KEY} is off (controller.txt needs '{CTL_KEY} = on')"));
    }
    let dir = out_dir.map(PathBuf::from).unwrap_or_else(|| default_dir(owner));
    let path = check_target(owner, &dir, file.unwrap_or(DEFAULT_FILE))?;
    let view = crate::vpr::open_verified(owner)?;
    let events: BTreeMap<String, vl::EventRow> = view.events.into_iter().collect();
    let mut found = cases_from_events(&events);
    found.extend(crate::aru_failures::action_cases(&events));
    found.extend(crate::aru_failures::question_cases(owner, &events));
    let mut existing = if path.exists() { read_table(&path).map_err(|e| format!("refused: existing file is not an aru table ({e})"))? } else { Vec::new() };
    let new: Vec<Case> = found.iter().filter(|c| !existing.iter().any(|x| x.case_id == c.case_id)).cloned().collect();
    let list: Vec<Value> = new.iter().map(|c| json!({"case_id": c.case_id, "kind": c.kind, "key": c.key, "old": c.old, "expected": c.expected, "cites": c.cites})).collect();
    let mut r = json!({"path": path.display().to_string(), "dry_run": dry_run, "contradicted": found.len(), "new_cases": list, "written": false});
    if dry_run || new.is_empty() {
        return Ok(r);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    existing.extend(new.iter().cloned());
    write_table(&path, &existing)?;
    let hash = vl::sha256_hex(&[&std::fs::read(&path).map_err(|e| e.to_string())?]);
    let mut tags: Vec<String> = vec!["aru_write".into()];
    let mut srcs: Vec<String> = new.iter().flat_map(|c| c.cites.clone()).collect();
    srcs.sort();
    srcs.dedup();
    tags.extend(srcs.iter().map(|s| format!("cites:{s}")));
    let ids: Vec<&str> = new.iter().map(|c| c.case_id.as_str()).collect();
    let ev = vl::NewEvent {
        source: "self_aru_write".into(), occurred_at: vl::now_iso(), kind: "action".into(),
        text: format!("aru write {} sha256 {} cases {}", path.display(), hash, ids.join(" ")), tags, redacted: false,
    };
    let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log open failed").to_string())?;
    let info = log.append_events(&[ev]).map_err(|e| e.to_string())?;
    r["written"] = json!(true);
    r["sha256"] = json!(hash);
    r["event_id"] = json!(info.event_ids.first().cloned().unwrap_or_default());
    Ok(r)
}

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let s = |k: &str| a.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let dry = a.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false);
    Some(match write(owner, s("out_dir"), s("file"), dry) {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

pub fn tool_defs() -> Vec<Value> {
    vec![json!({ "name": "self_aru_write",
      "description": "ARU code writer: turn contradicted numeric facts of the log ('fact: key = n', latest value tagged evidence:<event_id>) into regression cases in a <name>_aru.kore table run by the kore-self test harness. Needs controller 'aru_writer = on'; out_dir only the owner aru_out folder or kore-self/tests/generated; idempotent by content hash; each write is logged with path, sha256 and cited events.",
      "inputSchema": { "type": "object", "properties": {
        "dry_run": {"type": "boolean", "description": "list what would be written, write nothing"},
        "out_dir": {"type": "string", "description": "default: the owner's aru_out folder"},
        "file": {"type": "string", "description": "default regress_cases_aru.kore; must end in _aru.kore"} } } })]
}
