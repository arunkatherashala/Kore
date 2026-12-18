//! Unit tests and the (ignored) phase-1 runners of docs/EXPERTS_V3.md.
//!   cargo test --release -p kore-self experts_build_corpus -- --ignored   (writes EXPERTS_DIR/pairs.tsv + tables)
//!   cargo test --release -p kore-self experts_eval -- --ignored           (needs the expert GGUF)

use super::*;
use crate::reasoner::{rows_equal, Reasoner, World};
use crate::reasoner_exit_tests as ex;
use crate::taskm::{self, data, run_rows};
use std::fmt::Write as _;
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(std::env::var("EXPERTS_DIR").unwrap_or_else(|_| "C:/Users/skathera/kw/target-brain-experts/experts".into()))
}

fn canon(rows: &[Vec<String>]) -> String {
    let mut v: Vec<String> = rows.iter().map(|r| r.iter().map(|c| match c.parse::<f64>() { Ok(f) if f.is_finite() => format!("{f:.3}"), _ => c.clone() }).collect::<Vec<_>>().join("|")).collect();
    v.sort();
    v.join(";")
}

#[test]
fn experts_rewrites_follow_the_dialect_rules() {
    let q = "SELECT SUM(price) FROM orders WHERE order_date >= '2025-01-01' AND order_date <= '2025-12-31'";
    assert_eq!(rewrite(q, "kore"), q);
    assert!(rewrite(q, "duckdb").contains(">= DATE '2025-01-01'"));
    assert!(rewrite(q, "postgres").contains("'2025-01-01'::date"));
    assert_eq!(rewrite(q, "spark"), "SELECT SUM(`price`) FROM `orders` WHERE `order_date` >= to_date('2025-01-01') AND `order_date` <= to_date('2025-12-31')");
    assert!(rewrite(q, "snowflake").contains("'2025-12-31'::DATE"));
    let top = "SELECT city, SUM(price) AS s FROM orders GROUP BY city ORDER BY s DESC, city LIMIT 3";
    assert_eq!(rewrite(top, "tsql"), "SELECT TOP 3 [city], SUM([price]) AS [s] FROM [orders] GROUP BY [city] ORDER BY [s] DESC, [city]");
    let lat = "SELECT t.product, t.price, t.order_date FROM orders t JOIN (SELECT product AS a, MAX(order_date) AS dd FROM orders GROUP BY product) x ON t.product = x.a AND t.order_date = x.dd";
    assert_eq!(rewrite(lat, "snowflake"), "SELECT product, price, order_date FROM orders QUALIFY RANK() OVER (PARTITION BY product ORDER BY order_date DESC) = 1");
    assert!(rewrite(lat, "spark").contains("RANK() OVER (PARTITION BY `product`"));
    assert_eq!(rewrite(lat, "postgres"), lat);
    assert_eq!(rewrite("SELECT COUNT(*) FROM orders WHERE status = 'shipped'", "tsql"), "SELECT COUNT(*) FROM [orders] WHERE [status] = 'shipped'");
}

#[test]
fn experts_vote_needs_a_clear_majority() {
    let a = Some(vec![vec!["1".to_string()]]);
    let b = Some(vec![vec!["2".to_string()]]);
    assert_eq!(vote(&[a.clone(), b.clone(), a.clone(), None], 2), Some(0));
    assert_eq!(vote(&[a.clone(), b.clone()], 1), None); // tie
    assert_eq!(vote(&[None, b.clone(), a.clone(), b.clone()], 3), None); // too few votes
    assert_eq!(vote(&[None, None], 1), None);
}

#[test]
fn experts_extra_schemas_are_valid_and_avoid_test_names() {
    let xs = extra_schemas(48, 0xE5_0001);
    for s in &xs {
        for n in [s.fact, s.dim, s.id, s.key, s.date, s.m1, s.m2, s.cat1.0, s.cat2.0, s.cat3.0, s.cat4.0] {
            assert!(!TEST_NAMES.contains(&n), "{n}");
        }
    }
    for s in xs.iter().take(6) {
        let (ctx, _, _) = s.load();
        for q in data::questions_from(s, 99, 7, 24) {
            let rows = run_rows(&ctx, &q.sql).unwrap_or_else(|| panic!("{}: {}", s.fact, q.sql));
            assert!(!rows.is_empty(), "{}", q.sql);
        }
    }
}

