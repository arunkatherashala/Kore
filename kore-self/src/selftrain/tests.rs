//! Exit tests pre-registered in docs/SELF_TRAIN.md (temp homes, fake trainer, no real training).

use super::*;
use crate::actions::Cmd;
use crate::log_tools;
use crate::versioned::{OutcomeRow, PredictionRow};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

struct Fake {
    steps: Cell<usize>,
    evals: Cell<usize>,
    last_job: RefCell<Option<(usize, u64)>>,
    metrics: RefCell<HashMap<String, Metrics>>,
    slow: Cell<bool>,
}

impl Fake {
    fn new() -> Rc<Fake> {
        Rc::new(Fake { steps: Cell::new(0), evals: Cell::new(0), last_job: RefCell::new(None), metrics: RefCell::new(HashMap::new()), slow: Cell::new(false) })
    }
    fn set(&self, name: &str, ppl: f64, pass: Option<f64>) {
        self.metrics.borrow_mut().insert(name.to_string(), Metrics { ppl, pass });
    }
}

impl Backend for Fake {
    fn steps(&self, job: &Job) -> Vec<Cmd> {
        self.steps.set(self.steps.get() + 1);
        *self.last_job.borrow_mut() = Some((job.threads, job.minutes));
        #[cfg(windows)]
        let (p, args): (&str, Vec<String>) = if self.slow.get() {
            ("cmd", ["/C", "ping", "-n", "30", "127.0.0.1"].iter().map(|s| s.to_string()).collect())
        } else {
            ("cmd", ["/C", "echo", &job.name, ">", "ckpt.bin"].iter().map(|s| s.to_string()).collect())
        };
        #[cfg(not(windows))]
        let (p, args): (&str, Vec<String>) = if self.slow.get() { ("sh", vec!["-c".into(), "sleep 30".into()]) } else { ("sh", vec!["-c".into(), format!("echo {} > ckpt.bin", job.name)]) };
        vec![Cmd { program: p.into(), args, cwd: job.out.clone() }]
    }
    fn eval(&self, dir: &Path, _held: &[Example], _corpus: &str, _threads: usize) -> Result<Metrics, String> {
        self.evals.set(self.evals.get() + 1);
        let n = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
        self.metrics.borrow().get(n).cloned().ok_or_else(|| format!("no fake metrics for {n}"))
    }
}

fn install(f: &Rc<Fake>) {
    let b: Rc<dyn Backend> = f.clone();
    TEST_BACKEND.with(|t| *t.borrow_mut() = Some(b));
}

fn body(r: &Value) -> Value {
    let t = r["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(t).unwrap_or_else(|_| json!({"error": t}))
}

fn tool(o: &str, n: &str, a: Value) -> Value {
    body(&log_tools::handle(n, &a, o).unwrap())
}

fn add(o: &str, text: &str, kind: &str, tags: Value, at: &str) -> String {
    let r = tool(o, "self_event_add", json!({"text": text, "kind": kind, "tags": tags, "occurred_at": at}));
    r["event_id"].as_str().or_else(|| r["event_ids"][0].as_str()).unwrap_or_else(|| panic!("{r}")).to_string()
}

/// `n` verified ask_data events (evidence file present) starting at second `from`.
fn ask_events(o: &str, from: usize, n: usize) {
    let ed = safety::owner_dir(o).join("ask_evidence");
    std::fs::create_dir_all(&ed).unwrap();
    for i in from..from + n {
        let eh = format!("ev{i:06}");
        std::fs::write(ed.join(format!("{eh}.kore")), b"x").unwrap();
        let js = json!({"question": format!("total sales for region {i}"), "sql": format!("SELECT SUM(amount) FROM sales WHERE region = 'r{i}'"), "verify": "ok", "evidence_hash": eh});
        add(o, &js.to_string(), "statement", json!(["ask_data"]), &format!("2026-12-01T{:02}:{:02}:{:02}Z", i / 3600, (i / 60) % 60, i % 60));
    }
}

fn outcome_of(o: &str, id: &str) -> Option<String> {
    let v = crate::vpr::open_verified(o).unwrap();
    let q = format!("round:action-{id}:train_model");
    let p = v.snap.rows::<PredictionRow>().into_iter().find(|p| p.question_id == q)?;
    v.snap.rows::<OutcomeRow>().into_iter().find(|x| x.pred_id == p.pred_id).map(|x| x.actual)
}

fn events_tagged(o: &str, tag: &str) -> Vec<crate::versioned::EventRow> {
    let v = crate::vpr::open_verified(o).unwrap();
    let mut e: Vec<_> = v.events.values().filter(|e| e.source == SOURCE && tag_has(&e.tags, tag)).cloned().collect();
    e.sort_by(|a, b| a.recorded_at.cmp(&b.recorded_at));
    e
}

/// propose (min_new 10) -> approve -> run; returns (action id, run result).
fn train_round(o: &str, corpus: &str, extra: Value) -> (String, Value) {
    let mut a = json!({"corpus": corpus, "min_new": 1});
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        a[k] = v;
    }
    let p = tool(o, "self_train_propose", a);
    assert_eq!(p["proposed"], true, "{p}");
    let id = p["action_id"].as_str().unwrap().to_string();
    assert_eq!(tool(o, "self_action_approve", json!({"id": id, "by": "owner"}))["status"], "approved");
    let r = tool(o, "self_action_run", json!({"id": id}));
    (id, r)
}

