//! The learners L0..L5 (see docs/LEARNERS.md for the frozen design).

use super::{softmax, Learner, Rng};
use std::collections::VecDeque;

fn take(p: &[f64], at: &mut usize, n: usize) -> Result<Vec<f64>, String> {
    if *at + n > p.len() {
        return Err("parameter vector too short".into());
    }
    let v = p[*at..*at + n].to_vec();
    *at += n;
    Ok(v)
}

// ── L0a majority (lambda = 1) and L0c frequency-with-recency (lambda < 1) ──
pub struct Counts {
    c: Vec<f64>,
    lambda: f64,
}
impl Counts {
    pub fn new(k: usize, lambda: f64) -> Self {
        Counts { c: vec![0.0; k], lambda }
    }
}
impl Learner for Counts {
    fn predict(&mut self, _x: &[f64]) -> Vec<f64> {
        let s: f64 = self.c.iter().sum::<f64>() + self.c.len() as f64;
        self.c.iter().map(|v| (v + 1.0) / s).collect()
    }
    fn learn(&mut self, _x: &[f64], y: usize) {
        for v in self.c.iter_mut() {
            *v *= self.lambda;
        }
        self.c[y] += 1.0;
    }
    fn state_bytes(&self) -> usize {
        self.c.len() * 8
    }
    fn params(&self) -> Option<Vec<f64>> {
        Some(self.c.clone())
    }
    fn set_params(&mut self, p: &[f64]) -> Result<(), String> {
        let n = self.c.len();
        self.c = take(p, &mut 0, n)?;
        Ok(())
    }
}

// ── L0b last-value ──
pub struct LastValue {
    k: usize,
    last: Option<usize>,
}
impl LastValue {
    pub fn new(k: usize) -> Self {
        LastValue { k, last: None }
    }
}
impl Learner for LastValue {
    fn predict(&mut self, _x: &[f64]) -> Vec<f64> {
        match self.last {
            None => vec![1.0 / self.k as f64; self.k],
            Some(l) => {
                let rest = 0.2 / (self.k - 1).max(1) as f64;
                (0..self.k).map(|c| if c == l { 0.8 } else { rest }).collect()
            }
        }
    }
    fn learn(&mut self, _x: &[f64], y: usize) {
        self.last = Some(y);
    }
    fn state_bytes(&self) -> usize {
        16
    }
}

// ── L1 online softmax logistic regression ──
pub struct Logit {
    d: usize,
    k: usize,
    w: Vec<f64>, // k * (d + 1), bias last
    lr: f64,
}
impl Logit {
    pub fn new(d: usize, k: usize, lr: f64) -> Self {
        Logit { d, k, w: vec![0.0; k * (d + 1)], lr }
    }
    fn scores(&self, x: &[f64]) -> Vec<f64> {
        let mut z: Vec<f64> = (0..self.k)
            .map(|c| {
                let r = &self.w[c * (self.d + 1)..(c + 1) * (self.d + 1)];
                r[self.d] + r.iter().zip(x).map(|(a, b)| a * b).sum::<f64>()
            })
            .collect();
        softmax(&mut z);
        z
    }
}
impl Learner for Logit {
    fn predict(&mut self, x: &[f64]) -> Vec<f64> {
        self.scores(x)
    }
    fn learn(&mut self, x: &[f64], y: usize) {
        let p = self.scores(x);
        for c in 0..self.k {
            let g = p[c] - if c == y { 1.0 } else { 0.0 };
            let r = &mut self.w[c * (self.d + 1)..(c + 1) * (self.d + 1)];
            for i in 0..self.d {
                r[i] -= self.lr * g * x[i];
            }
            r[self.d] -= self.lr * g;
        }
    }
    fn state_bytes(&self) -> usize {
        self.w.len() * 8
    }
    fn params(&self) -> Option<Vec<f64>> {
        Some(self.w.clone())
    }
    fn set_params(&mut self, p: &[f64]) -> Result<(), String> {
        let n = self.w.len();
        self.w = take(p, &mut 0, n)?;
        Ok(())
    }
}

