//! Exit tests pre-registered in docs/L3_2.md (temp data root, temp data only).

use super::pool;
use super::{Req, submit};
use crate::reasoner::{rows_equal, Reasoner, ReasonerProposer, World};
use crate::reasoner_exit_tests as ex;
use serde_json::Value;

fn run_rows(ctx: &kore_sql::KqlContext, sql: &str) -> Option<Vec<Vec<String>>> {
    kore_sql::execute(sql, ctx).ok().map(|b| crate::kore_query::block_to_rows(&b))
}

struct Set {
    qs: Vec<(String, String)>,
    ctx: kore_sql::KqlContext,
    schemas: Vec<crate::ask::TableSchema>,
    blocks: Vec<kore_core::DataBlock>,
}

/// S7 and S8 (frozen) as sets: (question, gold SQL).
fn s78() -> Vec<Set> {
    [6usize, 7].iter().map(|&i| {
        let l = crate::taskm::load_schema(i);
        Set { qs: l.qs.iter().map(|q| (q.text.clone(), q.sql.clone())).collect(), ctx: l.ctx, schemas: l.schemas, blocks: l.blocks }
    }).collect()
}

fn sixty() -> Set {
    let mut ctx = kore_sql::KqlContext::new();
    let (mut schemas, mut blocks) = (Vec::new(), Vec::new());
    for (n, body) in [("accounts", ex::accounts_csv()), ("transactions", ex::transactions_csv()), ("prices", ex::prices_csv())] {
        let b = crate::ask::csv_block(&body).unwrap();
        ctx.register(n, b.clone());
        schemas.push(crate::ask::schema_of(n, &b));
        blocks.push(b);
    }
    let qs = ex::QS.iter().filter(|(_, s)| *s != ex::R).map(|(q, s)| (q.to_string(), s.to_string())).collect();
    Set { qs, ctx, schemas, blocks }
}

/// The 60-set has refusals that are expected; count answers on the answerable questions and any answer on a refuse-question as wrong.
fn eval_sixty(r: &Reasoner) -> (usize, usize, usize) {
    let s = sixty();
    let world = World::new(&s.schemas, &s.blocks);
    let (mut ok, mut wrong, mut refused) = (0, 0, 0);
    for (q, exp) in ex::QS.iter() {
        match r.answer(q, &world) {
            Err(_) => refused += 1,
            Ok(o) => {
                let right = *exp != ex::R && run_rows(&s.ctx, &o.sql).zip(run_rows(&s.ctx, exp)).map_or(false, |(a, b)| rows_equal(&a, &b));
                if right { ok += 1 } else { wrong += 1 }
            }
        }
    }
    (ok, wrong, refused)
}

/// (correct, wrong, refused) over `sets`; with `only` = Some(set of questions) only those are counted.
fn eval(r: &Reasoner, sets: &[Set], only: Option<&std::collections::BTreeSet<String>>) -> (usize, usize, usize) {
    let (mut ok, mut wrong, mut refused) = (0, 0, 0);
    for s in sets {
        let world = World::new(&s.schemas, &s.blocks);
        for (q, gold) in &s.qs {
            if only.map_or(false, |o| !o.contains(q)) { continue; }
            match r.answer(q, &world) {
                Err(_) => refused += 1,
                Ok(o) => {
                    if run_rows(&s.ctx, &o.sql).zip(run_rows(&s.ctx, gold)).map_or(false, |(a, b)| rows_equal(&a, &b)) { ok += 1 } else { wrong += 1 }
                }
            }
        }
    }
    (ok, wrong, refused)
}

fn pool_files(owner: &str) -> Vec<(String, String)> {
    crate::safety::test_support::init();
    let dir = crate::safety::owner_dir(owner).join("pool_in");
    std::fs::create_dir_all(&dir).unwrap();
    pool::tables().into_iter().map(|(n, body)| {
        let p = dir.join(format!("{n}.csv"));
        std::fs::write(&p, body).unwrap();
        (n.to_string(), p.to_string_lossy().into_owned())
    }).collect()
}

fn pool_ctx() -> kore_sql::KqlContext {
    let mut c = kore_sql::KqlContext::new();
    for (n, body) in pool::tables() { c.register(n, crate::ask::csv_block(&body).unwrap()); }
    c
}

fn feed(owner: &str, n: usize) -> (usize, usize, usize, usize) {
    let files = pool_files(owner);
    let ctx = pool_ctx();
    let (mut applied, mut noop, mut pending, mut rejected) = (0, 0, 0, 0);
    for e in pool::examples(n) {
        let tables: Vec<(String, String)> = files.iter().filter(|f| f.0 == e.table).cloned().collect();
        let want = run_rows(&ctx, &e.sql).expect("gold pool SQL");
        let r = submit(&Req { owner, question: &e.question, tables: &tables, sql: &e.sql, expect: Some(want), confirmed: false, source: "pool" }).unwrap_or_else(|er| panic!("{}: {er}", e.question));
        match r["status"].as_str().unwrap() {
            "applied" => applied += 1,
            "noop" => noop += 1,
            "pending" => { pending += 1; eprintln!("L32_POOL_PENDING {} :: {}", e.question, r["reason"]); }
            _ => { rejected += 1; eprintln!("L32_POOL_REJECTED {} :: {}", e.question, r["reason"]); }
        }
    }
    (applied, noop, pending, rejected)
}