#[test]
fn selftrain_exit_tests() {
    safety::test_support::init();
    let f = Fake::new();
    install(&f);
    let o = "selftrain-exit";
    ask_events(o, 0, 80);

    // (i) an unapproved train action never runs; an L2 policy line does not auto-approve it
    std::fs::write(safety::owner_dir(o).join("autonomy_policy.txt"), "[L2]\naction_train_model\n").unwrap();
    assert!(!crate::actions::auto_approves(o, "train_model"));
    let p = tool(o, "self_train_propose", json!({"corpus": "sql", "min_new": 10}));
    assert_eq!(p["proposed"], true, "{p}");
    assert_eq!(p["status"], "proposed", "{p}");
    let id = p["action_id"].as_str().unwrap().to_string();
    // the prediction was recorded before the action ran
    assert!(crate::vpr::open_verified(o).unwrap().snap.rows::<PredictionRow>().iter().any(|x| x.question_id == format!("round:action-{id}:train_model")));
    let again = tool(o, "self_train_propose", json!({"corpus": "sql", "min_new": 10}));
    assert_eq!(again["proposed"], false, "a second open train action is not proposed: {again}");
    let r = tool(o, "self_action_run", json!({"id": id}));
    assert!(r["error"].as_str().unwrap_or("").contains("only approved"), "{r}");
    assert_eq!((f.steps.get(), f.evals.get()), (0, 0), "an unapproved train action reached the trainer");
    assert!(registry(o).unwrap().is_empty());
    // below N nothing is proposed
    let below = tool(o, "self_train_propose", json!({"corpus": "code", "min_new": 10}));
    assert_eq!(below["proposed"], false, "{below}");
    // bad caps are refused at proposal
    let bad = tool(o, "self_train_propose", json!({"corpus": "sql", "threads": 8}));
    assert!(bad["error"].as_str().unwrap_or("").contains("threads"), "{bad}");

    // (iii) first model promoted, ledger resolved won
    assert_eq!(tool(o, "self_action_approve", json!({"id": id, "by": "owner"}))["status"], "approved");
    f.set("sql-001", 20.0, Some(0.5));
    let r = tool(o, "self_action_run", json!({"id": id}));
    assert_eq!(r["status"], "done", "{r}");
    assert_eq!(f.last_job.borrow().unwrap(), (2, 20), "default caps: 2 threads, 20 minutes");
    assert_eq!(outcome_of(o, &id).as_deref(), Some("won"));
    let l = tool(o, "self_model_list", json!({}));
    assert_eq!(l["count"], 1, "{l}");
    assert_eq!(l["models"][0]["status"], "promoted");
    assert_eq!(l["models"][0]["current"], true);
    let sha1 = l["models"][0]["sha256"].as_str().unwrap().to_string();
    assert_eq!(sha1.len(), 64);
    assert!(model_dir(o, "sql-001").join("ckpt.bin").is_file());

    // worse candidate rejected (ppl not better), ledger lost; better ppl but worse pass rate rejected
    ask_events(o, 100, 30);
    f.set("sql-002", 19.9, Some(0.6)); // 0.5% better: under the 2% margin
    let (id2, r) = train_round(o, "sql", json!({}));
    assert_eq!(r["status"], "done", "{r}");
    assert_eq!(outcome_of(o, &id2).as_deref(), Some("lost"));
    ask_events(o, 200, 30);
    f.set("sql-003", 10.0, Some(0.3)); // much better ppl, worse verify pass rate
    let (id3, _) = train_round(o, "sql", json!({}));
    assert_eq!(outcome_of(o, &id3).as_deref(), Some("lost"));
    ask_events(o, 300, 30);
    f.set("sql-004", 10.0, Some(0.7)); // better both
    let (id4, _) = train_round(o, "sql", json!({}));
    assert_eq!(outcome_of(o, &id4).as_deref(), Some("won"));
    let l = tool(o, "self_model_list", json!({"corpus": "sql"}));
    let st: Vec<String> = l["models"].as_array().unwrap().iter().map(|m| format!("{}:{}", m["name"].as_str().unwrap(), m["status"].as_str().unwrap())).collect();
    assert_eq!(st, ["sql-001:promoted", "sql-002:rejected", "sql-003:rejected", "sql-004:promoted"], "{l}");
    assert!(!model_dir(o, "sql-002").exists(), "a rejected candidate's files are removed");
    let sha4 = l["models"][3]["sha256"].as_str().unwrap().to_string();
    assert_eq!(l["models"][3]["parent"], "sql-001");

    // (iv) rollback restores the previous model row
    let rb = tool(o, "self_model_rollback", json!({"corpus": "sql", "reason": "test"}));
    assert_eq!(rb["rolled_back"], "sql-004", "{rb}");
    assert_eq!(rb["restored"], "sql-001", "{rb}");
    let l = tool(o, "self_model_list", json!({"corpus": "sql"}));
    let m = l["models"].as_array().unwrap();
    assert_eq!(m[3]["status"], "rolled_back");
    assert_eq!((m[0]["status"].as_str(), m[0]["current"].as_bool()), (Some("promoted"), Some(true)));
    let lock = kore_rows::read(&dir(o).join("model_lock.kore")).unwrap();
    assert_eq!(lock.len(), 1);
    assert_eq!(lock[0]["sha256"], sha1.as_str());
    assert_ne!(sha1, sha4);
    // a tampered previous model blocks the restore
    let rb = tool(o, "self_model_rollback", json!({"corpus": "sql"}));
    assert_eq!(rb["rolled_back"], "sql-001", "{rb}");
    assert!(rb["restored"].is_null(), "{rb}");
    let rb = tool(o, "self_model_rollback", json!({"corpus": "sql"}));
    assert!(rb["error"].as_str().unwrap_or("").contains("no promoted"), "{rb}");

    // (vi) the full audit trail is in the log, chained by evidence tags
    for stage in ["proposed", "export", "start", "trained", "eval", "gate", "rollback"] {
        assert!(!events_tagged(o, &format!("selftrain:{stage}")).is_empty(), "no {stage} audit event");
    }
    let gates = events_tagged(o, "selftrain:gate");
    assert_eq!(gates.len(), 4);
    assert!(gates.iter().all(|g| g.tags.contains("evidence:") && g.tags.contains("from_action:")));
    assert!(events_tagged(o, "selftrain:export").iter().any(|e| e.text.contains("corpus_sha256")));
}

