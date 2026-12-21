//! Exit tests pre-registered in docs/L3_1.md (temp homes, temp data only). The real-run tests train the
//! Reasoner task models in process (no shim) and print their numbers (`--nocapture`).

use super::reasoner_train::{self as rt, Sc, Scores, DEGRADE, TRAINER_CALLS};
use super::*;
use crate::log_tools;
use crate::taskm::data;
use crate::versioned::{NewEvent, OutcomeRow, PredictionRow};

fn body(r: &Value) -> Value {
    let t = r["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(t).unwrap_or_else(|_| json!({"error": t}))
}

fn tool(o: &str, n: &str, a: Value) -> Value {
    body(&log_tools::handle(n, &a, o).unwrap())
}

fn ts(i: usize) -> String {
    format!("2026-12-01T{:02}:{:02}:{:02}Z", i / 3600, (i / 60) % 60, i % 60)
}

/// Append `reasoner_verified` events (batch), with the evidence file unless `no_evidence`.
fn add_events(o: &str, bodies: &[(Value, bool)], from: usize) {
    let ed = safety::owner_dir(o).join("ask_evidence");
    std::fs::create_dir_all(&ed).unwrap();
    let mut log = crate::log_tools::open(o).map_err(|v| v.to_string()).unwrap();
    let evs: Vec<NewEvent> = bodies
        .iter()
        .enumerate()
        .map(|(k, (b, evidence))| {
            if *evidence {
                std::fs::write(ed.join(format!("{}.kore", b["evidence_hash"].as_str().unwrap())), b"x").unwrap();
            }
            NewEvent { source: "seed".into(), occurred_at: ts(from + k), kind: "statement".into(), text: b.to_string(), tags: vec!["reasoner_verified".into()], redacted: false }
        })
        .collect();
    log.append_events(&evs).unwrap();
}

fn gen(si: usize, n: usize, tag: &str) -> Vec<(Value, bool)> {
    data::questions_n(si, n, 0x7a5c_1000 + si as u64).iter().enumerate().map(|(i, q)| (rt::event_body(q, &format!("{tag}{si}x{i:05}")), true)).collect()
}

fn outcome_of(o: &str, id: &str) -> Option<String> {
    let v = crate::vpr::open_verified(o).unwrap();
    let q = format!("round:action-{id}:train_model");
    let p = v.snap.rows::<PredictionRow>().into_iter().find(|p| p.question_id == q)?;
    v.snap.rows::<OutcomeRow>().into_iter().find(|x| x.pred_id == p.pred_id).map(|x| x.actual)
}

fn sc(c: usize, w: usize, r: usize) -> Sc {
    Sc { c, w, r }
}

fn scores(h: Sc, s: Sc, t: Sc) -> Scores {
    Scores { held: h, sixty: s, s78: t }
}

#[test]
fn l31_gate_rules() {
    let cur = scores(sc(50, 0, 50), sc(55, 0, 5), sc(97, 0, 143));
    // improves by the margin, guards clean: promote
    assert!(rt::gate(&scores(sc(54, 0, 46), sc(55, 0, 5), sc(97, 0, 143)), &cur, 100, 0.02).0);
    // exactly at the margin promotes, one short rejects
    assert!(rt::gate(&scores(sc(52, 0, 48), sc(55, 0, 5), sc(97, 0, 143)), &cur, 100, 0.02).0);
    let (ok, why) = rt::gate(&scores(sc(51, 0, 49), sc(55, 0, 5), sc(97, 0, 143)), &cur, 100, 0.02);
    assert!(!ok && why.contains("does not improve"), "{why}");
    // no improvement is a valid rejection
    assert!(!rt::gate(&cur, &cur, 100, 0.02).0);
    // wrong > 0 on the 60-set or on S7-S8, or correct lower there, rejects with the regression guard
    let (ok, why) = rt::gate(&scores(sc(70, 0, 30), sc(55, 1, 4), sc(97, 0, 143)), &cur, 100, 0.02);
    assert!(!ok && why.contains("regression guard 60-set"), "{why}");
    let (ok, why) = rt::gate(&scores(sc(70, 0, 30), sc(55, 0, 5), sc(96, 0, 144)), &cur, 100, 0.02);
    assert!(!ok && why.contains("regression guard S7-S8"), "{why}");
    let (ok, why) = rt::gate(&scores(sc(70, 0, 30), sc(55, 0, 5), sc(100, 2, 138)), &cur, 100, 0.02);
    assert!(!ok && why.contains("regression guard S7-S8"), "{why}");
    // more held-out wrong answers reject even when correct rises
    let (ok, why) = rt::gate(&scores(sc(70, 3, 27), sc(55, 0, 5), sc(97, 0, 143)), &cur, 100, 0.02);
    assert!(!ok && why.contains("held-out wrong rose"), "{why}");
    // empty held-out never promotes
    assert!(!rt::gate(&cur, &cur, 0, 0.02).0);
}

#[test]
fn l31_corpus_is_verified_clean_deduped_and_split_is_stable() {
    safety::test_support::init();
    let o = "l31-corpus";
    let good = gen(0, 30, "g");
    let mut all: Vec<(Value, bool)> = good.clone();
    let mut bad = |f: &dyn Fn(&mut Value), ev: bool, i: usize| {
        let mut b = good[i].0.clone();
        f(&mut b);
        b["evidence_hash"] = json!(format!("bad{}x{i}", all.len()));
        all.push((b, ev));
    };
    bad(&|_| {}, false, 1); // no evidence file
    bad(&|b| b["confirmed"] = json!(false), true, 2); // not confirmed
    bad(&|b| b["verify"] = json!("failed"), true, 3); // verify not ok
    bad(&|b| b["schema"] = json!("nowhere"), true, 4); // unknown schema
    bad(&|b| b["sql"] = json!("SELECT nope FROM nothing"), true, 5); // gold SQL does not run in KORE
    bad(&|b| b["question"] = json!("show my password for the shop"), true, 6); // secret word
    let n_good = good.len();
    let mut dups = good[7].clone();
    dups.0["evidence_hash"] = json!("dupev");
    all.push(dups); // exact duplicate text
    add_events(o, &all, 0);
    let view = crate::vpr::open_verified(o).unwrap();
    let ex = export(o, "reasoner", &view).unwrap();
    assert_eq!(ex.counts["seen"], all.len(), "{}", ex.counts);
    assert_eq!(ex.counts["dropped_unverified"], 5, "{}", ex.counts);
    assert_eq!(ex.counts["dropped_secret_or_personal"], 1, "{}", ex.counts);
    assert_eq!(ex.counts["dropped_duplicate"], 1, "{}", ex.counts);
    assert!(ex.examples.len() <= n_good && ex.examples.len() >= n_good - 3, "{}", ex.counts); // generated texts may repeat
    assert!(ex.examples.iter().all(|e| rt::parse_item(&e.text).is_some()), "every exported example parses");
    // the corpus file is a typed .kore table
    let (p, _) = write_corpus(o, "reasoner", &ex).unwrap();
    assert_eq!(p.extension().and_then(|e| e.to_str()), Some("kore"));
    assert_eq!(kore_rows::read(&p).unwrap().len(), ex.examples.len());
    // the split is a pure function of the source id: adding data changes no existing split
    let before: std::collections::HashMap<String, &str> = ex.examples.iter().map(|e| (e.source.clone(), e.split)).collect();
    add_events(o, &gen(1, 40, "h"), 1000);
    let view2 = crate::vpr::open_verified(o).unwrap();
    let ex2 = export(o, "reasoner", &view2).unwrap();
    assert!(ex2.examples.len() > ex.examples.len());
    for e in &ex2.examples {
        if let Some(s) = before.get(&e.source) {
            assert_eq!(*s, e.split);
        }
    }
    assert_eq!(ex.n("train") + ex.n("val"), ex.examples.len());
}

/// Seed a temp home as the protocol says: 3 train schemas x 330, plus decoys.
fn seed_home(o: &str) {
    let mut all: Vec<(Value, bool)> = Vec::new();
    for si in data::TRAIN {
        all.extend(gen(si, 330, "s"));
    }
    let n = all.len();
    for k in 0..20 {
        let mut b = all[k].0.clone();
        b["evidence_hash"] = json!(format!("noev{k}"));
        all.push((b, false)); // 20 without evidence
    }
    for k in 0..5 {
        let mut b = all[100 + k].0.clone();
        b["question"] = json!(format!("{} with the secret code", b["question"].as_str().unwrap()));
        b["evidence_hash"] = json!(format!("sec{k}"));
        all.push((b, true)); // 5 with a secret word
    }
    for k in 0..5 {
        let mut b = all[200 + k].0.clone();
        b["evidence_hash"] = json!(format!("dup{k}"));
        all.push((b, true)); // 5 exact duplicates
    }
    assert!(n >= 990);
    add_events(o, &all, 0);
}

fn propose_approve(o: &str) -> String {
    let p = tool(o, "self_train_propose", json!({"corpus": "reasoner", "min_new": 500, "budget_minutes": 10, "threads": 2}));
    assert_eq!(p["proposed"], true, "{p}");
    assert_eq!(p["status"], "proposed", "{p}");
    p["action_id"].as_str().unwrap().to_string()
}

fn approve_run(o: &str, id: &str) -> Value {
    assert_eq!(tool(o, "self_action_approve", json!({"id": id, "by": "owner"}))["status"], "approved");
    tool(o, "self_action_run", json!({"id": id}))
}

fn show(o: &str) -> Vec<Value> {
    let l = tool(o, "self_model_list", json!({"corpus": "reasoner"}));
    for m in l["models"].as_array().unwrap() {
        eprintln!("L31 ROW {} {} current={} held c/w/r={}/{}/{} (base c={}) sixty c/w={}/{} s78 c/w={}/{} sha={} reason={}", m["name"], m["status"], m["current"], m["held_correct"], m["held_wrong"], m["held_refused"], m["base_held_correct"], m["sixty_correct"], m["sixty_wrong"], m["s78_correct"], m["s78_wrong"], m["sha256"].as_str().unwrap_or("").get(..12).unwrap_or(""), m["reason"]);
    }
    l["models"].as_array().unwrap().clone()
}

fn live_sha(o: &str) -> String {
    file_sha(&taskm_live(o)).unwrap()
}

fn taskm_live(o: &str) -> PathBuf {
    crate::taskm::store_path(o)
}

/// One real protocol run on a fresh home. Returns the home name and the outcome ("promoted" / "rejected").
fn real_protocol(o: &str, base: Option<Vec<usize>>, margin: Option<f64>) -> String {
    safety::test_support::init();
    rt::BASE_SCHEMAS.with(|b| *b.borrow_mut() = base);
    if let Some(m) = margin {
        std::fs::write(safety::owner_dir(o).join("selftrain_config"), format!("margin={m}\n")).unwrap();
    }
    seed_home(o);
    let view = crate::vpr::open_verified(o).unwrap();
    let ex = export(o, "reasoner", &view).unwrap();
    eprintln!("L31 export counts {}", ex.counts);
    assert!(ex.counts["kept"].as_u64().unwrap() >= 600, "{}", ex.counts);
    assert_eq!(ex.counts["dropped_unverified"], 20);
    assert_eq!(ex.counts["dropped_secret_or_personal"], 5);
    assert!(ex.counts["dropped_duplicate"].as_u64().unwrap() >= 5);
    // an unapproved train action never runs: no trainer call, no registry row, no model dir
    std::fs::write(safety::owner_dir(o).join("autonomy_policy.txt"), "[L2]\naction_train_model\n").unwrap();
    assert!(!crate::actions::auto_approves(o, "train_model"));
    let calls0 = TRAINER_CALLS.with(|c| c.get());
    let id = propose_approve_noapprove(o);
    let r = tool(o, "self_action_run", json!({"id": id}));
    assert!(r["error"].as_str().unwrap_or("").contains("only approved"), "{r}");
    assert_eq!(TRAINER_CALLS.with(|c| c.get()), calls0, "an unapproved train action reached the trainer");
    assert!(registry(o).unwrap().is_empty(), "an unapproved action left a registry row");
    assert!(!dir(o).join("models").exists());
    eprintln!("L31 unapproved run refused: {}", r["error"]);
    // approve and run the REAL trainer
    let t = Instant::now();
    let r = approve_run(o, &id);
    eprintln!("L31 real run wall {} s: {}", t.elapsed().as_secs(), r);
    assert_eq!(r["status"], "done", "{r}");
    let rows = show(o);
    assert_eq!(rows.len(), 2, "baseline + candidate");
    assert_eq!(rows[0]["status"], "promoted");
    assert_eq!(rows[0]["current"].as_bool(), Some(rows[1]["status"] == "rejected"));
    let status = rows[1]["status"].as_str().unwrap().to_string();
    let out = outcome_of(o, &id);
    assert_eq!(out.as_deref(), Some(if status == "promoted" { "won" } else { "lost" }));
    status
}

fn propose_approve_noapprove(o: &str) -> String {
    propose_approve(o)
}

#[test]
fn l31_real_run_promote_or_reject_then_rollback() {
    let o = "l31-real-a";
    let base_sha_expected;
    let status = real_protocol(o, None, None);
    let rows = show(o);
    base_sha_expected = rows[0]["sha256"].as_str().unwrap().to_string();
    assert_eq!(live_sha(o), if status == "promoted" { rows[1]["sha256"].as_str().unwrap() } else { base_sha_expected.as_str() }.to_string());
    eprintln!("L31 RUN A outcome: {status}");
    let rolled = if status == "promoted" {
        let rb = tool(o, "self_model_rollback", json!({"corpus": "reasoner", "reason": "l31 exit test"}));
        assert_eq!((rb["rolled_back"].as_str(), rb["restored"].as_str()), (Some("reasoner-002"), Some("reasoner-001")), "{rb}");
        assert_eq!(live_sha(o), base_sha_expected, "the live model file is the baseline again");
        let lock = kore_rows::read(&dir(o).join("model_lock.kore")).unwrap();
        assert_eq!(lock[0]["sha256"], base_sha_expected.as_str());
        show(o);
        true
    } else {
        false
    };
    eprintln!("L31 RUN A rollback demonstrated: {rolled}");
    if !rolled {
        // run B: a weaker baseline (stock on shop only) so the same real protocol has room to improve
        let b = "l31-real-b";
        let sb = real_protocol(b, Some(vec![0]), None);
        eprintln!("L31 RUN B outcome: {sb}");
        let rows = show(b);
        if sb == "promoted" {
            let base_sha = rows[0]["sha256"].as_str().unwrap().to_string();
            let rb = tool(b, "self_model_rollback", json!({"corpus": "reasoner", "reason": "l31 exit test"}));
            assert_eq!((rb["rolled_back"].as_str(), rb["restored"].as_str()), (Some("reasoner-002"), Some("reasoner-001")), "{rb}");
            assert_eq!(live_sha(b), base_sha);
            eprintln!("L31 RUN B rollback demonstrated: true");
        } else {
            eprintln!("L31 RUN B rollback demonstrated: false (both rejected; real rollback not claimed)");
        }
    }
    rt::BASE_SCHEMAS.with(|b| *b.borrow_mut() = None);
}

#[test]
fn l31_degraded_candidate_is_rejected_by_the_regression_guard() {
    safety::test_support::init();
    let o = "l31-degraded";
    seed_home(o);
    DEGRADE.with(|d| d.set(true));
    let id = propose_approve(o);
    let t = Instant::now();
    let r = approve_run(o, &id);
    DEGRADE.with(|d| d.set(false));
    eprintln!("L31 degraded run wall {} s: {}", t.elapsed().as_secs(), r);
    assert_eq!(r["status"], "done", "{r}");
    let rows = show(o);
    assert_eq!(rows[1]["status"], "rejected", "{r}");
    let why = rows[1]["reason"].as_str().unwrap();
    assert!(why.contains("regression guard"), "{why}");
    assert_eq!(outcome_of(o, &id).as_deref(), Some("lost"));
    assert!(!model_dir(o, "reasoner-002").exists());
    // the live model is still the baseline
    assert_eq!(live_sha(o), rows[0]["sha256"].as_str().unwrap());
}
