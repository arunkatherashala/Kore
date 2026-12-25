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
    // 55 before docs/WRONGFIX_R6.md; the verifier refuses "total ammount by chanel" (`account` is nearly as close)
    assert_eq!(cnt(&res[3].1), (54, 0, 6));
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

/// round 2 baseline: rule-only and round-1 models on every set, including the new frozen S7-S8
#[test]
fn taskm_r2_baseline_round1_on_new_sets() {
    let today = ex::today();
    let r = Reasoner::new(today);
    let mut m = train(today);
    let groups: [(&str, Vec<Set>); 6] = [("S4", sets_of(&[3])), ("S5-6", sets_of(&[4, 5])), ("S7", sets_of(&[6])), ("S8", sets_of(&[7])), ("S7-8", sets_of(&[6, 7])), ("sixty", vec![sixty()])];
    let mut log = Vec::new();
    for (name, sets) in &groups {
        let a = eval(sets, &r, None, &mut log);
        let b = eval(sets, &r, Some(&mut m), &mut log);
        eprintln!("BASE {name} n={} rule={:?} r1={:?}", a.len(), cnt(&a), cnt(&b));
    }
    for l in log.iter().take(60) { eprintln!("BASE {l}"); }
}

/// Round 2 pre-registered experiment (docs/TASK_MODELS_R2.md). Guards chosen on dev only; S7-S8 and the 60-set
/// are measured once with the chosen guard.
#[test]
fn taskm_r2_preregistered_experiment() {
    let today = ex::today();
    let r = Reasoner::new(today);
    let pre = pre_r2();
    let dev = sets_of(&data::DEV2);
    let mut best: Option<(Guard, usize, usize)> = None;
    for &e_min in &[0.2, 0.3, 0.4, 0.5] {
        for &m_oov in &[0.4, 0.6, 0.8] {
            for &rel in &[0.0, 0.3, 0.5, 0.7] {
                let g = Guard { e_min, m_oov, rel };
                let mut m = train_r2(today, g, &pre);
                let (c, w, _) = cnt(&eval(&dev, &r, Some(&mut m), &mut Vec::new()));
                eprintln!("R2GRID e_min={e_min} m_oov={m_oov} rel={rel} theta={:.2} dev correct={c} wrong={w}", m.theta);
                if best.map_or(true, |(_, bc, bw)| w < bw || (w == bw && c >= bc)) { best = Some((g, c, w)); }
            }
        }
    }
    let (g, _, _) = best.unwrap();
    eprintln!("R2 chosen guard {g:?}");
    let mut m2 = train_r2(today, g, &pre);
    let mut m1 = train(today);
    let groups: [(&str, Vec<Set>); 7] = [("train", sets_of(&data::TRAIN)), ("S4", sets_of(&[3])), ("S5-6", sets_of(&[4, 5])), ("S7", sets_of(&[6])), ("S8", sets_of(&[7])), ("S7-8", sets_of(&data::TEST2)), ("sixty", vec![sixty()])];
    let mut res = Vec::new();
    for (name, sets) in &groups {
        let (mut l0, mut l1, mut l2) = (Vec::new(), Vec::new(), Vec::new());
        let a = eval(sets, &r, None, &mut l0);
        let b = eval(sets, &r, Some(&mut m1), &mut l1);
        let c = eval(sets, &r, Some(&mut m2), &mut l2);
        eprintln!("R2 {name} n={} rule={:?} r1={:?} r2={:?}", a.len(), cnt(&a), cnt(&b), cnt(&c));
        if *name != "train" { for l in l2.iter().take(20) { eprintln!("R2 {name} {l}"); } }
        res.push((name.to_string(), a, b, c));
    }
    let (_, a, b, c) = &res[5];
    let (mean, lo, hi) = bootstrap_seed(a, c, 20261221);
    let (w2, w60) = (cnt(c).1, cnt(&res[6].3).1);
    let win = w60 == 0 && cnt(&res[6].3).0 >= 55 && w2 == 0 && cnt(c).0 >= cnt(b).0 && lo > 0.0;
    eprintln!("R2 theta={:.2} S7-8 r2-vs-rule {mean:.1}pp CI95=[{lo:.1},{hi:.1}] r2 correct={} r1 correct={} wrong r2={w2} sixty wrong={w60} WIN={win}", m2.theta, cnt(c).0, cnt(b).0);
    assert_eq!(cnt(&res[6].1), (54, 0, 6));
}

fn bootstrap_seed(a: &[u8], b: &[u8], seed: u64) -> (f64, f64, f64) {
    let n = a.len();
    let d: Vec<f64> = (0..n).map(|i| f64::from(u8::from(b[i] == 1)) - f64::from(u8::from(a[i] == 1))).collect();
    let mean = d.iter().sum::<f64>() / n as f64 * 100.0;
    let mut r = Rng::new(seed);
    let mut ms: Vec<f64> = (0..2000).map(|_| (0..n).map(|_| d[r.below(n)]).sum::<f64>() / n as f64 * 100.0).collect();
    ms.sort_by(|x, y| x.total_cmp(y));
    (mean, ms[49], ms[1949])
}

