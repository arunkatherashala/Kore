//! Non-LLM learners bake-off (docs/LEARNERS.md, pre-registered).
//!
//! Every learner is a small from-scratch online classifier: `predict` returns a probability per class,
//! `learn` takes the true class. The research harness is `bench`; `tools` exposes only the learners that
//! passed the pre-registered win rule. The spiking model (L4) is a simulation of leaky integrate-and-fire
//! units with STDP, nothing more.

#![allow(dead_code)]

pub mod bench;
pub mod models;
pub mod tasks;
pub mod tools;
#[cfg(test)]
mod tests;

/// Seeded splitmix64 PRNG (deterministic per seed, no crates).
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in [0, 1).
    pub fn f(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    pub fn normal(&mut self) -> f64 {
        let u1 = self.f().max(1e-300);
        let u2 = self.f();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// An online K-class learner.
pub trait Learner: Send {
    fn predict(&mut self, x: &[f64]) -> Vec<f64>;
    fn learn(&mut self, x: &[f64], y: usize);
    /// Bytes of learner state (parameters and stored samples).
    fn state_bytes(&self) -> usize;
    /// Flat parameter vector for persistence (None: not persistable).
    fn params(&self) -> Option<Vec<f64>> {
        None
    }
    fn set_params(&mut self, _p: &[f64]) -> Result<(), String> {
        Err("not persistable".into())
    }
}

/// A learner and its knobs.
#[derive(Clone, Debug, PartialEq)]
pub enum Spec {
    Majority,
    Last,
    FreqRec { lambda: f64 },
    Logit { lr: f64 },
    Mlp { hidden: usize, relu: bool, lr: f64 },
    Knn { k: usize },
    Lif { hidden: usize, a_plus: f64, linear: bool },
    Oja { eta: f64, beta: f64 },
}

impl Spec {
    pub fn family(&self) -> &'static str {
        match self {
            Spec::Majority => "L0a majority",
            Spec::Last => "L0b last-value",
            Spec::FreqRec { .. } => "L0c freq-recency",
            Spec::Logit { .. } => "L1 logistic",
            Spec::Mlp { .. } => "L2 MLP",
            Spec::Knn { .. } => "L3 kNN",
            Spec::Lif { .. } => "L4 LIF+STDP",
            Spec::Oja { .. } => "L5 Oja",
        }
    }
    pub fn is_baseline(&self) -> bool {
        matches!(self, Spec::Majority | Spec::Last | Spec::FreqRec { .. })
    }
    pub fn build(&self, d: usize, k: usize, seed: u64) -> Box<dyn Learner> {
        use models::*;
        match *self {
            Spec::Majority => Box::new(Counts::new(k, 1.0)),
            Spec::Last => Box::new(LastValue::new(k)),
            Spec::FreqRec { lambda } => Box::new(Counts::new(k, lambda)),
            Spec::Logit { lr } => Box::new(Logit::new(d, k, lr)),
            Spec::Mlp { hidden, relu, lr } => Box::new(Mlp::new(d, k, hidden, relu, lr, seed)),
            Spec::Knn { k: kk } => Box::new(Knn::new(d, k, kk, 1000)),
            Spec::Lif { hidden, a_plus, linear } => Box::new(Lif::new(d, k, hidden, a_plus, linear, seed)),
            Spec::Oja { eta, beta } => Box::new(Oja::new(d, k, eta, beta)),
        }
    }
}

/// Pre-registered tuning grids, one list per family.
pub fn grids() -> Vec<Vec<Spec>> {
    let mut g = vec![
        vec![Spec::Majority],
        vec![Spec::Last],
        [0.9, 0.97, 0.99].iter().map(|&lambda| Spec::FreqRec { lambda }).collect(),
        [0.01, 0.05, 0.2].iter().map(|&lr| Spec::Logit { lr }).collect(),
    ];
    let mut mlp = vec![];
    for relu in [true, false] {
        for lr in [0.02, 0.1] {
            mlp.push(Spec::Mlp { hidden: 16, relu, lr });
        }
    }
    g.push(mlp);
    g.push([5, 15, 31].iter().map(|&k| Spec::Knn { k }).collect());
    let mut lif = vec![];
    for hidden in [16, 48] {
        for a_plus in [0.01, 0.05] {
            for linear in [false, true] {
                lif.push(Spec::Lif { hidden, a_plus, linear });
            }
        }
    }
    g.push(lif);
    let mut oja = vec![];
    for eta in [0.01, 0.05, 0.2] {
        for beta in [1.0, 5.0] {
            oja.push(Spec::Oja { eta, beta });
        }
    }
    g.push(oja);
    g
}

/// Mean and 95% half-width (t(0.975, n-1); n = 10 gives 2.262).
pub fn mean_ci(v: &[f64]) -> (f64, f64) {
    let n = v.len() as f64;
    let m = v.iter().sum::<f64>() / n;
    if v.len() < 2 {
        return (m, 0.0);
    }
    let var = v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (n - 1.0);
    let t = match v.len() {
        10 => 2.262,
        5 => 2.776,
        _ => 1.96,
    };
    (m, t * (var / n).sqrt())
}

pub fn softmax(z: &mut [f64]) {
    let m = z.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let mut s = 0.0;
    for v in z.iter_mut() {
        *v = (*v - m).exp();
        s += *v;
    }
    for v in z.iter_mut() {
        *v /= s;
    }
}

pub fn argmax(p: &[f64]) -> usize {
    let mut b = 0;
    for i in 1..p.len() {
        if p[i] > p[b] {
            b = i;
        }
    }
    b
}
