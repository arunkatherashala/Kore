//! Bounded autonomy rules for kore-self.
//!
//! The policy is deliberately conservative: KORE may reason and record locally,
//! but effects outside its local state require explicit approval.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ActionClass {
    Observe,
    Reason,
    LocalWrite,
    External,
    Destructive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutonomyPolicy {
    pub max_actions_per_cycle: u32,
    pub max_local_writes_per_cycle: u32,
    pub require_approval_for_external: bool,
    pub require_approval_for_destructive: bool,
    #[serde(default = "default_storage_format")]
    pub storage_format: String,
    #[serde(default = "default_machine_transport")]
    pub machine_transport: String,
    #[serde(default)]
    pub json_persistence: bool,
    pub failure_cooldown_after: u32,
    pub consecutive_failures: u32,
}

impl Default for AutonomyPolicy {
    fn default() -> Self {
        Self {
            max_actions_per_cycle: 8,
            max_local_writes_per_cycle: 3,
            require_approval_for_external: true,
            require_approval_for_destructive: true,
            storage_format: "kore_only".to_string(),
            machine_transport: "kore_only".to_string(),
            json_persistence: false,
            failure_cooldown_after: 3,
            consecutive_failures: 0,
        }
    }
}

fn default_storage_format() -> String { "kore_only".to_string() }
fn default_machine_transport() -> String { "kore_only".to_string() }

impl AutonomyPolicy {
    pub fn load() -> Self {
        let candidates = [
            std::env::var("KORE_AUTONOMY_POLICY_FILE").ok(),
            Some(crate::safety::data_root().join("autonomy_policy.kore").to_string_lossy().to_string()),
        ];

        for candidate in candidates.into_iter().flatten() {
            if let Ok(Some(content)) = crate::aru_store::read_payload(std::path::Path::new(&candidate)) {
                if let Ok(policy) = serde_json::from_str::<Self>(&content) {
                    return policy;
                }
            }
        }

        Self::default()
    }

    pub fn allows(&self, class: ActionClass, actions: u32, local_writes: u32) -> bool {
        if self.consecutive_failures >= self.failure_cooldown_after {
            return false;
        }
        if actions >= self.max_actions_per_cycle {
            return false;
        }
        if class == ActionClass::LocalWrite && local_writes >= self.max_local_writes_per_cycle {
            return false;
        }
        if class == ActionClass::External && self.require_approval_for_external {
            return false;
        }
        if class == ActionClass::Destructive && self.require_approval_for_destructive {
            return false;
        }
        true
    }

    pub fn requires_native_kore(&self) -> bool {
        self.storage_format == "kore_only"
            && self.machine_transport == "kore_only"
            && !self.json_persistence
    }

    pub fn record_failure(&mut self) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
    }

    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_allows_local_reasoning_but_blocks_effects() {
        let policy = AutonomyPolicy::default();
        assert!(policy.allows(ActionClass::Reason, 0, 0));
        assert!(policy.allows(ActionClass::LocalWrite, 0, 0));
        assert!(!policy.allows(ActionClass::External, 0, 0));
        assert!(!policy.allows(ActionClass::Destructive, 0, 0));
    }

    #[test]
    fn policy_enters_cooldown_after_repeated_failures() {
        let mut policy = AutonomyPolicy::default();
        policy.record_failure();
        policy.record_failure();
        policy.record_failure();
        assert!(!policy.allows(ActionClass::Reason, 0, 0));
        policy.record_success();
        assert!(policy.allows(ActionClass::Reason, 0, 0));
    }

    #[test]
    fn default_policy_requires_native_kore_only() {
        assert!(AutonomyPolicy::default().requires_native_kore());
    }

    #[test]
    fn native_policy_artifact_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomy_policy.kore");
        let payload = serde_json::to_string(&AutonomyPolicy::default()).unwrap();
        crate::aru_store::write_payload(&path, &payload).unwrap();
        let loaded = crate::aru_store::read_payload(&path).unwrap().unwrap();
        let policy: AutonomyPolicy = serde_json::from_str(&loaded).unwrap();
        assert!(policy.requires_native_kore());
    }
}

// ─── L2 stream A: signals, outcomes, source refresh, safe envelope (docs/L2_STREAM_A.md) ───────────────────────

pub mod envelope;
pub mod outcome;
pub mod signals;
pub mod sources;
#[cfg(test)]
#[path = "autonomy/tests.rs"]
mod l2a_tests;

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

const STATE_FILE: &str = "loop_autonomy.kore";

#[cfg(test)]
thread_local! {
    /// Test hook: Some(x) replaces the measured free disk (GB); Some(None) = unknown.
    pub static FREE_GB: std::cell::Cell<Option<Option<f64>>> = const { std::cell::Cell::new(None) };
}

/// Free space (GB) on the volume of the owner directory.
pub fn free_disk_gb(owner: &str) -> Option<f64> {
    #[cfg(test)]
    if let Some(v) = FREE_GB.with(|c| c.get()) {
        return v;
    }
    crate::world_t_sched::free_disk_mb(&crate::safety::owner_dir(owner)).map(|mb| mb as f64 / 1024.0)
}

