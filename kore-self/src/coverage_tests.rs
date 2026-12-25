//! Coverage round 4 (docs/COVERAGE_R4.md): refusal analysis and before/after measurements.

use crate::reasoner::{raw_tokens, Ln, Reasoner, Refuse, World};
use crate::reasoner_exit_tests as ex;
use crate::taskm::{self, data, Guard};
use std::collections::{BTreeMap, BTreeSet};

/// The round-2 guard chosen on dev (docs/TASK_MODELS_R2.md).
const G2: Guard = Guard { e_min: 0.5, m_oov: 0.8, rel: 0.7 };

/// Class of a question word from its gold link: what kind of knowledge links it.
fn word_class(s: &data::Schema, w: &str, l: &Ln) -> &'static str {
    match l {
        Ln::Kw(_) => "keyword",
        Ln::Ignore => "filler",
        Ln::Table(_) | Ln::Val(..) => "exact",
        Ln::Col(_, c) => {
            let syn = s.syn.iter().find(|x| x.0 == c).map(|x| x.1).unwrap_or(&[]);
            if w == c || w == s.key_word { "exact" }
            else if syn.contains(&w) { "synonym" }
            else if data::is_key_trap(w) { "key-synonym" }
            else if taskm::lev(w, c) <= syn.iter().map(|x| taskm::lev(w, x)).min().unwrap_or(99) { "typo" }
            else { "typo-of-synonym" }
        }
    }
}

/// Refusals of the current system per class of the words the rules cannot link (aggregates only for S7-S8).
#[test]
#[ignore]
fn coverage_refusal_analysis() {
    let r = Reasoner::new(ex::today());
    let pre = taskm::pre_r2();
    let mut m = taskm::train_r2(ex::today(), G2, &pre);
    for (name, ids) in [("dev S4-S6", vec![3usize, 4, 5]), ("frozen S7-S8", vec![6, 7])] {
        let (mut by_class, mut by_reason): (BTreeMap<String, usize>, BTreeMap<String, usize>) = Default::default();
        let mut n = 0;
        for si in ids {
            let l = taskm::load_schema(si);
            let world = World::new(&l.schemas, &l.blocks);
            for q in &l.qs {
                let Err(e) = m.answer(&r, &q.text, &world) else { continue };
                n += 1;
                let mut hard: BTreeSet<&str> = BTreeSet::new();
                for w in raw_tokens(&q.text) {
                    if let Some((_, g)) = q.links.iter().find(|x| x.0 == w) {
                        if r.link(&w, &world, &BTreeMap::new(), &mut Vec::new()).is_empty() || matches!(g, Ln::Kw(_)) {
                            let c = word_class(&data::SCHEMAS[si], &w, g);
                            if c != "exact" { hard.insert(c); }
                        }
                    }
                }
                *by_class.entry(hard.iter().cloned().collect::<Vec<_>>().join("+")).or_default() += 1;
                let msg = e.msg();
                let kind = match &e {
                    Refuse::Unknown(_) => "unknown word",
                    Refuse::Tie(..) => "tie",
                    _ if msg.contains("ambiguous") => "model margin",
                    _ if msg.contains("weak evidence") => "oov guard",
                    _ if msg.contains("ties between columns") => "column tie guard",
                    _ if msg.contains("p(correct)") => "calibrator",
                    _ if msg.contains("one-letter") => "weak fuzzy",
                    _ => "grammar",
                };
                *by_reason.entry(kind.to_string()).or_default() += 1;
                if si < 6 { println!("COVA {} | {} | {msg}", data::SCHEMAS[si].name, q.text); }
            }
        }
        println!("COV {name} refused={n}\nCOV  class {by_class:?}\nCOV  reason {by_reason:?}");
    }
}

// ─── before / after ──────────────────────────────────────────────────────────

const OUT: &str = "COV_OUT"; // folder for the tables, gold and answers scored by DuckDB (scripts/coverage_score.py)

fn cov(on: bool) -> Reasoner {
    let mut r = Reasoner::new(ex::today());
    r.cov = on;
    r
}

type Tables = Vec<(String, String)>;