// ── L2 one-hidden-layer MLP, online backprop ──
pub struct Mlp {
    d: usize,
    k: usize,
    h: usize,
    relu: bool,
    lr: f64,
    w1: Vec<f64>, // h * d
    b1: Vec<f64>,
    w2: Vec<f64>, // k * h
    b2: Vec<f64>,
}
impl Mlp {
    pub fn new(d: usize, k: usize, h: usize, relu: bool, lr: f64, seed: u64) -> Self {
        let mut r = Rng::new(seed ^ 0x6d6c70);
        let a1 = (6.0 / (d + h) as f64).sqrt();
        let a2 = (6.0 / (h + k) as f64).sqrt();
        Mlp {
            d,
            k,
            h,
            relu,
            lr,
            w1: (0..h * d).map(|_| (r.f() * 2.0 - 1.0) * a1).collect(),
            b1: vec![0.0; h],
            w2: (0..k * h).map(|_| (r.f() * 2.0 - 1.0) * a2).collect(),
            b2: vec![0.0; k],
        }
    }
    fn forward(&self, x: &[f64]) -> (Vec<f64>, Vec<f64>) {
        let hid: Vec<f64> = (0..self.h)
            .map(|j| {
                let a = self.b1[j] + (0..self.d).map(|i| self.w1[j * self.d + i] * x[i]).sum::<f64>();
                if self.relu { a.max(0.0) } else { 1.0 / (1.0 + (-a).exp()) }
            })
            .collect();
        let mut o: Vec<f64> = (0..self.k).map(|c| self.b2[c] + (0..self.h).map(|j| self.w2[c * self.h + j] * hid[j]).sum::<f64>()).collect();
        softmax(&mut o);
        (hid, o)
    }
}
impl Learner for Mlp {
    fn predict(&mut self, x: &[f64]) -> Vec<f64> {
        self.forward(x).1
    }
    fn learn(&mut self, x: &[f64], y: usize) {
        let (hid, p) = self.forward(x);
        let go: Vec<f64> = (0..self.k).map(|c| p[c] - if c == y { 1.0 } else { 0.0 }).collect();
        let mut gh = vec![0.0; self.h];
        for c in 0..self.k {
            for j in 0..self.h {
                gh[j] += go[c] * self.w2[c * self.h + j];
                self.w2[c * self.h + j] -= self.lr * go[c] * hid[j];
            }
            self.b2[c] -= self.lr * go[c];
        }
        for j in 0..self.h {
            let dact = if self.relu { if hid[j] > 0.0 { 1.0 } else { 0.0 } } else { hid[j] * (1.0 - hid[j]) };
            let g = gh[j] * dact;
            for i in 0..self.d {
                self.w1[j * self.d + i] -= self.lr * g * x[i];
            }
            self.b1[j] -= self.lr * g;
        }
    }
    fn state_bytes(&self) -> usize {
        (self.w1.len() + self.b1.len() + self.w2.len() + self.b2.len()) * 8
    }
    fn params(&self) -> Option<Vec<f64>> {
        Some([&self.w1[..], &self.b1, &self.w2, &self.b2].concat())
    }
    fn set_params(&mut self, p: &[f64]) -> Result<(), String> {
        let mut at = 0;
        self.w1 = take(p, &mut at, self.h * self.d)?;
        self.b1 = take(p, &mut at, self.h)?;
        self.w2 = take(p, &mut at, self.k * self.h)?;
        self.b2 = take(p, &mut at, self.k)?;
        Ok(())
    }
}

