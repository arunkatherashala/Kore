//! Bayesian beliefs and bandit learning (docs/BAYES_RL.md, pre-registered).
//!
//! Beta-Bernoulli posteriors for binary claims, updated by weighted evidence events that cite the owner's
//! versioned log; credible intervals from exact Beta quantiles; Bayes-factor evidence strength. Bandits reuse
//! the same posteriors (bandit.rs). Storage is typed KORE under `<owner>/bayes/`.

pub mod bandit;
pub mod tools;
#[cfg(test)]
mod tests;

use crate::learners::Rng;
use serde_json::{json, Value};
use std::path::PathBuf;

pub fn dir(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("bayes")
}

// ---------- math ----------

/// ln Gamma(x), x > 0 (Lanczos, g = 7, 9 terms).
pub fn ln_gamma(x: f64) -> f64 {
    const C: [f64; 9] = [
        0.999_999_999_999_809_93, 676.520_368_121_885_1, -1_259.139_216_722_402_8, 771.323_428_777_653_13,
        -176.615_029_162_140_59, 12.507_343_278_686_905, -0.138_571_095_265_720_12, 9.984_369_578_019_571_6e-6,
        1.505_632_735_149_311_6e-7,
    ];
    if x < 0.5 {
        let pi = std::f64::consts::PI;
        return (pi / (pi * x).sin()).ln() - ln_gamma(1.0 - x);
    }
    let x = x - 1.0;
    let mut a = C[0];
    let t = x + 7.5;
    for (i, c) in C.iter().enumerate().skip(1) {
        a += c / (x + i as f64);
    }
    0.5 * (2.0 * std::f64::consts::PI).ln() + (x + 0.5) * t.ln() - t + a.ln()
}

pub fn ln_beta(a: f64, b: f64) -> f64 {
    ln_gamma(a) + ln_gamma(b) - ln_gamma(a + b)
}

fn beta_cf(x: f64, a: f64, b: f64) -> f64 {
    let tiny = 1e-300;
    let (qab, qap, qam) = (a + b, a + 1.0, a - 1.0);
    let mut c = 1.0;
    let mut d = 1.0 - qab * x / qap;
    if d.abs() < tiny {
        d = tiny;
    }
    d = 1.0 / d;
    let mut h = d;
    for m in 1..=1000 {
        let m = m as f64;
        let m2 = 2.0 * m;
        let aa = m * (b - m) * x / ((qam + m2) * (a + m2));
        d = 1.0 + aa * d;
        if d.abs() < tiny {
            d = tiny;
        }
        c = 1.0 + aa / c;
        if c.abs() < tiny {
            c = tiny;
        }
        d = 1.0 / d;
        h *= d * c;
        let aa = -(a + m) * (qab + m) * x / ((a + m2) * (qap + m2));
        d = 1.0 + aa * d;
        if d.abs() < tiny {
            d = tiny;
        }
        c = 1.0 + aa / c;
        if c.abs() < tiny {
            c = tiny;
        }
        d = 1.0 / d;
        let del = d * c;
        h *= del;
        if (del - 1.0).abs() < 1e-16 {
            break;
        }
    }
    h
}

/// Regularized incomplete beta I_x(a, b).
pub fn inc_beta(x: f64, a: f64, b: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let lbt = a * x.ln() + b * (1.0 - x).ln() - ln_beta(a, b);
    if x < (a + 1.0) / (a + b + 2.0) {
        (lbt.exp() * beta_cf(x, a, b) / a).clamp(0.0, 1.0)
    } else {
        (1.0 - lbt.exp() * beta_cf(1.0 - x, b, a) / b).clamp(0.0, 1.0)
    }
}

/// q-quantile of Beta(a, b) by bisection on I_x(a, b) (to 1e-13).
pub fn beta_quantile(q: f64, a: f64, b: f64) -> f64 {
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    for _ in 0..200 {
        let mid = 0.5 * (lo + hi);
        if inc_beta(mid, a, b) < q {
            lo = mid;
        } else {
            hi = mid;
        }
        if hi - lo < 1e-13 {
            break;
        }
    }
    0.5 * (lo + hi)
}

/// Gamma(shape, 1) draw (Marsaglia-Tsang; shape < 1 boosted).
pub fn sample_gamma(rng: &mut Rng, shape: f64) -> f64 {
    if shape < 1.0 {
        let u = rng.f().max(1e-300);
        return sample_gamma(rng, shape + 1.0) * u.powf(1.0 / shape);
    }
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let x = rng.normal();
        let v = (1.0 + c * x).powi(3);
        if v <= 0.0 {
            continue;
        }
        let u = rng.f().max(1e-300);
        if u.ln() < 0.5 * x * x + d - d * v + d * v.ln() {
            return d * v;
        }
    }
}