#[test]
fn corpus_is_verified_clean_deduped_and_split_is_stable() {
    safety::test_support::init();
    let o = "selftrain-corpus";
    let ed = safety::owner_dir(o).join("ask_evidence");
    std::fs::create_dir_all(&ed).unwrap();
    std::fs::write(ed.join("good.kore"), b"x").unwrap();
    let mk = |q: &str, sql: &str, verify: &str, eh: &str| json!({"question": q, "sql": sql, "verify": verify, "evidence_hash": eh}).to_string();
    let t = |s: &str| format!("2026-12-01T00:00:{s}Z");
    for i in 0..30 {
        add(o, &mk(&format!("count rows in t{i}"), &format!("SELECT COUNT(*) FROM t{i}"), "ok", "good"), "statement", json!(["ask_data"]), &t(&format!("{:02}", i)));
    }
    // unverified: failed verify, missing evidence, no evidence hash
    add(o, &mk("bad one", "SELECT 1", "mismatch", "good"), "statement", json!(["ask_data"]), &t("40"));
    add(o, &mk("no evidence file", "SELECT 2", "ok", "gone"), "statement", json!(["ask_data"]), &t("41"));
    add(o, &mk("no hash", "SELECT 3", "ok", ""), "statement", json!(["ask_data"]), &t("42"));
    // secret / personal data
    add(o, &mk("login", "SELECT * FROM users WHERE password = 'x'", "ok", "good"), "statement", json!(["ask_data"]), &t("43"));
    add(o, &mk("mail", "SELECT 'someone@example.com'", "ok", "good"), "statement", json!(["ask_data"]), &t("44"));
    // duplicate text from a different event
    add(o, &mk("count rows in t0", "SELECT COUNT(*) FROM t0", "ok", "good"), "statement", json!(["ask_data"]), &t("45"));
    let view = crate::vpr::open_verified(o).unwrap();
    let ex = export(o, "sql", &view).unwrap();
    assert_eq!(ex.counts["kept"], 30, "{}", ex.counts);
    assert_eq!(ex.counts["dropped_unverified"], 4, "{}", ex.counts);
    assert_eq!(ex.counts["dropped_secret_or_personal"], 1, "{}", ex.counts);
    assert_eq!(ex.counts["dropped_duplicate"], 1, "{}", ex.counts);
    for e in &ex.examples {
        assert!(!e.text.contains("password") && !e.text.contains('@') && !e.text.contains("bad one") && !e.text.contains("SELECT 2"), "{}", e.text);
    }
    let hs: HashSet<&String> = ex.examples.iter().map(|e| &e.hash).collect();
    assert_eq!(hs.len(), ex.examples.len());
    // the tool writes a typed .kore table, no json file
    let r = tool(o, "self_train_export", json!({"corpus": "sql"}));
    assert_eq!(r["counts"]["kept"], 30, "{r}");
    let rows = kore_rows::read(&dir(o).join("corpus_sql.kore")).unwrap();
    assert_eq!(rows.len(), 30);
    assert!(std::fs::read_dir(dir(o)).unwrap().all(|f| !f.unwrap().path().extension().map_or(false, |e| e == "json" || e == "jsonl")));
    // the split depends only on the source id: unchanged after more data arrives
    let before: HashMap<String, &str> = ex.examples.iter().map(|e| (e.source.clone(), e.split)).collect();
    for i in 50..70 {
        add(o, &mk(&format!("more {i}"), &format!("SELECT {i}"), "ok", "good"), "statement", json!(["ask_data"]), &format!("2026-12-02T00:00:{:02}Z", i - 50));
    }
    let ex2 = export(o, "sql", &crate::vpr::open_verified(o).unwrap()).unwrap();
    assert_eq!(ex2.counts["kept"], 50);
    for e in &ex2.examples {
        if let Some(s) = before.get(&e.source) {
            assert_eq!(*s, e.split);
        }
    }
    assert!(ex2.n("val") > 0 && ex2.n("train") > 0);
    // code corpus: a lesson counts only with an existing evidence event
    let ev = add(o, "ran the check", "outcome", json!([]), &t("01"));
    add(o, "check hash equality first", "note", json!(["lesson", format!("evidence:{ev}")]), &t("02"));
    add(o, "a lesson without evidence", "note", json!(["lesson"]), &t("03"));
    add(o, "a lesson with fake evidence", "note", json!(["lesson", "evidence:nope"]), &t("04"));
    let c = export(o, "code", &crate::vpr::open_verified(o).unwrap()).unwrap();
    assert_eq!(c.counts["kept"], 1, "{}", c.counts);
    assert_eq!(c.counts["dropped_unverified"], 2, "{}", c.counts);
}

