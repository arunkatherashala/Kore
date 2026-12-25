//! Tests of the grounding verifier and the scoring harness of docs/WRONGFIX_R6.md and docs/TIES_R7.md.

use crate::reasoner::{Reasoner, World};
use crate::reasoner_exit_tests as ex;
use crate::taskm::{self, Guard};
use std::path::Path;

/// The round-2 guard chosen on dev (docs/TASK_MODELS_R2.md).
const G2: Guard = Guard { e_min: 0.5, m_oov: 0.8, rel: 0.7 };

fn reasoner(verify: bool) -> Reasoner {
    let mut r = Reasoner::new(ex::today());
    r.verify = verify;
    r
}

/// WF_IN = `;`-separated folders with `<set>_<schema>.tsv` (set, schema, question, gold, ...) and `tables/<schema>/*.csv`;
/// WF_OUT = one folder for the answers: set, schema, question, gold, rules before, rules after, models before, models after.
/// Before = without the tie checks, after = with them, run on our engine like `self_ask_data` (docs/TIES_R7.md).
/// Prints counts only, never a question.
#[test]
#[ignore]
fn wrongfix_score_sets() {
    let out = std::env::var("WF_OUT").unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let mut m = taskm::train_r2(ex::today(), G2, &taskm::pre_r2());
    for (di, dir) in std::env::var("WF_IN").unwrap().split(';').enumerate() {
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().map_or(false, |x| x == "tsv")).collect();
        files.sort();
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            let schema = text.lines().next().unwrap().split('\t').nth(1).unwrap().to_string();
            let tables = Path::new(dir).join("tables").join(&schema);
            let mut csvs: Vec<_> = std::fs::read_dir(&tables).unwrap().map(|e| e.unwrap().path()).collect();
            csvs.sort();
            let (mut schemas, mut blocks) = (Vec::new(), Vec::new());
            for c in csvs {
                let b = crate::ask::csv_block(&std::fs::read_to_string(&c).unwrap()).unwrap();
                schemas.push(crate::ask::schema_of(&c.file_stem().unwrap().to_string_lossy(), &b));
                blocks.push(b);
            }
            let world = World::new(&schemas, &blocks);
            let mut ctx = kore_sql::KqlContext::new();
            for (s, b) in schemas.iter().zip(&blocks) { ctx.register(&s.name, b.clone()); }
            let named = || schemas.iter().map(|s| s.name.clone()).zip(blocks.iter().cloned()).collect();
            let (mut tsv, mut answered, mut changed) = (String::new(), [0usize; 4], 0);
            for line in text.lines().filter(|l| !l.is_empty()) {
                let p: Vec<&str> = line.split('\t').collect();
                let got: Vec<String> = [reasoner(true).answer(p[2], &world), m.answer(&reasoner(true), p[2], &world)].into_iter().flat_map(|g| match g {
                    Ok(o) => {
                        let after = crate::ties::run(&ctx, &named, &o).map_or("UNANSWERABLE".into(), |_| o.sql.clone());
                        [o.sql, after]
                    }
                    Err(_) => ["UNANSWERABLE".to_string(), "UNANSWERABLE".to_string()],
                }).collect();
                for (i, g) in got.iter().enumerate() { answered[i] += usize::from(g != "UNANSWERABLE"); }
                for i in [0, 2] { changed += usize::from(got[i + 1] != "UNANSWERABLE" && got[i + 1] != got[i]); }
                tsv.push_str(&format!("{dir}\t{}\t{}\t{}\t{}\t{}\n", p[0], p[1], p[2], p[3], got.join("\t")));
            }
            std::fs::write(Path::new(&out).join(format!("{di}_{}", f.file_name().unwrap().to_string_lossy())), tsv).unwrap();
            println!("WF {} n={} answered rules {}->{} models {}->{} changed={changed}", f.file_stem().unwrap().to_string_lossy(), text.lines().count(), answered[0], answered[1], answered[2], answered[3]);
        }
    }
}

/// (question, reason) of every refusal of the verifier in one folder of development sets; prints questions, so never for a held-out set.
#[test]
#[ignore]
fn wrongfix_dev_refusals() {
    let dir = std::env::var("WF_DEV").unwrap();
    for e in std::fs::read_dir(&dir).unwrap() {
        let f = e.unwrap().path();
        if f.extension().map_or(true, |x| x != "tsv") { continue; }
        let text = std::fs::read_to_string(&f).unwrap();
        let schema = text.lines().next().unwrap().split('\t').nth(1).unwrap().to_string();
        let (mut schemas, mut blocks) = (Vec::new(), Vec::new());
        for c in std::fs::read_dir(Path::new(&dir).join("tables").join(&schema)).unwrap() {
            let c = c.unwrap().path();
            let b = crate::ask::csv_block(&std::fs::read_to_string(&c).unwrap()).unwrap();
            schemas.push(crate::ask::schema_of(&c.file_stem().unwrap().to_string_lossy(), &b));
            blocks.push(b);
        }
        let world = World::new(&schemas, &blocks);
        for l in text.lines() {
            let q = l.split('\t').nth(2).unwrap();
            if let (Ok(o), Err(e)) = (reasoner(false).answer(q, &world), reasoner(true).answer(q, &world)) { println!("WFR {q} | {} | {}", e.msg(), o.sql); }
        }
    }
}

