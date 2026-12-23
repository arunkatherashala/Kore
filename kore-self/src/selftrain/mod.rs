//! Self-train stage (docs/SELF_TRAIN.md): the brain exports verified examples from its own log,
//! proposes a `train_model` action (always L3), runs the kore-tinylm trainer inside the action
//! sandbox with a time and thread budget, gates the candidate on a held-out split fixed by event hash,
//! and records every model in a typed `.kore` registry (promote / reject / rollback).

use crate::kore_rows;
use crate::log_tools::{err, text, LOG_LOCK};
use crate::safety;
use crate::versioned::{self as vl, NewEvent};
use crate::vpr::LogView;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod real;
pub mod reasoner_train;
#[cfg(test)]
mod reasoner_tests;
#[cfg(test)]
mod tests;

pub const SOURCE: &str = "self_train";
pub const TOOLS: [&str; 4] = ["self_train_export", "self_train_propose", "self_model_list", "self_model_rollback"];
pub const CORPORA: [&str; 3] = ["sql", "code", "reasoner"];
pub const MAX_BUDGET_MIN: u64 = 180;
pub const MAX_THREADS: usize = 2;
pub const DEFAULT_BUDGET_MIN: u64 = 20;
pub const DEFAULT_MIN_NEW: usize = 500;
pub const DEFAULT_MARGIN: f64 = 0.02;
const GRACE_S: u64 = 120;
const SECRET_WORDS: [&str; 8] = ["password", "passwd", "secret", "api_key", "apikey", "private key", "bearer ", "token="];

// ─── params, config, paths ──────────────────────────────────────────────────

/// Validate and normalise `train_model` params (defaults filled in; caps enforced, not clamped).
pub fn check_params(p: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, String> {
    let corpus = p.get("corpus").map(|s| s.trim()).unwrap_or("");
    if !CORPORA.contains(&corpus) {
        return Err(format!("corpus must be one of {}", CORPORA.join(", ")));
    }
    let minutes = match p.get("budget_minutes") {
        Some(v) => v.trim().parse::<u64>().map_err(|_| "budget_minutes must be a whole number".to_string())?,
        None => DEFAULT_BUDGET_MIN,
    };
    if minutes == 0 || minutes > MAX_BUDGET_MIN {
        return Err(format!("budget_minutes must be 1..={MAX_BUDGET_MIN}"));
    }
    let threads = match p.get("threads") {
        Some(v) => v.trim().parse::<usize>().map_err(|_| "threads must be a whole number".to_string())?,
        None => MAX_THREADS,
    };
    if threads == 0 || threads > MAX_THREADS {
        return Err(format!("threads must be 1..={MAX_THREADS}"));
    }
    Ok(BTreeMap::from([("corpus".into(), corpus.to_string()), ("budget_minutes".into(), minutes.to_string()), ("threads".into(), threads.to_string())]))
}

pub fn dir(owner: &str) -> PathBuf {
    safety::owner_dir(owner).join("selftrain")
}

struct Cfg {
    min_new: usize,
    margin: f64,
    trainer: String,
}

/// `<home>/selftrain_config`: lines `key=value` (`min_new`, `margin`, `trainer`).
fn load_cfg(owner: &str) -> Cfg {
    let mut c = Cfg { min_new: DEFAULT_MIN_NEW, margin: DEFAULT_MARGIN, trainer: "tinylm".into() };
    if let Ok(t) = std::fs::read_to_string(safety::owner_dir(owner).join("selftrain_config")) {
        for l in t.lines() {
            if let Some((k, v)) = l.split('#').next().unwrap_or("").split_once('=') {
                let v = v.trim();
                match k.trim() {
                    "min_new" => c.min_new = v.parse().unwrap_or(c.min_new),
                    "margin" => c.margin = v.parse::<f64>().ok().filter(|m| (0.0..1.0).contains(m)).unwrap_or(c.margin),
                    "trainer" if !v.is_empty() => c.trainer = v.to_string(),
                    _ => {}
                }
            }
        }
    }
    c
}

// ─── corpus export ──────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct Example {
    pub hash: String,
    pub kind: String,
    pub source: String,
    pub occurred_at: String,
    pub split: &'static str,
    pub text: String,
}