/// Before / after answers on (question, gold SQL or REFUSE); written for DuckDB and scored here with our engine.
fn run_set(name: &str, schema: &str, tables: Tables, qs: &[(String, String)], m: &mut taskm::Models, show: bool) -> [(usize, usize, usize); 2] {
    let mut ctx = kore_sql::KqlContext::new();
    let (mut schemas, mut blocks) = (Vec::new(), Vec::new());
    for (n, body) in &tables {
        let b = crate::ask::csv_block(body).unwrap();
        ctx.register(n, b.clone());
        schemas.push(crate::ask::schema_of(n, &b));
        blocks.push(b);
    }
    let world = World::new(&schemas, &blocks);
    let mut tsv = String::new();
    let mut c = [(0, 0, 0); 2];
    for (q, gold) in qs {
        let mut a = Vec::new();
        for (k, on) in [false, true].into_iter().enumerate() {
            let got = m.answer(&cov(on), q, &world);
            let ok = got.as_ref().map_or(false, |o| gold != "REFUSE" && match (taskm::run_rows(&ctx, &o.sql), taskm::run_rows(&ctx, gold)) {
                (Some(x), Some(y)) => crate::reasoner::rows_equal(&x, &y),
                _ => false,
            });
            match &got { Err(_) => c[k].2 += 1, Ok(_) if ok => c[k].0 += 1, Ok(o) => { c[k].1 += 1; if show { println!("COVW {name} {} | {q} | {}", if on { "after" } else { "before" }, o.sql); } } }
            if let (Err(e), true, true) = (&got, on, show) { println!("COVR {name} | {q} | {}", e.msg()); }
            a.push(got.map(|o| o.sql).unwrap_or_else(|_| "UNANSWERABLE".into()));
        }
        tsv.push_str(&format!("{name}\t{schema}\t{q}\t{gold}\t{}\t{}\n", a[0], a[1]));
    }
    if let Ok(root) = std::env::var(OUT) {
        let d = std::path::Path::new(&root).join("tables").join(schema);
        std::fs::create_dir_all(&d).unwrap();
        for (n, body) in &tables { std::fs::write(d.join(format!("{n}.csv")), body).unwrap(); }
        std::fs::write(std::path::Path::new(&root).join(format!("{name}_{schema}.tsv")), tsv).unwrap();
    }
    println!("COV {name} {schema} n={} before c/w/r={:?} after={:?}", qs.len(), c[0], c[1]);
    c
}

fn tabs(s: &data::Schema) -> Tables { vec![(s.fact.into(), s.fact_csv()), (s.dim.into(), s.dim_csv())] }
fn pairs(qs: Vec<data::Q>) -> Vec<(String, String)> { qs.into_iter().map(|q| (q.text, q.sql)).collect() }
fn models() -> taskm::Models { taskm::train_r2(ex::today(), G2, &taskm::pre_r2()) }

/// Development only: S1-S6, new seeds, answers and refusals printed.
#[test]
#[ignore]
fn coverage_dev() {
    let mut m = models();
    for si in 0..6 { run_set("dev", data::SCHEMAS[si].name, tabs(&data::SCHEMAS[si]), &pairs(data::questions_n(si, 480, 0xDE70 + si as u64)), &mut m, true); }
}

/// F1, F2, F2-R (docs/COVERAGE_R4.md), held out.
#[test]
#[ignore]
fn coverage_fresh() {
    use crate::coverage_blind::{BLIND, KEY_WORDS, PHR, REFUSE};
    static B: [data::Schema; 4] = BLIND;
    static P: data::Phrasing = PHR;
    static K: [&[&str]; 4] = KEY_WORDS;
    let mut m = models();
    for si in data::TEST2 { run_set("F1", data::SCHEMAS[si].name, tabs(&data::SCHEMAS[si]), &pairs(data::questions_n(si, 240, 0xC0F4_0000 + si as u64)), &mut m, false); }
    for i in 0..4 {
        run_set("F2", B[i].name, tabs(&B[i]), &pairs(data::questions_of(&B[i], 100 + i, 120, 0xC0F4_0100 + i as u64, false, Some(&P), K[i])), &mut m, false);
        let r: Vec<(String, String)> = REFUSE[i].iter().map(|q| (q.to_string(), "REFUSE".to_string())).collect();
        run_set("F2R", B[i].name, tabs(&B[i]), &r, &mut m, false);
    }
}

/// The frozen sets, run once at the end.
#[test]
#[ignore]
fn coverage_frozen_once() {
    let mut m = models();
    for si in data::TEST2 { run_set("S7S8", data::SCHEMAS[si].name, tabs(&data::SCHEMAS[si]), &pairs(data::questions(si)), &mut m, false); }
    let t = vec![("accounts".into(), ex::accounts_csv()), ("transactions".into(), ex::transactions_csv()), ("prices".into(), ex::prices_csv())];
    let q: Vec<(String, String)> = ex::QS.iter().map(|(q, g)| (q.to_string(), if *g == ex::R { "REFUSE".into() } else { g.to_string() })).collect();
    run_set("SIXTY", "fin60", t, &q, &mut m, false);
}