fn pickups() -> (Vec<crate::ask::TableSchema>, Vec<kore_core::DataBlock>) {
    let fact = "pickup_id,depot_id,material,pickup_date,volume,bags,box_count,weight_kg,discount_pct\n1,1,glass,2025-01-07,42,14,3,10,5\n2,2,paper,2025-02-09,79,7,12,20,10\n3,1,glass,2026-03-01,120,30,5,30,15\n4,3,metal,2026-04-02,64,9,8,40,20\n";
    let dim = "depot_id,depot_name,district,capacity\n1,alpha,harbor,100\n2,beta,hillside,200\n3,gamma,harbor,300\n";
    let (mut s, mut b) = (Vec::new(), Vec::new());
    for (n, c) in [("pickups", fact), ("depots", dim)] {
        let x = crate::ask::csv_block(c).unwrap();
        s.push(crate::ask::schema_of(n, &x));
        b.push(x);
    }
    (s, b)
}

/// `Some(sql)` = still answered with exactly the reading of the unverified grammar.
fn ask(q: &str) -> (Option<String>, Result<String, String>) {
    let (s, b) = pickups();
    let w = World::new(&s, &b);
    (reasoner(false).answer(q, &w).ok().map(|o| o.sql), reasoner(true).answer(q, &w).map(|o| o.sql).map_err(|e| e.msg()))
}

#[test]
fn grounding_refuses_what_it_cannot_prove() {
    for q in [
        // V1 thresholds
        "number of pickups with fewer than 10 bags", "how many pickups with volume over 50 bags", "how many pickups over 2", "total bags of pickups over 2", "volume and bags over 20 pickups",
        "how many pickups with total volume over 50", "how many depots with more than 1 pickups", "number of pickups with depot_id and bags over 5",
        // V2 keys
        "total depot_id by material", "average pickup_id", "total discount_pct",
        // V3 column proof
        "total discount", "total vol by material", "how many boxes", "total amount",
        // V4 aggregates
        "average total volume", "number of pickups and total volume", "number of bags", "top 2 materials by volume", "top 2 materials by number of bags", "which material has the highest volume", "average volume for the top 2 materials", "average number of bags per material", "latest pickup in material glass", "latest volume for each material by pickup_date", "latest pickup_date for depot_id 1", "latest pickup_date for depot id 1",
        "pickups with the highest volume", "total bags across pickups with a volume under 100",
        // V5 dropped words
        "latest value for each material", "total volume of glass or harbor pickups", "total volume with bags under 10 or weight_kg over 20", "total volume in 2025 and 2026", "total volume not glass",
        "how many pickups in march", "total distinct volume", "latest pickup date",
        // V6 joins
        "number of depots by material", "total capacity by material", "how many depots with glass pickups",
        // V7 groups and lists
        "average volume per pickup", "total volume by pickups", "total volume by bags", "list material", "latest pickups",
    ] {
        let (_, after) = ask(q);
        assert!(after.is_err(), "{q}: {after:?}");
    }
}

#[test]
fn grounding_keeps_proven_readings_unchanged() {
    for q in [
        "total volume by material", "number of pickups per material", "how many pickups with volume over 50", "how many pickups with a volume over 50 and bags under 20", "total volume of glass pickups",
        "total volume by district", "number of glass pickups by district", "average weight by material", "total number of bags per material", "top 2 materials by total volume", "top 2 materials by number of pickups",
        "latest volume per material", "latest pickup per material", "how many distinct materials", "list the distinct materials", "total volume of glass and paper pickups", "total bags in 2025",
        "highest volume", "what is the highest volume", "how many depots", "average capacity by district", "total volume per depot", "how many pickups have bags of at least 9", "total volume by material and district",
        "how many pickups between 2025-01-01 and 2025-12-31", "total volume of glass or paper pickups", "total volume by month", "show pickups with volume over 50", "total volume for depot 1",
    ] {
        let (before, after) = ask(q);
        assert!(before.is_some(), "not answered before: {q}");
        assert_eq!(after.as_ref().ok(), before.as_ref(), "{q}: {after:?}");
    }
}

/// Development probe: WF_PROBE = a folder with `probe.tsv` and `tables/<schema>`; prints what is still answered.
#[test]
#[ignore]
fn wrongfix_probe() {
    let dir = std::env::var("WF_PROBE").unwrap();
    let mut m = taskm::train_r2(ex::today(), G2, &taskm::pre_r2());
    for l in std::fs::read_to_string(Path::new(&dir).join("probe.tsv")).unwrap().lines() {
        let (schema, q) = l.split_once('\t').unwrap();
        let (mut schemas, mut blocks) = (Vec::new(), Vec::new());
        for c in std::fs::read_dir(Path::new(&dir).join("tables").join(schema)).unwrap() {
            let c = c.unwrap().path();
            let b = crate::ask::csv_block(&std::fs::read_to_string(&c).unwrap()).unwrap();
            schemas.push(crate::ask::schema_of(&c.file_stem().unwrap().to_string_lossy(), &b));
            blocks.push(b);
        }
        let world = World::new(&schemas, &blocks);
        let (a, b, c) = (reasoner(true).answer(q, &world), m.answer(&reasoner(true), q, &world), reasoner(false).answer(q, &world).is_ok() || m.answer(&reasoner(false), q, &world).is_ok());
        match (a, b) {
            (Ok(o), _) | (_, Ok(o)) => println!("PA {q} => {}", o.sql),
            (Err(e), _) => println!("PR{} {q} | {}", if c { "*" } else { "" }, e.msg()),
        }
    }
}