pub struct Export {
    pub examples: Vec<Example>,
    pub counts: Value,
}

impl Export {
    pub fn n(&self, split: &str) -> usize {
        self.examples.iter().filter(|e| e.split == split).count()
    }
    pub fn data_until(&self) -> String {
        self.examples.iter().map(|e| e.occurred_at.clone()).max().unwrap_or_default()
    }
}

/// Held out when the first byte of sha256(source id) mod 10 is 0: a pure function of the source id.
pub fn split_of(source: &str) -> &'static str {
    let h = vl::sha256_hex(&[source.as_bytes()]);
    if u8::from_str_radix(&h[..2], 16).unwrap_or(1) % 10 == 0 {
        "val"
    } else {
        "train"
    }
}

fn has_secret_word(t: &str) -> bool {
    let l = t.to_lowercase();
    SECRET_WORDS.iter().any(|w| l.contains(w))
}

fn tag_has(tags: &str, p: &str) -> bool {
    tags.split(',').any(|t| t.trim() == p)
}

struct Cand {
    kind: &'static str,
    source: String,
    at: String,
    text: String,
    verified: bool,
}

fn candidates(owner: &str, corpus: &str, view: &LogView) -> Vec<Cand> {
    let mut out = Vec::new();
    let od = safety::owner_dir(owner);
    if corpus == "sql" {
        for e in view.events.values().filter(|e| tag_has(&e.tags, "ask_data")) {
            let js: Value = serde_json::from_str(&e.text).unwrap_or(Value::Null);
            let (q, sql) = (js["question"].as_str().unwrap_or(""), js["sql"].as_str().unwrap_or(""));
            let eh = js["evidence_hash"].as_str().unwrap_or("");
            let safe = !eh.is_empty() && eh.chars().all(|c| c.is_ascii_alphanumeric());
            let verified = !e.redacted && js["verify"] == "ok" && !q.is_empty() && !sql.is_empty() && safe && od.join("ask_evidence").join(format!("{eh}.kore")).is_file();
            out.push(Cand { kind: "ask_data", source: e.event_id.clone(), at: e.occurred_at.clone(), text: format!("-- question: {q}\n{sql}\n"), verified });
        }
    } else if corpus == "reasoner" {
        out = reasoner_train::candidates(owner, view);
    } else {
        let dir = crate::aru_writer::default_dir(owner);
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).map(|d| d.filter_map(|x| x.ok()).map(|x| x.path()).collect()).unwrap_or_default();
        files.sort();
        for f in files.iter().filter(|f| f.file_name().and_then(|n| n.to_str()).map_or(false, |n| n.ends_with("_aru.kore"))) {
            for c in crate::aru_writer::read_table(f).unwrap_or_default() {
                let verified = crate::aru_writer::check_case(&c, crate::aru_writer::resolve).is_ok();
                let hist: Vec<String> = c.obs.iter().map(|o| o.value.clone()).collect();
                out.push(Cand { kind: "aru_case", source: c.case_id.clone(), at: c.obs.last().map(|o| o.at.clone()).unwrap_or_default(), text: format!("fact {}: expected {} (observed {})\n", c.key, c.expected, hist.join(", ")), verified });
            }
        }
        for e in view.events.values().filter(|e| e.kind.eq_ignore_ascii_case("lesson") || tag_has(&e.tags, "lesson")) {
            let verified = !e.redacted && e.tags.split(',').filter_map(|t| t.trim().strip_prefix("evidence:")).any(|id| view.events.contains_key(id));
            out.push(Cand { kind: "lesson", source: e.event_id.clone(), at: e.occurred_at.clone(), text: format!("lesson: {}\n", e.text.trim()), verified });
        }
    }
    out.sort_by(|a, b| (&a.at, &a.source).cmp(&(&b.at, &b.source)));
    out
}