#[test]
fn experts_router_separates_sql_from_other_requests() {
    let mut d = Vec::new();
    for (i, q) in data::questions(0).iter().enumerate() { d.push((q.text.clone(), 1, if i % 2 == 0 { 0 } else { 4 })); }
    for i in 0..60 { d.push((format!("write a rust function number {i} that parses a file"), 0, 0)); }
    for i in 0..60 { d.push((format!("explain what the brain did on day {i}"), 0, 0)); }
    for e in d.iter_mut().filter(|e| e.2 == 4) { e.0 = format!("in snowflake {}", e.0); }
    let mut r = Router::fit(&d, 5, 1);
    assert_eq!(r.route("write a rust function that sorts a list").0, 0);
    assert_eq!(r.route("total price by city").0, 1);
    assert_eq!(r.route("in snowflake total price by city").1, 4);
}

// ─── phase-1 runners (ignored: long, write outside git) ─────────────────────

/// amendment 1 (docs/EXPERTS_V3.md): many small generated schemas so names must be copied from the prompt
const N_EXTRA: usize = 1200;
const Q_EXTRA: usize = 25;

/// (split, schema id, schema, questions)
fn corpus_sets() -> Vec<(&'static str, String, &'static Schema, Vec<data::Q>)> {
    let extra: &'static [Schema] = Box::leak(extra_schemas(N_EXTRA, 0xE5_0001).into_boxed_slice());
    let mut v = Vec::new();
    for &si in &data::TRAIN {
        let s = &data::SCHEMAS[si];
        v.push(("train", s.name.to_string(), s, data::questions_from(s, si, 0xE500_0000 + si as u64, 600)));
    }
    for (i, s) in extra.iter().enumerate() {
        v.push(("train", s.name.to_string(), s, data::questions_from(s, 100 + i, 0xE501_0000 + i as u64, Q_EXTRA)));
    }
    for &si in &data::DEV { v.push(("dev", data::SCHEMAS[si].name.to_string(), &data::SCHEMAS[si], data::questions(si))); }
    for &si in &data::TEST { v.push(("test", data::SCHEMAS[si].name.to_string(), &data::SCHEMAS[si], data::questions(si))); }
    v
}

#[test]
#[ignore]
fn experts_build_corpus() {
    let d = dir();
    std::fs::create_dir_all(d.join("tables")).unwrap();
    let mut pairs = String::new();
    let (mut n_q, mut n_skip) = (0, 0);
    for (split, sid, s, qs) in corpus_sets() {
        let td = d.join("tables").join(&sid);
        std::fs::create_dir_all(&td).unwrap();
        std::fs::write(td.join(format!("{}.csv", s.fact)), s.fact_csv()).unwrap();
        std::fs::write(td.join(format!("{}.csv", s.dim)), s.dim_csv()).unwrap();
        let (ctx, _, _) = s.load();
        for (qi, q) in qs.iter().enumerate() {
            let Some(rows) = run_rows(&ctx, &q.sql).filter(|r| !r.is_empty()) else { n_skip += 1; continue };
            n_q += 1;
            let c = canon(&rows);
            for dl in DIALECTS {
                writeln!(pairs, "{split}\t{sid}\t{qi}\t{dl}\t{}\t{}\t{c}", prompt(dl, s, &q.text), rewrite(&q.sql, dl)).unwrap();
            }
        }
    }
    std::fs::write(d.join("pairs.tsv"), pairs).unwrap();
    eprintln!("EXPERTS corpus: questions={n_q} skipped(gold empty/failed)={n_skip} pairs={}", n_q * DIALECTS.len());
}

fn bootstrap(a: &[u8], b: &[u8]) -> (f64, f64, f64) {
    let n = a.len();
    let d: Vec<f64> = (0..n).map(|i| f64::from(u8::from(b[i] == 1)) - f64::from(u8::from(a[i] == 1))).collect();
    let mean = d.iter().sum::<f64>() / n as f64 * 100.0;
    let mut r = Rng::new(20261216);
    let mut ms: Vec<f64> = (0..2000).map(|_| (0..n).map(|_| d[r.below(n)]).sum::<f64>() / n as f64 * 100.0).collect();
    ms.sort_by(|x, y| x.total_cmp(y));
    (mean, ms[49], ms[1949])
}

fn cnt(v: &[u8]) -> (usize, usize, usize) {
    (v.iter().filter(|x| **x == 1).count(), v.iter().filter(|x| **x == 2).count(), v.iter().filter(|x| **x == 0).count())
}

/// per question: candidate results and whether each equals gold
struct Cand { res: Vec<Option<Vec<Vec<String>>>>, ok: Vec<bool> }

fn outcome(c: &Cand, v: usize) -> u8 {
    match vote(&c.res, v) { None => 0, Some(i) => if c.ok[i] { 1 } else { 2 } }
}