fn today() -> i64 { ex::today() }

#[test]
fn l32_exit_e1_e2_e3_heldout_rises_with_n() {
    crate::safety::test_support::init();
    let sets = s78();
    let base = Reasoner::new(today());
    let held: std::collections::BTreeSet<String> = sets.iter().flat_map(|s| {
        let w = World::new(&s.schemas, &s.blocks);
        s.qs.iter().filter(|(q, _)| base.answer(q, &w).is_err()).map(|(q, _)| q.clone()).collect::<Vec<_>>()
    }).collect();
    let total: usize = sets.iter().map(|s| s.qs.len()).sum();
    eprintln!("L32_HELDOUT size={} of {total} S7-S8 questions (refused with no aliases)", held.len());
    let mut results = Vec::new();
    for n in [0usize, 20, 50, 100] {
        let owner = format!("l32-n{n}");
        let (a, no, p, rj) = if n == 0 { (0, 0, 0, 0) } else { feed(&owner, n) };
        let r = ReasonerProposer::load(&owner, today()).r;
        let h = eval(&r, &sets, Some(&held));
        let s60 = eval_sixty(&r);
        let aliases = r.aliases.len();
        eprintln!("L32_SCORE N={n} heldout correct={} wrong={} refused={} | sixty correct={} wrong={} refused={} | pool applied={a} noop={no} pending={p} rejected={rj} aliases={aliases}", h.0, h.1, h.2, s60.0, s60.1, s60.2);
        results.push((n, h, s60));
    }
    let base60 = results[0].2;
    for w in results.windows(2) {
        assert!(w[1].1 .0 > w[0].1 .0, "E1: correct must rise: N={} {} -> N={} {}", w[0].0, w[0].1 .0, w[1].0, w[1].1 .0);
    }
    for (n, h, s60) in &results {
        assert_eq!(h.1, 0, "E2: wrong on held-out at N={n}");
        assert_eq!(s60.1, 0, "E3: 60-set wrong at N={n}");
        assert_eq!(s60.0, base60.0, "E3: 60-set correct changed at N={n}");
    }
}

fn tables_of(files: &[(String, String)], name: &str) -> Vec<(String, String)> {
    files.iter().filter(|f| f.0 == name).cloned().collect()
}

fn answers(owner: &str, q: &str, table: &str) -> bool {
    let files = pool_files(owner);
    let ctx_tables = tables_of(&files, table);
    let (_c, schemas, blocks) = crate::ask::load_tables(owner, &ctx_tables).unwrap();
    let r = ReasonerProposer::load(owner, today()).r;
    r.answer(q, &World::new(&schemas, &blocks)).is_ok()
}

#[test]
fn l32_exit_e4_wrong_proposal_and_unconfirmed_never_alias() {
    const O: &str = "l32-e4";
    let files = pool_files(O);
    let t = tables_of(&files, "bookings");
    let ctx = pool_ctx();
    let good = "SELECT country, SUM(revenue) FROM bookings GROUP BY country";
    // runs, but the result differs from the expectation (the expectation is for a different measure)
    let other = run_rows(&ctx, "SELECT country, SUM(nights) FROM bookings GROUP BY country").unwrap();
    let r = submit(&Req { owner: O, question: "total turnover by nation", tables: &t, sql: good, expect: Some(other), confirmed: false, source: "llm" }).unwrap();
    assert_eq!(r["status"], "rejected", "{r}");
    // does not execute
    let r = submit(&Req { owner: O, question: "total turnover by nation", tables: &t, sql: "SELECT nope FROM bookings", expect: None, confirmed: true, source: "owner" }).unwrap();
    assert_eq!(r["status"], "rejected", "{r}");
    assert!(ReasonerProposer::load(O, today()).r.aliases.is_empty());
    assert!(!answers(O, "total turnover by nation", "bookings"));
    // no expectation and no owner confirmation: pending, still no alias
    let r = submit(&Req { owner: O, question: "total turnover by nation", tables: &t, sql: good, expect: None, confirmed: false, source: "llm" }).unwrap();
    assert_eq!(r["status"], "pending", "{r}");
    assert!(ReasonerProposer::load(O, today()).r.aliases.is_empty());
    // the owner confirms the pending proposal: applied
    let id = r["id"].as_str().unwrap().to_string();
    let r = super::confirm_pending(O, &id).unwrap();
    assert_eq!(r["status"], "applied", "{r}");
    assert!(answers(O, "total turnover by nation", "bookings"));
}