// ─── per category (shop schema) ──────────────────────────────────────────────

fn shop(q: &str, on: bool) -> Result<String, String> {
    let l = taskm::load_schema(0);
    let world = World::new(&l.schemas, &l.blocks);
    cov(on).answer(q, &world).map(|o| o.sql).map_err(|e| e.msg())
}

/// each wording gives the same SQL as the plain wording, and was refused before
fn same_as(plain: &str, qs: &[&str]) {
    let p = shop(plain, false).unwrap();
    for q in qs {
        assert_eq!(shop(q, true).as_ref(), Ok(&p), "{q}");
        assert!(shop(q, false).is_err(), "answered before: {q}");
    }
}

#[test]
fn coverage_operation_words_and_openers() {
    same_as("total price by city", &["hi, can you tell me the combined price by city", "cumulative price across each city", "i need total price segmented by city", "grand total price split by city please"]);
    same_as("maximum price", &["greatest price", "could you find the biggest price"]);
    same_as("minimum price by status", &["least price per individual status"]);
    same_as("how many orders", &["total number of orders", "amount of orders", "tally of orders"]);
    same_as("how many distinct product", &["how many kinds of product"]);
    same_as("latest price per product", &["freshest price per product"]);
    same_as("how many orders with price over 200", &["how many orders with price in excess of 200"]);
}

#[test]
fn coverage_unique_typos() {
    same_as("total quantity by product", &["total quantiyt by prdouct", "total qauntity by produtc"]);
    // short words with two edits, a second near name, everyday words: refused
    for q in ["total prcie2 by city", "total pirec by city", "total stats by city", "total rice by city"] { assert!(shop(q, true).is_err(), "{q}"); }
}

#[test]
fn coverage_still_refuses_what_it_cannot_check() {
    for q in [
        "total turnover by city", "gross price by city", "median price", "net price by city", "total price across all city", "total price excluding returned",
        "average total price by city", "total price and number of orders", "which city has the highest total price", "how many customers with price over 200",
        "list product", "total distinct price", "top 3 latest price", "refunded price by city", "running total price by city", "price not over 200",
        "how many orders over 200", "how many orders by customers in lyon", "total price by city and overall",
    ] { assert!(shop(q, true).is_err(), "{q}: {:?}", shop(q, true)); }
}

#[test]
fn coverage_off_by_default_and_controller_key_validated() {
    use crate::being::controller::Controller;
    assert!(!Reasoner::new(0).cov);
    assert!(Controller::parse("reasoner_coverage = maybe\n").is_err());
    assert!(crate::coverage::enabled_from_text(Some("reasoner_coverage = on\n")));
    for t in [None, Some("reasoner_coverage = off\n"), Some("reasoner_coverage = on\nbogus_key = 1\n")] { assert!(!crate::coverage::enabled_from_text(t)); }
}

/// Development only: near-miss questions on the shop schema; every answer is printed for review.
#[test]
#[ignore]
fn coverage_dev_near_miss() {
    let mut m = models();
    let l = taskm::load_schema(0);
    let world = World::new(&l.schemas, &l.blocks);
    for q in [
        "total price by city last quarter", "average price of refunded orders", "total price for first orders", "how many orders were late", "price per unit by product",
        "average quantity per order by city", "total price by city for new customers", "how many customers ordered more than 3 times", "how many customers never ordered",
        "total discount by product", "how many orders per day", "total price by week", "total price by supplier", "total price for berlin", "how many orders shipped on time",
        "highest price increase by product", "percentage of returned orders", "share of price by city", "how many orders with price between 100 and 200", "top 3 products",
        "top customer by total price", "total price of cancelled orders", "average age of customers", "total price before tax", "total price after discount",
        "how many repeat customers", "latest price per product in paris", "how many orders in progress", "total cost of goods by city", "average price in local currency",
        "number of customers by city with orders", "most common product", "most popular city", "how many orders by customers in lyon or nice", "total price not shipped",
        "total price for customers who joined in 2024", "how many orders joined in 2023", "how many customers joined in 2023", "average price per customer in retail",
        "the second highest price", "total price by product and status", "how many distinct customers per city", "how many products per city", "how many orders this year versus last year",
        "how many orders each customer", "average days between orders", "price of the last order", "last price per city", "maximum quantity in one order", "least popular product",
        "total number of customers", "total orders by city", "total customers", "total order by product", "average orders", "overall orders", "combined quantity and price",
        "combined product and status count", "final status per customer", "final orders", "peak month for orders", "peak order date", "count orders with quantity over 20 and price below 100",
        "how many shipped and pending orders", "price over 200", "orders over 200", "how many orders over 200", "total price over 2025", "overall best product", "least quantity ordered by city",
        "total price by city and overall", "price by city", "total price in stock", "how many separate orders", "how many separate customers", "total quantity left", "total returned quantity",
    ] {
        match m.answer(&cov(true), q, &world) { Ok(o) => println!("NM {q} => {}{}", o.sql, if m.answer(&cov(false), q, &world).is_ok() { "  [also before]" } else { "" }), Err(_) => println!("NMR {q}") }
    }
}

