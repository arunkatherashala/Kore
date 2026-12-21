//! Corpus kind `reasoner` (docs/L3_1.md): verified Reasoner examples from the log, the real in-process
//! trainer (`taskm::train_r2`), held-out scoring, the regression guards and the model files. The run is
//! driven by `run` from `selftrain::run_action`; registry, ledger and rollback are the shared ones.

use super::{audit, current, file_sha, locked, model_dir, registry, tag_has, write_corpus, write_registry, Cand, Example, TrainErr, TrainOk};
use crate::reasoner::{days_from_civil, rows_equal, Ln, Reasoner, World};
use crate::safety;
use crate::taskm::{self, data, Guard, Loaded, Models, Pre};
use crate::versioned as vl;
use crate::vpr::LogView;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const MODEL_FILE: &str = "models.kore";
/// Guard chosen on dev only in docs/TASK_MODELS_R2.md.
pub const GUARD: Guard = Guard { e_min: 0.5, m_oov: 0.8, rel: 0.7 };
/// Fixed "today" of the pre-registered sets (the 60-set has date-relative questions).
pub fn today() -> i64 {
    days_from_civil(2026, 6, 15)
}

#[cfg(test)]
thread_local! {
    /// Test seam: train a deliberately degraded candidate (links rotated) through the same code path.
    pub static DEGRADE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Counts calls of the real trainer (the unapproved-never-runs test reads it).
    pub static TRAINER_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Test seam: schemas of the stock baseline (default: the three train schemas).
    pub static BASE_SCHEMAS: std::cell::RefCell<Option<Vec<usize>>> = const { std::cell::RefCell::new(None) };
}

// ─── items ──────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct Item {
    pub schema: usize,
    pub question: String,
    pub sql: String,
    pub shape: usize,
    pub links: Vec<(String, Ln)>,
}

pub fn schema_index(name: &str) -> Option<usize> {
    data::SCHEMAS.iter().position(|s| s.name == name)
}

fn dec_ln(s: &str) -> Option<Ln> {
    if let Some(r) = s.strip_prefix("value:") {
        let (tc, v) = r.split_once('=')?;
        let (t, c) = tc.split_once('.')?;
        return Some(Ln::Val(t.into(), c.into(), v.into()));
    }
    Ln::dec(s)
}

/// The summary a log event carries: tables and their columns.
pub fn schema_summary(si: usize) -> String {
    let (_, schemas, _) = data::SCHEMAS[si].load();
    schemas.iter().map(|t| format!("{}({})", t.name, t.columns.iter().map(|c| c.0.clone()).collect::<Vec<_>>().join(", "))).collect::<Vec<_>>().join("; ")
}

/// The JSON body of a `reasoner_verified` event for a generated question (used to seed and by the log writer).
pub fn event_body(q: &data::Q, evidence_hash: &str) -> Value {
    let links: Vec<Value> = q.links.iter().map(|(w, l)| json!([w, l.enc()])).collect();
    json!({"schema": data::SCHEMAS[q.schema].name, "schema_summary": schema_summary(q.schema), "question": q.text, "sql": q.sql, "shape": q.shape, "links": links, "verify": "ok", "confirmed": true, "evidence_hash": evidence_hash})
}

fn example_text(js: &Value) -> String {
    format!("-- schema: {}\n-- tables: {}\n-- question: {}\n-- shape: {}\n-- links: {}\n{}\n", js["schema"].as_str().unwrap_or(""), js["schema_summary"].as_str().unwrap_or(""), js["question"].as_str().unwrap_or(""), js["shape"], js["links"], js["sql"].as_str().unwrap_or("").trim())
}

pub fn parse_item(text: &str) -> Option<Item> {
    let mut l = text.lines();
    let schema = schema_index(l.next()?.strip_prefix("-- schema: ")?)?;
    l.next()?.strip_prefix("-- tables: ")?;
    let question = l.next()?.strip_prefix("-- question: ")?.to_string();
    let shape = l.next()?.strip_prefix("-- shape: ")?.trim().parse::<usize>().ok().filter(|s| *s < taskm::SHAPES.len())?;
    let js: Value = serde_json::from_str(l.next()?.strip_prefix("-- links: ")?).ok()?;
    let sql = l.collect::<Vec<_>>().join("\n").trim().to_string();
    let links = js.as_array()?.iter().filter_map(|p| Some((p[0].as_str()?.to_string(), dec_ln(p[1].as_str()?)?))).collect();
    (!question.is_empty() && !sql.is_empty()).then_some(Item { schema, question, sql, shape, links })
}

