//! Exit tests pre-registered in docs/L3_5_L3_6.md (L3.6). Temp owner homes only.

use super::*;
use crate::aliaslearn::{self, pool};
use crate::learn::{derive, evolve, Params};
use std::path::PathBuf;

fn owner(tag: &str) -> String {
    safety::test_support::init();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let o = format!("l36-{tag}-{nanos}");
    std::fs::create_dir_all(safety::owner_dir(&o)).unwrap();
    o
}

fn call(o: &str, a: Value) -> Result<Value, String> {
    let r = handle("self_rollback", &a, o).unwrap();
    let t = r["content"][0]["text"].as_str().unwrap().to_string();
    let v: Value = serde_json::from_str(&t).unwrap_or_else(|_| json!({"error": t}));
    if r["isError"] == json!(true) || v.get("error").is_some() { Err(t) } else { Ok(v) }
}

/// The audit event of the last rollback of `kind`: (before, after).
fn audit(o: &str, kind: &str, r: &Value) -> (String, String) {
    let ev = crate::actions::open_events(o).unwrap();
    let e = ev.get(r["event_id"].as_str().unwrap()).expect("audit event exists");
    assert_eq!(e.source, SOURCE);
    assert!(e.tags.contains(&format!("rollback_kind:{kind}")));
    let js: Value = serde_json::from_str(&e.text).unwrap();
    (js["before"].as_str().unwrap().into(), js["after"].as_str().unwrap().into())
}

#[test]
fn l36_config_change_then_rollback_is_byte_exact() {
    let o = owner("config");
    let f = safety::owner_dir(&o).join(config::FILE);
    assert!(config::set(&o, "auto_approve_per_hour", "9999").is_err());
    assert!(config::set(&o, "no_such_key", "1").is_err());
    assert!(config::set(&o, "llm_trust_min", "2").is_err());
    config::set(&o, "auto_approve_per_hour", "10").unwrap();
    let bytes1 = std::fs::read(&f).unwrap();
    let h1 = state_hash(&o, "config", "").unwrap();
    config::set(&o, "auto_approve_per_hour", "20").unwrap();
    config::set(&o, "llm_trust_min", "0.5").unwrap();
    assert_ne!(state_hash(&o, "config", "").unwrap(), h1);
    // restore a named version (the state after the first change)
    let r = call(&o, json!({"kind": "config", "version": 1})).unwrap();
    assert_eq!(std::fs::read(&f).unwrap(), bytes1);
    assert_eq!(audit(&o, "config", &r).1, h1);
    assert_eq!(config::get(&o, "auto_approve_per_hour").as_deref(), Some("10"));
    // undo the last change (here: the restore itself), then back to the initial state
    let r = call(&o, json!({"kind": "config"})).unwrap();
    assert_ne!(audit(&o, "config", &r).1, h1);
    let r = call(&o, json!({"kind": "config", "version": 0})).unwrap();
    assert!(!f.exists(), "version 0 had no file");
    assert_eq!(audit(&o, "config", &r).1, vl::sha256_hex(&[b""]));
    assert!(call(&o, json!({"kind": "config", "version": 99})).is_err());
}

#[test]
fn l36_rule_promotion_then_rollback_restores_the_rule_set() {
    let o = owner("rule");
    let (a, b, c) = (Params { habit_min_n: 5, ..Params::default() }, Params { habit_min_n: 6, ..Params::default() }, Params { habit_min_n: 7, ..Params::default() });
    let promote = |p: &Params| -> u64 {
        let _g = LOG_LOCK.lock().unwrap_or_else(|x| x.into_inner());
        let mut log = crate::log_tools::open(&o).unwrap();
        let events = crate::learn::learnable(&log.open_latest().rows());
        let base = evolve::evolve(&events, &Params::default(), &[], &evolve::EvolveCfg::default());
        let d = evolve::Decision { verdict: evolve::Verdict::Promoted, candidate: Some(p.clone()), reason: "test".into(), ..base };
        evolve::record(&mut log, &d, &events).unwrap().expect("recorded").version
    };
    {
        let _g = LOG_LOCK.lock().unwrap_or_else(|x| x.into_inner());
        let mut log = crate::log_tools::open(&o).unwrap();
        let (events, _) = crate::synth::generate(&crate::synth::default_config(3, 0.1));
        log.append_events(&events).unwrap();
    }
    let va = promote(&a);
    let ha = state_hash(&o, "rule", "").unwrap();
    promote(&b);
    let hb = state_hash(&o, "rule", "").unwrap();
    assert_ne!(ha, hb);
    // default: the previous rule set
    let r = call(&o, json!({"kind": "rule"})).unwrap();
    assert_eq!(audit(&o, "rule", &r), (hb.clone(), ha.clone()));
    assert_eq!(state_hash(&o, "rule", "").unwrap(), ha);
    // by version: promote another set, restore the one current at `va`
    promote(&c);
    assert_ne!(state_hash(&o, "rule", "").unwrap(), ha);
    let r = call(&o, json!({"kind": "rule", "version": va as i64})).unwrap();
    assert_eq!(audit(&o, "rule", &r).1, ha);
    let log = crate::log_tools::open(&o).unwrap();
    assert_eq!(derive::current_params(&log).0, a);
    // nothing to restore at a version before any promotion
    assert!(call(&o, json!({"kind": "rule", "version": 0})).is_err());
}