const PHRASES: [&[&str]; 6] = [&["", "", "", "in kore", "kore sql"], &["using duckdb", "duckdb query", "in duckdb"], &["in postgres", "postgresql query", "for postgres"],
    &["spark sql", "in spark", "pyspark sql"], &["in snowflake", "snowflake sql", "for snowflake"], &["t-sql", "in sql server", "for mssql"]];
const OTHER: [&str; 12] = ["write a rust function that {}", "fix the python script that {}", "explain how the java class {} works", "what does the word {} mean",
    "translate {} to telugu", "summarize the notes about {}", "remind me about {} tomorrow", "how do I install {} on windows",
    "refactor the code that {}", "tell me a story about {}", "why did the build fail on {}", "plan my day around {}"];
const FILL: [&str; 10] = ["parsing csv files", "the brain loop", "memory recall", "a broken test", "the gguf reader", "sorting numbers", "the daily log",
    "network retries", "my garden", "the weekend"];

fn router_data(r: &mut Rng, qs: &[String], other_tmpl: &[&str], fill: &[&str], docs: &[String]) -> Vec<(String, usize, usize)> {
    let mut d = Vec::new();
    for q in qs {
        let di = r.below(6);
        let ph = PHRASES[di][r.below(PHRASES[di].len())];
        let t = if ph.is_empty() { q.clone() } else if r.below(2) == 0 { format!("{ph}: {q}") } else { format!("{q} {ph}") };
        d.push((t, 1, di));
    }
    for t in other_tmpl { for f in fill { d.push((t.replace("{}", f), 0, 0)); } }
    for l in docs { d.push((l.clone(), 0, 0)); }
    d
}

fn doc_lines(test: bool) -> Vec<String> {
    let mut files: Vec<_> = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../docs")).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().map_or(false, |e| e == "md")).collect();
    files.sort();
    let mut out = Vec::new();
    for (i, f) in files.iter().enumerate() {
        if (i % 5 == 0) != test { continue; }
        for l in std::fs::read_to_string(f).unwrap_or_default().lines() {
            let n = l.split_whitespace().count();
            if l.chars().next().map_or(false, |c| c.is_alphabetic()) && (4..=30).contains(&n) { out.push(l.to_string()); }
        }
    }
    out
}