fn load_state(owner: &str) -> BTreeMap<String, String> {
    crate::kore_rows::read(&crate::safety::owner_dir(owner).join(STATE_FILE))
        .unwrap_or_default()
        .iter()
        .filter_map(|r| Some((r.get("k")?.as_str()?.to_string(), r.get("v").and_then(|v| v.as_str()).unwrap_or("").to_string())))
        .collect()
}

fn save_state(owner: &str, st: &BTreeMap<String, String>) -> Result<(), String> {
    let rows: Vec<Value> = st.iter().map(|(k, v)| json!({"k": k, "v": v})).collect();
    crate::kore_rows::write(&crate::safety::owner_dir(owner).join(STATE_FILE), &rows)
}

/// Cheap change signature of a folder tree (file count, total size, newest mtime): no log open, no replay.
fn tree_sig(p: &std::path::Path) -> String {
    fn walk(p: &std::path::Path, acc: &mut (u64, u64, u128)) {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                walk(&e.path(), acc);
            } else {
                acc.0 += 1;
                acc.1 += m.len();
                acc.2 = acc.2.max(m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos()));
            }
        }
    }
    let mut acc = (0, 0, 0);
    walk(p, &mut acc);
    format!("{}.{}.{}", acc.0, acc.1, acc.2)
}

fn stat_sig(p: &std::path::Path) -> String {
    std::fs::metadata(p)
        .ok()
        .map(|m| format!("{}:{}", m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos()), m.len()))
        .unwrap_or_default()
}

/// What `daily::run_tick` needs from the autonomy pass.
#[derive(Debug, Default)]
pub struct Pre {
    /// Docs files of checkouts whose HEAD changed (resolved through the loop's source allow-list).
    pub extra_sources: Vec<String>,
    /// A HEAD changed: the tick must not stay idle and must call `commit_heads` when it finishes.
    pub work: bool,
    pub pending_heads: Vec<(String, String)>,
    pub opened: usize,
    pub closed: usize,
    pub swept: usize,
}

/// Run inside the loop tick, after the gate. Does nothing (no reads of the log, no writes) unless `autonomy = on`.
/// Incremental: when the fingerprint (log version, facts file, checkout heads, disk below threshold) equals the
/// stored one, nothing is detected and nothing is written. Caller holds `LOG_LOCK`.
pub fn tick_pre(owner: &str) -> Pre {
    let mut pre = Pre::default();
    if !envelope::detectors_on(owner) {
        return pre;
    }
    let od = crate::safety::owner_dir(owner);
    let mut st = load_state(owner);

    // L2.6: heads of the configured checkouts
    let mut source_changes: Vec<(String, String, String)> = Vec::new();
    let mut heads: Vec<(String, String)> = Vec::new();
    for c in sources::checkouts(owner) {
        let Some(h) = sources::read_head(&c.path) else { continue };
        let key = format!("head:{}", c.name);
        let old = st.get(&key).cloned();
        if old.as_deref() != Some(h.as_str()) {
            if let Some(o) = &old {
                source_changes.push((c.name.clone(), o.clone(), h.clone()));
            }
            for f in sources::docs(&c) {
                let p = f.to_string_lossy().to_string();
                if crate::daily::resolve_source(owner, &p).is_ok() {
                    pre.extra_sources.push(p);
                }
            }
            pre.work = true;
            heads.push((key, h));
        }
    }
    pre.pending_heads = heads;

    let free = free_disk_gb(owner);
    let fp = format!("v{}|f{}|d{}|s{}", tree_sig(&od.join("log")), stat_sig(&od.join("loop_facts.kore")), free.map_or(2, |g| (g < signals::DISK_LOW_GB) as u8), source_changes.iter().map(|c| format!("{}={}", c.0, c.2)).collect::<Vec<_>>().join(";"));
    if st.get("fp") == Some(&fp) && !pre.work {
        return pre;
    }

    let Ok(view) = crate::vpr::open_verified(owner) else { return pre };
    pre.swept = outcome::sweep(owner, &view).unwrap_or(0);
    let facts = crate::kore_rows::read(&od.join("loop_facts.kore")).unwrap_or_default();
    let view = if pre.swept > 0 { crate::vpr::open_verified(owner).unwrap_or(view) } else { view };
    let active = signals::detect(&signals::Inputs { view: &view, facts: &facts, free_gb: free, source_changes: &source_changes });
    let prior: HashSet<String> = st.get("active").map(|a| a.split('\n').filter(|x| !x.is_empty()).map(str::to_string).collect()).unwrap_or_default();
    if let Ok(o) = signals::sync(owner, &view, &active, &prior) {
        pre.opened = o.opened.len();
        pre.closed = o.closed.len();
    }
    st.insert("active".into(), active.iter().map(|s| signals::clean(&s.key)).collect::<Vec<_>>().join("\n"));
    st.insert("fp".into(), format!("v{}|{}", tree_sig(&od.join("log")), fp.split_once('|').map_or("", |x| x.1)));
    let _ = save_state(owner, &st);
    pre
}

/// Called when the tick finished its ingest: the new HEADs become the baseline.
pub fn commit_heads(owner: &str, heads: &[(String, String)]) {
    if heads.is_empty() {
        return;
    }
    let mut st = load_state(owner);
    for (k, v) in heads {
        st.insert(k.clone(), v.clone());
    }
    let _ = save_state(owner, &st);
}
