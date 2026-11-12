//! Track S1 diagnosis (`docs/s1_diagnosis.md`): why the self-tuned beta lost. Diagnosis only: no S1 constant or
//! default is changed, and only the tuning seeds 101..120 are run (the report seeds are refused).
//!   cargo run -p kore-self --example diag_s1 --offline --release -- [--seeds 101..120] [--out-dir DIR]
//!
//! For every seed at penalty 10 x weight 1 ("harsh") and penalty 0 x weight 1 ("main"), budget 6000:
//! * the S1 life (the measurement loop of `self_tune::run_life_s1`), traced per step and per block, with the state at
//!   every block start;
//! * B1 (file key on, prior weight 2) with every grid beta, and B1p (the W2b table), traced per step;
//! * bug checks: per-step beta = the block's beta; every block equals B1 with that block's beta run from the same
//!   state; block reward / energy / steps = the sum of its steps; the state at every block start carries everything
//!   before it (no reset); every block pick and promotion re-derived by an independent implementation of the
//!   pre-registered rule from the trace;
//! * counterfactuals from S1's state at the start of block 6 (after the forced blocks): B1 with the world's best
//!   fixed beta to the end of life, as is and with the realized-rate counters replaced by those of B1 (best beta) at
//!   the same step (isolates the skip bar's lifetime rate from what the being knows).
//! Writes `s1_diag_blocks_seeds<A>-<B>.tsv` (one row per S1 block) into `--out-dir` (default: the current
//! directory) and prints the summary.

#![allow(dead_code)]
#[path = "../src/versioned/mod.rs"]
mod versioned;
#[path = "../src/being/mod.rs"]
mod being;

use being::world_t::engine::{ChooserT, EngineT, MemSandbox, StateT, ToolCache, DEFAULT_DISCOVER_EVERY};
use being::world_t::learner::{LearnerT, LearnerTCfg};
use being::world_t::self_tune::{self, SelfTune, SelfTunedT, BLOCK, C, GRID, MIN_BLOCKS, START};
use being::world_t::world::{Plan, WTCfg, WorldT, DEFAULT_BUDGET};
use rayon::prelude::*;

fn arg(args: &[String], k: &str) -> Option<String> {
    args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned()
}

const POINTS: [(&str, u32, u32); 2] = [("harsh", 10_000, 1000), ("main", 0, 1000)];
/// Grid order of the forced blocks: block k plays GRID[(START + k) % 6].
fn forced_pos(i: usize) -> usize {
    (i + GRID.len() - START) % GRID.len()
}