/// Verified, redacted-clean, deduplicated examples of `corpus` from the log.
pub fn export(owner: &str, corpus: &str, view: &LogView) -> Result<Export, String> {
    if !CORPORA.contains(&corpus) {
        return Err(format!("corpus must be one of {}", CORPORA.join(", ")));
    }
    let red = crate::redact::Redactor::load(&safety::owner_dir(owner));
    let (mut seen, mut unverified, mut secret, mut dup) = (0usize, 0usize, 0usize, 0usize);
    let mut hashes: HashSet<String> = HashSet::new();
    let mut examples = Vec::new();
    for c in candidates(owner, corpus, view) {
        seen += 1;
        if !c.verified {
            unverified += 1;
            continue;
        }
        if red.redact(&c.text).changed() || has_secret_word(&c.text) {
            secret += 1;
            continue;
        }
        let hash = vl::sha256_hex(&[c.text.as_bytes()]);
        if !hashes.insert(hash.clone()) {
            dup += 1;
            continue;
        }
        examples.push(Example { hash, kind: c.kind.into(), split: split_of(&c.source), source: c.source, occurred_at: c.at, text: c.text });
    }
    let counts = json!({"corpus": corpus, "seen": seen, "dropped_unverified": unverified, "dropped_secret_or_personal": secret, "dropped_duplicate": dup,
        "kept": examples.len(), "train": examples.iter().filter(|e| e.split == "train").count(), "val": examples.iter().filter(|e| e.split == "val").count()});
    Ok(Export { examples, counts })
}

fn write_corpus(owner: &str, corpus: &str, ex: &Export) -> Result<(PathBuf, String), String> {
    let d = dir(owner);
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    let rows: Vec<Value> = ex.examples.iter().map(|e| json!({"hash": e.hash, "kind": e.kind, "source": e.source, "occurred_at": e.occurred_at, "split": e.split, "text": e.text})).collect();
    let p = d.join(format!("corpus_{corpus}.kore"));
    kore_rows::write(&p, &rows)?;
    let sha = file_sha(&p)?;
    Ok((p, sha))
}

fn file_sha(p: &Path) -> Result<String, String> {
    let b = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(vl::sha256_hex(&[&b]))
}

// ─── audit events ───────────────────────────────────────────────────────────

/// One audit event of the stage; `prev` chains evidence. Caller holds `LOG_LOCK`.
fn audit(owner: &str, stage: &str, action: &str, body: Value, prev: &mut String) -> Result<String, String> {
    let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log open failed").to_string())?;
    let mut tags = vec!["selftrain".to_string(), format!("selftrain:{stage}")];
    if !action.is_empty() {
        tags.push(format!("from_action:{action}"));
    }
    if !prev.is_empty() {
        tags.push(format!("evidence:{prev}"));
    }
    let ev = NewEvent { source: SOURCE.into(), occurred_at: vl::now_iso(), kind: "note".into(), text: format!("selftrain {stage}: {body}"), tags, redacted: false };
    let info = log.append_events(&[ev]).map_err(|e| e.to_string())?;
    let id = info.event_ids.first().cloned().unwrap_or_default();
    *prev = id.clone();
    Ok(id)
}

fn locked<T>(f: impl FnOnce() -> T) -> T {
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    f()
}

// ─── registry ───────────────────────────────────────────────────────────────

fn registry_path(owner: &str) -> PathBuf {
    dir(owner).join("model_registry.kore")
}

pub fn registry(owner: &str) -> Result<Vec<Value>, String> {
    kore_rows::read(&registry_path(owner))
}

/// The current model of a corpus: the latest row still `promoted`.
fn current<'a>(rows: &'a [Value], corpus: &str) -> Option<&'a Value> {
    rows.iter().filter(|r| r["corpus"] == corpus && r["status"] == "promoted").max_by_key(|r| r["seq"].as_i64().unwrap_or(0))
}

