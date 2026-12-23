//! Exit tests of the self loop tick (docs/DAILY_LOOP.md), temp homes only.

use super::*;
use crate::versioned::EventRow;

fn setup(o: &str, policy: bool) -> PathBuf {
    crate::safety::test_support::init();
    let od = safety::owner_dir(o);
    std::fs::create_dir_all(od.join("src")).unwrap();
    if policy {
        std::fs::write(od.join(authorize::POLICY_FILE), "[L2]\nself_loop_tick\n").unwrap();
    }
    od
}

const BENCH: &str = "# Workload bench 2026-12-01\n\n| query | kore ms | duckdb ms |\n|---|---:|---:|\n| q1 | 12 | 30 |\n| q2 | 7 | 9 |\n\nscan: KORE 5 ms vs DuckDB 9 ms\n";
const SUMMARY: &str = "2026-12-02 kore-self: passed=796 failed=0 ignored=13\n";

fn tick(o: &str, a: Value) -> Value {
    let r = handle(TOOL, &a, o).unwrap();
    assert!(!r["isError"].as_bool().unwrap_or(false), "{r}");
    serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn events(o: &str) -> Vec<EventRow> {
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    match crate::log_tools::open(o) {
        Ok(l) => l.open_latest().rows::<EventRow>(),
        Err(_) => vec![],
    }
}

fn status_count(o: &str, st: &str) -> usize {
    load_facts(o).unwrap().iter().filter(|f| f.status == st).count()
}

fn srcs(od: &Path) -> Value {
    json!([od.join("src/bench.md").to_string_lossy(), od.join("src/summary.txt").to_string_lossy()])
}

#[test]
fn i_idempotent_and_iv_summary_counts() {
    let o = "loop-i";
    let od = setup(o, true);
    std::fs::write(od.join("src/bench.md"), BENCH).unwrap();
    std::fs::write(od.join("src/summary.txt"), SUMMARY).unwrap();
    let r = tick(o, json!({ "sources": srcs(&od) }));
    assert_eq!(r["status"], "ran", "{r}");
    // 4 table cells + 2 KORE/DuckDB + 3 counters
    assert_eq!(r["counts"]["facts_added"], 9, "{r}");
    assert_eq!(r["counts"]["facts_verified"], 9, "{r}");
    assert_eq!(status_count(o, "current"), 9);
    assert_eq!(vpr::load_claims(o).unwrap().iter().filter(|c| c.origin == SOURCE).count(), 9);
    // (iv) the summary event carries exactly the reported counts
    let sum: Vec<EventRow> = events(o).into_iter().filter(|e| e.tags.contains("loop_summary")).collect();
    assert_eq!(sum.len(), 1);
    let body: Value = serde_json::from_str(&sum[0].text).unwrap();
    assert_eq!(body["counts"], r["counts"]);
    assert_eq!(body["counts"]["facts_contradicted"], 0);
    // second tick on the same files: nothing added, no event
    let n = events(o).len();
    let r2 = tick(o, json!({ "sources": srcs(&od) }));
    assert_eq!(r2["status"], "idle", "{r2}");
    assert_eq!(events(o).len(), n);
    assert_eq!(status_count(o, "current"), 9);
    // the alias is the same tool
    let r3 = handle("self_daily_run", &json!({}), o).unwrap();
    assert!(r3["content"][0]["text"].as_str().unwrap().contains("idle"));
}

#[test]
fn ii_changed_number_contradicts_and_viii_next_tick() {
    let o = "loop-ii";
    let od = setup(o, true);
    std::fs::write(od.join("src/bench.md"), BENCH).unwrap();
    std::fs::write(od.join("src/summary.txt"), SUMMARY).unwrap();
    tick(o, json!({ "sources": srcs(&od) }));
    // (viii) change one number; the very next tick (no sources argument) picks it up
    std::fs::write(od.join("src/bench.md"), BENCH.replace("| q1 | 12 | 30 |", "| q1 | 1200 | 30 |")).unwrap();
    let r = tick(o, json!({}));
    assert_eq!(r["status"], "ran", "{r}");
    assert_eq!(r["counts"]["files_changed"], 1);
    assert_eq!(r["counts"]["facts_added"], 1, "{r}");
    assert_eq!(r["counts"]["facts_contradicted"], 1, "{r}");
    assert_eq!(r["counts"]["facts_unchanged"], 5, "{r}");
    let f = load_facts(o).unwrap();
    let old = f.iter().find(|x| x.key == "bench:q1:kore_ms" && x.value == "12").unwrap();
    let new = f.iter().find(|x| x.key == "bench:q1:kore_ms" && x.value == "1200").unwrap();
    assert_eq!(old.status, "contradicted");
    assert_eq!(old.superseded_by, new.claim_id);
    assert_eq!(new.status, "current");
    assert_eq!(status_count(o, "current"), 9);
    // a removed line makes its facts stale
    std::fs::write(od.join("src/summary.txt"), "nothing numeric here\n").unwrap();
    let r = tick(o, json!({}));
    assert_eq!(r["counts"]["facts_stale"], 3, "{r}");
    assert_eq!(r["research_due"].as_array().unwrap().len(), 3);
}

#[test]
fn iii_mapped_prediction_resolved_other_open() {
    let o = "loop-iii";
    let od = setup(o, true);
    let _g = ();
    for (round, target) in [("r1", "q1"), ("r2", "q2")] {
        let r = crate::log_tools::handle("self_round_predict", &json!({"round": round, "target": target, "prediction": "kore under 20 ms", "confidence": 0.8}), o).unwrap();
        assert!(!r["isError"].as_bool().unwrap_or(false), "{r}");
    }
    // only r1/q1 has a mapping; r2/q2 has none and must stay open
    std::fs::write(od.join(MAP_FILE), "# hand-edited\nround=r1 target=q1 fact=bench:q1:kore_ms op=lt value=20\n").unwrap();
    std::fs::write(od.join("src/bench.md"), BENCH).unwrap();
    let r = tick(o, json!({ "sources": [od.join("src/bench.md").to_string_lossy()] }));
    assert_eq!(r["counts"]["predictions_resolved"], 1, "{r}");
    assert_eq!(r["resolved"][0]["won"], true);
    assert_eq!(r["score"]["resolved"], 1);
    assert_eq!(r["score"]["pending"], 1);
    let outs: Vec<EventRow> = events(o).into_iter().filter(|e| e.kind == "outcome").collect();
    assert_eq!(outs.len(), 1);
    assert!(outs[0].text.starts_with("round:r1:q1 outcome (won)"), "{}", outs[0].text);
}

#[test]
fn v_scheduler_off_and_no_policy_write_nothing() {
    let o = "loop-v";
    let od = setup(o, true);
    std::fs::write(od.join("src/bench.md"), BENCH).unwrap();
    // no controller: off
    let r = scheduler_tick(o);
    assert_eq!(r["ran"], false, "{r}");
    std::fs::write(od.join("controller.txt"), "loop_tick = off\nloop_interval_s = 60\n").unwrap();
    assert_eq!(scheduler_tick(o)["ran"], false);
    assert!(!od.join(STATE_FILE).exists() && events(o).is_empty());
    // on + policy: runs (idle: nothing watched yet)
    std::fs::write(od.join("controller.txt"), "loop_tick = on\nloop_interval_s = 10\n").unwrap();
    assert_eq!(schedule(o), (true, 10));
    let r = scheduler_tick(o);
    assert_eq!(r["ran"], true, "{r}");
    // policy without the tool: the tick refuses before any write
    let o2 = "loop-v2";
    let od2 = setup(o2, false);
    std::fs::write(od2.join("controller.txt"), "loop_tick = on\n").unwrap();
    std::fs::write(od2.join("src/bench.md"), BENCH).unwrap();
    let r = tick(o2, json!({ "sources": [od2.join("src/bench.md").to_string_lossy()] }));
    assert_eq!(r["status"], "denied", "{r}");
    assert!(!od2.join(STATE_FILE).exists() && events(o2).is_empty());
}

#[test]
fn vi_source_outside_root_refused() {
    let o = "loop-vi";
    let od = setup(o, true);
    let outside = std::env::temp_dir().join(format!("kore-loop-outside-{}", std::process::id()));
    std::fs::create_dir_all(&outside).unwrap();
    let f = outside.join("bench.md");
    std::fs::write(&f, BENCH).unwrap();
    std::fs::write(od.join("loop_map.txt"), "").unwrap();
    for p in [f.to_string_lossy().to_string(), "../x.md".into(), od.join("autonomy_policy.txt").to_string_lossy().to_string(), od.join("loop_map.txt").to_string_lossy().to_string()] {
        assert!(resolve_source(o, &p).is_err(), "{p} must be refused");
    }
    let r = tick(o, json!({ "sources": [f.to_string_lossy()] }));
    assert_eq!(r["refused"].as_array().unwrap().len(), 1, "{r}");
    assert!(load_facts(o).unwrap().is_empty());
    assert!(load_sources(o).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn vii_hundred_idle_ticks_no_events_under_budget() {
    let o = "loop-vii";
    let od = setup(o, true);
    std::fs::write(od.join("src/bench.md"), BENCH).unwrap();
    std::fs::write(od.join("src/summary.txt"), SUMMARY).unwrap();
    assert_eq!(tick(o, json!({ "sources": srcs(&od) }))["status"], "ran");
    let n = events(o).len();
    let t = Instant::now();
    for _ in 0..100 {
        assert_eq!(tick(o, json!({}))["status"], "idle");
    }
    let ms = t.elapsed().as_millis();
    assert_eq!(events(o).len(), n, "idle ticks added events");
    assert!(ms < 10_000, "100 idle ticks took {ms} ms (budget 10000)");
    assert_eq!(load_state(o).unwrap()["heartbeat"], "101");
    // expiry makes facts due: a tick a week later re-checks and marks them stale
    let r = tick(o, json!({ "now": iso(epoch(&vl::now_iso()).unwrap() + FACT_TTL_S + 60) }));
    assert_eq!(r["status"], "ran", "{r}");
    assert_eq!(r["counts"]["facts_stale"], 9, "{r}");
}

/// CALIB_FIX exit test 4: a stale fact whose source is available is re-verified and closed by a tick.
#[test]
fn calib_stale_fact_with_available_source_is_reverified() {
    let o = "loop-calib-reverify";
    let od = setup(o, true);
    std::fs::write(od.join("src/bench.md"), BENCH).unwrap();
    std::fs::write(od.join("src/summary.txt"), SUMMARY).unwrap();
    assert_eq!(tick(o, json!({ "sources": srcs(&od) }))["status"], "ran");
    let later = iso(epoch(&vl::now_iso()).unwrap() + FACT_TTL_S + 60);
    let r = tick(o, json!({ "now": later }));
    assert_eq!(r["counts"]["facts_stale"], 9, "{r}");
    assert_eq!(r["counts"]["facts_reverified"], 9, "{r}");
    assert_eq!(status_count(o, "current"), 9);
    assert_eq!(status_count(o, "stale"), 0);
    let now = later.clone();
    let view = vpr::open_verified(o).unwrap();
    for c in vpr::load_claims(o).unwrap().iter().filter(|c| c.origin == SOURCE) {
        assert_eq!(check_fact(&view, c, &now), "verified", "{}", c.claim_id);
        assert!(c.evidence.starts_with("reverified"), "{}", c.evidence);
    }
    // a source that is gone stays stale (nothing to verify against)
    std::fs::remove_file(od.join("src/summary.txt")).unwrap();
    let much_later = iso(epoch(&vl::now_iso()).unwrap() + 2 * FACT_TTL_S + 3600);
    let r = tick(o, json!({ "now": much_later }));
    assert_eq!(r["counts"]["facts_stale"], 9, "{r}");
    assert_eq!(r["counts"]["facts_reverified"], 6, "{r}");
    assert_eq!(status_count(o, "stale"), 3);
}
