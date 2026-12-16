//! Seeded synthetic task generators with known ground truth (docs/LEARNERS.md).

use super::Rng;

pub type Stream = Vec<(Vec<f64>, usize)>;

pub const N_EVENTS: usize = 5000;
pub const DRIFT_AT: usize = 2500;

fn one_hot_hist(hist: &[usize], k: usize) -> Vec<f64> {
    let mut x = vec![0.0; hist.len() * k];
    for (j, &h) in hist.iter().enumerate() {
        x[j * k + h] = 1.0;
    }
    x
}

/// T1: K = 4 event types, hidden period-6 pattern, 20% random replacement; features = one-hot of last 3.
pub fn t1(seed: u64) -> (Stream, usize, usize) {
    const PAT: [usize; 6] = [0, 1, 0, 2, 0, 3];
    let mut r = Rng::new(seed ^ 0x7431);
    let ev: Vec<usize> = (0..N_EVENTS + 3).map(|t| if r.f() < 0.2 { r.below(4) } else { PAT[t % 6] }).collect();
    let s = (3..ev.len()).map(|t| (one_hot_hist(&ev[t - 3..t], 4), ev[t])).collect();
    (s, 12, 4)
}

pub fn rule_a(x: &[f64]) -> bool {
    (x[0] > 0.5 && x[1] < 0.4) || x[2] > 0.75
}
pub fn rule_b(x: &[f64]) -> bool {
    (x[3] > 0.5 && x[4] < 0.4) || x[5] > 0.75
}

/// T2 (drift = false) and T4 (drift = true, rule changes at DRIFT_AT); 20% label noise.
pub fn t2(seed: u64, drift: bool) -> (Stream, usize, usize) {
    let mut r = Rng::new(seed ^ if drift { 0x7434 } else { 0x7432 });
    let s = (0..N_EVENTS)
        .map(|t| {
            let x: Vec<f64> = (0..6).map(|_| r.f()).collect();
            let truth = if drift && t >= DRIFT_AT { rule_b(&x) } else { rule_a(&x) };
            let y = truth ^ (r.f() < 0.2);
            (x, y as usize)
        })
        .collect();
    (s, 6, 2)
}

/// One T3 stream: (raw values, change point).
pub fn t3_raw(seed: u64, stream: u64) -> (Vec<f64>, usize) {
    let mut r = Rng::new(seed.wrapping_mul(1000).wrapping_add(stream) ^ 0x7433);
    let change = 600 + r.below(801);
    let shift = 1.5 / (1.0f64 - 0.25).sqrt();
    let mut x = 0.0;
    let v = (0..2000)
        .map(|t| {
            let mu = if t >= change { shift } else { 0.0 };
            x = mu + 0.5 * (x - mu) + r.normal();
            x
        })
        .collect();
    (v, change)
}

/// Bin a T3 stream into 8 bins by quantiles of the first 200 points; returns bins.
pub fn t3_bins(v: &[f64]) -> Vec<usize> {
    let mut w: Vec<f64> = v[..200].to_vec();
    w.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let edges: Vec<f64> = (1..8).map(|q| w[q * 200 / 8]).collect();
    v.iter().map(|&x| edges.iter().filter(|&&e| x >= e).count()).collect()
}

/// T3 classification view: features = one-hot of last 3 bins (24 dims), target = next bin.
pub fn t3_stream(bins: &[usize]) -> Stream {
    (3..bins.len()).map(|t| (one_hot_hist(&bins[t - 3..t], 8), bins[t])).collect()
}