fn write_registry(owner: &str, rows: &[Value]) -> Result<(), String> {
    std::fs::create_dir_all(dir(owner)).map_err(|e| e.to_string())?;
    kore_rows::write(&registry_path(owner), rows)?;
    // model.lock equivalent: the hash of the current model of every corpus
    let lock: Vec<Value> = CORPORA.iter().filter_map(|c| current(rows, c)).map(|r| json!({"corpus": r["corpus"], "name": r["name"], "sha256": r["sha256"], "size": r["size"]})).collect();
    kore_rows::write(&dir(owner).join("model_lock.kore"), &lock)
}

fn model_dir(owner: &str, name: &str) -> PathBuf {
    dir(owner).join("models").join(name)
}

// ─── backend (real trainer, or a fake in tests) ─────────────────────────────

pub struct Job {
    pub corpus: String,
    pub name: String,
    pub threads: usize,
    pub minutes: u64,
    pub stage: PathBuf,
    pub out: PathBuf,
    pub trainer: String,
}

#[derive(Clone, Debug)]
pub struct Metrics {
    pub ppl: f64,
    pub pass: Option<f64>,
}

pub trait Backend {
    /// Commands to run in order (each under the remaining time budget, `TINYLM_THREADS` set).
    fn steps(&self, job: &Job) -> Vec<crate::actions::Cmd>;
    /// Score a model directory on the held-out examples.
    fn eval(&self, model_dir: &Path, held: &[Example], corpus: &str, threads: usize) -> Result<Metrics, String>;
}

#[cfg(test)]
thread_local! {
    pub static TEST_BACKEND: std::cell::RefCell<Option<std::rc::Rc<dyn Backend>>> = const { std::cell::RefCell::new(None) };
}

fn with_backend<T>(f: impl FnOnce(&dyn Backend) -> T) -> T {
    #[cfg(test)]
    if let Some(b) = TEST_BACKEND.with(|b| b.borrow().clone()) {
        return f(&*b);
    }
    f(&real::RealBackend)
}

// ─── the action runner ──────────────────────────────────────────────────────

pub struct TrainOk {
    pub promoted: bool,
    pub summary: String,
}

pub struct TrainErr {
    pub msg: String,
    pub timed_out: bool,
}

fn fail(msg: impl Into<String>) -> TrainErr {
    TrainErr { msg: msg.into(), timed_out: false }
}