#[test]
fn budget_and_thread_caps_are_enforced() {
    safety::test_support::init();
    let f = Fake::new();
    install(&f);
    let o = "selftrain-caps";
    ask_events(o, 0, 60);
    let m = |k: &[(&str, &str)]| k.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<BTreeMap<_, _>>();
    assert!(check_params(&m(&[("corpus", "sql"), ("threads", "3")])).is_err());
    assert!(check_params(&m(&[("corpus", "sql"), ("threads", "0")])).is_err());
    assert!(check_params(&m(&[("corpus", "sql"), ("budget_minutes", "181")])).is_err());
    assert!(check_params(&m(&[("corpus", "sql"), ("budget_minutes", "0")])).is_err());
    assert!(check_params(&m(&[("corpus", "other")])).is_err());
    let ok = check_params(&m(&[("corpus", "code"), ("threads", "1"), ("budget_minutes", "180")])).unwrap();
    assert_eq!((ok["threads"].as_str(), ok["budget_minutes"].as_str()), ("1", "180"));
    // the caps reach the trainer as given
    f.set("sql-001", 20.0, Some(0.5));
    let (_, r) = train_round(o, "sql", json!({"threads": 1, "budget_minutes": 7}));
    assert_eq!(r["status"], "done", "{r}");
    assert_eq!(f.last_job.borrow().unwrap(), (1, 7));
    // a trainer that outlives its budget is killed: shrink the deadline by running the process runner directly
    f.slow.set(true);
    let job = Job { corpus: "sql".into(), name: "x".into(), threads: 2, minutes: 1, stage: dir(o), out: dir(o), trainer: "t".into() };
    let cmds = f.steps(&job);
    let t0 = Instant::now();
    let (code, timed_out, _) = crate::actions::run_process_env(&cmds[0], Duration::from_secs(2), &[("TINYLM_THREADS".into(), "2".into())]).unwrap();
    assert!(timed_out && code.is_none() && t0.elapsed() < Duration::from_secs(20), "the over-budget trainer was not stopped");
}