#[test]
fn l36_alias_apply_then_rollback_restores_the_reasoner_file() {
    let o = owner("alias");
    let dir = safety::owner_dir(&o).join("pool_in");
    std::fs::create_dir_all(&dir).unwrap();
    let files: Vec<(String, String)> = pool::tables().into_iter().map(|(n, body)| {
        let p = dir.join(format!("{n}.csv"));
        std::fs::write(&p, body).unwrap();
        (n.to_string(), p.to_string_lossy().into_owned())
    }).collect();
    let mut ctx = kore_sql::KqlContext::new();
    for (n, body) in pool::tables() {
        ctx.register(n, crate::ask::csv_block(&body).unwrap());
    }
    let before = state_hash(&o, "alias", "").unwrap();
    assert!(call(&o, json!({"kind": "alias", "version": 0})).is_err(), "nothing to roll back yet");
    let mut applied = 0;
    for ex in pool::examples(60) {
        let want = kore_sql::execute(&ex.sql, &ctx).ok().map(|b| crate::kore_query::block_to_rows(&b)).unwrap();
        let t: Vec<(String, String)> = files.iter().filter(|f| f.0 == ex.table).cloned().collect();
        let r = aliaslearn::submit(&aliaslearn::Req { owner: &o, question: &ex.question, tables: &t, sql: &ex.sql, expect: Some(want), confirmed: false, source: "pool" }).unwrap();
        if r["status"] == "applied" {
            applied += 1;
            if applied == 2 { break; }
        }
    }
    assert!(applied >= 1, "at least one alias must be applied");
    let promoted = state_hash(&o, "alias", "").unwrap();
    assert_ne!(promoted, before);
    // one alias by id first (when there are two), then everything by version
    if applied == 2 {
        let id = aliaslearn::list(&o).iter().find(|r| r["status"] == "active").unwrap()["id"].as_str().unwrap().to_string();
        let r = call(&o, json!({"kind": "alias", "id": id})).unwrap();
        assert_eq!(audit(&o, "alias", &r).0, promoted);
    }
    let r = call(&o, json!({"kind": "alias", "version": 0})).unwrap();
    assert_eq!(audit(&o, "alias", &r).1, before);
    assert_eq!(state_hash(&o, "alias", "").unwrap(), before);
    assert!(aliaslearn::list(&o).iter().all(|r| r["status"] != "active"));
}

#[test]
fn l36_model_promotion_then_rollback_restores_the_model_file() {
    let o = owner("model");
    let sd = crate::selftrain::dir(&o);
    let mk = |name: &str, body: &[u8]| -> PathBuf {
        let d = sd.join("models").join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(crate::selftrain::reasoner_train::MODEL_FILE), body).unwrap();
        d
    };
    let (da, db) = (mk("reasoner-001", b"model A bytes"), mk("reasoner-002", b"model B bytes"));
    let hsh = |d: &PathBuf| vl::sha256_hex(&[&std::fs::read(d.join(crate::selftrain::reasoner_train::MODEL_FILE)).unwrap()]);
    let row = |seq: i64, name: &str, d: &PathBuf| json!({"corpus": "reasoner", "seq": seq, "status": "promoted", "name": name, "path": d.display().to_string(), "sha256": hsh(d), "size": 13, "evidence": ""});
    crate::kore_rows::write(&sd.join("model_registry.kore"), &[row(1, "reasoner-001", &da), row(2, "reasoner-002", &db)]).unwrap();
    // the live file is model A; promoting B installs it
    crate::selftrain::reasoner_train::install(&o, &da.join(crate::selftrain::reasoner_train::MODEL_FILE)).unwrap();
    let before = state_hash(&o, "model", "").unwrap();
    crate::selftrain::reasoner_train::install(&o, &db.join(crate::selftrain::reasoner_train::MODEL_FILE)).unwrap();
    assert_ne!(state_hash(&o, "model", "").unwrap(), before);
    let live = crate::taskm::store_path(&o);
    let r = call(&o, json!({"kind": "model", "id": "reasoner"})).unwrap();
    assert_eq!(std::fs::read(&live).unwrap(), b"model A bytes");
    assert_eq!(audit(&o, "model", &r), (hsh(&db), before));
    // no earlier promoted model: refused, state unchanged
    let h = state_hash(&o, "model", "").unwrap();
    assert!(call(&o, json!({"kind": "model", "id": "reasoner"})).is_err());
    assert_eq!(state_hash(&o, "model", "").unwrap(), h);
    assert!(call(&o, json!({"kind": "model"})).is_err(), "model needs the corpus");
}

#[test]
fn l36_unknown_kind_is_refused() {
    let o = owner("kind");
    assert!(call(&o, json!({"kind": "weights"})).is_err());
    assert!(call(&o, json!({})).is_err());
    assert!(call(&o, json!({"kind": "config"})).is_err(), "no history: nothing to roll back");
}