/// Run an approved `train_model` action (the caller `actions::run` already checked approval).
pub fn run_action(owner: &str, a: &crate::actions::Action) -> Result<TrainOk, TrainErr> {
    let p = check_params(&a.params).map_err(fail)?;
    let (corpus, minutes, threads) = (p["corpus"].clone(), p["budget_minutes"].parse::<u64>().unwrap_or(1), p["threads"].parse::<usize>().unwrap_or(1));
    let cfg = load_cfg(owner);
    if corpus == "reasoner" {
        return reasoner_train::run(owner, a, &corpus, minutes, cfg.margin);
    }
    let mut prev = a.trail.last().map(|t| t.1.clone()).unwrap_or_default();
    // 1. export + split manifest, recorded before any training
    let (ex, corpus_sha, name, rows_before) = locked(|| -> Result<_, String> {
        let view = crate::vpr::open_verified(owner)?;
        let ex = export(owner, &corpus, &view)?;
        let (_, sha) = write_corpus(owner, &corpus, &ex)?;
        let rows = registry(owner)?;
        let name = format!("{corpus}-{:03}", rows.iter().map(|r| r["seq"].as_i64().unwrap_or(0)).max().unwrap_or(0) + 1);
        audit(owner, "export", &a.id, json!({"counts": ex.counts, "corpus_sha256": sha, "split": "sha256(source id) first byte mod 10 == 0 is held out", "name": name}), &mut prev)?;
        Ok((ex, sha, name, rows))
    })
    .map_err(fail)?;
    if ex.n("train") == 0 || ex.n("val") == 0 {
        locked(|| audit(owner, "failed", &a.id, json!({"reason": "need at least one train and one held-out example", "counts": ex.counts}), &mut prev)).ok();
        return Err(fail("not enough verified examples (need train and held-out)"));
    }
    // 2. stage the training files (train split only) and run the trainer under the budget
    let od = dir(owner);
    let stage = od.join(format!("stage-{name}"));
    let out = model_dir(owner, &name);
    let setup = (|| -> Result<(), String> {
        let _ = std::fs::remove_dir_all(&stage);
        std::fs::create_dir_all(stage.join("docs")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(stage.join("empty")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        for (i, chunk) in ex.examples.iter().filter(|e| e.split == "train").collect::<Vec<_>>().chunks(50).enumerate() {
            let body: String = chunk.iter().map(|e| format!("{}\n", e.text)).collect();
            std::fs::write(stage.join("docs").join(format!("train_{i:05}.md")), body).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if let Err(e) = setup {
        return Err(fail(e));
    }
    let job = Job { corpus: corpus.clone(), name: name.clone(), threads, minutes, stage: stage.clone(), out: out.clone(), trainer: cfg.trainer.clone() };
    let cmds = with_backend(|b| b.steps(&job));
    let started = Instant::now();
    let total = Duration::from_secs(minutes * 60 + GRACE_S);
    locked(|| audit(owner, "start", &a.id, json!({"name": name, "threads": threads, "budget_minutes": minutes, "deadline_s": total.as_secs(), "steps": cmds.iter().map(|c| format!("{} {}", c.program, c.args.join(" "))).collect::<Vec<_>>()}), &mut prev)).map_err(fail)?;
    let env = vec![("TINYLM_THREADS".to_string(), threads.to_string())];
    for c in &cmds {
        let left = total.saturating_sub(started.elapsed());
        let r = crate::actions::run_process_env(c, left, &env);
        let (code, timed_out, tail) = match r {
            Ok(x) => x,
            Err(e) => (None, false, e),
        };
        if code != Some(0) || timed_out {
            let why = if timed_out { format!("trainer outlived the budget ({} s) and was stopped", total.as_secs()) } else { format!("trainer step failed (exit {code:?}): {tail}") };
            locked(|| audit(owner, "failed", &a.id, json!({"name": name, "reason": why}), &mut prev)).ok();
            let _ = std::fs::remove_dir_all(&stage);
            let _ = std::fs::remove_dir_all(&out);
            return Err(TrainErr { msg: why, timed_out });
        }
    }
    let _ = std::fs::remove_dir_all(&stage);
    let ckpt = out.join("ckpt.bin");
    let sha = file_sha(&ckpt).map_err(fail)?;
    let size = std::fs::metadata(&ckpt).map(|m| m.len()).unwrap_or(0);
    locked(|| audit(owner, "trained", &a.id, json!({"name": name, "sha256": sha, "size": size, "wall_s": started.elapsed().as_secs()}), &mut prev)).map_err(fail)?;
    // 3. score candidate and current model on the same held-out examples
    let held: Vec<Example> = ex.examples.iter().filter(|e| e.split == "val").cloned().collect();
    let cur = current(&rows_before, &corpus).cloned();
    let cand = with_backend(|b| b.eval(&out, &held, &corpus, threads)).map_err(|e| fail(format!("candidate eval failed: {e}")))?;
    let base = match &cur {
        Some(r) => Some(with_backend(|b| b.eval(Path::new(r["path"].as_str().unwrap_or("")), &held, &corpus, threads)).map_err(|e| fail(format!("current model eval failed: {e}")))?),
        None => None,
    };
    let fm = |m: &Option<Metrics>| m.as_ref().map(|m| json!({"ppl": m.ppl, "pass": m.pass})).unwrap_or(Value::Null);
    locked(|| audit(owner, "eval", &a.id, json!({"name": name, "held_out": held.len(), "candidate": {"ppl": cand.ppl, "pass": cand.pass}, "current": fm(&base)}), &mut prev)).map_err(fail)?;
    // 4. gate
    let (promoted, reason) = gate(&corpus, &cand, base.as_ref(), cfg.margin);
    let status = if promoted { "promoted" } else { "rejected" };
    let evidence = locked(|| -> Result<String, String> {
        let ev = audit(owner, "gate", &a.id, json!({"name": name, "status": status, "reason": reason, "margin": cfg.margin}), &mut prev)?;
        let mut rows = registry(owner)?;
        let seq = rows.iter().map(|r| r["seq"].as_i64().unwrap_or(0)).max().unwrap_or(0) + 1;
        let mut row = json!({"seq": seq, "name": name, "corpus": corpus, "status": status, "sha256": sha, "size": size, "parent": cur.as_ref().map(|r| r["name"].clone()).unwrap_or(json!("")),
            "train_n": ex.n("train"), "val_n": ex.n("val"), "val_ppl": cand.ppl, "base_ppl": base.as_ref().map(|m| m.ppl), "pass_rate": cand.pass, "base_pass_rate": base.as_ref().and_then(|m| m.pass),
            "corpus_sha256": corpus_sha, "data_until": ex.data_until(), "action": a.id, "reason": reason, "evidence": ev,
            "path": out.display().to_string(), "created_at": vl::now_iso()});
        if let Some(o) = row.as_object_mut() {
            o.retain(|_, v| !v.is_null());
        }
        rows.push(row);
        write_registry(owner, &rows)?;
        Ok(ev)
    })
    .map_err(fail)?;
    if !promoted {
        let _ = std::fs::remove_dir_all(&out);
    }
    Ok(TrainOk { promoted, summary: format!("{name} {status}: {reason} (cand ppl {:.3}, current {}, evidence {evidence})", cand.ppl, base.as_ref().map(|m| format!("{:.3}", m.ppl)).unwrap_or("none".into())) })
}

/// Promote only on a real improvement; fail closed on missing or non-finite numbers.
pub fn gate(corpus: &str, cand: &Metrics, base: Option<&Metrics>, margin: f64) -> (bool, String) {
    if !cand.ppl.is_finite() || cand.ppl <= 0.0 {
        return (false, "candidate perplexity is not a finite number".into());
    }
    if corpus == "sql" && cand.pass.is_none() {
        return (false, "sql corpus: candidate pass rate missing".into());
    }
    let Some(b) = base else { return (true, "first model for this corpus".into()) };
    if cand.ppl > b.ppl * (1.0 - margin) {
        return (false, format!("perplexity {:.3} does not improve on {:.3} by the margin {margin}", cand.ppl, b.ppl));
    }
    if corpus == "sql" {
        if let (Some(c), Some(p)) = (cand.pass, b.pass) {
            if c < p {
                return (false, format!("verify pass rate got worse ({c:.3} < {p:.3})"));
            }
        }
    }
    (true, format!("perplexity {:.3} beats {:.3} by more than {margin}", cand.ppl, b.ppl))
}

// ─── tools ──────────────────────────────────────────────────────────────────

fn propose(owner: &str, corpus: &str, min_new: Option<usize>, a: &Value) -> Result<Value, String> {
    let cfg = load_cfg(owner);
    let n = min_new.unwrap_or(cfg.min_new);
    let mut raw = BTreeMap::from([("corpus".to_string(), corpus.to_string())]);
    for k in ["budget_minutes", "threads"] {
        if let Some(v) = a.get(k) {
            raw.insert(k.into(), v.as_u64().map(|x| x.to_string()).or_else(|| v.as_str().map(str::to_string)).unwrap_or_default());
        }
    }
    let params = check_params(&raw)?;
    let view = crate::vpr::open_verified(owner)?;
    let events = &view.events;
    let acts = crate::actions::replay(events);
    if let Some(x) = acts.values().find(|x| x.kind == "train_model" && x.params.get("corpus").map(String::as_str) == Some(corpus) && matches!(x.status.as_str(), "proposed" | "approved" | "running")) {
        return Ok(json!({"proposed": false, "reason": format!("train action {} is already {}", x.id, x.status)}));
    }
    let ex = export(owner, corpus, &view)?;
    let rows = registry(owner)?;
    let since = current(&rows, corpus).and_then(|r| r["data_until"].as_str().map(str::to_string)).unwrap_or_default();
    let new = ex.examples.iter().filter(|e| e.occurred_at > since).count();
    if new < n {
        return Ok(json!({"proposed": false, "new_verified_examples": new, "needed": n, "since": since, "counts": ex.counts}));
    }
    let expected = if corpus == "reasoner" { format!("candidate promoted: held-out correct improves by >= {} of the held-out set with 60-set and S7-S8 wrong 0", cfg.margin) } else { format!("candidate promoted: held-out perplexity improves by >= {} over the current {corpus} model", cfg.margin) };
    let cites: Vec<String> = ex.examples.iter().rev().filter(|e| events.contains_key(&e.source)).take(3).map(|e| e.source.clone()).collect();
    let seed = format!("{corpus}|{}|{new}|{}", ex.data_until(), rows.len());
    let rationale = format!("{new} new verified {corpus} examples since the last promoted model (needed {n})");
    let (act, pred) = crate::actions::propose_raw(owner, "train_model", &params, &rationale, cites, &seed, &expected)?;
    let mut prev = act.trail.last().map(|t| t.1.clone()).unwrap_or_default();
    audit(owner, "proposed", &act.id, json!({"corpus": corpus, "new": new, "needed": n, "counts": ex.counts, "status": act.status}), &mut prev)?;
    Ok(json!({"proposed": true, "action_id": act.id, "status": act.status, "new_verified_examples": new, "needed": n, "prediction": pred, "params": act.params}))
}

fn list(owner: &str, corpus: Option<&str>) -> Result<Value, String> {
    let rows = registry(owner)?;
    let cur: Vec<Value> = CORPORA.iter().filter_map(|c| current(&rows, c)).map(|r| r["name"].clone()).collect();
    let items: Vec<Value> = rows
        .iter()
        .filter(|r| corpus.map_or(true, |c| r["corpus"] == c))
        .map(|r| {
            let mut r = r.clone();
            r["current"] = json!(cur.contains(&r["name"]));
            r
        })
        .collect();
    Ok(json!({"count": items.len(), "models": items}))
}

pub(crate) fn rollback(owner: &str, corpus: &str, reason: &str) -> Result<Value, String> {
    if !CORPORA.contains(&corpus) {
        return Err(format!("corpus must be one of {}", CORPORA.join(", ")));
    }
    let mut rows = registry(owner)?;
    let cur = current(&rows, corpus).cloned().ok_or_else(|| format!("no promoted {corpus} model to roll back"))?;
    let cur_seq = cur["seq"].as_i64().unwrap_or(0);
    let prev_row = rows.iter().filter(|r| r["corpus"] == corpus && r["status"] == "promoted" && r["seq"].as_i64().unwrap_or(0) < cur_seq).max_by_key(|r| r["seq"].as_i64().unwrap_or(0)).cloned();
    if let Some(p) = &prev_row {
        // the previous model must still match its recorded hash before it becomes current again
        let f = Path::new(p["path"].as_str().unwrap_or("")).join(if corpus == "reasoner" { reasoner_train::MODEL_FILE } else { "ckpt.bin" });
        let sha = file_sha(&f).map_err(|e| format!("cannot restore {}: {e}", p["name"]))?;
        if Some(sha.as_str()) != p["sha256"].as_str() {
            return Err(format!("cannot restore {}: file hash differs from the registry", p["name"]));
        }
    }
    for r in rows.iter_mut() {
        if r["seq"].as_i64() == Some(cur_seq) {
            r["status"] = json!("rolled_back");
        }
    }
    write_registry(owner, &rows)?;
    if let (true, Some(p)) = (corpus == "reasoner", &prev_row) {
        reasoner_train::install(owner, &Path::new(p["path"].as_str().unwrap_or("")).join(reasoner_train::MODEL_FILE))?;
    }
    let mut prev = cur["evidence"].as_str().unwrap_or("").to_string();
    let ev = audit(owner, "rollback", "", json!({"corpus": corpus, "rolled_back": cur["name"], "restored": prev_row.as_ref().map(|p| p["name"].clone()), "reason": reason}), &mut prev)?;
    Ok(json!({"rolled_back": cur["name"], "restored": prev_row.as_ref().map(|p| p["name"].clone()), "event_id": ev}))
}

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let s = |k: &str| a.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let r: Result<Value, String> = (|| {
        safety::validate_owner(owner)?;
        let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        match name {
            "self_train_export" => {
                let c = s("corpus").ok_or("pass 'corpus' (sql, code or reasoner)")?;
                let view = crate::vpr::open_verified(owner)?;
                let ex = export(owner, c, &view)?;
                let (path, sha) = write_corpus(owner, c, &ex)?;
                let mut prev = String::new();
                let ev = audit(owner, "export", "", json!({"counts": ex.counts, "corpus_sha256": sha}), &mut prev)?;
                Ok(json!({"counts": ex.counts, "file": path.display().to_string(), "sha256": sha, "data_until": ex.data_until(), "event_id": ev}))
            }
            "self_train_propose" => propose(owner, s("corpus").ok_or("pass 'corpus' (sql, code or reasoner)")?, a.get("min_new").and_then(|v| v.as_u64()).map(|v| v as usize), a),
            "self_model_list" => list(owner, s("corpus")),
            _ => rollback(owner, s("corpus").ok_or("pass 'corpus'")?, s("reason").unwrap_or("")),
        }
    })();
    Some(match r {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

pub fn tool_defs() -> Vec<Value> {
    let corpus = json!({"type": "string", "enum": CORPORA});
    vec![
        json!({ "name": "self_train_export",
          "description": "Export the verified examples of a corpus from the log as a typed .kore table with counts: ask_data answers with verify ok and a stored evidence file (sql); passing *_aru cases and lessons that cite evidence (code); confirmed Reasoner answers whose gold SQL runs in KORE (reasoner). Unverified, redacted, secret-pattern and duplicate items are dropped and counted. The train / held-out split is fixed by the source event id hash",
          "inputSchema": { "type": "object", "properties": { "corpus": corpus }, "required": ["corpus"] } }),
        json!({ "name": "self_train_propose",
          "description": "Propose a train_model action when at least N (default 500) verified examples are new since the last promoted model; the round prediction is recorded first. The action is always L3 (a person must approve it) and runs with self_action_run under a time and thread budget",
          "inputSchema": { "type": "object", "properties": { "corpus": corpus, "min_new": {"type": "integer", "minimum": 1}, "budget_minutes": {"type": "integer", "minimum": 1, "maximum": 180}, "threads": {"type": "integer", "minimum": 1, "maximum": 2} }, "required": ["corpus"] } }),
        json!({ "name": "self_model_list",
          "description": "Read-only list of the self-trained model registry: name, corpus, sha256, size, parent, data counts, metrics, status (promoted, rejected, rolled_back) and which row is current",
          "inputSchema": { "type": "object", "properties": { "corpus": corpus } } }),
        json!({ "name": "self_model_rollback",
          "description": "Roll back the current promoted model of a corpus: its row becomes rolled_back and the previous promoted row (hash re-checked against the registry) becomes current again",
          "inputSchema": { "type": "object", "properties": { "corpus": corpus, "reason": {"type": "string"} }, "required": ["corpus"] } }),
    ]
}
