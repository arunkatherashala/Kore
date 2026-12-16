//! `self_learner_predict` / `self_learner_feed`: only the learners that passed the pre-registered win rule
//! (docs/LEARNERS.md, Results). State is one typed KORE file per task under `<owner>/learners/<task>.kore`:
//! a `meta` row (dims, classes, learner, events seen) and one `p` row per parameter (Int64 index, Float64 value).

use super::Spec;
use crate::log_tools::{err, text};
use serde_json::{json, Value};
use std::path::PathBuf;

pub const TOOLS: [&str; 2] = ["self_learner_predict", "self_learner_feed"];

/// (tool task name, bake-off task, learner that passed the win rule there).
pub fn winners() -> Vec<(&'static str, &'static str, Spec)> {
    WINNERS.iter().map(|(a, b, s)| (*a, *b, s())).collect()
}
type Mk = fn() -> Spec;
const WINNERS: &[(&str, &str, Mk)] = &[
    ("next_event", "T1", || Spec::Knn { k: 15 }),
    ("fix_wins", "T2", || Spec::Knn { k: 31 }),
    ("fix_wins_drift", "T4", || Spec::Oja { eta: 0.05, beta: 1.0 }),
];

const MAX_DIMS: usize = 256;
const MAX_CLASSES: usize = 64;

fn path(owner: &str, task: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("learners").join(format!("{task}.kore"))
}

struct State {
    d: usize,
    k: usize,
    n: i64,
    learner: Box<dyn super::Learner>,
}

fn load(owner: &str, task: &str, spec: &Spec) -> Result<Option<State>, String> {
    let rows = crate::kore_rows::read(&path(owner, task))?;
    let Some(meta) = rows.iter().find(|r| r["kind"] == "meta") else { return Ok(None) };
    let d = meta["dims"].as_u64().ok_or("bad state: dims")? as usize;
    let k = meta["classes"].as_u64().ok_or("bad state: classes")? as usize;
    if meta["learner"].as_str() != Some(&format!("{spec:?}")) {
        return Err("stored state was made by a different learner; delete the task file to restart".into());
    }
    let mut p: Vec<(i64, f64)> = rows.iter().filter(|r| r["kind"] == "p").map(|r| (r["i"].as_i64().unwrap_or(0), r["v"].as_f64().unwrap_or(0.0))).collect();
    p.sort_by_key(|x| x.0);
    let mut learner = spec.build(d, k, 1);
    learner.set_params(&p.iter().map(|x| x.1).collect::<Vec<_>>())?;
    Ok(Some(State { d, k, n: meta["events"].as_i64().unwrap_or(0), learner }))
}

fn save(owner: &str, task: &str, spec: &Spec, s: &State) -> Result<(), String> {
    let p = s.learner.params().ok_or("learner is not persistable")?;
    let mut rows = vec![json!({"kind": "meta", "dims": s.d, "classes": s.k, "learner": format!("{spec:?}"), "events": s.n})];
    rows.extend(p.iter().enumerate().map(|(i, v)| json!({"kind": "p", "i": i, "v": v})));
    let f = path(owner, task);
    std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| e.to_string())?;
    crate::kore_rows::write(&f, &rows)
}

fn features(a: &Value) -> Result<Vec<f64>, String> {
    let v = a.get("features").and_then(|v| v.as_array()).ok_or("'features' (array of numbers) is required")?;
    if v.is_empty() || v.len() > MAX_DIMS {
        return Err(format!("'features' must have 1..{MAX_DIMS} numbers"));
    }
    v.iter().map(|x| x.as_f64().filter(|f| f.is_finite()).ok_or_else(|| "'features' must be finite numbers".to_string())).collect()
}

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    Some(match run(name, a, owner) {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

fn run(name: &str, a: &Value, owner: &str) -> Result<Value, String> {
    crate::safety::validate_owner(owner)?;
    let task = a.get("task").and_then(|v| v.as_str()).ok_or("'task' is required")?;
    let w = winners();
    let Some((_, bake, spec)) = w.iter().find(|w| w.0 == task) else {
        return Err(format!("no learner passed the win rule for task '{task}'; available: {:?}", w.iter().map(|w| w.0).collect::<Vec<_>>()));
    };
    let x = features(a)?;
    let st = load(owner, task, spec)?;
    if let Some(s) = &st {
        if s.d != x.len() {
            return Err(format!("task '{task}' was started with {} features, got {}", s.d, x.len()));
        }
    }
    if name == "self_learner_predict" {
        let Some(mut s) = st else { return Ok(json!({"task": task, "status": "no_data", "note": "feed outcomes first; nothing is guessed"})) };
        let p = s.learner.predict(&x);
        return Ok(json!({"task": task, "learner": spec.family(), "bake_off_task": bake, "events_seen": s.n, "probabilities": p,
            "predicted": super::argmax(&p), "note": "online learner that beat the best baseline in docs/LEARNERS.md; a probability, not a guarantee"}));
    }
    let y = a.get("outcome").and_then(|v| v.as_u64()).ok_or("'outcome' (class index, integer >= 0) is required")? as usize;
    let mut s = match st {
        Some(s) => s,
        None => {
            let k = a.get("classes").and_then(|v| v.as_u64()).unwrap_or(2) as usize;
            if !(2..=MAX_CLASSES).contains(&k) {
                return Err(format!("'classes' must be 2..{MAX_CLASSES}"));
            }
            State { d: x.len(), k, n: 0, learner: spec.build(x.len(), k, 1) }
        }
    };
    if y >= s.k {
        return Err(format!("'outcome' must be < {} (classes)", s.k));
    }
    s.learner.learn(&x, y);
    s.n += 1;
    save(owner, task, spec, &s)?;
    Ok(json!({"task": task, "learner": spec.family(), "events_seen": s.n, "stored": "typed .kore"}))
}

pub fn tool_defs() -> Vec<Value> {
    let tasks: Vec<&str> = WINNERS.iter().map(|w| w.0).collect();
    vec![
        json!({"name": "self_learner_predict",
          "description": "Class probabilities from the online learner that passed the pre-registered win rule for the task (docs/LEARNERS.md). Returns no_data until outcomes have been fed",
          "inputSchema": {"type": "object", "properties": {
            "task": {"type": "string", "enum": tasks},
            "features": {"type": "array", "items": {"type": "number"}, "description": "Feature vector, values ideally in [0,1]; length fixed by the first feed"}
          }, "required": ["task", "features"]}}),
        json!({"name": "self_learner_feed",
          "description": "Teach the task's learner one observed outcome (online, one update); state is stored as typed .kore in the owner directory",
          "inputSchema": {"type": "object", "properties": {
            "task": {"type": "string", "enum": tasks},
            "features": {"type": "array", "items": {"type": "number"}},
            "outcome": {"type": "integer", "minimum": 0, "description": "Class index of what happened"},
            "classes": {"type": "integer", "minimum": 2, "maximum": 64, "description": "Number of classes, used on the first feed only. Default 2"}
          }, "required": ["task", "features", "outcome"]}}),
    ]
}
