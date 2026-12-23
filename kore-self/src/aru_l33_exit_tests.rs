//! Exit tests pre-registered in docs/L3_3.md (temp home and temp dirs only).

use super::*;
use crate::aru_failures::{self, Subjects};
use crate::aru_writer::{self, Obs};
use crate::aliaslearn::{self, pool, Req};

fn body(r: &Value) -> Value {
    let t = r["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(t).unwrap_or_else(|_| json!({"error": t}))
}

fn aru(o: &str, a: Value) -> Value {
    body(&log_tools::handle("self_aru_write", &a, o).unwrap())
}

fn set_ctl(o: &str, text: &str) {
    let dir = safety::owner_dir(o);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("controller.txt"), text).unwrap();
}

fn ev(o: &str, text: &str, at: &str, tags: Vec<String>) -> String {
    let r = body(&log_tools::handle("self_event_add", &json!({"text": text, "kind": "statement", "tags": tags, "occurred_at": at}), o).unwrap());
    r["event_id"].as_str().or_else(|| r["event_ids"][0].as_str()).unwrap_or_else(|| panic!("{r}")).to_string()
}

fn event_count(o: &str) -> usize {
    crate::vpr::open_verified(o).unwrap().events.len()
}

/// Plant a failed action: it exits 0 but its output says a test failed.
fn plant_failed_action(o: &str) {
    let id = "l33a1";
    let spec = json!({"status": "proposed", "seq": 0, "kind": "run_tests", "params": {"worktree": "wt", "crate": "kore-self"},
        "rationale": "planted", "cites": [], "pattern": "", "expected": "run_tests completes with exit 0", "confidence": 0.5, "risk": {}});
    let tags = vec![format!("action:{id}"), "action_status:proposed".to_string(), "action_kind:run_tests".to_string()];
    let (eid, _) = actions::append(o, "action", format!("action {id} proposed: {spec}"), tags).unwrap();
    let mut a = actions::replay(&actions::open_events(o).unwrap()).remove(id).unwrap();
    assert_eq!(a.trail[0].1, eid);
    for st in ["approved", "running"] {
        actions::transition(o, &mut a, st, json!({"by": "owner"})).unwrap();
    }
    let result = json!({"exit_code": 0, "timed_out": false, "duration_ms": 5, "summary": "test result: FAILED. 3 passed; 1 failed; 0 ignored"});
    actions::transition(o, &mut a, "failed", json!({"result": result})).unwrap();
}

/// Plant a refused question that the alias gate then answers (verified by its expected result).
fn plant_corrected_question(o: &str) -> String {
    let dir = safety::owner_dir(o).join("pool_in");
    std::fs::create_dir_all(&dir).unwrap();
    let files: Vec<(String, String)> = pool::tables().into_iter().map(|(n, b)| {
        let p = dir.join(format!("{n}.csv"));
        std::fs::write(&p, b).unwrap();
        (n.to_string(), p.to_string_lossy().into_owned())
    }).collect();
    let mut ctx = kore_sql::KqlContext::new();
    for (n, b) in pool::tables() { ctx.register(n, crate::ask::csv_block(&b).unwrap()); }
    for e in pool::examples(20) {
        let tables: Vec<(String, String)> = files.iter().filter(|f| f.0 == e.table).cloned().collect();
        let want = kore_sql::execute(&e.sql, &ctx).ok().map(|b| crate::kore_query::block_to_rows(&b)).unwrap();
        aliaslearn::log_opportunity(o, &e.question, "unknown word 'x'");
        let r = aliaslearn::submit(&Req { owner: o, question: &e.question, tables: &tables, sql: &e.sql, expect: Some(want), confirmed: false, source: "pool" }).unwrap();
        if r["status"] == "applied" {
            return e.question;
        }
    }
    panic!("no pool example was applied");
}

