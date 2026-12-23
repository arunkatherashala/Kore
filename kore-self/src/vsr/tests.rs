//! Pre-registered experiment (docs/VSR.md) and integration tests. Temp data only.
use super::*;
use crate::reasoner::rows_equal;
use crate::reasoner_exit_tests as ex;
use crate::taskm::{data, load_schema, pre_r2, run_rows, train_r2, Guard, Pre};

struct Set {
    qs: Vec<(String, Option<String>)>,
    ctx: kore_sql::KqlContext,
    schemas: Vec<crate::ask::TableSchema>,
    blocks: Vec<kore_core::DataBlock>,
}

fn set_of(i: usize) -> Set {
    let l = load_schema(i);
    Set { qs: l.qs.iter().map(|q| (q.text.clone(), Some(q.sql.clone()))).collect(), ctx: l.ctx, schemas: l.schemas, blocks: l.blocks }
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

/// 0 refused, 1 correct, 2 wrong
fn judge(s: &Set, gold: &Option<String>, got: Option<&str>) -> u8 {
    match (got, gold) {
        (None, _) => 0,
        (Some(_), None) => 2,
        (Some(sql), Some(g)) => {
            let gr = run_rows(&s.ctx, g).unwrap();
            if run_rows(&s.ctx, sql).map_or(false, |a| rows_equal(&a, &gr)) { 1 } else { 2 }
        }
    }
}

fn cnt(v: &[u8]) -> (usize, usize, usize) {
    (v.iter().filter(|x| **x == 1).count(), v.iter().filter(|x| **x == 2).count(), v.iter().filter(|x| **x == 0).count())
}

/// baseline: rules + task models
fn baseline(s: &Set, r: &Reasoner, m: &mut Models) -> Vec<u8> {
    let world = World::new(&s.schemas, &s.blocks);
    s.qs.iter().map(|(q, g)| judge(s, g, m.answer(r, q, &world).ok().as_ref().map(|o| o.sql.as_str()))).collect()
}

/// VSR alone
fn vsr_alone(s: &Set, r: &Reasoner, m: &mut Models, p: &Params) -> Vec<u8> {
    let world = World::new(&s.schemas, &s.blocks);
    let run = |sql: &str| run_rows(&s.ctx, sql);
    s.qs.iter().map(|(q, g)| judge(s, g, answer(r, Some(&mut *m), q, &world, &run, p).ok().as_ref().map(|(o, _)| o.sql.as_str()))).collect()
}

/// deployed combination: baseline answer, else VSR
fn combo(s: &Set, r: &Reasoner, m: &mut Models, p: &Params, log: &mut Vec<String>) -> Vec<u8> {
    let world = World::new(&s.schemas, &s.blocks);
    let run = |sql: &str| run_rows(&s.ctx, sql);
    s.qs.iter().map(|(q, g)| {
        if let Ok(o) = m.answer(r, q, &world) { return judge(s, g, Some(&o.sql)); }
        match answer(r, Some(&mut *m), q, &world, &run, p) {
            Ok((o, _)) => { let v = judge(s, g, Some(&o.sql)); if v == 2 { log.push(format!("WRONG {q} :: {}", o.sql)); } v }
            Err(_) => 0,
        }
    }).collect()
}

fn boot(a: &[u8], b: &[u8], seed: u64) -> (f64, f64, f64) {
    let n = a.len();
    let d: Vec<f64> = (0..n).map(|i| f64::from(u8::from(b[i] == 1)) - f64::from(u8::from(a[i] == 1))).collect();
    let mean = d.iter().sum::<f64>() / n as f64 * 100.0;
    let mut r = crate::learners::Rng::new(seed);
    let mut ms: Vec<f64> = (0..2000).map(|_| (0..n).map(|_| d[r.below(n)]).sum::<f64>() / n as f64 * 100.0).collect();
    ms.sort_by(|x, y| x.total_cmp(y));
    (mean, ms[49], ms[1949])
}

const G: Guard = Guard { e_min: 0.5, m_oov: 0.8, rel: 0.7 };

fn grid() -> Vec<Params> {
    let mut v = Vec::new();
    for &m in &[0.6, 0.75, 0.9] { for &s_min in &[0.05, 0.2, 0.4, 0.6] { for &e_min in &[0.0, 0.3, 0.5] { for &p_oov in &[0.7, 0.9] { v.push(Params { m, s_min, e_min, p_oov }); } } } }
    v
}

/// Tuning on train S1-S3 (fold models) + dev S4 (full models). Prints the chosen knobs.
#[test]
#[ignore]
fn vsr_tune_on_train_and_s4() {
    let today = ex::today();
    let r = Reasoner::new(today);
    let pre: Pre = pre_r2();
    let train: Vec<Set> = data::TRAIN.iter().map(|&i| set_of(i)).collect();
    let s4 = set_of(3);
    let mut folds: Vec<Models> = pre.folds.iter().map(|m| { let mut m = m.dup(); m.g = G; m }).collect();
    let mut full = pre.full.dup();
    full.g = G;
    let mut best: Option<(Params, usize, usize)> = None;
    for p in grid() {
        let mut v = Vec::new();
        for (k, s) in train.iter().enumerate() { v.extend(vsr_alone(s, &r, &mut folds[k], &p)); }
        v.extend(vsr_alone(&s4, &r, &mut full, &p));
        let (c, w, _) = cnt(&v);
        eprintln!("VSRGRID m={} s_min={} e_min={} p_oov={} correct={c} wrong={w}", p.m, p.s_min, p.e_min, p.p_oov);
        // fewest wrong, then most correct, then larger values (later grid points are larger)
        let better = match best { None => true, Some((_, bc, bw)) => w < bw || (w == bw && c >= bc) };
        if better { best = Some((p, c, w)); }
    }
    eprintln!("VSRCHOSEN {:?} correct/wrong={:?}", best.unwrap().0, (best.unwrap().1, best.unwrap().2));
}

/// The pre-registered measurement with the chosen knobs. S7-S8 is read here and only here.
#[test]
#[ignore]
fn vsr_final_experiment() {
    let today = ex::today();
    let r = Reasoner::new(today);
    let pre = pre_r2();
    let mut m = train_r2(today, G, &pre);
    let p = CHOSEN;
    let groups: [(&str, Vec<Set>); 6] = [("S4", vec![set_of(3)]), ("S5-6", vec![set_of(4), set_of(5)]), ("S7", vec![set_of(6)]), ("S8", vec![set_of(7)]), ("S7-8", vec![set_of(6), set_of(7)]), ("sixty", vec![sixty()])];
    let mut res = Vec::new();
    for (name, sets) in &groups {
        let (mut a, mut c, mut v) = (Vec::new(), Vec::new(), Vec::new());
        let mut log = Vec::new();
        for s in sets {
            a.extend(baseline(s, &r, &mut m));
            c.extend(combo(s, &r, &mut m, &p, &mut log));
            v.extend(vsr_alone(s, &r, &mut m, &p));
        }
        eprintln!("VSR {name} n={} baseline={:?} combined={:?} vsr_alone={:?}", a.len(), cnt(&a), cnt(&c), cnt(&v));
        for l in log.iter().take(15) { eprintln!("VSR {name} {l}"); }
        res.push((name.to_string(), a, c));
    }
    let (_, a, c) = &res[4];
    let (mean, lo, hi) = boot(a, c, 20261223);
    let (w2, w60) = (cnt(c).1, cnt(&res[5].2).1);
    let win = w60 == 0 && w2 == 0 && cnt(c).0 > cnt(a).0 && lo > 0.0;
    eprintln!("VSR S7-8 diff={mean:.1}pp CI95=[{lo:.1},{hi:.1}] wrong={w2} sixty_wrong={w60} WIN={win}");
}

fn set_ctl(owner: &str, text: &str) {
    let dir = crate::safety::owner_dir(owner);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("controller.txt"), text).unwrap();
}