#[test]
fn l32_exit_e5_e7_rollback_and_provenance() {
    const O: &str = "l32-e5";
    let files = pool_files(O);
    let t = tables_of(&files, "bookings");
    let ctx = pool_ctx();
    let q = "total turnover by nation";
    let sql = "SELECT country, SUM(revenue) FROM bookings GROUP BY country";
    let want = run_rows(&ctx, sql).unwrap();
    assert!(!answers(O, q, "bookings"));
    let apply = |source: &str| submit(&Req { owner: O, question: q, tables: &t, sql, expect: Some(want.clone()), confirmed: false, source }).unwrap();
    let r = apply("llm_x");
    assert_eq!(r["status"], "applied", "{r}");
    assert!(answers(O, q, "bookings"));
    // E7: rows cite evidence and source; stores are .kore
    let rows = super::list(O);
    assert!(rows.len() >= 2, "{rows:?}");
    for a in &rows {
        assert!(!a["evidence"].as_str().unwrap().is_empty() && a["source"] == "llm_x" && a["status"] == "active", "{a}");
    }
    let dir = crate::safety::owner_dir(O).join("aliaslearn");
    assert!(dir.join("aliases.kore").exists() && dir.join("pending.kore").exists() == false);
    // E5: disable every alias of the answer: refused again exactly as before
    for a in &rows { super::disable(O, a["id"].as_str().unwrap()).unwrap(); }
    assert!(!answers(O, q, "bookings"));
    assert!(super::list(O).iter().all(|a| a["status"] == "disabled"));
    // re-learning restores it, and revert_to(0) takes it away again
    assert_eq!(apply("llm_x")["status"], "applied");
    assert!(answers(O, q, "bookings"));
    super::revert_to(O, 0).unwrap();
    assert!(!answers(O, q, "bookings"));
    // revert_to(1) keeps version 1 and drops later ones
    assert_eq!(apply("llm_x")["status"], "applied");
    let v = super::list(O).iter().filter_map(|a| a["version"].as_i64()).max().unwrap();
    super::revert_to(O, v - 1).unwrap();
    assert!(!answers(O, q, "bookings"));
}

#[test]
fn l32_exit_e6_guard_ties_and_conflicts() {
    const O: &str = "l32-e6";
    crate::safety::test_support::init();
    let dir = crate::safety::owner_dir(O).join("tie_in");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("t.csv");
    std::fs::write(&p, "room,rate_a,rate_b\nx,1,10\ny,2,20\nx,3,30\n").unwrap();
    let t = vec![("t".to_string(), p.to_string_lossy().into_owned())];
    let mut c = kore_sql::KqlContext::new();
    c.register("t", crate::ask::csv_block("room,rate_a,rate_b\nx,1,10\ny,2,20\nx,3,30\n").unwrap());
    // "rate" ties between rate_a and rate_b: an alias would just pick a side, so it is refused and queued
    let sql = "SELECT room, SUM(rate_a) FROM t GROUP BY room";
    let r = submit(&Req { owner: O, question: "total rate by room", tables: &t, sql, expect: run_rows(&c, sql), confirmed: false, source: "llm" }).unwrap();
    assert_eq!(r["status"], "pending", "{r}");
    assert!(r["reason"].as_str().unwrap().contains("ambiguous"), "{r}");
    assert!(ReasonerProposer::load(O, today()).r.aliases.is_empty());
    // conflict with an active alias
    const P: &str = "l32-e6b";
    let files = pool_files(P);
    let ctx = pool_ctx();
    let a = "SELECT country, SUM(revenue) FROM bookings GROUP BY country";
    let r = submit(&Req { owner: P, question: "total turnover by nation", tables: &tables_of(&files, "bookings"), sql: a, expect: run_rows(&ctx, a), confirmed: false, source: "llm" }).unwrap();
    assert_eq!(r["status"], "applied", "{r}");
    let b = "SELECT cover, SUM(premium) FROM policy_book GROUP BY cover";
    let r = submit(&Req { owner: P, question: "total turnover by cover", tables: &tables_of(&files, "policy_book"), sql: b, expect: run_rows(&ctx, b), confirmed: false, source: "llm" }).unwrap();
    assert_eq!(r["status"], "pending", "{r}");
    assert!(r["reason"].as_str().unwrap().contains("already has the active alias"), "{r}");
}

#[test]
fn l32_owner_learn_records_provenance() {
    const O: &str = "l32-owner";
    let files = pool_files(O);
    let t = tables_of(&files, "bookings");
    let l = crate::reasoner::learn(O, "total takings by origin", &t, "SELECT country, SUM(revenue) FROM bookings GROUP BY country", today()).unwrap();
    assert_eq!(l["learned"], true, "{l}");
    let rows = super::list(O);
    assert!(rows.len() >= 2 && rows.iter().all(|a| a["source"] == "owner" && !a["evidence"].as_str().unwrap().is_empty()), "{rows:?}");
    let _: &Value = &rows[0];
    for a in &rows { super::disable(O, a["id"].as_str().unwrap()).unwrap(); }
    assert!(ReasonerProposer::load(O, today()).r.aliases.is_empty());
}