pub fn sample_beta(rng: &mut Rng, a: f64, b: f64) -> f64 {
    let x = sample_gamma(rng, a);
    let y = sample_gamma(rng, b);
    if x + y <= 0.0 {
        0.5
    } else {
        x / (x + y)
    }
}

// ---------- posterior ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Beta {
    pub a0: f64,
    pub b0: f64,
    pub a: f64,
    pub b: f64,
    /// number of evidence events folded in
    pub n: u64,
}

impl Beta {
    pub fn new(a0: f64, b0: f64) -> Beta {
        Beta { a0, b0, a: a0, b: b0, n: 0 }
    }
    pub fn update(&mut self, support: bool, w: f64) {
        if support {
            self.a += w;
        } else {
            self.b += w;
        }
        self.n += 1;
    }
    pub fn mean(&self) -> f64 {
        self.a / (self.a + self.b)
    }
    pub fn interval(&self, mass: f64) -> (f64, f64) {
        let t = (1.0 - mass) / 2.0;
        (beta_quantile(t, self.a, self.b), beta_quantile(1.0 - t, self.a, self.b))
    }
    /// log10 Bayes factor of the Beta-prior model against the point null p = 0.5.
    pub fn log10_bf(&self) -> f64 {
        let s = (self.a - self.a0) + (self.b - self.b0);
        (ln_beta(self.a, self.b) - ln_beta(self.a0, self.b0) + s * std::f64::consts::LN_2) / std::f64::consts::LN_10
    }
}

pub fn jeffreys_label(l10: f64) -> &'static str {
    match l10 {
        x if x < 0.0 => "negative (favours p = 0.5)",
        x if x < 0.5 => "barely worth mentioning",
        x if x < 1.0 => "substantial",
        x if x < 1.5 => "strong",
        x if x < 2.0 => "very strong",
        _ => "decisive",
    }
}

/// 90% interval of noisy-OR over independent components `c_i * Beta(a_i, b_i)`: exact for one component,
/// else 5th / 95th percentile of `draws` seeded posterior draws.
pub fn noisy_or_interval(parts: &[(f64, f64, f64)], seed: u64, draws: usize) -> (f64, f64) {
    match parts {
        [] => (0.0, 0.0),
        [(c, a, b)] => (c * beta_quantile(0.05, *a, *b), c * beta_quantile(0.95, *a, *b)),
        _ => {
            let mut rng = Rng::new(seed);
            let mut v: Vec<f64> = (0..draws)
                .map(|_| 1.0 - parts.iter().map(|(c, a, b)| 1.0 - c * sample_beta(&mut rng, *a, *b)).product::<f64>())
                .collect();
            v.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
            let at = |q: f64| v[((q * (draws - 1) as f64).round() as usize).min(draws - 1)];
            (at(0.05), at(0.95))
        }
    }
}

pub fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

// ---------- belief storage ----------

fn updates_path(owner: &str) -> PathBuf {
    dir(owner).join("belief_updates.kore")
}

pub fn updates(owner: &str) -> Result<Vec<Value>, String> {
    let mut v = crate::kore_rows::read(&updates_path(owner))?;
    v.sort_by_key(|r| r["version"].as_u64().unwrap_or(0));
    Ok(v)
}

/// Posterior of `claim` as of `as_of` (None: latest). Default prior Beta(1,1) when the claim has no rows.
pub fn posterior(rows: &[Value], claim: &str, as_of: Option<u64>) -> Beta {
    let mut p: Option<Beta> = None;
    for r in rows.iter().filter(|r| r["claim"].as_str() == Some(claim)) {
        if as_of.map_or(false, |v| r["version"].as_u64().unwrap_or(0) > v) {
            continue;
        }
        let b = p.get_or_insert_with(|| Beta::new(r["prior_a"].as_f64().unwrap_or(1.0), r["prior_b"].as_f64().unwrap_or(1.0)));
        b.update(r["outcome"].as_str() == Some("support"), r["weight"].as_f64().unwrap_or(1.0));
    }
    p.unwrap_or(Beta::new(1.0, 1.0))
}

/// Append one update row (caller has validated the evidence event). Returns the new version.
pub fn append_update(owner: &str, claim: &str, support: bool, w: f64, ev: &str, prior: (f64, f64)) -> Result<u64, String> {
    std::fs::create_dir_all(dir(owner)).map_err(|e| e.to_string())?;
    let mut rows = updates(owner)?;
    let v = rows.last().and_then(|r| r["version"].as_u64()).unwrap_or(0) + 1;
    rows.push(json!({"version": v, "claim": claim, "outcome": if support { "support" } else { "contradict" }, "weight": w,
        "evidence_event": ev, "prior_a": prior.0, "prior_b": prior.1, "recorded_at": crate::versioned::now_iso()}));
    crate::kore_rows::write(&updates_path(owner), &rows)?;
    Ok(v)
}
