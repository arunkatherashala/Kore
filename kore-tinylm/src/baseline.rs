//! Count-based baselines on the same token targets as the model.
//! Unigram: add-one smoothing. Bigram: interpolated absolute discounting (d = 0.75) with the
//! add-one unigram as the lower order. Both fitted on train tokens only, no tuning on val.

use std::collections::HashMap;

pub struct Baselines {
    uni: Vec<f64>,
    big: HashMap<(u32, u32), f64>,
    ctx_total: Vec<f64>,
    ctx_types: Vec<f64>,
}

pub const DISCOUNT: f64 = 0.75;

impl Baselines {
    pub fn fit(train: &[u32], vocab: usize) -> Self {
        let mut uc = vec![0.0f64; vocab];
        for &t in train {
            uc[t as usize] += 1.0;
        }
        let tot: f64 = uc.iter().sum::<f64>() + vocab as f64;
        let uni = uc.iter().map(|c| (c + 1.0) / tot).collect();
        let mut big = HashMap::new();
        let mut ctx_total = vec![0.0f64; vocab];
        for w in train.windows(2) {
            *big.entry((w[0], w[1])).or_insert(0.0) += 1.0;
            ctx_total[w[0] as usize] += 1.0;
        }
        let mut ctx_types = vec![0.0f64; vocab];
        for &(a, _) in big.keys() {
            ctx_types[a as usize] += 1.0;
        }
        Baselines { uni, big, ctx_total, ctx_types }
    }

    pub fn p_uni(&self, t: u32) -> f64 {
        self.uni[t as usize]
    }

    pub fn p_bi(&self, prev: u32, t: u32) -> f64 {
        let n = self.ctx_total[prev as usize];
        if n == 0.0 {
            return self.p_uni(t);
        }
        let c = self.big.get(&(prev, t)).copied().unwrap_or(0.0);
        let lambda = DISCOUNT * self.ctx_types[prev as usize] / n;
        (c - DISCOUNT).max(0.0) / n + lambda * self.p_uni(t)
    }

    /// (unigram ppl, bigram ppl) over (prev, target) pairs.
    pub fn ppl(&self, pairs: &[(u32, u32)]) -> (f64, f64) {
        let mut lu = 0.0;
        let mut lb = 0.0;
        for &(p, t) in pairs {
            lu -= self.p_uni(t).ln();
            lb -= self.p_bi(p, t).ln();
        }
        let n = pairs.len() as f64;
        ((lu / n).exp(), (lb / n).exp())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bigram_is_normalized() {
        let train: Vec<u32> = (0..500).map(|i| ((i * 7) % 5) as u32).collect();
        let b = Baselines::fit(&train, 6);
        for prev in 0..6 {
            let s: f64 = (0..6).map(|t| b.p_bi(prev, t)).sum();
            assert!((s - 1.0).abs() < 1e-9, "prev {prev} sum {s}");
        }
    }
}
