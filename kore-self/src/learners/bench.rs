//! Bake-off harness: tune on seeds 101..105, report on seeds 1..10, apply the win rule.

use super::tasks::{self, Stream, DRIFT_AT};
use super::{argmax, grids, mean_ci, Spec};
use std::time::Instant;

pub const TUNE: [u64; 5] = [101, 102, 103, 104, 105];
pub const REPORT: [u64; 10] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];

#[derive(Clone, Debug, Default)]
pub struct ClsRun {
    pub acc: f64,
    pub brier: f64,
    pub logloss: f64,
    pub post_acc: f64,
    pub recovery: f64,
    pub ms_per_10k: f64,
    pub bytes: f64,
}

/// Prequential run: predict, score, then learn. Also returns per-step surprise (-ln p of the truth).
pub fn run_cls(s: &Stream, d: usize, k: usize, spec: &Spec, seed: u64) -> (ClsRun, Vec<f64>) {
    let mut l = spec.build(d, k, seed);
    let t0 = Instant::now();
    let (mut ok, mut brier, mut ll) = (Vec::with_capacity(s.len()), 0.0, 0.0);
    let mut surprise = Vec::with_capacity(s.len());
    for (x, y) in s {
        let p = l.predict(x);
        ok.push(argmax(&p) == *y);
        brier += p.iter().enumerate().map(|(c, v)| (v - if c == *y { 1.0 } else { 0.0 }).powi(2)).sum::<f64>();
        let sp = -p[*y].max(1e-6).ln();
        ll += sp;
        surprise.push(sp);
        l.learn(x, *y);
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let n = s.len() as f64;
    let frac = |a: usize, b: usize| ok[a..b].iter().filter(|&&v| v).count() as f64 / (b - a) as f64;
    let mut r = ClsRun {
        acc: frac(0, s.len()),
        brier: brier / n,
        logloss: ll / n,
        ms_per_10k: ms * 10_000.0 / n,
        bytes: l.state_bytes() as f64,
        ..Default::default()
    };
    if s.len() >= DRIFT_AT + 500 {
        r.post_acc = frac(DRIFT_AT, DRIFT_AT + 500);
        let pre = frac(DRIFT_AT - 500, DRIFT_AT);
        r.recovery = 2500.0;
        for t in DRIFT_AT + 99..s.len().min(DRIFT_AT + 2500) {
            if frac(t - 99, t + 1) >= 0.9 * pre {
                r.recovery = (t - DRIFT_AT) as f64;
                break;
            }
        }
    }
    (r, surprise)
}

fn par<T: Send>(seeds: &[u64], f: impl Fn(u64) -> T + Sync) -> Vec<T> {
    std::thread::scope(|sc| {
        let hs: Vec<_> = seeds.iter().map(|&s| { let f = &f; sc.spawn(move || f(s)) }).collect();
        hs.into_iter().map(|h| h.join().expect("bench thread")).collect()
    })
}

fn cls_task(task: &str, seed: u64) -> (Stream, usize, usize) {
    match task {
        "T1" => tasks::t1(seed),
        "T2" => tasks::t2(seed, false),
        _ => tasks::t2(seed, true),
    }
}

fn primary(task: &str, r: &ClsRun) -> f64 {
    if task == "T4" { r.post_acc } else { r.acc }
}

/// Best spec of a family on the tuning seeds (higher primary is better).
pub fn tune(task: &str, grid: &[Spec]) -> Spec {
    let mut best = (f64::NEG_INFINITY, grid[0].clone());
    for spec in grid {
        let v = par(&TUNE, |s| { let (st, d, k) = cls_task(task, s); primary(task, &run_cls(&st, d, k, spec, s).0) });
        let m = v.iter().sum::<f64>() / v.len() as f64;
        if m > best.0 {
            best = (m, spec.clone());
        }
    }
    best.1
}

// ── T3 ──
pub struct T3Series {
    score: Vec<f64>, // indexed by raw time; 0 before it is defined
    change: usize,
}

pub fn t3_series(spec: &Spec, seed: u64) -> (Vec<T3Series>, f64, f64) {
    let (mut out, mut ms, mut bytes) = (vec![], 0.0, 0.0);
    for st in 0..10 {
        let (raw, change) = tasks::t3_raw(seed, st);
        let bins = tasks::t3_bins(&raw);
        let s = tasks::t3_stream(&bins);
        let (r, sp) = run_cls(&s, 24, 8, spec, seed * 100 + st);
        ms += r.ms_per_10k / 10.0;
        bytes += r.bytes / 10.0;
        let mut score = vec![0.0; raw.len()];
        for t in 22..raw.len() {
            // surprise index i corresponds to raw time i + 3
            score[t] = sp[t - 22..=t - 3].iter().sum::<f64>() / 20.0;
        }
        out.push(T3Series { score, change });
    }
    (out, ms, bytes)
}

/// (false alarms per 1000 pre-change steps, mean detection delay) for a threshold.
pub fn t3_eval(series: &[T3Series], tau: f64) -> (f64, f64) {
    let (mut fa, mut pre_steps, mut delay) = (0.0, 0.0, 0.0);
    for s in series {
        pre_steps += (s.change - 200) as f64;
        let mut quiet = 0;
        let mut d = 500.0;
        for t in 200..s.score.len() {
            if t < quiet || s.score[t] <= tau {
                continue;
            }
            quiet = t + 50;
            if t < s.change {
                fa += 1.0;
            } else {
                d = ((t - s.change) as f64).min(500.0);
                break;
            }
        }
        delay += d;
    }
    (fa * 1000.0 / pre_steps, delay / series.len() as f64)
}

fn tau_grid() -> impl Iterator<Item = f64> {
    (1..=80).map(|i| i as f64 / 10.0)
}

/// CUSUM reference on raw values (mean/sd from the first 200 points, k = 0.5, reset after an alarm).
pub fn cusum_eval(seed: u64, h: f64) -> (f64, f64) {
    let (mut fa, mut pre_steps, mut delay) = (0.0, 0.0, 0.0);
    for st in 0..10 {
        let (raw, change) = tasks::t3_raw(seed, st);
        let m = raw[..200].iter().sum::<f64>() / 200.0;
        let sd = (raw[..200].iter().map(|x| (x - m).powi(2)).sum::<f64>() / 199.0).sqrt();
        pre_steps += (change - 200) as f64;
        let (mut s, mut quiet, mut d) = (0.0f64, 0, 500.0);
        for t in 200..raw.len() {
            s = (s + (raw[t] - m) / sd - 0.5).max(0.0);
            if t < quiet || s <= h {
                continue;
            }
            s = 0.0;
            quiet = t + 50;
            if t < change {
                fa += 1.0;
            } else {
                d = ((t - change) as f64).min(500.0);
                break;
            }
        }
        delay += d;
    }
    (fa * 1000.0 / pre_steps, delay / 10.0)
}

// ── report ──
pub struct Row {
    pub task: &'static str,
    pub family: &'static str,
    pub spec: String,
    pub prim: (f64, f64),
    pub extra: String,
    pub ms: f64,
    pub bytes: f64,
    pub baseline: bool,
    pub helps: Option<bool>,
}

fn fmt(m: (f64, f64)) -> String {
    format!("{:.3} ± {:.3}", m.0, m.1)
}

/// Run the whole pre-registered bake-off. Returns rows (with the win rule applied) and a markdown report.
pub fn run_all() -> (Vec<Row>, String) {
    let mut rows: Vec<Row> = vec![];
    let mut t1_specs = vec![];
    for task in ["T1", "T2", "T4"] {
        for grid in grids() {
            let spec = tune(task, &grid);
            if task == "T1" {
                t1_specs.push(spec.clone());
            }
            let rs: Vec<ClsRun> = par(&REPORT, |s| { let (st, d, k) = cls_task(task, s); run_cls(&st, d, k, &spec, s).0 });
            let col = |f: &dyn Fn(&ClsRun) -> f64| mean_ci(&rs.iter().map(f).collect::<Vec<_>>());
            let extra = if task == "T4" {
                format!("recovery {} steps; whole-run acc {}", fmt(col(&|r: &ClsRun| r.recovery)), fmt(col(&|r: &ClsRun| r.acc)))
            } else {
                format!("Brier {}; log-loss {}", fmt(col(&|r: &ClsRun| r.brier)), fmt(col(&|r: &ClsRun| r.logloss)))
            };
            rows.push(Row {
                task,
                family: spec.family(),
                spec: format!("{spec:?}"),
                prim: col(&|r: &ClsRun| primary(task, r)),
                extra,
                ms: col(&|r: &ClsRun| r.ms_per_10k).0,
                bytes: col(&|r: &ClsRun| r.bytes).0,
                baseline: spec.is_baseline(),
                helps: None,
            });
        }
    }
    // T3: learner knobs from T1, tau tuned on the tuning seeds for FA <= 1 per 1000
    for spec in &t1_specs {
        let tune_s = par(&TUNE, |s| t3_series(spec, s).0);
        let all: Vec<T3Series> = tune_s.into_iter().flatten().collect();
        let tau = tau_grid().find(|&t| t3_eval(&all, t).0 <= 1.0).unwrap_or(8.0);
        let rep = par(&REPORT, |s| { let (ser, ms, b) = t3_series(spec, s); let (fa, d) = t3_eval(&ser, tau); (fa, d, ms, b) });
        let fa = mean_ci(&rep.iter().map(|r| r.0).collect::<Vec<_>>());
        rows.push(Row {
            task: "T3",
            family: spec.family(),
            spec: format!("{spec:?}, tau {tau:.1}"),
            prim: mean_ci(&rep.iter().map(|r| r.1).collect::<Vec<_>>()),
            extra: format!("false alarms/1000 {}", fmt(fa)),
            ms: rep.iter().map(|r| r.2).sum::<f64>() / 10.0,
            bytes: rep.iter().map(|r| r.3).sum::<f64>() / 10.0,
            baseline: spec.is_baseline(),
            helps: None,
        });
    }
    let h = (1..=60).map(|i| i as f64 / 2.0).find(|&h| {
        let v: Vec<(f64, f64)> = TUNE.iter().map(|&s| cusum_eval(s, h)).collect();
        v.iter().map(|x| x.0).sum::<f64>() / 5.0 <= 1.0
    }).unwrap_or(30.0);
    let cu: Vec<(f64, f64)> = REPORT.iter().map(|&s| cusum_eval(s, h)).collect();
    let cusum_line = format!(
        "CUSUM reference (not a learner, h {h:.1}): delay {}, false alarms/1000 {}",
        fmt(mean_ci(&cu.iter().map(|x| x.1).collect::<Vec<_>>())),
        fmt(mean_ci(&cu.iter().map(|x| x.0).collect::<Vec<_>>()))
    );
    // win rule
    for task in ["T1", "T2", "T3", "T4"] {
        let lower = task == "T3";
        let better = |a: f64, b: f64| if lower { a < b } else { a > b };
        let best0 = rows.iter().filter(|r| r.task == task && r.baseline)
            .fold(None::<(f64, f64)>, |acc, r| match acc { Some(a) if !better(r.prim.0, a.0) => Some(a), _ => Some(r.prim) })
            .unwrap();
        for r in rows.iter_mut().filter(|r| r.task == task && !r.baseline) {
            r.helps = Some(if lower { r.prim.0 + r.prim.1 < best0.0 - best0.1 } else { r.prim.0 - r.prim.1 > best0.0 + best0.1 });
        }
    }
    let mut md = String::from("| Task | Learner | Primary (mean ± 95% CI) | Other | ms/10k | state bytes | Helps |\n|---|---|---|---|---|---|---|\n");
    for r in &rows {
        md.push_str(&format!(
            "| {} | {} `{}` | {} | {} | {:.1} | {:.0} | {} |\n",
            r.task, r.family, r.spec, fmt(r.prim), r.extra, r.ms, r.bytes,
            match r.helps { None => "baseline", Some(true) => "yes", Some(false) => "no" }
        ));
    }
    md.push_str(&format!("\n{cusum_line}\n"));
    (rows, md)
}
