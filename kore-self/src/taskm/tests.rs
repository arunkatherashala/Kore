//! Pre-registered experiment (docs/TASK_MODELS.md) and integration tests. Temp data only.

use super::*;
use crate::reasoner::rows_equal;
use crate::reasoner_exit_tests as ex;

/// (question, gold SQL or None = refusal expected)
struct Set {
    qs: Vec<(String, Option<String>)>,
    ctx: kore_sql::KqlContext,
    schemas: Vec<crate::ask::TableSchema>,
    blocks: Vec<kore_core::DataBlock>,
}

fn sets_of(ids: &[usize]) -> Vec<Set> {
    ids.iter().map(|&i| {
        let l = load_schema(i);
        Set { qs: l.qs.iter().map(|q| (q.text.clone(), Some(q.sql.clone()))).collect(), ctx: l.ctx, schemas: l.schemas, blocks: l.blocks }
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
    let qs = ex::QS.iter().map(|(q, s)| (q.to_string(), if *s == ex::R { None } else { Some(s.to_string()) })).collect();
    Set { qs, ctx, schemas, blocks }
}

/// per question: 0 refused, 1 correct, 2 wrong
fn eval(sets: &[Set], r: &Reasoner, mut m: Option<&mut Models>, log: &mut Vec<String>) -> Vec<u8> {
    let mut out = Vec::new();
    for s in sets {
        let world = World::new(&s.schemas, &s.blocks);
        for (q, gold) in &s.qs {
            let got = match m.as_deref_mut() { Some(m) => m.answer(r, q, &world), None => r.answer(q, &world) };
            let v = match (got, gold) {
                (Err(_), _) => 0,
                (Ok(_), None) => 2,
                (Ok(o), Some(g)) => {
                    let gr = run_rows(&s.ctx, g).unwrap_or_else(|| panic!("gold SQL failed: {g}"));
                    if run_rows(&s.ctx, &o.sql).map_or(false, |a| rows_equal(&a, &gr)) { 1 } else { 2 }
                }
            };
            if v == 2 { log.push(format!("WRONG [{}] {q}", if m.is_some() { "models" } else { "rule" })); }
            out.push(v);
        }
    }
    out
}

fn cnt(v: &[u8]) -> (usize, usize, usize) {
    (v.iter().filter(|x| **x == 1).count(), v.iter().filter(|x| **x == 2).count(), v.iter().filter(|x| **x == 0).count())
}

/// 95% paired bootstrap CI of the answered-correct difference (models - rule), in percentage points.
fn bootstrap(a: &[u8], b: &[u8]) -> (f64, f64, f64) {
    let n = a.len();
    let d: Vec<f64> = (0..n).map(|i| f64::from(u8::from(b[i] == 1)) - f64::from(u8::from(a[i] == 1))).collect();
    let mean = d.iter().sum::<f64>() / n as f64 * 100.0;
    let mut r = Rng::new(20261216);
    let mut ms: Vec<f64> = (0..2000).map(|_| (0..n).map(|_| d[r.below(n)]).sum::<f64>() / n as f64 * 100.0).collect();
    ms.sort_by(|x, y| x.total_cmp(y));
    (mean, ms[49], ms[1949])
}

#[test]
fn taskm_gold_sql_runs_and_shapes_cover_all_classes() {
    let mut seen = [0usize; 8];
    for i in 0..data::SCHEMAS.len() {
        let l = load_schema(i);
        assert_eq!(l.qs.len(), data::PER_SCHEMA);
        for q in &l.qs {
            let rows = run_rows(&l.ctx, &q.sql).unwrap_or_else(|| panic!("{}: {}", q.text, q.sql));
            assert!(!rows.is_empty(), "{}", q.sql);
            seen[q.shape] += 1;
        }
    }
    assert!(seen.iter().all(|n| *n > 0), "{seen:?}");
}

#[test]
fn taskm_preregistered_experiment() {
    let today = ex::today();
    let r = Reasoner::new(today);
    let mut m = train(today);
    let groups: [(&str, Vec<Set>); 4] = [("train", sets_of(&data::TRAIN)), ("dev", sets_of(&data::DEV)), ("test", sets_of(&data::TEST)), ("sixty", vec![sixty()])];
    let mut log = Vec::new();
    let mut res = Vec::new();
    for (name, sets) in &groups {
        let a = eval(sets, &r, None, &mut log);
        let b = eval(sets, &r, Some(&mut m), &mut log);
        let (ca, wa, ra) = cnt(&a);
        let (cb, wb, rb) = cnt(&b);
        eprintln!("TASKM {name} n={} rule: correct={ca} wrong={wa} refused={ra} | models: correct={cb} wrong={wb} refused={rb}", a.len());
        res.push((name.to_string(), a, b));
    }
    let (_, a, b) = &res[2];
    let (mean, lo, hi) = bootstrap(a, b);
    let test_wrong = cnt(b).1;
    let sixty_wrong = cnt(&res[3].2).1;
    let win = lo > 0.0 && test_wrong * 100 <= b.len() && sixty_wrong == 0;
    eprintln!("TASKM theta={:.2} test diff={mean:.1}pp CI95=[{lo:.1}, {hi:.1}] test_wrong={test_wrong} sixty_wrong={sixty_wrong} WIN={win}", m.theta);
    for l in log.iter().take(40) { eprintln!("TASKM {l}"); }
    // the pre-registered win rule held (docs/TASK_MODELS.md); the integration depends on it
    assert!(win, "win rule failed");
    // the rule-only Reasoner is unchanged by this work
    assert_eq!(cnt(&res[3].1), (55, 0, 5));
}

fn set_ctl(owner: &str, text: &str) {
    let dir = crate::safety::owner_dir(owner);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("controller.txt"), text).unwrap();
}

#[test]
fn taskm_controller_key_default_off_validated_and_models_stored_as_kore() {
    crate::safety::test_support::init();
    use crate::being::controller::Controller;
    assert!(Controller::parse("reasoner_models = on\n").is_ok());
    assert!(Controller::parse("reasoner_models = maybe\n").is_err());
    assert!(!enabled_from_text(None));
    assert!(!enabled_from_text(Some("reasoner_models = off\n")));
    assert!(!enabled_from_text(Some("reasoner_models = on\nbogus_key = 1\n")));
    assert!(enabled_from_text(Some("reasoner_models = on\n")));

    const OWNER: &str = "taskm-integ";
    let today = ex::today();
    // a test-schema question the rules refuse and the models answer right
    let s = &data::SCHEMAS[data::TEST[0]];
    let l = load_schema(data::TEST[0]);
    let world = World::new(&l.schemas, &l.blocks);
    let r = Reasoner::new(today);
    // default off: no models, nothing stored
    assert!(crate::reasoner::ReasonerProposer::load(OWNER, today).models.borrow().is_none());
    assert!(!store_path(OWNER).exists());
    set_ctl(OWNER, "reasoner_models = on\n");
    let rp = crate::reasoner::ReasonerProposer::load(OWNER, today);
    assert!(rp.models.borrow().is_some());
    assert!(store_path(OWNER).exists(), "weights stored as .kore");
    let mut back = Models::load(&store_path(OWNER)).unwrap();
    let q = l.qs.iter().find(|q| r.answer(&q.text, &world).is_err() && judge(&r, Some(&mut back), &l, &world, q) == (true, true)).expect("a repaired question").clone();
    // through the real self_ask_data pipeline (S1 verify) with csv files under the owner directory
    let dir = crate::safety::owner_dir(OWNER).join("taskm_in");
    std::fs::create_dir_all(&dir).unwrap();
    let mut tables = Vec::new();
    for (n, body) in [(s.fact, s.fact_csv()), (s.dim, s.dim_csv())] {
        let p = dir.join(format!("{n}.csv"));
        std::fs::write(&p, body).unwrap();
        tables.push((n.to_string(), p.to_string_lossy().into_owned()));
    }
    let a = crate::ask::answer(OWNER, &q.text, &tables, None, &rp).unwrap_or_else(|e| panic!("{}: {e}", q.text));
    assert!(rows_equal(&crate::kore_query::block_to_rows(&a.block), &run_rows(&l.ctx, &q.sql).unwrap()));
    assert!(a.explain.unwrap()["models"]["p_correct"].as_f64().unwrap() >= back.theta);
    // key off again: the same question is refused by the rules
    set_ctl(OWNER, "reasoner_models = off\n");
    let off = crate::reasoner::ReasonerProposer::load(OWNER, today);
    assert!(crate::ask::answer(OWNER, &q.text, &tables, None, &off).is_err());
}
