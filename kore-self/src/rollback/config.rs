//! L3.6 config history: bounded numeric tuned constants with version history and byte-exact restore.
//!
//! The tuned config is `<owner>/tuned_config.txt` (`key = value` lines). Only keys of `TUNABLES`, with values inside
//! their pre-declared bounds, can be set. Every change keeps a snapshot of the whole file in `<owner>/rollback/config/`
//! (`v<N>.txt`, N = 0 is the state before the first change) and a row in `history.kore` with its sha256.
//! A restore writes the snapshot back byte for byte, after re-checking its hash, and is itself a new history row.

use crate::kore_rows;
use crate::log_tools::LOG_LOCK;
use crate::safety;
use crate::versioned as vl;
use serde_json::{json, Value};
use std::path::PathBuf;

pub const FILE: &str = "tuned_config.txt";

/// (key, integer?, lo, hi): the pre-declared bounds of every tunable constant.
pub const TUNABLES: [(&str, bool, f64, f64); 5] = [
    ("auto_approve_per_hour", true, 1.0, 60.0),
    ("llm_trust_min", false, 0.0, 1.0),
    ("max_steps_per_run", true, 100.0, 5000.0),
    ("checkpoint_every", true, 100.0, 1_000_000.0),
    ("evolution_budget_pm", true, 0.0, 100.0),
];

/// Value check against the bounds table (shared with the patch type `tune_constant`).
pub fn check_value(key: &str, value: &str) -> Result<(), String> {
    let (_, int, lo, hi) = *TUNABLES.iter().find(|t| t.0 == key).ok_or_else(|| format!("'{}' is not a tunable key", safety::trunc(key, 40)))?;
    let v: f64 = value.trim().parse().ok().filter(|v: &f64| v.is_finite()).ok_or_else(|| format!("{key}: '{}' is not a number", safety::trunc(value, 40)))?;
    if int && v.fract() != 0.0 {
        return Err(format!("{key} must be an integer"));
    }
    if v < lo || v > hi {
        return Err(format!("{key} must be within {lo}..={hi}"));
    }
    Ok(())
}

fn dir(owner: &str) -> PathBuf {
    safety::owner_dir(owner).join("rollback").join("config")
}
fn live(owner: &str) -> PathBuf {
    safety::owner_dir(owner).join(FILE)
}
fn hist_path(owner: &str) -> PathBuf {
    dir(owner).join("history.kore")
}
fn snap(owner: &str, n: i64) -> PathBuf {
    dir(owner).join(format!("v{n}.txt"))
}
fn sha(b: &[u8]) -> String {
    vl::sha256_hex(&[b])
}

pub fn history(owner: &str) -> Vec<Value> {
    kore_rows::read(&hist_path(owner)).unwrap_or_default()
}

/// sha256 of the live tuned config (of the empty content when the file does not exist).
pub fn state_hash(owner: &str) -> String {
    sha(&std::fs::read(live(owner)).unwrap_or_default())
}

fn write_atomic(p: &std::path::Path, b: &[u8]) -> Result<(), String> {
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, b).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, p).map_err(|e| e.to_string())
}

/// Record the current live content as the next version (and v0 first when the history is empty).
fn push(owner: &str, note: &str, key: &str, value: &str) -> Result<i64, String> {
    std::fs::create_dir_all(dir(owner)).map_err(|e| e.to_string())?;
    let mut h = history(owner);
    let existed = live(owner).exists();
    let now = std::fs::read(live(owner)).unwrap_or_default();
    let n = h.iter().filter_map(|r| r["version"].as_i64()).max().map_or(0, |m| m + 1);
    write_atomic(&snap(owner, n), &now)?;
    h.push(json!({"version": n, "sha256": sha(&now), "existed": existed, "note": note, "key": key, "value": value, "at": vl::now_iso()}));
    kore_rows::write(&hist_path(owner), &h)?;
    Ok(n)
}

/// Change one tunable inside its bounds. The previous file is kept as a version.
pub fn set(owner: &str, key: &str, value: &str) -> Result<Value, String> {
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    set_locked(owner, key, value)
}

pub(crate) fn set_locked(owner: &str, key: &str, value: &str) -> Result<Value, String> {
    safety::validate_owner(owner)?;
    check_value(key, value)?;
    if history(owner).is_empty() {
        push(owner, "initial", "", "")?; // v0: the state before the first change
    }
    let old = String::from_utf8_lossy(&std::fs::read(live(owner)).unwrap_or_default()).to_string();
    let mut lines: Vec<String> = Vec::new();
    let mut done = false;
    for l in old.lines() {
        if l.split('=').next().map(str::trim) == Some(key) {
            if !done {
                lines.push(format!("{key} = {}", value.trim()));
            }
            done = true;
        } else {
            lines.push(l.to_string());
        }
    }
    if !done {
        lines.push(format!("{key} = {}", value.trim()));
    }
    let before = state_hash(owner);
    write_atomic(&live(owner), (lines.join("\n") + "\n").as_bytes())?;
    let n = push(owner, "set", key, value.trim())?;
    let ev = crate::authorize::append_event_locked(owner, super::SOURCE, "statement", &json!({"event": "config_set", "key": key, "value": value.trim(), "version": n, "before": before, "after": state_hash(owner)}).to_string(), vec!["config_set".into()])?.0;
    Ok(json!({"version": n, "key": key, "value": value.trim(), "before": before, "after": state_hash(owner), "event_id": ev}))
}

/// Value of a tuned key now (None when unset).
pub fn get(owner: &str, key: &str) -> Option<String> {
    let t = std::fs::read_to_string(live(owner)).ok()?;
    t.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_string())
}

/// Restore the file as of `version` (None: undo the last change). Caller holds the log lock.
pub(crate) fn restore_locked(owner: &str, version: Option<i64>) -> Result<Value, String> {
    let h = history(owner);
    let cur = h.iter().filter_map(|r| r["version"].as_i64()).max().ok_or("no config history: nothing to roll back")?;
    let target = match version {
        Some(v) => v,
        None => {
            // the state before the last change = the version before the newest row that is not the current content
            let now = state_hash(owner);
            h.iter().rev().skip_while(|r| r["sha256"].as_str() == Some(now.as_str())).filter_map(|r| r["version"].as_i64()).next().ok_or("no earlier config version")?
        }
    };
    let row = h.iter().find(|r| r["version"].as_i64() == Some(target)).ok_or_else(|| format!("unknown config version {target}"))?;
    let bytes = std::fs::read(snap(owner, target)).map_err(|e| format!("snapshot v{target}: {e}"))?;
    if Some(sha(&bytes).as_str()) != row["sha256"].as_str() {
        return Err(format!("snapshot v{target} does not match its recorded hash"));
    }
    let before = state_hash(owner);
    if row["existed"] == json!(false) {
        let _ = std::fs::remove_file(live(owner));
    } else {
        write_atomic(&live(owner), &bytes)?;
    }
    let n = push(owner, &format!("rollback to v{target}"), "", "")?;
    Ok(json!({"restored_version": target, "from_version": cur, "new_version": n, "before": before, "after": state_hash(owner)}))
}
