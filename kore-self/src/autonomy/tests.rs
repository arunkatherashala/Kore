//! Exit tests of L2 stream A (docs/L2_STREAM_A.md): temp homes, synthetic data, test-only runner shim.

use super::*;
use crate::actions::{self, Action, Cmd, SHIM};
use crate::authorize;
use crate::log_tools::{self, LOG_LOCK};
use crate::safety;
use crate::versioned::EventRow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

static FLIP_PASSES: AtomicBool = AtomicBool::new(false);

fn body(r: &Value) -> Value {
    let t = r["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(t).unwrap_or_else(|_| json!({"error": t}))
}

fn tool(o: &str, n: &str, a: Value) -> Value {
    body(&log_tools::handle(n, &a, o).or_else(|| actions::handle(n, &a, o)).unwrap_or_else(|| panic!("no tool {n}")))
}

fn ev(o: &str, text: &str) -> String {
    let r = tool(o, "self_event_add", json!({"text": text, "kind": "statement", "tags": ["open"], "occurred_at": "2026-12-01T00:00:00Z"}));
    r["event_id"].as_str().or_else(|| r["event_ids"][0].as_str()).unwrap_or_else(|| panic!("{r}")).to_string()
}

fn echo(text: &[&str], cwd: PathBuf) -> Cmd {
    #[cfg(windows)]
    let (p, mut args): (&str, Vec<String>) = ("cmd", vec!["/C".into(), "echo".into()]);
    #[cfg(not(windows))]
    let (p, mut args): (&str, Vec<String>) = ("sh", vec!["-c".into()]);
    #[cfg(windows)]
    args.extend(text.iter().map(|s| s.to_string()));
    #[cfg(not(windows))]
    args.push(format!("echo {}", text.join(" ")));
    Cmd { program: p.into(), args, cwd }
}

fn exit1(cwd: PathBuf) -> Cmd {
    #[cfg(windows)]
    return Cmd { program: "cmd".into(), args: vec!["/C".into(), "exit".into(), "1".into()], cwd };
    #[cfg(not(windows))]
    Cmd { program: "sh".into(), args: vec!["-c".into(), "exit 1".into()], cwd }
}

fn shim(a: &Action) -> Cmd {
    let f = a.params.get("filter").cloned().unwrap_or_default();
    let cwd = PathBuf::from(&a.params["worktree"]);
    match f.as_str() {
        "pass" => echo(&["test", "result:", "ok.", "1", "passed"], cwd),
        "flip" if FLIP_PASSES.load(Ordering::SeqCst) => echo(&["test", "result:", "ok.", "1", "passed"], cwd),
        "metricok" => echo(&["q1_ms", "=", "12"], cwd),
        "metricbad" => echo(&["q1_ms", "=", "30"], cwd),
        _ => exit1(cwd),
    }
}

struct Home {
    o: String,
    od: PathBuf,
    root: tempfile::TempDir,
    wt: String,
}

impl Home {
    /// Owner dir with policy (loop tick + the given action kinds), controller and an action root.
    fn new(o: &str, ctl: &str, policy_extra: &str) -> Home {
        safety::test_support::init();
        SHIM.with(|s| *s.borrow_mut() = Some(shim));
        FREE_GB.with(|c| c.set(Some(Some(500.0))));
        let od = safety::owner_dir(o);
        std::fs::create_dir_all(od.join("src")).unwrap();
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        std::fs::write(od.join(actions::ROOTS_FILE), format!("{}\n", root.path().display())).unwrap();
        std::fs::write(od.join(authorize::POLICY_FILE), format!("[L2]\nself_loop_tick\n{policy_extra}")).unwrap();
        std::fs::write(od.join("controller.txt"), ctl).unwrap();
        let w = wt.canonicalize().unwrap().display().to_string();
        Home { o: o.into(), od, root, wt: w }
    }
    fn tick(&self) -> Value {
        let r = crate::daily::handle("self_loop_tick", &json!({}), &self.o).unwrap();
        assert!(!r["isError"].as_bool().unwrap_or(false), "{r}");
        body(&r)
    }
    fn events(&self) -> Vec<EventRow> {
        let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        match crate::log_tools::open(&self.o) {
            Ok(l) => l.open_latest().rows::<EventRow>(),
            Err(_) => vec![],
        }
    }
    /// (event, open) of the autonomy items whose key starts with `prefix`.
    fn items(&self, prefix: &str) -> Vec<(EventRow, bool)> {
        let evs = self.events();
        let done: HashSet<String> = evs.iter().flat_map(|e| e.tags.split(',').filter_map(|t| t.strip_prefix("done:").map(str::to_string)).collect::<Vec<_>>()).collect();
        evs.into_iter()
            .filter(|e| e.source == signals::SOURCE && e.tags.split(',').any(|t| t.starts_with(&format!("signal:{prefix}"))))
            .map(|e| {
                let open = !done.contains(&e.event_id);
                (e, open)
            })
            .collect()
    }
    fn open_items(&self, prefix: &str) -> usize {
        self.items(prefix).iter().filter(|x| x.1).count()
    }
    fn action_src(&self, filter: &str, extra: &str) -> String {
        ev(&self.o, &format!("open: run the {filter} action{extra} action: run_tests worktree={} crate=demo filter={filter}", self.wt))
    }
    fn propose(&self) -> Value {
        tool(&self.o, "self_action_propose_next", json!({}))
    }
    fn run_one(&self, id: &str) -> Value {
        assert_eq!(tool(&self.o, "self_action_approve", json!({"id": id, "by": "owner"}))["status"], "approved");
        tool(&self.o, "self_action_run", json!({"id": id, "budget_s": 60}))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        SHIM.with(|s| *s.borrow_mut() = None);
        FREE_GB.with(|c| c.set(None));
        let _ = &self.root;
    }
}

fn id_for(r: &Value, src: &str) -> String {
    r["proposed"].as_array().unwrap().iter().find(|p| p["cites"][0] == src).unwrap_or_else(|| panic!("no proposal for {src}: {r}"))["id"].as_str().unwrap().to_string()
}

fn closed_by(h: &Home, src: &str) -> Option<EventRow> {
    h.events().into_iter().find(|e| e.tags.split(',').any(|t| t == format!("done:{src}")))
}

// ─── unit: judge and parsers ───────────────────────────────────────────────

#[test]
fn judge_maps_results_to_pass_fail() {
    let ok = "running\ntest result: ok. 5 passed; 0 failed; 1 ignored";
    assert_eq!(outcome::test_totals(&format!("{ok}\ntest result: ok. 2 passed; 0 failed")), Some((7, 0)));
    assert!(outcome::judge("x completes", Some(0), false, ok).passed);
    assert!(!outcome::judge("x", Some(1), false, ok).passed);
    assert!(!outcome::judge("x", None, true, ok).passed);
    assert!(!outcome::judge("x", Some(0), false, "test result: FAILED. 4 passed; 2 failed").passed, "failed tests fail even with exit 0");
    let exp = "run completes (metric q1_ms <= 20 action: run_tests)";
    assert!(outcome::judge(exp, Some(0), false, "q1_ms = 12").passed);
    assert!(!outcome::judge(exp, Some(0), false, "q1_ms = 30").passed);
    assert!(!outcome::judge(exp, Some(0), false, "nothing here").passed, "metric missing = fail");
    assert_eq!(outcome::parse_metric("a\nscore: 0.93 ok", "score"), Some(0.93));
    assert!(outcome::expected_metric("no metric").is_none());
    assert_eq!(signals::direction("bench:q1:kore_ms"), Some(true));
    assert_eq!(signals::direction("summary:x:passed"), Some(false));
    assert_eq!(signals::direction("cfg:t1:rows"), None);
    assert!(signals::worsening("a:ms", "100", "116").unwrap() > signals::REGRESSION);
    assert!(signals::worsening("a:ms", "100", "114").unwrap() < signals::REGRESSION);
    assert!(signals::worsening("a:passed", "100", "80").unwrap() > signals::REGRESSION);
    assert!(signals::worsening("a:passed", "100", "120").unwrap() < 0.0);
}

// ─── L2.1 ───────────────────────────────────────────────────────────────────

#[test]
fn l21_failed_action_item_dedupe_and_close() {
    let h = Home::new("l21-failed", "autonomy = on\n", "");
    let src = h.action_src("flip", "");
    FLIP_PASSES.store(false, Ordering::SeqCst);
    let r = h.propose();
    let id = id_for(&r, &src);
    let x = h.run_one(&id);
    assert_eq!(x["status"], "failed", "{x}");
    // within 2 ticks: exactly one open item citing the failure and the source event
    h.tick();
    h.tick();
    let items = h.items("action_failed");
    assert_eq!(items.len(), 1, "{items:?}");
    let it = &items[0].0;
    assert!(items[0].1 && it.text.contains(&id) && it.tags.contains("evidence:"), "{}", it.text);
    let evs: HashSet<String> = h.events().into_iter().map(|e| e.event_id).collect();
    for t in it.tags.split(',').filter_map(|t| t.strip_prefix("evidence:")) {
        assert!(evs.contains(t), "evidence {t} is not an event");
    }
    // no duplicates over more ticks
    for _ in 0..3 {
        h.tick();
    }
    assert_eq!(h.items("action_failed").len(), 1);
    // the signal clears when the same action later succeeds: the item closes
    FLIP_PASSES.store(true, Ordering::SeqCst);
    let src2 = h.action_src("flip", " again");
    let r2 = h.propose();
    // same kind and params as the failed one
    let id2 = id_for(&r2, &src2);
    assert_eq!(h.run_one(&id2)["status"], "done");
    h.tick();
    assert_eq!(h.open_items("action_failed"), 0, "{:?}", h.items("action_failed"));
    assert_eq!(h.items("action_failed").len(), 1, "the item is closed, not duplicated");
    FLIP_PASSES.store(false, Ordering::SeqCst);
}

const CFG: &str = "# Config 2026-12-01\n\n| name | rows |\n|---|---:|\n| t1 | 100 |\n| t2 | 7 |\n";
const BENCH: &str = "# Bench 2026-12-01\n\n| query | kore ms |\n|---|---:|\n| q1 | 100 |\n| q2 | 50 |\n";

#[test]
fn l21_contradicted_and_stale_fact_items() {
    let h = Home::new("l21-facts", "autonomy = on\n", "");
    let f = h.od.join("src/cfg.md");
    std::fs::write(&f, CFG).unwrap();
    let t = crate::daily::handle("self_loop_tick", &json!({"sources": [f.to_string_lossy()]}), &h.o).unwrap();
    assert!(!t["isError"].as_bool().unwrap_or(false), "{t}");
    h.tick();
    assert_eq!(h.items("fact_").len(), 0);
    // a changed number of unknown direction: ingest tick, then one detector tick
    std::fs::write(&f, CFG.replace("| t1 | 100 |", "| t1 | 250 |")).unwrap();
    h.tick();
    h.tick();
    let c = h.items("fact_contradicted");
    assert_eq!(c.len(), 1, "{:?}", h.items(""));
    assert!(c[0].0.text.contains("100") && c[0].0.text.contains("250") && c[0].0.tags.contains("evidence:"), "{}", c[0].0.text);
    h.tick();
    assert_eq!(h.items("fact_contradicted").len(), 1, "no duplicate");
    // a removed row makes its facts stale: one item each
    std::fs::write(&f, "no numbers any more\n").unwrap();
    h.tick();
    h.tick();
    assert_eq!(h.open_items("fact_stale"), 2, "{:?}", h.items(""));
    // the numbers come back: the facts are current again, the stale items close
    std::fs::write(&f, CFG).unwrap();
    h.tick();
    h.tick();
    assert_eq!(h.open_items("fact_stale"), 0, "{:?}", h.items("fact_stale"));
}

#[test]
fn l21_ledger_miss_item() {
    let h = Home::new("l21-ledger", "autonomy = on\n", "");
    ev(&h.o, "context event");
    tool(&h.o, "self_round_predict", json!({"round": "r1", "target": "q9", "prediction": "kore under 20 ms", "confidence": 0.9}));
    tool(&h.o, "self_round_outcome", json!({"round": "r1", "target": "q9", "outcome": "it took 40 ms", "won": false}));
    h.tick();
    h.tick();
    let m = h.items("ledger_miss");
    assert_eq!(m.len(), 1, "{:?}", h.items(""));
    assert!(m[0].1 && m[0].0.tags.contains("evidence:") && m[0].0.text.contains("round:r1:q9"), "{}", m[0].0.text);
    h.tick();
    assert_eq!(h.items("ledger_miss").len(), 1, "no duplicate");
    // a later win on the same target clears the signal
    std::thread::sleep(std::time::Duration::from_millis(1200));
    tool(&h.o, "self_round_predict", json!({"round": "r2", "target": "q9", "prediction": "kore under 50 ms", "confidence": 0.7}));
    tool(&h.o, "self_round_outcome", json!({"round": "r2", "target": "q9", "outcome": "it took 40 ms", "won": true}));
    h.tick();
    assert_eq!(h.open_items("ledger_miss"), 0, "{:?}", h.items("ledger_miss"));
}

#[test]
fn l21_benchmark_regression_threshold_15pct() {
    let h = Home::new("l21-bench", "autonomy = on\n", "");
    let f = h.od.join("src/bench.md");
    std::fs::write(&f, BENCH).unwrap();
    crate::daily::handle("self_loop_tick", &json!({"sources": [f.to_string_lossy()]}), &h.o).unwrap();
    // +14% on q2 (50 -> 57): not a regression
    std::fs::write(&f, BENCH.replace("| q2 | 50 |", "| q2 | 57 |")).unwrap();
    h.tick();
    h.tick();
    assert_eq!(h.items("bench_regression").len(), 0, "{:?}", h.items(""));
    assert_eq!(h.items("fact_contradicted").len(), 0, "a known-direction change is judged by the threshold only");
    // +16% on q1 (100 -> 116): one regression item citing both facts
    std::fs::write(&f, BENCH.replace("| q1 | 100 |", "| q1 | 116 |")).unwrap();
    h.tick();
    h.tick();
    let r = h.items("bench_regression");
    assert_eq!(r.len(), 1, "{:?}", h.items(""));
    assert!(r[0].0.text.contains("100 -> 116") && r[0].0.tags.matches("evidence:").count() == 2, "{}", r[0].0.text);
    h.tick();
    assert_eq!(h.items("bench_regression").len(), 1, "no duplicate");
    // back to 100: the next fact is better than the regressed one, the item closes
    std::fs::write(&f, BENCH).unwrap();
    h.tick();
    h.tick();
    assert_eq!(h.open_items("bench_regression"), 0, "{:?}", h.items("bench_regression"));
}

#[test]
fn l21_low_disk_item() {
    let h = Home::new("l21-disk", "autonomy = on\n", "");
    ev(&h.o, "context event");
    FREE_GB.with(|c| c.set(Some(Some(12.0))));
    h.tick();
    let d = h.items("disk_low");
    assert_eq!(d.len(), 1);
    assert!(d[0].1 && d[0].0.text.contains("free disk 12.0 GB"), "{}", d[0].0.text);
    h.tick();
    h.tick();
    assert_eq!(h.items("disk_low").len(), 1, "no duplicate");
    FREE_GB.with(|c| c.set(Some(Some(80.0))));
    h.tick();
    assert_eq!(h.open_items("disk_low"), 0);
    FREE_GB.with(|c| c.set(Some(Some(500.0))));
}

#[test]
fn l21_idle_ticks_write_nothing() {
    let h = Home::new("l21-idle", "autonomy = on\n", "");
    ev(&h.o, "context event");
    FREE_GB.with(|c| c.set(Some(Some(5.0))));
    h.tick();
    h.tick();
    h.tick();
    let n = h.events().len();
    let sig = std::fs::metadata(h.od.join(STATE_FILE)).unwrap().modified().unwrap();
    let t = std::time::Instant::now();
    for _ in 0..100 {
        assert_eq!(h.tick()["status"], "idle");
    }
    assert_eq!(h.events().len(), n, "idle ticks wrote events");
    assert_eq!(std::fs::metadata(h.od.join(STATE_FILE)).unwrap().modified().unwrap(), sig, "idle ticks rewrote the autonomy state");
    assert!(t.elapsed().as_secs() < 30, "100 idle ticks took {:?}", t.elapsed());
    FREE_GB.with(|c| c.set(Some(Some(500.0))));
}

// ─── L2.2 ───────────────────────────────────────────────────────────────────

#[test]
fn l22_pass_closes_item_with_evidence() {
    let h = Home::new("l22-pass", "", "");
    let src = h.action_src("pass", "");
    let id = id_for(&h.propose(), &src);
    assert!(closed_by(&h, &src).is_none());
    let x = h.run_one(&id);
    assert_eq!(x["status"], "done", "{x}");
    let c = closed_by(&h, &src).expect("the item is closed");
    let done_ev = x["evidence"].as_array().unwrap().last().unwrap()["event_id"].as_str().unwrap().to_string();
    assert!(c.tags.contains(&format!("evidence:{done_ev}")), "closing event cites the done event: {}", c.tags);
    assert!(c.text.contains("exit test passed"), "{}", c.text);
    // a passing metric closes too; a missed metric (exit 0) is a failure and keeps the item open
    let ok = ev(&h.o, &format!("open: bench check ok. Exit test: metric q1_ms <= 20 action: run_tests worktree={} crate=demo filter=metricok", h.wt));
    let bad = ev(&h.o, &format!("open: bench check bad. Exit test: metric q1_ms <= 20 action: run_tests worktree={} crate=demo filter=metricbad", h.wt));
    let r = h.propose();
    let (i_ok, i_bad) = (id_for(&r, &ok), id_for(&r, &bad));
    assert_eq!(h.run_one(&i_ok)["status"], "done");
    assert!(closed_by(&h, &ok).is_some());
    let xb = h.run_one(&i_bad);
    assert_eq!(xb["status"], "failed", "metric above the bound with exit 0 must fail: {xb}");
    assert!(closed_by(&h, &bad).is_none());
}

#[test]
fn l22_fail_leaves_open_and_records_failure() {
    let h = Home::new("l22-fail", "", "");
    let src = h.action_src("fail", "");
    let id = id_for(&h.propose(), &src);
    let x = h.run_one(&id);
    assert_eq!(x["status"], "failed", "{x}");
    assert!(closed_by(&h, &src).is_none(), "a failing action must not close its item");
    let rec: Vec<EventRow> = h.events().into_iter().filter(|e| e.tags.split(',').any(|t| t == format!("action_failure:{id}"))).collect();
    assert_eq!(rec.len(), 1, "failure recorded once");
    assert!(rec[0].text.contains("stays open") && rec[0].tags.contains(&format!("evidence:{src}")), "{}", rec[0].text);
}

// ─── L2.4 ───────────────────────────────────────────────────────────────────

fn pending_predictions(o: &str) -> (u64, u64) {
    let s = tool(o, "self_round_score", json!({}));
    (s["pending"].as_u64().unwrap(), s["resolved"].as_u64().unwrap())
}

/// 10 simulated actions in one home: 4 run through the runner (resolve at once), 4 crash after the state change
/// (prediction left open), 2 rejected (few: a Beta pattern below 0.25 is suppressed). Returns (pending, resolved) after 1 tick.
fn ten_actions(name: &str) -> (u64, u64) {
    let h = Home::new(name, "autonomy = on\n", "");
    // the planner shows at most 10 steps per call, so each home holds 10 actions
    let srcs: Vec<String> = (0..10).map(|i| h.action_src(if i % 2 == 0 { "pass" } else { "fail" }, &format!(" number {i}"))).collect();
    let r = h.propose();
    let b: Vec<String> = srcs.iter().map(|s| id_for(&r, s)).collect();
    for id in &b[0..4] {
        h.run_one(id);
    }
    for (n, id) in b[4..8].iter().enumerate() {
        assert_eq!(tool(&h.o, "self_action_approve", json!({"id": id, "by": "owner"}))["status"], "approved");
        let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut a = actions::replay(&actions::open_events(&h.o).unwrap()).remove(id).unwrap();
        actions::transition(&h.o, &mut a, "running", json!({})).unwrap();
        let (st, code) = if n % 2 == 0 { ("done", 0) } else { ("failed", 1) };
        actions::transition(&h.o, &mut a, st, json!({"result": {"exit_code": code, "timed_out": false, "summary": "test result: ok. 1 passed"}})).unwrap();
    }
    for id in &b[8..10] {
        assert_eq!(tool(&h.o, "self_action_reject", json!({"id": id, "by": "owner", "reason": "no"}))["status"], "rejected");
    }
    assert!(pending_predictions(&h.o).0 >= 6, "4 crashed + 2 rejected are still open before the tick");
    h.tick();
    let after = pending_predictions(&h.o);
    // the swept ones also updated beliefs and the graph
    let g = crate::kg::load(&h.o, None).unwrap();
    assert!(g.edges.iter().any(|e| e.src == format!("decision:action-{}", b[4]) && e.weight == 1.0), "swept done action has its kg edge");
    assert!(g.edges.iter().any(|e| e.src == format!("decision:action-{}", b[5]) && e.weight == 0.0), "swept failed action has its kg edge");
    let score = tool(&h.o, "self_round_score", json!({}));
    let row = |i: usize| score["rows"].as_array().unwrap().iter().find(|r| r["question_id"] == format!("round:action-{}:run_tests", b[i])).unwrap().clone();
    assert_eq!((row(4)["won"].clone(), row(5)["won"].clone(), row(8)["won"].clone()), (json!(true), json!(false), json!(false)));
    after
}

#[test]
fn l24_twenty_actions_no_open_predictions() {
    let (a, b) = (ten_actions("l24-a"), ten_actions("l24-b"));
    assert_eq!((a.0 + b.0, a.1 + b.1), (0, 20), "20 actions, 0 predictions open after 1 tick");
}

// ─── L2.6 ───────────────────────────────────────────────────────────────────

fn plant_checkout(dir: &std::path::Path, sha: &str, doc: &str) {
    std::fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(dir.join(".git/refs/heads/main"), format!("{sha}\n")).unwrap();
    std::fs::write(dir.join("docs/status.md"), doc).unwrap();
}

#[test]
fn l26_head_reading_variants() {
    let t = tempfile::tempdir().unwrap();
    let c = t.path().join("c");
    plant_checkout(&c, &"a".repeat(40), "x");
    assert_eq!(sources::read_head(&c), Some("a".repeat(40)));
    std::fs::remove_file(c.join(".git/refs/heads/main")).unwrap();
    std::fs::write(c.join(".git/packed-refs"), format!("# pack\n{} refs/heads/main\n", "b".repeat(40))).unwrap();
    assert_eq!(sources::read_head(&c), Some("b".repeat(40)));
    std::fs::write(c.join(".git/HEAD"), format!("{}\n", "c".repeat(40))).unwrap();
    assert_eq!(sources::read_head(&c), Some("c".repeat(40)));
    assert_eq!(sources::read_head(t.path()), None);
}

#[test]
fn l26_planted_head_change_reingested_next_tick() {
    let h = Home::new("l26-src", "autonomy = on\n", "");
    let t = tempfile::tempdir().unwrap();
    let c = t.path().join("checkout");
    plant_checkout(&c, &"a".repeat(40), "# Status 2026-12-01\n\npassed=10 failed=0\n");
    std::fs::write(h.od.join(sources::FILE), format!("{}\n", c.display())).unwrap();
    // first sight: baseline ingest, no source-changed item
    let r = h.tick();
    assert_eq!(r["status"], "ran", "{r}");
    assert_eq!(r["counts"]["files_changed"], 1, "{r}");
    assert_eq!(h.items("source_changed").len(), 0);
    assert_eq!(h.tick()["status"], "idle", "unchanged HEAD: idle");
    // plant a change: doc edited and HEAD moved; the very next tick picks it up
    std::fs::write(c.join("docs/status.md"), "# Status 2026-12-01\n\npassed=11 failed=0\n").unwrap();
    std::fs::write(c.join(".git/refs/heads/main"), format!("{}\n", "b".repeat(40))).unwrap();
    let r = h.tick();
    assert_eq!(r["status"], "ran", "{r}");
    assert_eq!(r["counts"]["files_changed"], 1, "{r}");
    assert_eq!(r["counts"]["facts_contradicted"], 1, "{r}");
    let ing = h.events().into_iter().filter(|e| e.source == "self_loop" && e.text.starts_with("loop ingest status.md")).count();
    assert_eq!(ing, 2, "the changed doc was re-ingested");
    // the change became one item; it closes once the re-ingest is done
    assert_eq!(h.items("source_changed").len(), 1, "{:?}", h.items(""));
    h.tick();
    assert_eq!(h.open_items("source_changed"), 0);
    assert_eq!(h.items("source_changed").len(), 1, "no duplicate");
    assert_eq!(h.tick()["status"], "idle");
    // the reserved file cannot be reached through tools
    assert!(safety::safe_path(&h.o, sources::FILE).is_err());
}

// ─── L2.7 ───────────────────────────────────────────────────────────────────

#[test]
fn l27_controller_keys_validate() {
    assert_eq!(envelope::from_text(Some("autonomy = on\nauto_approve_per_hour = 5\n")), envelope::Env { on: Some(true), cap: Some(5) });
    assert_eq!(envelope::from_text(Some("autonomy = off\n")).on, Some(false));
    assert_eq!(envelope::from_text(None), envelope::Env::default());
    for bad in ["autonomy = maybe\n", "auto_approve_per_hour = 0\n", "auto_approve_per_hour = 1001\n", "auto_approve_per_hour = x\n"] {
        assert_eq!(envelope::from_text(Some(bad)).on, Some(false), "{bad}: invalid controller fails closed");
    }
}

#[test]
fn l27_flood_cap_holds() {
    let h = Home::new("l27-flood", "autonomy = on\nauto_approve_per_hour = 3\n", "action_open_work_item\n");
    for i in 0..10 {
        ev(&h.o, &format!("open: write note number {i}"));
    }
    let r = h.propose();
    let all = r["proposed"].as_array().unwrap();
    assert_eq!(all.len(), 10, "{r}");
    let approved = all.iter().filter(|p| p["status"] == "approved" && p["by"] == "policy:L2").count();
    assert_eq!(approved, 3, "cap of 3 per hour: {r}");
    assert_eq!(all.iter().filter(|p| p["status"] == "proposed").count(), 7);
    // a second flood in the same hour approves none
    for i in 12..24 {
        ev(&h.o, &format!("open: write note number {i}"));
    }
    let r2 = h.propose();
    assert_eq!(r2["proposed"].as_array().unwrap().iter().filter(|p| p["status"] == "approved").count(), 0, "{r2}");
    assert_eq!(envelope::auto_approved_last_hour(&h.o), 3);
    // without a cap the policy approves all (existing behaviour)
    let h2 = Home::new("l27-nocap", "autonomy = on\n", "action_open_work_item\n");
    for i in 0..5 {
        ev(&h2.o, &format!("open: write note number {i}"));
    }
    let r3 = h2.propose();
    assert_eq!(r3["proposed"].as_array().unwrap().iter().filter(|p| p["status"] == "approved").count(), 5, "{r3}");
}

#[test]
fn l27_kill_switch_stops_within_one_tick() {
    let h = Home::new("l27-kill", "autonomy = on\n", "action_open_work_item\n");
    ev(&h.o, "context event");
    FREE_GB.with(|c| c.set(Some(Some(10.0))));
    h.tick();
    assert_eq!(h.items("disk_low").len(), 1, "detectors on");
    // switch off: a new signal creates nothing on the very next tick; the old signal's item is not touched either
    std::fs::write(h.od.join("controller.txt"), "autonomy = off\n").unwrap();
    tool(&h.o, "self_round_predict", json!({"round": "k1", "target": "kq", "prediction": "p", "confidence": 0.9}));
    tool(&h.o, "self_round_outcome", json!({"round": "k1", "target": "kq", "outcome": "lost", "won": false}));
    FREE_GB.with(|c| c.set(Some(Some(500.0))));
    let n = h.events().len();
    h.tick();
    assert_eq!(h.items("ledger_miss").len(), 0, "no new item while off");
    assert_eq!(h.open_items("disk_low"), 1, "no auto-close while off");
    assert_eq!(h.events().len(), n, "no autonomy write while off");
    // auto-approval stops at once too, although the policy lists the kind
    ev(&h.o, "open: write a note while off");
    let r = h.propose();
    assert!(r["proposed"].as_array().unwrap().iter().all(|p| p["status"] == "proposed"), "{r}");
    // switch on again: the next tick catches up
    std::fs::write(h.od.join("controller.txt"), "autonomy = on\n").unwrap();
    h.tick();
    assert_eq!(h.items("ledger_miss").len(), 1);
    assert_eq!(h.open_items("disk_low"), 0);
}

#[test]
fn l27_default_off_without_controller_key() {
    let h = Home::new("l27-default", "", "");
    ev(&h.o, "context event");
    FREE_GB.with(|c| c.set(Some(Some(1.0))));
    let n = h.events().len();
    h.tick();
    assert_eq!(h.events().len(), n, "detectors are off unless autonomy = on");
    assert!(h.items("").is_empty());
}