#[test]
#[ignore]
fn experts_eval() {
    let d = dir();
    let gguf = std::env::var("EXPERT_GGUF").unwrap_or_else(|_| "C:/Users/skathera/kw/models/expert-sql.gguf".into());
    let (m, tok) = kore_tinylm::gguf::import_llama(std::path::Path::new(&gguf)).expect("expert gguf");
    let mut rep = String::new();
    // expert candidates on dev + test
    let mut cands: Vec<(usize, Vec<Cand>)> = Vec::new();
    let mut samples = String::new();
    for &si in data::DEV.iter().chain(data::TEST.iter()) {
        let l = taskm::load_schema(si);
        let mut v = Vec::new();
        for (qi, q) in l.qs.iter().enumerate() {
            let p = tok.encode(&prompt("kore", &data::SCHEMAS[si], &q.text));
            let outs = m.sample_k(&p, 10, 96, kore_tinylm::bpe::EOS_ID, 0.8, 1000 * si as u64 + qi as u64);
            let gold = run_rows(&l.ctx, &q.sql).expect("gold");
            let mut c = Cand { res: vec![], ok: vec![] };
            for (k, o) in outs.iter().enumerate() {
                let sql = tok.decode(o).trim().to_string();
                let r = run_rows(&l.ctx, &sql);
                c.ok.push(r.as_ref().map_or(false, |r| rows_equal(r, &gold)));
                if k == 0 { writeln!(samples, "{si}\t{qi}\t{}\t{}\t{sql}", c.ok[0], q.text).unwrap(); }
                c.res.push(r);
            }
            v.push(c);
        }
        cands.push((si, v));
    }
    std::fs::write(d.join("greedy_samples.tsv"), samples).unwrap();
    let dev: Vec<&Cand> = cands.iter().filter(|(si, _)| data::DEV.contains(si)).flat_map(|(_, v)| v.iter()).collect();
    let test: Vec<&Cand> = cands.iter().filter(|(si, _)| data::TEST.contains(si)).flat_map(|(_, v)| v.iter()).collect();
    let p1 = |s: &[&Cand]| s.iter().filter(|c| c.ok[0]).count();
    let p10 = |s: &[&Cand]| s.iter().filter(|c| c.ok.iter().any(|x| *x)).count();
    let runs = |s: &[&Cand]| s.iter().map(|c| c.res.iter().filter(|r| r.is_some()).count()).sum::<usize>();
    writeln!(rep, "dev n={} pass@1={} pass@10={} runnable_cands={}", dev.len(), p1(&dev), p10(&dev), runs(&dev)).unwrap();
    writeln!(rep, "test n={} pass@1={} pass@10={} runnable_cands={}", test.len(), p1(&test), p10(&test), runs(&test)).unwrap();
    // V on dev only
    let mut vsel = 11;
    for v in 1..=10 {
        let o: Vec<u8> = dev.iter().map(|c| outcome(c, v)).collect();
        let (c, w, _) = cnt(&o);
        writeln!(rep, "dev V={v}: correct={c} wrong={w}").unwrap();
        if vsel == 11 && w * 100 <= dev.len() { vsel = v; }
    }
    let ex_out: Vec<u8> = test.iter().map(|c| if vsel > 10 { 0 } else { outcome(c, vsel) }).collect();
    let (ec, ew, er) = cnt(&ex_out);
    writeln!(rep, "V={vsel} expert+verify test: correct={ec} wrong={ew} refused={er}").unwrap();
    // baselines on the same test questions
    let today = ex::today();
    let r = Reasoner::new(today);
    let mut models = taskm::train(today);
    let (mut rule, mut tm) = (Vec::new(), Vec::new());
    for &si in &data::TEST {
        let l = taskm::load_schema(si);
        let world = World::new(&l.schemas, &l.blocks);
        for q in &l.qs {
            let gold = run_rows(&l.ctx, &q.sql).unwrap();
            let j = |got: Result<crate::reasoner::Out, crate::reasoner::Refuse>| -> u8 {
                match got { Err(_) => 0, Ok(o) => if run_rows(&l.ctx, &o.sql).map_or(false, |a| rows_equal(&a, &gold)) { 1 } else { 2 } }
            };
            rule.push(j(r.answer(&q.text, &world)));
            tm.push(j(models.answer(&r, &q.text, &world)));
        }
    }
    let fb: Vec<u8> = tm.iter().zip(&ex_out).map(|(a, e)| if *a == 0 { *e } else { *a }).collect();
    let fb_rule: Vec<u8> = rule.iter().zip(&ex_out).map(|(a, e)| if *a == 0 { *e } else { *a }).collect();
    for (name, v) in [("reasoner_rule", &rule), ("reasoner+taskm", &tm), ("expert+verify", &ex_out), ("rule+expert_fallback", &fb_rule), ("reasoner+taskm+expert_fallback", &fb)] {
        let (c, w, rf) = cnt(v);
        writeln!(rep, "TABLE {name}: correct={c} wrong={w} refused={rf}").unwrap();
    }
    let added_wrong = tm.iter().zip(&fb).filter(|(a, b)| **a == 0 && **b == 2).count();
    let (mean, lo, hi) = bootstrap(&tm, &fb);
    let win = lo > 0.0 && added_wrong * 100 <= test.len();
    writeln!(rep, "fallback vs reasoner+taskm: diff={mean:.1}pp CI95=[{lo:.1}, {hi:.1}] expert_added_wrong={added_wrong} WIN={win}").unwrap();
    // router
    let mut rr = Rng::new(0xE5_0777);
    let train_q: Vec<String> = corpus_sets().into_iter().filter(|s| s.0 == "train").flat_map(|s| s.3.into_iter().step_by(20).map(|q| q.text)).collect();
    let test_q: Vec<String> = cands.iter().flat_map(|(si, _)| data::questions(*si).into_iter().map(|q| q.text)).collect();
    let tr = router_data(&mut rr, &train_q, &OTHER[..8], &FILL[..6], &doc_lines(false));
    let te = router_data(&mut rr, &test_q, &OTHER[8..], &FILL[6..], &doc_lines(true));
    let mut router = Router::fit(&tr, 5, 3);
    let (mut eok, mut dok, mut nsql) = (0, 0, 0);
    for (t, e, dl) in &te {
        let (pe, pd) = router.route(t);
        eok += usize::from(pe == *e);
        if *e == 1 { nsql += 1; dok += usize::from(pd == *dl); }
    }
    writeln!(rep, "router: train={} test={} expert_acc={:.4} dialect_acc={:.4} (sql test n={nsql})", tr.len(), te.len(), eok as f64 / te.len() as f64, dok as f64 / nsql.max(1) as f64).unwrap();
    std::fs::write(d.join("results.txt"), &rep).unwrap();
    eprintln!("{rep}");
}