#[test]
fn aru_l33_exit_tests() {
    safety::test_support::init();
    let o = "aru-l33-exit";
    let gen = tempfile::tempdir().unwrap();
    let out = gen.path().join("kore-self").join("tests").join("generated");
    let outs = out.display().to_string();
    let file = out.join(aru_writer::DEFAULT_FILE);

    // planted failures of all three kinds
    ev(o, "fact: A = 10", "2026-12-01T00:00:00Z", vec![]);
    let evd = ev(o, "re-measured A with the bench: 12", "2026-12-02T00:00:00Z", vec![]);
    ev(o, "fact: A = 12", "2026-12-03T00:00:00Z", vec![format!("evidence:{evd}")]);
    plant_failed_action(o);
    let question = plant_corrected_question(o);

    // (6) kill switch
    let r = aru(o, json!({"out_dir": outs}));
    assert!(r["error"].as_str().unwrap_or("").contains("refused"), "{r}");
    set_ctl(o, "aru_writer = off\n");
    let r = aru(o, json!({"out_dir": outs}));
    assert!(r["error"].as_str().unwrap_or("").contains("aru_writer is off"), "{r}");
    assert!(!out.exists());
    set_ctl(o, "aru_writer = on\n");

    // (5) dry run lists all three kinds, writes nothing
    let n0 = event_count(o);
    let r = aru(o, json!({"out_dir": outs, "dry_run": true}));
    let kinds: Vec<&str> = r["new_cases"].as_array().unwrap().iter().map(|c| c["kind"].as_str().unwrap()).collect();
    assert_eq!(r["written"], false, "{r}");
    for k in [aru_writer::KIND_FACT, aru_writer::KIND_ACTION, aru_writer::KIND_QUESTION] {
        assert_eq!(kinds.iter().filter(|x| **x == k).count(), 1, "{kinds:?}");
    }
    assert!(!out.exists() && event_count(o) == n0, "dry run wrote something");

    // (4) allow-list and name refusals
    for bad in [json!({"out_dir": gen.path().join("elsewhere").display().to_string()}),
                json!({"out_dir": outs, "file": "main.rs"}),
                json!({"out_dir": outs, "file": "../x_aru.kore"})] {
        let r = aru(o, bad.clone());
        assert!(r["error"].as_str().unwrap_or("").starts_with("refused"), "{bad} -> {r}");
    }
    assert!(!out.exists());

    // (1) one case per kind
    let r = aru(o, json!({"out_dir": outs}));
    assert_eq!(r["written"], true, "{r}");
    let cases = aru_writer::read_table(&file).unwrap();
    assert_eq!(cases.len(), 3, "{r}");
    let act = cases.iter().find(|c| c.kind == aru_writer::KIND_ACTION).unwrap();
    assert_eq!((act.key.as_str(), act.expected.as_str(), act.old.as_str()), ("run_tests", "failed", "exit 0"));
    let q = cases.iter().find(|c| c.kind == aru_writer::KIND_QUESTION).unwrap();
    assert_eq!(q.key, question);
    assert!(!q.cites.is_empty() && !act.cites.is_empty());

    // (2) per kind: the harness fails on the before fixture and passes on the after fixture
    let first = |obs: &[Obs]| obs.first().map(|o| o.value.clone());
    let exit_only = |_: &str, code: Option<i32>, _: bool, _: &str| code == Some(0);
    let no_alias = |c: &aru_failures::QCase| aru_failures::ask_with(c, false);
    let real = aru_failures::real();
    let befores = [
        ("fact", Subjects { fact: &first, ..aru_failures::real() }),
        ("action", Subjects { judge: &exit_only, ..aru_failures::real() }),
        ("question", Subjects { ask: &no_alias, ..aru_failures::real() }),
    ];
    for (name, before) in &befores {
        let errs = crate::aru_regress_harness::run_dir_with(&out, before).expect_err(name);
        assert_eq!(errs.len(), 1, "{name}: only its own kind may fail: {errs:?}");
    }
    assert_eq!(crate::aru_regress_harness::run_dir_with(&out, &real), Ok((1, 3)));

    // tamper: a changed payload no longer matches its content hash
    let mut t = cases.clone();
    t.iter_mut().find(|c| c.kind == aru_writer::KIND_ACTION).unwrap().payload.push(' ');
    let tdir = gen.path().join("t");
    std::fs::create_dir_all(&tdir).unwrap();
    aru_writer::write_table(&tdir.join("x_aru.kore"), &t).unwrap();
    assert!(crate::aru_regress_harness::run_dir_with(&tdir, &real).is_err());

    // (3) idempotent
    let bytes = std::fs::read(&file).unwrap();
    let n1 = event_count(o);
    let r = aru(o, json!({"out_dir": outs}));
    assert_eq!((r["written"].as_bool(), r["new_cases"].as_array().map(|a| a.len())), (Some(false), Some(0)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!(event_count(o), n1);

    // (7) an old 6-column table still loads as fact cases
    let mut c6 = vec![cases.iter().find(|c| c.kind == aru_writer::KIND_FACT).unwrap().clone()];
    let col = |n: &str, f: &dyn Fn(&aru_writer::Case) -> String| kore_core::Column::str_col(n, c6.iter().map(|c| Some(f(c))).collect());
    let obs = |c: &aru_writer::Case| c.obs.iter().map(|o| format!("{}|{}|{}", o.at, o.value, if o.evidenced { 1 } else { 0 })).collect::<Vec<_>>().join("\n");
    let b = kore_core::DataBlock::new(vec![col("case_id", &|c| c.case_id.clone()), col("key", &|c| c.key.clone()), col("expected", &|c| c.expected.clone()),
        col("old", &|c| c.old.clone()), col("obs", &obs), col("cites", &|c| c.cites.join(","))]).unwrap();
    let odir = gen.path().join("old");
    std::fs::create_dir_all(&odir).unwrap();
    kore_store::KoreWriter::write_file(&odir.join("old_aru.kore"), &b).unwrap();
    assert_eq!(crate::aru_regress_harness::run_dir_with(&odir, &real), Ok((1, 1)));
    c6.clear();
}