#[test]
fn vsr_controller_key_default_off_and_validated() {
    use crate::being::controller::Controller;
    assert!(Controller::parse("vsr = on\n").is_ok());
    assert!(Controller::parse("vsr = maybe\n").is_err());
    assert!(!enabled_from_text(None));
    assert!(!enabled_from_text(Some("vsr = off\n")));
    assert!(!enabled_from_text(Some("vsr = on\nbogus_key = 1\n")));
    assert!(enabled_from_text(Some("vsr = on\n")));
}

#[test]
fn vsr_sanity_rejects_degenerate_results() {
    let r = |v: &[&[&str]]| v.iter().map(|x| x.iter().map(|s| s.to_string()).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert!(sane(&r(&[&["a", "1"], &["b", "2"]])));
    assert!(!sane(&[]));
    assert!(!sane(&r(&[&["NULL"]])));
    assert!(!sane(&r(&[&["a", "NULL"], &["b", ""]])));
}

#[test]
fn vsr_rule_answerable_question_and_off_by_default() {
    crate::safety::test_support::init();
    let today = ex::today();
    let s = set_of(data::TEST2[0]);
    let world = World::new(&s.schemas, &s.blocks);
    let r = Reasoner::new(today);
    let run = |sql: &str| run_rows(&s.ctx, sql);
    // a question the rules answer directly: VSR returns the same result
    let (q, gold) = s.qs.iter().find(|(q, _)| r.answer(q, &world).is_ok()).unwrap().clone();
    let (o, info) = answer(&r, None, &q, &world, &run, &Params { m: 0.5, s_min: 0.1, e_min: 0.0, p_oov: 0.5 }).unwrap();
    assert!(rows_equal(&run_rows(&s.ctx, &o.sql).unwrap(), &run_rows(&s.ctx, gold.as_ref().unwrap()).unwrap()));
    assert!(info.verified >= 1);
    // proposer: key off by default
    const OWNER: &str = "vsr-integ";
    assert!(!crate::reasoner::ReasonerProposer::load(OWNER, today).vsr.get());
    set_ctl(OWNER, "vsr = on\n");
    assert!(crate::reasoner::ReasonerProposer::load(OWNER, today).vsr.get());
    set_ctl(OWNER, "vsr = off\n");
    assert!(!crate::reasoner::ReasonerProposer::load(OWNER, today).vsr.get());
}