fn b1_cfg(beta: u32) -> LearnerTCfg {
    LearnerTCfg { beta_milli: beta, file_key: true, ..Default::default() }
}
fn b1p_cfg() -> LearnerTCfg {
    LearnerTCfg { file_key: true, file_beta_table: true, ..Default::default() }
}
fn bn(b: u32) -> String {
    format!("{}", b as f64 / 1000.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rec {
    beta: u32,
    reward: i64,
    cost: i64,
    wrong: bool,
    skip: bool,
    /// The lifetime realized rate (reward / energy) before this step was below 0.
    neg_rate: bool,
    plan: Option<Plan>,
}

fn rec(beta: u32, st: &StateT, t: &being::world_t::engine::TrueT, nr: bool) -> Rec {
    let _ = st;
    Rec { beta, reward: t.reward, cost: t.cost, wrong: t.wrong, skip: t.plan.is_none(), neg_rate: nr, plan: t.plan }
}

fn neg_rate(st: &StateT) -> bool {
    st.total_cost > 0 && st.total_reward < 0
}

/// A fixed-constant learner life (or `n` steps of it from a state), traced per step.
fn run_fixed(cfg: &WTCfg, l: LearnerTCfg, from: Option<&StateT>, n: u64, cache: &mut ToolCache) -> Vec<Rec> {
    let st = match from {
        Some(s) => s.clone(),
        None => {
            let mut st = StateT::default();
            st.start(cfg.clone(), l, "genesis".into());
            st
        }
    };
    let w = WorldT::new(cfg.clone());
    let mut eng = EngineT::new(st, None);
    eng.measure = true;
    eng.cache = std::mem::take(cache);
    let mut ch = LearnerT { cfg: l };
    let mut out = vec![];
    for _ in 0..n {
        let nr = neg_rate(&eng.state);
        let Ok(s) = eng.step(&mut ch as &mut dyn ChooserT, &MemSandbox(&w)) else { break };
        out.push(rec(l.beta_milli, &eng.state, &s.truth, nr));
        if eng.state.step % DEFAULT_DISCOVER_EVERY == 0 {
            eng.discover_pass();
        }
    }
    *cache = std::mem::take(&mut eng.cache);
    out
}

struct S1Life {
    recs: Vec<Rec>,
    tune: SelfTune,
    /// State right after each block's pick (as `measure_s1 equiv`).
    starts: Vec<StateT>,
}

fn run_s1(cfg: &WTCfg, cache: &mut ToolCache) -> S1Life {
    let mut st = StateT::default();
    st.start(cfg.clone(), self_tune::s1_learner(), "genesis".into());
    st.self_tune = SelfTune::on();
    let w = WorldT::new(cfg.clone());
    let mut eng = EngineT::new(st, None);
    eng.measure = true;
    eng.cache = std::mem::take(cache);
    let (mut recs, mut starts) = (vec![], vec![]);
    loop {
        if self_tune::before_step(&mut eng.state).is_some() {
            starts.push(eng.state.clone());
        }
        let beta = eng.state.learner_now().beta_milli;
        let nr = neg_rate(&eng.state);
        let Ok(s) = eng.step(&mut SelfTunedT, &MemSandbox(&w)) else { break };
        recs.push(rec(beta, &eng.state, &s.truth, nr));
        if eng.state.step % DEFAULT_DISCOVER_EVERY == 0 {
            eng.discover_pass();
        }
    }
    *cache = std::mem::take(&mut eng.cache);
    S1Life { recs, tune: eng.state.self_tune.clone(), starts }
}

// ------------------------------------------------------------ independent re-implementation of the S1 rule

#[derive(Clone, Debug)]
struct TB {
    beta: u32,
    r: i64,
    c: i64,
}

/// The pre-registered rule, written again from the text (not from `self_tune::plan`): (promotion (from, to), beta,
/// mode) at the start of block k, given the earlier blocks, the incumbent and the block of the latest promotion.
fn replan(blocks: &[TB], k: usize, inc: u32, since: Option<usize>) -> (Option<(u32, u32)>, u32, &'static str) {
    let vals = |b: u32| -> Vec<f64> { blocks.iter().filter(|x| x.beta == b).map(|x| x.r as f64 / x.c.max(1) as f64).collect() };
    let m = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let var = |v: &[f64]| {
        let mm = m(v);
        if v.len() > 1 { v.iter().map(|x| (x - mm).powi(2)).sum::<f64>() / (v.len() - 1) as f64 } else { 0.0 }
    };
    let vi = vals(inc);
    let mut promo: Option<(u32, f64)> = None;
    for &g in GRID.iter() {
        let va = vals(g);
        if g == inc || va.len() < MIN_BLOCKS || vi.is_empty() {
            continue;
        }
        let (na, ni) = (va.len() as f64, vi.len() as f64);
        let sp2 = ((na - 1.0) * var(&va) + (ni - 1.0) * var(&vi)) / (na + ni - 2.0);
        let se = (sp2 * (1.0 / na + 1.0 / ni)).sqrt();
        if m(&va) - m(&vi) > se && promo.map_or(true, |(_, pm)| m(&va) > pm) {
            promo = Some((g, m(&va)));
        }
    }
    let inc2 = promo.map_or(inc, |p| p.0);
    let since2 = if promo.is_some() { Some(k) } else { since };
    let p = promo.map(|x| (inc, x.0));
    if k < 6 {
        return (p, GRID[(START + k) % 6], "forced");
    }
    if let Some(s) = since2 {
        if (k - s) % 4 != 3 {
            return (p, inc2, "incumbent");
        }
    }
    let n_all = blocks.len() as f64;
    let mut best = (f64::NEG_INFINITY, 0u32);
    for &g in GRID.iter() {
        let bs: Vec<&TB> = blocks.iter().filter(|x| x.beta == g).collect();
        let s = if bs.is_empty() {
            f64::INFINITY
        } else {
            let r: i64 = bs.iter().map(|x| x.r).sum();
            let c: i64 = bs.iter().map(|x| x.c).sum();
            r as f64 / c.max(1) as f64 + C * (2.0 * n_all.ln() / bs.len() as f64).sqrt()
        };
        if s > best.0 {
            best = (s, g);
        }
    }
    (p, best.1, "ucb")
}

// ------------------------------------------------------------ helpers

fn rpe(r: &[Rec]) -> f64 {
    let (a, b) = r.iter().fold((0i64, 0i64), |(a, b), x| (a + x.reward, b + x.cost));
    a as f64 / b.max(1) as f64
}
fn sums(r: &[Rec]) -> (i64, i64) {
    r.iter().fold((0i64, 0i64), |(a, b), x| (a + x.reward, b + x.cost))
}
fn mean(x: &[f64]) -> f64 {
    x.iter().sum::<f64>() / x.len().max(1) as f64
}
fn sd(x: &[f64]) -> f64 {
    let m = mean(x);
    (x.iter().map(|v| (v - m) * (v - m)).sum::<f64>() / (x.len() as f64 - 1.0).max(1.0)).sqrt()
}
/// Two-sided 95% t quantiles for small df (n - 1).
fn tq(df: usize) -> f64 {
    const T: [f64; 30] = [12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160, 2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086, 2.080, 2.074, 2.069, 2.064, 2.060, 2.056, 2.052, 2.048, 2.045, 2.042];
    if df == 0 { f64::NAN } else if df <= 30 { T[df - 1] } else { 1.96 }
}
fn ci(x: &[f64]) -> String {
    let m = mean(x);
    let h = tq(x.len().saturating_sub(1)) * sd(x) / (x.len() as f64).sqrt();
    let w = x.iter().filter(|v| **v > 1e-12).count();
    let l = x.iter().filter(|v| **v < -1e-12).count();
    format!("{m:+.3} [{:+.3}, {:+.3}] ({w}/{}/{l})", m - h, m + h, x.len() - w - l)
}
fn slice(r: &[Rec], a: usize, b: usize) -> &[Rec] {
    &r[a.min(r.len())..b.min(r.len())]
}

// ------------------------------------------------------------ one world

struct BlockRow {
    k: usize,
    beta: u32,
    mode: String,
    inc: u32,
    promoted: bool,
    steps: usize,
    reward: i64,
    cost: i64,
    wrong: usize,
    skips: usize,
    /// B1 with each grid beta over the same steps: (reward, energy, steps covered).
    b1: [(i64, i64, usize); 6],
    b1p: (i64, i64, usize),
    equiv: bool,
}

struct World {
    seed: u64,
    point: usize,
    s1: f64,
    b1: [f64; 6],
    b1p: f64,
    b1_recs: Vec<Vec<Rec>>,
    s1_recs: Vec<Rec>,
    blocks: Vec<BlockRow>,
    promos: Vec<(usize, u32, u32)>,
    /// bug-check counts: (checked, mismatched)
    chk_beta: (usize, usize),
    chk_equiv: (usize, usize),
    chk_sums: (usize, usize),
    chk_carry: (usize, usize),
    chk_replan: (usize, usize),
    /// counterfactual from S1's state at block 6: (B1 best from genesis over steps >= 1200, from S1 state, from S1
    /// state with B1's rate counters) reward per energy over the rest of the life; best beta index
    cf: Option<(f64, f64, f64)>,
    best: usize,
}

fn world(seed: u64, point: usize) -> World {
    let (_, pen, cost) = POINTS[point];
    let cfg = WTCfg { penalty_pm: pen, cost_pm: cost, ..WTCfg::new(seed, DEFAULT_BUDGET) };
    let mut cache = ToolCache::new();
    let big = 1_000_000;
    let s1 = run_s1(&cfg, &mut cache);
    let b1_recs: Vec<Vec<Rec>> = GRID.iter().map(|g| run_fixed(&cfg, b1_cfg(*g), None, big, &mut cache)).collect();
    let b1p_recs = run_fixed(&cfg, b1p_cfg(), None, big, &mut cache);
    let b1: [f64; 6] = std::array::from_fn(|i| rpe(&b1_recs[i]));
    let best = (0..6).fold(0, |bi, i| if b1[i] > b1[bi] { i } else { bi });
    let tune = &s1.tune;
    let n = s1.recs.len();
    // bug check: every step's beta is the block's beta
    let mut chk_beta = (0, 0);
    for (i, r) in s1.recs.iter().enumerate() {
        chk_beta.0 += 1;
        if tune.blocks.get(i / BLOCK as usize).map(|b| b.beta_milli) != Some(r.beta) {
            chk_beta.1 += 1;
        }
    }
    // bug check: block sums; block equals B1 with its beta from the same state; state carried
    let (mut chk_equiv, mut chk_sums, mut chk_carry) = ((0, 0), (0, 0), (0, 0));
    let mut rows = vec![];
    let mut tbs: Vec<TB> = vec![];
    let mut chk_replan = (0, 0);
    let (mut inc, mut since) = (GRID[START], None::<usize>);
    let mut promos = vec![];
    for (k, b) in tune.blocks.iter().enumerate() {
        let (a, z) = (k * BLOCK as usize, ((k + 1) * BLOCK as usize).min(n));
        let seg = slice(&s1.recs, a, z);
        let (r, c) = sums(seg);
        chk_sums.0 += 1;
        if (r, c, seg.len() as u32) != (b.reward, b.cost, b.steps) || b.outcomes.len() != seg.len() {
            chk_sums.1 += 1;
        }
        let st = &s1.starts[k];
        chk_carry.0 += 1;
        let (pr, pc) = sums(&s1.recs[..a]);
        let cells: u32 = st.by_plan.values().map(|c| c.n).sum();
        let att = s1.recs[..a].iter().filter(|x| x.plan.is_some()).count() as u32;
        let file_n: u32 = st.files.values().flat_map(|m| m.values()).map(|c| c.n).sum();
        let carried = st.step as usize == a && st.total_reward == pr && st.total_cost == pc && (st.right + st.wrong + st.skips + st.no_answer) as usize == a && cells == att && file_n == att && st.self_tune.blocks.len() == k + 1;
        if !carried {
            chk_carry.1 += 1;
        }
        let cf = run_fixed(&cfg, b1_cfg(b.beta_milli), Some(st), seg.len() as u64, &mut ToolCache::new());
        chk_equiv.0 += 1;
        let same = cf.iter().map(|x| (x.plan, x.reward, x.cost)).collect::<Vec<_>>() == seg.iter().map(|x| (x.plan, x.reward, x.cost)).collect::<Vec<_>>();
        if !same {
            chk_equiv.1 += 1;
        }
        // independent re-derivation of the pick and the promotion
        let (p, beta, mode) = replan(&tbs, k, inc, since);
        let logged_promo = tune.promotions.iter().find(|x| x.k as usize == k).map(|x| (x.from_milli, x.to_milli));
        chk_replan.0 += 1;
        if p != logged_promo || beta != b.beta_milli || mode != b.mode {
            chk_replan.1 += 1;
        }
        if let Some((f, t)) = logged_promo {
            inc = t;
            since = Some(k);
            promos.push((k, f, t));
        }
        tbs.push(TB { beta: b.beta_milli, r, c });
        let cover = |v: &[Rec]| -> (i64, i64, usize) {
            let s = slice(v, a, z);
            let (r, c) = sums(s);
            (r, c, s.len())
        };
        rows.push(BlockRow {
            k,
            beta: b.beta_milli,
            mode: b.mode.clone(),
            inc: st.self_tune.incumbent_milli,
            promoted: logged_promo.is_some(),
            steps: seg.len(),
            reward: r,
            cost: c,
            wrong: seg.iter().filter(|x| x.wrong).count(),
            skips: seg.iter().filter(|x| x.skip).count(),
            b1: std::array::from_fn(|i| cover(&b1_recs[i])),
            b1p: cover(&b1p_recs),
            equiv: same,
        });
    }
    // counterfactual from the state at the start of block 6
    let cf = if s1.starts.len() > 6 {
        let a = 6 * BLOCK as usize;
        let gb = &b1_recs[best];
        let from_gen = rpe(slice(gb, a, gb.len()));
        // the state at block 6 start, before its pick was applied, is starts[6] minus the pick; the pick only
        // changes self_tune, which B1 does not read
        let st = &s1.starts[6];
        let cont = rpe(&run_fixed(&cfg, b1_cfg(GRID[best]), Some(st), big, &mut ToolCache::new()));
        let mut st2 = st.clone();
        let (gr, gc) = sums(slice(gb, 0, a));
        st2.total_reward = gr;
        st2.total_cost = gc;
        let reset = rpe(&run_fixed(&cfg, b1_cfg(GRID[best]), Some(&st2), big, &mut ToolCache::new()));
        Some((from_gen, cont, reset))
    } else {
        None
    };
    World { seed, point, s1: rpe(&s1.recs), b1, b1p: rpe(&b1p_recs), b1_recs, s1_recs: s1.recs, blocks: rows, promos, chk_beta, chk_equiv, chk_sums, chk_carry, chk_replan, cf, best }
}

// ------------------------------------------------------------ summary

fn group(b: &BlockRow) -> usize {
    match (b.mode.as_str(), b.beta) {
        ("forced", 2000) => 0,
        ("forced", x) if x > 2000 => 1,
        ("forced", _) => 2,
        ("ucb", _) => 3,
        _ => 4,
    }
}
const GROUPS: [&str; 5] = ["forced block 0 (beta 2, as B1)", "forced beta 4,8,16 (blocks 1-3)", "forced beta 0.5,1 (blocks 4-5)", "ucb", "incumbent"];

fn summary(ws: &[&World], name: &str) {
    let nw = ws.len();
    println!("\n## {name} (penalty {} pm, cost {} pm), {nw} tuning-seed worlds", POINTS[ws[0].point].1, POINTS[ws[0].point].2);
    // life totals
    let s1: Vec<f64> = ws.iter().map(|w| w.s1).collect();
    let b1 = |i: usize| -> Vec<f64> { ws.iter().map(|w| w.b1[i]).collect() };
    let b1p: Vec<f64> = ws.iter().map(|w| w.b1p).collect();
    let bestv: Vec<f64> = ws.iter().map(|w| w.b1[w.best]).collect();
    let d = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x - y).collect::<Vec<f64>>();
    println!("life rpe: S1 {:.3}; B1 {}; B1p {:.3}; best fixed in hindsight {:.3}", mean(&s1), (0..6).map(|i| format!("beta {} {:.3}", bn(GRID[i]), mean(&b1(i)))).collect::<Vec<_>>().join(", "), mean(&b1p), mean(&bestv));
    println!("S1 minus B1 (beta 2): {}; S1 minus B1p: {}; S1 minus best fixed: {}; B1p minus B1 (beta 2): {}", ci(&d(&s1, &b1(2))), ci(&d(&s1, &b1p)), ci(&d(&s1, &bestv)), ci(&d(&b1p, &b1(2))));
    let bc: Vec<String> = (0..6).map(|i| format!("{} {}", bn(GRID[i]), ws.iter().filter(|w| w.best == i).count())).collect();
    println!("best fixed beta per world: {}", bc.join(", "));
    let steps = |w: &World| w.s1_recs.len() as f64;
    println!("life length (steps): S1 {:.0}; B1 {}", mean(&ws.iter().map(|w| steps(w)).collect::<Vec<_>>()), (0..6).map(|i| format!("{} {:.0}", bn(GRID[i]), mean(&ws.iter().map(|w| w.b1_recs[i].len() as f64).collect::<Vec<_>>()))).collect::<Vec<_>>().join(", "));
    // bug checks
    let tot = |f: &dyn Fn(&World) -> (usize, usize)| ws.iter().fold((0, 0), |a, w| (a.0 + f(w).0, a.1 + f(w).1));
    let (b, e, s, c, r) = (tot(&|w| w.chk_beta), tot(&|w| w.chk_equiv), tot(&|w| w.chk_sums), tot(&|w| w.chk_carry), tot(&|w| w.chk_replan));
    println!("BUG CHECKS (checked / mismatched): per-step beta = block beta {}/{}; block = B1 with its beta from the same state (plans, reward, energy) {}/{}; block reward/energy/steps/outcomes = sum of its steps {}/{}; state carried at block start (step, totals, counts, cells, file keys, blocks) {}/{}; pick + promotion re-derived independently {}/{}", b.0, b.1, e.0, e.1, s.0, s.1, c.0, c.1, r.0, r.1);
    // decomposition by group: (C_g / C) (rpe_g - R)
    for (ri, rname) in [(None, "B1 (beta 2)"), (Some(()), "best fixed beta")] {
        let mut contrib = [0.0f64; 5];
        let mut share = [0.0f64; 5];
        let mut tot_d = 0.0;
        for w in ws {
            let rref = if ri.is_none() { w.b1[2] } else { w.b1[w.best] };
            let ctot: i64 = w.blocks.iter().map(|b| b.cost).sum();
            for b in &w.blocks {
                let g = group(b);
                let rb = b.reward as f64 / b.cost.max(1) as f64;
                contrib[g] += b.cost as f64 / ctot as f64 * (rb - rref) / nw as f64;
                share[g] += b.cost as f64 / ctot as f64 / nw as f64;
            }
            tot_d += (w.s1 - rref) / nw as f64;
        }
        println!("decomposition of S1 minus {rname} = {tot_d:+.3} into (energy share of group) x (group rpe - reference): {}", (0..5).map(|g| format!("{} {:+.3} (energy share {:.3})", GROUPS[g], contrib[g], share[g])).collect::<Vec<_>>().join("; "));
    }
    // pooled group rpe vs B1 with the same beta over the same steps
    for g in 0..5 {
        let (mut r, mut c, mut br, mut bc, mut b2r, mut b2c, mut bbr, mut bbc, mut nb, mut cov) = (0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0, 0);
        for w in ws {
            for b in w.blocks.iter().filter(|b| group(b) == g) {
                let i = GRID.iter().position(|x| *x == b.beta).unwrap();
                nb += 1;
                if b.b1[i].2 == b.steps && b.b1[2].2 == b.steps && b.b1[w.best].2 == b.steps {
                    cov += 1;
                    r += b.reward;
                    c += b.cost;
                    br += b.b1[i].0;
                    bc += b.b1[i].1;
                    b2r += b.b1[2].0;
                    b2c += b.b1[2].1;
                    bbr += b.b1[w.best].0;
                    bbc += b.b1[w.best].1;
                }
            }
        }
        let f = |a: i64, b: i64| a as f64 / b.max(1) as f64;
        println!("  {}: {nb} blocks ({cov} with all three B1 lives covering the same steps): pooled rpe S1 {:.3}, B1 same beta same steps {:.3}, B1 beta 2 same steps {:.3}, B1 best beta same steps {:.3}", GROUPS[g], f(r, c), f(br, bc), f(b2r, b2c), f(bbr, bbc));
    }
    // stitched counterfactual: every S1 block as B1 with that block's beta played it at those steps
    let (mut st_d, mut hy_d, mut cnt) = (vec![], vec![], 0);
    for w in ws {
        if w.blocks.iter().all(|b| {
            let i = GRID.iter().position(|x| *x == b.beta).unwrap();
            b.b1[i].2 == b.steps
        }) {
            cnt += 1;
            let (r, c) = w.blocks.iter().fold((0i64, 0i64), |a, b| {
                let i = GRID.iter().position(|x| *x == b.beta).unwrap();
                (a.0 + b.b1[i].0, a.1 + b.b1[i].1)
            });
            let stitched = r as f64 / c.max(1) as f64;
            st_d.push(stitched - w.b1[2]);
            hy_d.push(w.s1 - stitched);
        }
    }
    println!("stitched life (each S1 block replaced by the fixed-beta B1 life at the same steps; {cnt} of {nw} worlds fully covered): stitched minus B1 (beta 2) {} [the beta choices]; S1 minus stitched {} [carried state]", ci(&st_d), ci(&hy_d));
    // persistent damage: counterfactual from S1's state at block 6
    let cfs: Vec<(f64, f64, f64)> = ws.iter().filter_map(|w| w.cf).collect();
    let a: Vec<f64> = cfs.iter().map(|x| x.1 - x.0).collect();
    let b2: Vec<f64> = cfs.iter().map(|x| x.2 - x.0).collect();
    let c2: Vec<f64> = cfs.iter().map(|x| x.1 - x.2).collect();
    println!("from step 1200 to the end of life with the world's best fixed beta ({} worlds): from genesis {:.3}; from S1's state at block 6 {:.3}; same with B1's rate counters {:.3}. S1 state minus genesis {}; rate-reset minus genesis {}; S1 state minus rate-reset {}", cfs.len(), mean(&cfs.iter().map(|x| x.0).collect::<Vec<_>>()), mean(&cfs.iter().map(|x| x.1).collect::<Vec<_>>()), mean(&cfs.iter().map(|x| x.2).collect::<Vec<_>>()), ci(&a), ci(&b2), ci(&c2));
    // negative lifetime rate share
    let nr = |v: &[Rec]| v.iter().filter(|x| x.neg_rate).count() as f64 / v.len().max(1) as f64;
    println!("share of steps with the lifetime realized rate below 0 (the skip bar is then below 0): S1 {:.3}; B1 {}", mean(&ws.iter().map(|w| nr(&w.s1_recs)).collect::<Vec<_>>()), (0..6).map(|i| format!("{} {:.3}", bn(GRID[i]), mean(&ws.iter().map(|w| nr(&w.b1_recs[i])).collect::<Vec<_>>()))).collect::<Vec<_>>().join(", "));
    let wr = |v: &[Rec]| 100.0 * v.iter().filter(|x| x.wrong).count() as f64 / v.len().max(1) as f64;
    let sk = |v: &[Rec]| v.iter().filter(|x| x.skip).count() as f64 / v.len().max(1) as f64;
    println!("wrong per 100 / skip share: S1 {:.2} / {:.3}; B1 {}", mean(&ws.iter().map(|w| wr(&w.s1_recs)).collect::<Vec<_>>()), mean(&ws.iter().map(|w| sk(&w.s1_recs)).collect::<Vec<_>>()), (0..6).map(|i| format!("{} {:.2} / {:.3}", bn(GRID[i]), mean(&ws.iter().map(|w| wr(&w.b1_recs[i])).collect::<Vec<_>>()), mean(&ws.iter().map(|w| sk(&w.b1_recs[i])).collect::<Vec<_>>()))).collect::<Vec<_>>().join(", "));
    // learning curve of fixed-beta lives: per-block rpe by block index
    println!("learning curve, B1 fixed beta: pooled rpe per block index k (worlds with that block); and S1 per block (mode mix)");
    let maxk = ws.iter().map(|w| w.b1_recs.iter().map(|v| v.len()).max().unwrap_or(0)).max().unwrap_or(0) / BLOCK as usize + 1;
    print!("  k");
    for g in GRID {
        print!("\tB1 {}", bn(g));
    }
    println!("\tS1\tS1 beta mix");
    for k in 0..maxk {
        print!("  {k}");
        for i in 0..6 {
            let (r, c, m) = ws.iter().fold((0i64, 0i64, 0), |a, w| {
                let s = slice(&w.b1_recs[i], k * BLOCK as usize, (k + 1) * BLOCK as usize);
                if s.is_empty() { a } else { let (r, c) = sums(s); (a.0 + r, a.1 + c, a.2 + 1) }
            });
            if m > 0 { print!("\t{:.3} ({m})", r as f64 / c.max(1) as f64) } else { print!("\t-") }
        }
        let bs: Vec<&BlockRow> = ws.iter().filter_map(|w| w.blocks.get(k)).collect();
        let (r, c) = bs.iter().fold((0i64, 0i64), |a, b| (a.0 + b.reward, a.1 + b.cost));
        let mix: Vec<String> = GRID.iter().filter_map(|g| { let n = bs.iter().filter(|b| b.beta == *g).count(); (n > 0).then(|| format!("{}x{n}", bn(*g))) }).collect();
        if bs.is_empty() { println!("\t-\t-") } else { println!("\t{:.3} ({})\t{}", r as f64 / c.max(1) as f64, bs.len(), mix.join(" ")) }
    }
    // time confound: B1(beta) at the forced position of beta vs B1(beta) over its whole life, and the ranking
    let mut bias = vec![vec![]; 6];
    let mut late = vec![vec![]; 6];
    let (mut agree_forced, mut agree_s1, mut agree_late) = (0, 0, 0);
    for w in ws {
        let mut fv = [f64::NAN; 6];
        let mut lv = [f64::NAN; 6];
        for i in 0..6 {
            let p = forced_pos(i);
            let s = slice(&w.b1_recs[i], p * BLOCK as usize, (p + 1) * BLOCK as usize);
            fv[i] = rpe(s);
            bias[i].push(fv[i] - w.b1[i]);
            let s2 = slice(&w.b1_recs[i], 5 * BLOCK as usize, 6 * BLOCK as usize);
            lv[i] = rpe(s2);
            late[i].push(lv[i] - w.b1[i]);
        }
        let am = |v: &[f64]| (0..6).fold(0, |bi, i| if v[i] > v[bi] { i } else { bi });
        agree_forced += (am(&fv) == w.best) as usize;
        agree_late += (am(&lv) == w.best) as usize;
        let sv: Vec<f64> = (0..6).map(|i| w.blocks.iter().find(|b| b.k == forced_pos(i)).map_or(f64::NEG_INFINITY, |b| b.reward as f64 / b.cost.max(1) as f64)).collect();
        agree_s1 += (am(&sv) == w.best) as usize;
    }
    println!("time confound: B1(beta) rpe in the block where S1 forces that beta minus B1(beta) whole-life rpe: {}", (0..6).map(|i| format!("beta {} (block {}) {}", bn(GRID[i]), forced_pos(i), ci(&bias[i]))).collect::<Vec<_>>().join("; "));
    println!("  same at one common block (block 5) for every beta: {}", (0..6).map(|i| format!("beta {} {}", bn(GRID[i]), ci(&late[i]))).collect::<Vec<_>>().join("; "));
    println!("  argmax over betas equals the world's best fixed beta: using B1(beta) at its forced block {agree_forced}/{nw}; using B1(beta) all at block 5 {agree_late}/{nw}; using S1's own forced blocks {agree_s1}/{nw}");
    // noise: within-life sd of per-block rpe (full blocks, k >= 6) for B1 fixed beta vs between-beta life gaps
    let mut sds = vec![vec![]; 6];
    for w in ws {
        for i in 0..6 {
            let v: Vec<f64> = (6..).map(|k| slice(&w.b1_recs[i], k * BLOCK as usize, (k + 1) * BLOCK as usize)).take_while(|s| s.len() == BLOCK as usize).map(rpe).collect();
            if v.len() > 1 {
                sds[i].push(sd(&v));
            }
        }
    }
    let gap: Vec<f64> = ws.iter().map(|w| w.b1[w.best] - w.b1[2]).collect();
    println!("noise: within-life sd of per-block rpe (B1 fixed beta, full blocks from block 6): {}; mean gap best fixed minus beta 2: {:.3}", (0..6).map(|i| format!("{} {:.3}", bn(GRID[i]), mean(&sds[i]))).collect::<Vec<_>>().join(", "), mean(&gap));
    // promotions: to a beta whose fixed life is worse than the replaced incumbent's
    let (mut np, mut worse) = (0, 0);
    let mut fin = [0usize; 6];
    for w in ws {
        for (_, f, t) in &w.promos {
            np += 1;
            let (fi, ti) = (GRID.iter().position(|x| x == f).unwrap(), GRID.iter().position(|x| x == t).unwrap());
            worse += (w.b1[ti] < w.b1[fi]) as usize;
        }
        let inc = w.promos.last().map_or(GRID[START], |p| p.2);
        fin[GRID.iter().position(|x| *x == inc).unwrap()] += 1;
    }
    println!("promotions: {np} ({:.2} per life), {worse} to a beta whose fixed-beta life was worse than the replaced incumbent's; final incumbent {}", np as f64 / nw as f64, (0..6).map(|i| format!("{} {}", bn(GRID[i]), fin[i])).collect::<Vec<_>>().join(", "));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (a, b): (u64, u64) = match arg(&args, "--seeds") {
        Some(s) => {
            let (a, b) = s.split_once("..").expect("--seeds A..B");
            (a.parse().unwrap(), b.parse().unwrap())
        }
        None => (101, 120),
    };
    assert!(a >= 101 && b <= 120 && a <= b, "the S1 diagnosis runs on the tuning seeds 101..120 only (report seeds are never run)");
    let dir = arg(&args, "--out-dir").unwrap_or_else(|| ".".into());
    let jobs: Vec<(u64, usize)> = (a..=b).flat_map(|s| (0..POINTS.len()).map(move |p| (s, p))).collect();
    let ws: Vec<World> = jobs.par_iter().map(|&(s, p)| {
        let w = world(s, p);
        eprintln!("seed {s} {} done", POINTS[p].0);
        w
    }).collect();
    let mut tsv = String::from("seed\tpoint\tblock\tbeta\tmode\tincumbent\tpromoted_at_start\tsteps\treward\tenergy\trpe\twrong\tskips\tb1_0.5_rpe\tb1_1_rpe\tb1_2_rpe\tb1_4_rpe\tb1_8_rpe\tb1_16_rpe\tb1p_rpe\tb1_steps_covered(0.5;1;2;4;8;16;p)\tequal_to_b1_same_state\n");
    let f = |x: (i64, i64, usize)| if x.2 == 0 { "-".to_string() } else { format!("{:.4}", x.0 as f64 / x.1.max(1) as f64) };
    for w in &ws {
        for r in &w.blocks {
            let cov: Vec<String> = r.b1.iter().map(|x| x.2.to_string()).chain(std::iter::once(r.b1p.2.to_string())).collect();
            tsv.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.4}\t{}\t{}\t{}\t{}\t{}\n", w.seed, POINTS[w.point].0, r.k, bn(r.beta), r.mode, bn(r.inc), r.promoted, r.steps, r.reward, r.cost, r.reward as f64 / r.cost.max(1) as f64, r.wrong, r.skips, r.b1.iter().map(|x| f(*x)).collect::<Vec<_>>().join("\t"), f(r.b1p), format!("{}\t{}", cov.join(";"), r.equiv)));
        }
    }
    let path = std::path::Path::new(&dir).join(format!("s1_diag_blocks_seeds{a}-{b}.tsv"));
    std::fs::write(&path, tsv).expect("write the block TSV");
    println!("# S1 diagnosis on tuning seeds {a}..{b} (not report seeds; a diagnosis, not a result). Block rows: {}", path.display());
    println!("# rpe = reward per energy. CIs: paired 95% t over worlds (wins/ties/losses).");
    for p in 0..POINTS.len() {
        let v: Vec<&World> = ws.iter().filter(|w| w.point == p).collect();
        summary(&v, POINTS[p].0);
    }
}