#[test]
fn coverage_table_word_is_its_id_not_its_date() {
    let s = shop("average quantity per order", true).unwrap();
    assert!(s.contains("GROUP BY order_id"), "{s}");
}

/// columns spelled like lexicon words
static CLASH: data::Schema = data::Schema { name: "clash", fact: "payments", id: "payment_id", key: "payer_id", key_word: "payer", cat1: ("peak", &["dawn", "noon"]), date: "pay_date", m1: "amount", m2: "volume", cat2: ("final", &["yes", "maybe"]),
    dim: "payers", dname: "pname", cat3: ("overall", &["solid", "weak"]), cat4: ("separate", &["joint", "single"]), ddate: "start_date", syn: &[] };

#[test]
fn coverage_schema_name_wins_over_the_lexicon() {
    let (_, schemas, blocks) = CLASH.load();
    let world = World::new(&schemas, &blocks);
    let ask = |q: &str| cov(true).answer(q, &world).map(|o| o.sql).map_err(|e| e.msg());
    for m in ["amount", "volume"] {
        for q in [format!("total {m} of noon payments"), format!("the total {m} of payments with peak noon"), format!("{m} of payments"), format!("combined {m} of noon payments")] {
            if let Ok(s) = ask(&q) { assert!(s.contains(&format!("SUM({m})")) && !s.contains("COUNT"), "{q}: {s}"); }
        }
        assert!(ask(&format!("total {m} of noon payments")).is_ok());
    }
    for (q, g) in [("total amount by peak", "peak"), ("total amount by final", "final"), ("total amount by overall", "overall"), ("total amount by separate", "separate")] {
        let s = ask(q).unwrap();
        assert!(s.contains("GROUP BY") && s.split("GROUP BY").nth(1).unwrap().contains(g), "{q}: {s}");
    }
}

/// F3 (docs/COVERAGE_R4.md, Deviations): confirmation after the fix, seeds never used before.
#[test]
#[ignore]
fn coverage_confirm() {
    use crate::coverage_blind::{BLIND, KEY_WORDS, PHR, REFUSE};
    static B: [data::Schema; 4] = BLIND;
    static P: data::Phrasing = PHR;
    static K: [&[&str]; 4] = KEY_WORDS;
    let mut m = models();
    for si in data::TEST2 { run_set("F3a", data::SCHEMAS[si].name, tabs(&data::SCHEMAS[si]), &pairs(data::questions_n(si, 240, 0xC0F4_0300 + si as u64)), &mut m, false); }
    for i in 0..4 {
        run_set("F3b", B[i].name, tabs(&B[i]), &pairs(data::questions_of(&B[i], 100 + i, 240, 0xC0F4_0400 + i as u64, false, Some(&P), K[i])), &mut m, false);
        let r: Vec<(String, String)> = REFUSE[i].iter().map(|q| (q.to_string(), "REFUSE".to_string())).collect();
        run_set("F3R", B[i].name, tabs(&B[i]), &r, &mut m, false);
    }
    run_set("F3c", CLASH.name, tabs(&CLASH), &pairs(data::questions_of(&CLASH, 200, 240, 0xC0F4_0500, false, None, &[])), &mut m, false);
    run_set("F3d", CLASH.name, tabs(&CLASH), &pairs(data::questions_of(&CLASH, 201, 240, 0xC0F4_0501, false, Some(&P), &[])), &mut m, false);
}