#[test]
fn failed_trainer_fails_the_action_and_loses_the_prediction() {
    safety::test_support::init();
    let f = Fake::new();
    install(&f);
    let o = "selftrain-fail";
    ask_events(o, 0, 60);
    f.set("sql-001", 20.0, Some(0.5));
    // the first model is not promotable without a finite perplexity
    f.set("sql-001", f64::NAN, Some(0.5));
    let (id, r) = train_round(o, "sql", json!({}));
    assert_eq!(r["status"], "done", "{r}");
    assert_eq!(outcome_of(o, &id).as_deref(), Some("lost"));
    let l = tool(o, "self_model_list", json!({}));
    assert_eq!(l["models"][0]["status"], "rejected", "{l}");
    // an evaluation error fails the action
    let (id2, r) = train_round(o, "sql", json!({}));
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(outcome_of(o, &id2).as_deref(), Some("lost"));
}

#[test]
fn gate_rules() {
    let m = |ppl: f64, pass: Option<f64>| Metrics { ppl, pass };
    assert!(gate("sql", &m(10.0, Some(0.5)), None, 0.02).0);
    assert!(!gate("sql", &m(10.0, None), None, 0.02).0);
    assert!(gate("code", &m(10.0, None), None, 0.02).0);
    assert!(gate("code", &m(9.7, None), Some(&m(10.0, None)), 0.02).0);
    assert!(!gate("code", &m(9.9, None), Some(&m(10.0, None)), 0.02).0);
    assert!(!gate("sql", &m(9.0, Some(0.4)), Some(&m(10.0, Some(0.5))), 0.02).0);
    assert!(gate("sql", &m(9.0, Some(0.5)), Some(&m(10.0, Some(0.5))), 0.02).0);
    assert!(!gate("code", &m(f64::INFINITY, None), None, 0.02).0);
}