// ── L3 kNN over a sliding window ──
pub struct Knn {
    d: usize,
    k: usize,
    kk: usize,
    cap: usize,
    win: VecDeque<(Vec<f64>, usize)>,
}
impl Knn {
    pub fn new(d: usize, k: usize, kk: usize, cap: usize) -> Self {
        Knn { d, k, kk, cap, win: VecDeque::new() }
    }
}
impl Learner for Knn {
    fn predict(&mut self, x: &[f64]) -> Vec<f64> {
        let mut dist: Vec<(f64, usize)> =
            self.win.iter().map(|(v, y)| (v.iter().zip(x).map(|(a, b)| (a - b) * (a - b)).sum::<f64>(), *y)).collect();
        let n = self.kk.min(dist.len());
        if n > 0 && n < dist.len() {
            dist.select_nth_unstable_by(n - 1, |a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        }
        let mut votes = vec![1.0; self.k];
        for (_, y) in dist.iter().take(n) {
            votes[*y] += 1.0;
        }
        let s: f64 = votes.iter().sum();
        votes.iter().map(|v| v / s).collect()
    }
    fn learn(&mut self, x: &[f64], y: usize) {
        if self.win.len() == self.cap {
            self.win.pop_front();
        }
        self.win.push_back((x.to_vec(), y));
    }
    fn state_bytes(&self) -> usize {
        self.win.len() * (self.d * 8 + 8)
    }
    fn params(&self) -> Option<Vec<f64>> {
        let mut p = vec![self.win.len() as f64];
        for (v, y) in &self.win {
            p.extend_from_slice(v);
            p.push(*y as f64);
        }
        Some(p)
    }
    fn set_params(&mut self, p: &[f64]) -> Result<(), String> {
        let n = *p.first().ok_or("empty")? as usize;
        let mut at = 1;
        let mut w = VecDeque::new();
        for _ in 0..n.min(self.cap) {
            let v = take(p, &mut at, self.d)?;
            let y = take(p, &mut at, 1)?[0] as usize;
            if y >= self.k {
                return Err("stored label out of range".into());
            }
            w.push_back((v, y));
        }
        self.win = w;
        Ok(())
    }
}

// ── L4 spiking model: LIF neurons + pair-based STDP ──
pub struct Lif {
    d: usize,
    k: usize,
    h: usize,
    a_plus: f64,
    linear: bool,
    w: Vec<f64>, // h * n_in
    rng: Rng,
    labels: Vec<f64>, // h * k decayed label counts (winner readout)
    ro: Logit,        // linear readout over spike counts
    cache: Option<(Vec<f64>, Vec<f64>)>,
}
const T_STEPS: usize = 20;
const TAU_M: f64 = 10.0;
const TAU_TR: f64 = 10.0;
const V_TH: f64 = 1.0;
const V_REST: f64 = 0.0;
const R_M: f64 = 1.0;
const REFRAC: usize = 2;
impl Lif {
    pub fn new(d: usize, k: usize, h: usize, a_plus: f64, linear: bool, seed: u64) -> Self {
        let mut rng = Rng::new(seed ^ 0x6c6966);
        let n_in = 2 * d;
        let w = (0..h * n_in).map(|_| rng.f()).collect();
        let mut s = Lif { d, k, h, a_plus, linear, w, rng, labels: vec![0.0; h * k], ro: Logit::new(h, k, 0.05), cache: None };
        s.normalise();
        s
    }
    fn normalise(&mut self) {
        let n_in = 2 * self.d;
        let target = 0.5 * n_in as f64;
        for j in 0..self.h {
            let r = &mut self.w[j * n_in..(j + 1) * n_in];
            let s: f64 = r.iter().sum();
            if s > 0.0 {
                for v in r.iter_mut() {
                    *v = (*v * target / s).min(1.0);
                }
            }
        }
    }
    /// Run one event through the network with STDP on; returns hidden spike counts.
    fn simulate(&mut self, x: &[f64]) -> Vec<f64> {
        let n_in = 2 * self.d;
        let lines: Vec<f64> = x.iter().flat_map(|&v| [v.clamp(0.0, 1.0), 1.0 - v.clamp(0.0, 1.0)]).collect();
        let gain = 12.0 / self.d as f64;
        let a_minus = 1.05 * self.a_plus;
        let dec = (-1.0 / TAU_TR).exp();
        let (mut v, mut refr, mut post_tr, mut counts) = (vec![V_REST; self.h], vec![0usize; self.h], vec![0.0; self.h], vec![0.0; self.h]);
        let mut pre_tr = vec![0.0; n_in];
        let mut spk = vec![false; n_in];
        for _ in 0..T_STEPS {
            for i in 0..n_in {
                spk[i] = self.rng.f() < 0.5 * lines[i];
                pre_tr[i] = pre_tr[i] * dec + if spk[i] { 1.0 } else { 0.0 };
            }
            for t in post_tr.iter_mut() {
                *t *= dec;
            }
            // LTD on pre spikes
            for i in 0..n_in {
                if spk[i] {
                    for j in 0..self.h {
                        let wv = &mut self.w[j * n_in + i];
                        *wv = (*wv - a_minus * post_tr[j]).max(0.0);
                    }
                }
            }
            let mut best: Option<usize> = None;
            for j in 0..self.h {
                if refr[j] > 0 {
                    refr[j] -= 1;
                    continue;
                }
                let i_syn: f64 = gain * (0..n_in).filter(|&i| spk[i]).map(|i| self.w[j * n_in + i]).sum::<f64>();
                v[j] += (1.0 / TAU_M) * (-(v[j] - V_REST) + R_M * i_syn);
                if v[j] >= V_TH && best.map_or(true, |b| v[j] > v[b]) {
                    best = Some(j);
                }
            }
            if let Some(b) = best {
                for j in 0..self.h {
                    if j != b && v[j] >= V_TH {
                        v[j] = V_REST; // soft winner-take-all
                    }
                }
                v[b] = V_REST;
                refr[b] = REFRAC;
                counts[b] += 1.0;
                post_tr[b] += 1.0;
                for i in 0..n_in {
                    let wv = &mut self.w[b * n_in + i];
                    *wv = (*wv + self.a_plus * pre_tr[i]).min(1.0);
                }
            }
        }
        self.normalise();
        counts
    }
    fn counts_for(&mut self, x: &[f64]) -> Vec<f64> {
        if let Some((cx, c)) = &self.cache {
            if cx.as_slice() == x {
                return c.clone();
            }
        }
        let c = self.simulate(x);
        self.cache = Some((x.to_vec(), c.clone()));
        c
    }
}
impl Learner for Lif {
    fn predict(&mut self, x: &[f64]) -> Vec<f64> {
        let c = self.counts_for(x);
        if self.linear {
            let f: Vec<f64> = c.iter().map(|v| v / 5.0).collect();
            return self.ro.predict(&f);
        }
        if c.iter().all(|&v| v == 0.0) {
            return vec![1.0 / self.k as f64; self.k];
        }
        let win = super::argmax(&c);
        let row = &self.labels[win * self.k..(win + 1) * self.k];
        let s: f64 = row.iter().sum::<f64>() + self.k as f64;
        row.iter().map(|v| (v + 1.0) / s).collect()
    }
    fn learn(&mut self, x: &[f64], y: usize) {
        let c = self.counts_for(x);
        self.cache = None;
        if self.linear {
            let f: Vec<f64> = c.iter().map(|v| v / 5.0).collect();
            self.ro.learn(&f, y);
        } else if c.iter().any(|&v| v > 0.0) {
            for v in self.labels.iter_mut() {
                *v *= 0.999;
            }
            let win = super::argmax(&c);
            self.labels[win * self.k + y] += 1.0;
        }
    }
    fn state_bytes(&self) -> usize {
        (self.w.len() + self.labels.len()) * 8 + self.ro.state_bytes()
    }
}

// ── L5 Hebbian / Oja associative memory (post activity clamped to the target) ──
pub struct Oja {
    d: usize,
    k: usize,
    eta: f64,
    beta: f64,
    w: Vec<f64>, // k * d
}
impl Oja {
    pub fn new(d: usize, k: usize, eta: f64, beta: f64) -> Self {
        Oja { d, k, eta, beta, w: vec![0.5; k * d] }
    }
}
impl Learner for Oja {
    fn predict(&mut self, x: &[f64]) -> Vec<f64> {
        let mut z: Vec<f64> = (0..self.k)
            .map(|c| -self.beta * (0..self.d).map(|i| (x[i] - self.w[c * self.d + i]).powi(2)).sum::<f64>())
            .collect();
        softmax(&mut z);
        z
    }
    fn learn(&mut self, x: &[f64], y: usize) {
        // dW_c = eta * y_c * (x - y_c * W_c) with y_c = 1 for the target, 0 otherwise
        for i in 0..self.d {
            let w = &mut self.w[y * self.d + i];
            *w += self.eta * (x[i] - *w);
        }
    }
    fn state_bytes(&self) -> usize {
        self.w.len() * 8
    }
    fn params(&self) -> Option<Vec<f64>> {
        Some(self.w.clone())
    }
    fn set_params(&mut self, p: &[f64]) -> Result<(), String> {
        let n = self.w.len();
        self.w = take(p, &mut 0, n)?;
        Ok(())
    }
}