/// Candidates of the `reasoner` corpus: events tagged `reasoner_verified`.
pub fn candidates(owner: &str, view: &LogView) -> Vec<Cand> {
    let od = safety::owner_dir(owner);
    let mut worlds: std::collections::HashMap<usize, kore_sql::KqlContext> = Default::default();
    let mut out = Vec::new();
    for e in view.events.values().filter(|e| tag_has(&e.tags, "reasoner_verified")) {
        let js: Value = serde_json::from_str(&e.text).unwrap_or(Value::Null);
        let (q, sql) = (js["question"].as_str().unwrap_or(""), js["sql"].as_str().unwrap_or(""));
        let eh = js["evidence_hash"].as_str().unwrap_or("");
        let safe = !eh.is_empty() && eh.chars().all(|c| c.is_ascii_alphanumeric());
        let si = js["schema"].as_str().and_then(schema_index);
        let mut verified = !e.redacted && js["verify"] == "ok" && js["confirmed"] == true && !q.is_empty() && !q.contains('\n') && !sql.is_empty() && safe && si.is_some() && od.join("ask_evidence").join(format!("{eh}.kore")).is_file();
        if verified {
            // the KORE execution of the gold SQL must succeed on the schema's world
            let si = si.unwrap_or(0);
            let ctx = worlds.entry(si).or_insert_with(|| data::SCHEMAS[si].load().0);
            verified = taskm::run_rows(ctx, sql).is_some();
        }
        out.push(Cand { kind: "reasoner", source: e.event_id.clone(), at: e.occurred_at.clone(), text: example_text(&js), verified });
    }
    out
}

// ─── evaluation sets ────────────────────────────────────────────────────────

