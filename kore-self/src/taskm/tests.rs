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
    // the rule-only Reasoner is unchanged by this work
    assert_eq!(cnt(&res[3].1), (55, 0, 5));
}
