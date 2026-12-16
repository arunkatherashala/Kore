//! Multi-armed bandits over Beta posteriors (docs/BAYES_RL.md, part B).

use super::sample_beta;
use crate::learners::Rng;

pub const METHODS: [&str; 5] = ["thompson", "discounted_thompson", "ucb1", "epsilon_greedy", "random"];

#[derive(Clone, Debug, PartialEq)]
pub struct Arm {
    pub name: String,
    pub alpha: f64,
    pub beta: f64,
    pub pulls: u64,
    pub reward_sum: f64,
}

impl Arm {
    pub fn new(name: &str) -> Arm {
        Arm { name: name.to_string(), alpha: 1.0, beta: 1.0, pulls: 0, reward_sum: 0.0 }
    }
    pub fn mean_reward(&self) -> f64 {
        if self.pulls == 0 {
            0.0
        } else {
            self.reward_sum / self.pulls as f64
        }
    }
}

#[derive(Clone, Debug)]
pub struct Bandit {
    pub method: String,
    pub discount: f64,
    pub epsilon: f64,
    pub arms: Vec<Arm>,
}

fn argmax(v: &[f64]) -> usize {
    let mut best = 0;
    for (i, x) in v.iter().enumerate() {
        if *x > v[best] {
            best = i;
        }
    }
    best
}

impl Bandit {
    pub fn new(method: &str, n: usize) -> Bandit {
        Bandit {
            method: method.to_string(),
            discount: if method == "discounted_thompson" { 0.98 } else { 1.0 },
            epsilon: 0.1,
            arms: (0..n).map(|i| Arm::new(&format!("arm{i}"))).collect(),
        }
    }

    /// Index of the chosen arm among `among` (all arms when empty).
    pub fn choose_among(&self, among: &[usize], rng: &mut Rng) -> usize {
        let idx: Vec<usize> = if among.is_empty() { (0..self.arms.len()).collect() } else { among.to_vec() };
        let arms: Vec<&Arm> = idx.iter().map(|i| &self.arms[*i]).collect();
        let pick = match self.method.as_str() {
            "random" => rng.below(arms.len()),
            "ucb1" => match arms.iter().position(|a| a.pulls == 0) {
                Some(i) => i,
                None => {
                    let t: u64 = arms.iter().map(|a| a.pulls).sum();
                    let lt = (t.max(1) as f64).ln();
                    argmax(&arms.iter().map(|a| a.mean_reward() + (2.0 * lt / a.pulls as f64).sqrt()).collect::<Vec<_>>())
                }
            },
            "epsilon_greedy" => {
                if rng.f() < self.epsilon {
                    rng.below(arms.len())
                } else {
                    match arms.iter().position(|a| a.pulls == 0) {
                        Some(i) => i,
                        None => argmax(&arms.iter().map(|a| a.mean_reward()).collect::<Vec<_>>()),
                    }
                }
            }
            _ => argmax(&arms.iter().map(|a| sample_beta(rng, a.alpha, a.beta)).collect::<Vec<_>>()),
        };
        idx[pick]
    }

    pub fn choose(&self, rng: &mut Rng) -> usize {
        self.choose_among(&[], rng)
    }

    /// Reward in [0, 1]: adds r to alpha and 1 - r to beta; discounted methods first decay every arm to the prior.
    pub fn reward(&mut self, i: usize, r: f64) {
        let r = r.clamp(0.0, 1.0);
        if self.discount < 1.0 {
            let g = self.discount;
            for a in &mut self.arms {
                a.alpha = 1.0 + g * (a.alpha - 1.0);
                a.beta = 1.0 + g * (a.beta - 1.0);
            }
        }
        let a = &mut self.arms[i];
        a.alpha += r;
        a.beta += 1.0 - r;
        a.pulls += 1;
        a.reward_sum += r;
    }
}