pub struct EvalSet {
    pub qs: Vec<(String, Option<String>)>,
    pub ctx: kore_sql::KqlContext,
    pub schemas: Vec<crate::ask::TableSchema>,
    pub blocks: Vec<kore_core::DataBlock>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sc {
    pub c: usize,
    pub w: usize,
    pub r: usize,
}

impl Sc {
    fn add(&mut self, o: Sc) {
        self.c += o.c;
        self.w += o.w;
        self.r += o.r;
    }
    fn j(&self) -> Value {
        json!({"correct": self.c, "wrong": self.w, "refused": self.r})
    }
}

pub fn score(m: &mut Models, r: &Reasoner, sets: &[EvalSet]) -> Sc {
    let mut t = Sc::default();
    for s in sets {
        let world = World::new(&s.schemas, &s.blocks);
        for (q, gold) in &s.qs {
            let mut o = Sc::default();
            match (m.answer(r, q, &world), gold) {
                (Err(_), _) => o.r = 1,
                (Ok(_), None) => o.w = 1,
                (Ok(a), Some(g)) => match (taskm::run_rows(&s.ctx, &a.sql), taskm::run_rows(&s.ctx, g)) {
                    (Some(x), Some(y)) if rows_equal(&x, &y) => o.c = 1,
                    _ => o.w = 1,
                },
            }
            t.add(o);
        }
    }
    t
}

fn set_of_loaded(l: Loaded) -> EvalSet {
    EvalSet { qs: l.qs.iter().map(|q| (q.text.clone(), Some(q.sql.clone()))).collect(), ctx: l.ctx, schemas: l.schemas, blocks: l.blocks }
}

/// The 60-set of docs/REASONER.md (tables accounts, transactions, prices).
pub fn sixty() -> EvalSet {
    use crate::reasoner_exit_tests as ex;
    let mut ctx = kore_sql::KqlContext::new();
    let (mut schemas, mut blocks) = (Vec::new(), Vec::new());
    for (n, body) in [("accounts", ex::accounts_csv()), ("transactions", ex::transactions_csv()), ("prices", ex::prices_csv())] {
        let b = crate::ask::csv_block(&body).expect("60-set csv");
        ctx.register(n, b.clone());
        schemas.push(crate::ask::schema_of(n, &b));
        blocks.push(b);
    }
    let qs = ex::QS.iter().map(|(q, s)| (q.to_string(), if *s == ex::R { None } else { Some(s.to_string()) })).collect();
    EvalSet { qs, ctx, schemas, blocks }
}

/// The frozen S7-S8 set of docs/TASK_MODELS_R2.md.
pub fn s78() -> Vec<EvalSet> {
    data::TEST2.iter().map(|&i| set_of_loaded(taskm::load_schema(i))).collect()
}

/// Held-out items as eval sets, one per schema.
pub fn held_sets(items: &[Item]) -> Vec<EvalSet> {
    let mut by: std::collections::BTreeMap<usize, Vec<&Item>> = Default::default();
    for i in items {
        by.entry(i.schema).or_default().push(i);
    }
    by.into_iter()
        .map(|(si, v)| {
            let (ctx, schemas, blocks) = data::SCHEMAS[si].load();
            EvalSet { qs: v.iter().map(|i| (i.question.clone(), Some(i.sql.clone()))).collect(), ctx, schemas, blocks }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Scores {
    pub held: Sc,
    pub sixty: Sc,
    pub s78: Sc,
}

pub fn score_all(m: &mut Models, held: &[EvalSet], sixty: &[EvalSet], s78: &[EvalSet]) -> Scores {
    let r = Reasoner::new(today());
    Scores { held: score(m, &r, held), sixty: score(m, &r, sixty), s78: score(m, &r, s78) }
}

fn scores_json(s: &Scores) -> Value {
    json!({"held": s.held.j(), "sixty": s.sixty.j(), "s78": s.s78.j()})
}

// ─── the gate ───────────────────────────────────────────────────────────────

/// Promote only if held-out correct improves by `margin` (fraction of n) without more wrong answers, and the
/// regression guards hold: 60-set and S7-S8 wrong = 0 and correct not lower than the current model's.
pub fn gate(cand: &Scores, cur: &Scores, n_held: usize, margin: f64) -> (bool, String) {
    let mut why: Vec<String> = Vec::new();
    let gain = cand.held.c as f64 - cur.held.c as f64;
    if n_held == 0 || gain + 1e-9 < margin * n_held as f64 {
        why.push(format!("held-out correct {} vs current {} of {n_held} does not improve by the margin {margin}", cand.held.c, cur.held.c));
    }
    if cand.held.w > cur.held.w {
        why.push(format!("held-out wrong rose ({} > {})", cand.held.w, cur.held.w));
    }
    for (name, c, p) in [("60-set", &cand.sixty, &cur.sixty), ("S7-S8", &cand.s78, &cur.s78)] {
        if c.w != 0 || c.c < p.c {
            why.push(format!("regression guard {name}: wrong {} (must be 0), correct {} (current {})", c.w, c.c, p.c));
        }
    }
    if why.is_empty() {
        (true, format!("held-out correct {} beats {} of {n_held} by the margin {margin}; regression guards hold", cand.held.c, cur.held.c))
    } else {
        (false, why.join("; "))
    }
}

// ─── training ───────────────────────────────────────────────────────────────

fn pre_from(sets: Vec<Loaded>) -> Pre {
    let folds = (0..sets.len())
        .map(|k| {
            let others: Vec<&Loaded> = sets.iter().enumerate().filter(|(j, _)| *j != k).map(|(_, s)| s).collect();
            taskm::fit_b1_b2_g(&others, Some(taskm::GUARD0))
        })
        .collect();
    let all: Vec<&Loaded> = sets.iter().collect();
    let full = taskm::fit_b1_b2_g(&all, Some(taskm::GUARD0));
    Pre { sets, folds, full }
}

/// Stock questions of the schemas `schemas` plus the logged train examples; `degrade` rotates the link targets.
pub fn train_on(schemas: &[usize], items: &[Item], degrade: bool) -> Models {
    let mut sets: Vec<Loaded> = Vec::new();
    for &si in schemas {
        let mut l = taskm::load_schema(si);
        l.qs.extend(items.iter().filter(|i| i.schema == si).map(|i| data::Q { schema: si, text: i.question.clone(), sql: i.sql.clone(), shape: i.shape, links: i.links.clone() }));
        if degrade {
            let t: Vec<Ln> = l.qs.iter().flat_map(|q| q.links.iter().map(|x| x.1.clone())).collect();
            let mut k = 0usize;
            for q in l.qs.iter_mut() {
                for x in q.links.iter_mut() {
                    k += 1;
                    x.1 = t[(k + 1) % t.len()].clone();
                }
            }
        }
        sets.push(l);
    }
    taskm::train_r2(today(), GUARD, &pre_from(sets))
}

fn model_path(owner: &str, name: &str) -> PathBuf {
    model_dir(owner, name).join(MODEL_FILE)
}

fn live_path(owner: &str) -> PathBuf {
    taskm::store_path(owner)
}

/// Install a model file as the live Reasoner models (what `taskm::for_owner` reads).
pub fn install(owner: &str, from: &Path) -> Result<(), String> {
    let to = live_path(owner);
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::copy(from, &to).map(|_| ()).map_err(|e| format!("{}: {e}", to.display()))
}

/// The stock schemas of the baseline and of the candidate (the train schemas of the task models).
pub fn base_schemas() -> Vec<usize> {
    #[cfg(test)]
    if let Some(v) = BASE_SCHEMAS.with(|b| b.borrow().clone()) {
        return v;
    }
    data::TRAIN.to_vec()
}

/// Register the current model as the baseline (first row): the home's live file, else the stock round-2 model.
fn ensure_baseline(owner: &str) -> Result<(), String> {
    let rows = registry(owner)?;
    if current(&rows, "reasoner").is_some() {
        return Ok(());
    }
    let (m, from) = match Models::load(&live_path(owner)) {
        Ok(m) => (m, "live reasoner/models.kore"),
        Err(_) => (train_on(&base_schemas(), &[], false), "stock round-2 models"),
    };
    let name = format!("reasoner-{:03}", rows.iter().map(|r| r["seq"].as_i64().unwrap_or(0)).max().unwrap_or(0) + 1);
    let p = model_path(owner, &name);
    std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
    m.save(&p)?;
    let sha = file_sha(&p)?;
    let size = std::fs::metadata(&p).map(|x| x.len()).unwrap_or(0);
    locked(|| -> Result<(), String> {
        let mut prev = String::new();
        let ev = audit(owner, "baseline", "", json!({"name": name, "sha256": sha, "from": from}), &mut prev)?;
        let mut rows = registry(owner)?;
        let seq = rows.iter().map(|r| r["seq"].as_i64().unwrap_or(0)).max().unwrap_or(0) + 1;
        rows.push(json!({"seq": seq, "name": name, "corpus": "reasoner", "status": "promoted", "sha256": sha, "size": size, "parent": "", "reason": format!("baseline: {from}"), "evidence": ev,
            "path": model_dir(owner, &name).display().to_string(), "created_at": vl::now_iso(), "data_until": ""}));
        write_registry(owner, &rows)
    })?;
    install(owner, &p)
}

pub fn run(owner: &str, a: &crate::actions::Action, corpus: &str, minutes: u64, margin: f64) -> Result<TrainOk, TrainErr> {
    let fail = |m: String| TrainErr { msg: m, timed_out: false };
    ensure_baseline(owner).map_err(fail)?;
    let mut prev = a.trail.last().map(|t| t.1.clone()).unwrap_or_default();
    let (ex, corpus_sha, name) = locked(|| -> Result<_, String> {
        let view = crate::vpr::open_verified(owner)?;
        let ex = super::export(owner, corpus, &view)?;
        let (_, sha) = write_corpus(owner, corpus, &ex)?;
        let rows = registry(owner)?;
        let name = format!("{corpus}-{:03}", rows.iter().map(|r| r["seq"].as_i64().unwrap_or(0)).max().unwrap_or(0) + 1);
        audit(owner, "export", &a.id, json!({"counts": ex.counts, "corpus_sha256": sha, "split": "sha256(source id) first byte mod 10 == 0 is held out", "name": name}), &mut prev)?;
        Ok((ex, sha, name))
    })
    .map_err(fail)?;
    let items_of = |split: &str| -> Vec<Item> { ex.examples.iter().filter(|e: &&Example| e.split == split).filter_map(|e| parse_item(&e.text)).collect() };
    let (train_items, held_items) = (items_of("train"), items_of("val"));
    if train_items.is_empty() || held_items.is_empty() {
        locked(|| audit(owner, "failed", &a.id, json!({"reason": "need at least one train and one held-out example", "counts": ex.counts}), &mut prev)).ok();
        return Err(fail("not enough verified examples (need train and held-out)".into()));
    }
    // 1. train in process under the budget (the trainer is single threaded)
    let started = Instant::now();
    locked(|| audit(owner, "start", &a.id, json!({"name": name, "trainer": "taskm::train_r2 (in process)", "threads": 1, "budget_minutes": minutes, "train": train_items.len(), "held_out": held_items.len()}), &mut prev)).map_err(fail)?;
    #[cfg(test)]
    let degrade = DEGRADE.with(|d| d.get());
    #[cfg(not(test))]
    let degrade = false;
    #[cfg(test)]
    TRAINER_CALLS.with(|c| c.set(c.get() + 1));
    let (tx, rx) = std::sync::mpsc::channel();
    let base = base_schemas();
    std::thread::spawn(move || {
        let _ = tx.send(train_on(&base, &train_items, degrade));
    });
    let mut cand = match rx.recv_timeout(Duration::from_secs(minutes * 60)) {
        Ok(m) => m,
        Err(_) => {
            let why = format!("trainer outlived the budget ({minutes} min) and was abandoned");
            locked(|| audit(owner, "failed", &a.id, json!({"name": name, "reason": why}), &mut prev)).ok();
            return Err(TrainErr { msg: why, timed_out: true });
        }
    };
    let out = model_path(owner, &name);
    std::fs::create_dir_all(out.parent().unwrap()).map_err(|e| fail(e.to_string()))?;
    cand.save(&out).map_err(fail)?;
    let sha = file_sha(&out).map_err(fail)?;
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    locked(|| audit(owner, "trained", &a.id, json!({"name": name, "sha256": sha, "size": size, "wall_s": started.elapsed().as_secs()}), &mut prev)).map_err(fail)?;
    // 2. score candidate and current model on the same held-out and guard sets
    let (held, sixty_set, s78_set) = (held_sets(&held_items), vec![sixty()], s78());
    let cur = current(&registry(owner).map_err(fail)?, corpus).cloned().ok_or_else(|| fail("no current reasoner model".into()))?;
    let cs = score_all(&mut cand, &held, &sixty_set, &s78_set);
    let cp = Path::new(cur["path"].as_str().unwrap_or("")).join(MODEL_FILE);
    let mut cm = Models::load(&cp).map_err(|e| fail(format!("current model {}: {e}", cp.display())))?;
    let bs = score_all(&mut cm, &held, &sixty_set, &s78_set);
    locked(|| audit(owner, "eval", &a.id, json!({"name": name, "held_out": held_items.len(), "candidate": scores_json(&cs), "current": scores_json(&bs)}), &mut prev)).map_err(fail)?;
    // 3. gate
    let (promoted, reason) = gate(&cs, &bs, held_items.len(), margin);
    let status = if promoted { "promoted" } else { "rejected" };
    let evidence = locked(|| -> Result<String, String> {
        let ev = audit(owner, "gate", &a.id, json!({"name": name, "status": status, "reason": reason, "margin": margin}), &mut prev)?;
        let mut rows = registry(owner)?;
        let seq = rows.iter().map(|r| r["seq"].as_i64().unwrap_or(0)).max().unwrap_or(0) + 1;
        rows.push(json!({"seq": seq, "name": name, "corpus": corpus, "status": status, "sha256": sha, "size": size, "parent": cur["name"].clone(),
            "train_n": ex.n("train"), "val_n": ex.n("val"), "held_correct": cs.held.c, "held_wrong": cs.held.w, "held_refused": cs.held.r, "base_held_correct": bs.held.c, "base_held_wrong": bs.held.w,
            "sixty_correct": cs.sixty.c, "sixty_wrong": cs.sixty.w, "s78_correct": cs.s78.c, "s78_wrong": cs.s78.w,
            "corpus_sha256": corpus_sha, "data_until": ex.data_until(), "action": a.id, "reason": reason, "evidence": ev, "path": model_dir(owner, &name).display().to_string(), "created_at": vl::now_iso()}));
        write_registry(owner, &rows)?;
        Ok(ev)
    })
    .map_err(fail)?;
    if promoted {
        install(owner, &out).map_err(fail)?;
    } else {
        let _ = std::fs::remove_dir_all(model_dir(owner, &name));
    }
    Ok(TrainOk { promoted, summary: format!("{name} {status}: {reason} (held-out c/w/r cand {}/{}/{} current {}/{}/{}, evidence {evidence})", cs.held.c, cs.held.w, cs.held.r, bs.held.c, bs.held.w, bs.held.r) })
}
