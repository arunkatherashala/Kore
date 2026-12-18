//! Llama-architecture transformer with a hand-written forward and backward pass.
//!
//! Matches the GGUF "llama" inference convention used by the reference engine:
//! pre-norm RMSNorm (x / sqrt(mean(x^2) + eps) * w), interleaved-pair RoPE (non-NeoX),
//! separate Q/K/V/O projections, causal softmax attention scaled by 1/sqrt(head_dim),
//! SwiGLU MLP (down(silu(gate(x)) * up(x))), final RMSNorm and an untied output head.
//! The reference engine also clamps the MLP output to 3x the residual L2 norm (floor 1);
//! `Config::ffn_clamp` reproduces that in the forward pass (scale treated as a constant
//! in the backward pass) so training and inference see the same function.
//!
//! All weights are row-major [out, in]; one flat parameter vector holds everything.

use crate::gemm::{linear, linear_bwd_w, linear_bwd_x, par_ranges, SyncPtr};
use crate::rng::Rng;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub vocab: usize,
    pub dim: usize,
    pub n_layers: usize,
    pub n_heads: usize,
    pub ff: usize,
    pub ctx: usize,
    pub eps: f32,
    pub rope_theta: f32,
    pub ffn_clamp: bool,
}

impl Config {
    pub fn head_dim(&self) -> usize {
        self.dim / self.n_heads
    }
}

#[derive(Clone, Debug)]
pub struct LayerOff {
    pub attn_norm: usize,
    pub wq: usize,
    pub wk: usize,
    pub wv: usize,
    pub wo: usize,
    pub ffn_norm: usize,
    pub w_gate: usize,
    pub w_up: usize,
    pub w_down: usize,
}

#[derive(Clone, Debug)]
pub struct Layout {
    pub emb: usize,
    pub layers: Vec<LayerOff>,
    pub out_norm: usize,
    pub out: usize,
    pub total: usize,
    /// (offset, len, is_matrix) for every tensor, used for weight decay masks.
    pub tensors: Vec<(String, usize, usize, bool)>,
}

impl Layout {
    pub fn new(c: &Config) -> Self {
        let (d, f, v) = (c.dim, c.ff, c.vocab);
        let mut off = 0usize;
        let mut tensors = Vec::new();
        let mut take = |name: String, n: usize, mat: bool, tensors: &mut Vec<(String, usize, usize, bool)>| {
            let o = off;
            off += n;
            tensors.push((name, o, n, mat));
            o
        };
        let emb = take("token_embd.weight".into(), v * d, true, &mut tensors);
        let mut layers = Vec::new();
        for l in 0..c.n_layers {
            let p = |s: &str| format!("blk.{l}.{s}");
            layers.push(LayerOff {
                attn_norm: take(p("attn_norm.weight"), d, false, &mut tensors),
                wq: take(p("attn_q.weight"), d * d, true, &mut tensors),
                wk: take(p("attn_k.weight"), d * d, true, &mut tensors),
                wv: take(p("attn_v.weight"), d * d, true, &mut tensors),
                wo: take(p("attn_output.weight"), d * d, true, &mut tensors),
                ffn_norm: take(p("ffn_norm.weight"), d, false, &mut tensors),
                w_gate: take(p("ffn_gate.weight"), f * d, true, &mut tensors),
                w_up: take(p("ffn_up.weight"), f * d, true, &mut tensors),
                w_down: take(p("ffn_down.weight"), d * f, true, &mut tensors),
            });
        }
        let out_norm = take("output_norm.weight".into(), d, false, &mut tensors);
        let out = take("output.weight".into(), v * d, true, &mut tensors);
        Layout { emb, layers, out_norm, out, total: off, tensors }
    }
}

pub struct Model {
    pub cfg: Config,
    pub lay: Layout,
    pub w: Vec<f32>,
    cos: Vec<f32>,
    sin: Vec<f32>,
}

/// RoPE tables computed with the same f32 formula as the reference engine.
fn rope_tables(c: &Config) -> (Vec<f32>, Vec<f32>) {
    let hd = c.head_dim();
    let half = hd / 2;
    let mut cos = vec![0.0f32; c.ctx * half];
    let mut sin = vec![0.0f32; c.ctx * half];
    for pos in 0..c.ctx {
        for i in 0..half {
            let freq = 1.0 / c.rope_theta.powf(2.0 * i as f32 / hd as f32);
            let angle = pos as f32 * freq;
            let (s, co) = angle.sin_cos();
            cos[pos * half + i] = co;
            sin[pos * half + i] = s;
        }
    }
    (cos, sin)
}

impl Model {
    pub fn new(cfg: Config, seed: u64, std: f32) -> Self {
        let lay = Layout::new(&cfg);
        let mut w = vec![0.0f32; lay.total];
        let mut rng = Rng::new(seed);
        let resid_std = std / (2.0 * cfg.n_layers as f32).sqrt();
        for (name, o, n, mat) in &lay.tensors {
            if !mat {
                w[*o..*o + n].iter_mut().for_each(|x| *x = 1.0);
            } else {
                let s = if name.ends_with("attn_output.weight") || name.ends_with("ffn_down.weight") { resid_std } else { std };
                w[*o..*o + n].iter_mut().for_each(|x| *x = rng.normal() as f32 * s);
            }
        }
        Self::from_weights(cfg, w)
    }

    pub fn from_weights(cfg: Config, w: Vec<f32>) -> Self {
        let lay = Layout::new(&cfg);
        assert_eq!(w.len(), lay.total);
        let (cos, sin) = rope_tables(&cfg);
        Model { cfg, lay, w, cos, sin }
    }

    pub fn n_params(&self) -> usize {
        self.lay.total
    }

    fn p(&self, off: usize, n: usize) -> &[f32] {
        &self.w[off..off + n]
    }
}

pub struct LayerCache {
    x_in: Vec<f32>,
    inv1: Vec<f32>,
    xn: Vec<f32>,
    q: Vec<f32>,
    k: Vec<f32>,
    v: Vec<f32>,
    att: Vec<f32>,
    o: Vec<f32>,
    x_mid: Vec<f32>,
    inv2: Vec<f32>,
    xn2: Vec<f32>,
    g: Vec<f32>,
    u: Vec<f32>,
    h: Vec<f32>,
    s: Vec<f32>,
}

pub struct Cache {
    pub b: usize,
    pub t: usize,
    tokens: Vec<u32>,
    layers: Vec<LayerCache>,
    x_fin: Vec<f32>,
    invf: Vec<f32>,
    xf: Vec<f32>,
    /// Logits [N, V] after `forward`; softmax probabilities after `loss_and_dlogits`.
    pub logits: Vec<f32>,
}

fn rmsnorm_fwd(x: &[f32], w: &[f32], d: usize, eps: f32) -> (Vec<f32>, Vec<f32>) {
    let n = x.len() / d;
    let mut inv = vec![0.0f32; n];
    let mut y = vec![0.0f32; x.len()];
    for r in 0..n {
        let xr = &x[r * d..(r + 1) * d];
        let ss: f32 = xr.iter().map(|&v| v * v).sum::<f32>() / d as f32;
        let iv = 1.0 / (ss + eps).sqrt();
        inv[r] = iv;
        for i in 0..d {
            y[r * d + i] = xr[i] * iv * w[i];
        }
    }
    (y, inv)
}

/// dx += rmsnorm backward; dw += weight grad.
fn rmsnorm_bwd(x: &[f32], inv: &[f32], w: &[f32], dy: &[f32], dx: &mut [f32], dw: &mut [f32], d: usize) {
    let n = x.len() / d;
    for r in 0..n {
        let xr = &x[r * d..(r + 1) * d];
        let dyr = &dy[r * d..(r + 1) * d];
        let iv = inv[r];
        let mut dot = 0.0f32;
        for i in 0..d {
            dot += dyr[i] * w[i] * xr[i];
            dw[i] += dyr[i] * xr[i] * iv;
        }
        let c = iv * iv * iv * dot / d as f32;
        let dxr = &mut dx[r * d..(r + 1) * d];
        for i in 0..d {
            dxr[i] += iv * dyr[i] * w[i] - c * xr[i];
        }
    }
}

fn silu(x: f32) -> f32 {
    x / (1.0 + (-x).exp())
}

impl Model {
    fn rope_apply(&self, x: &mut [f32], t: usize, inverse: bool) {
        let d = self.cfg.dim;
        let hd = self.cfg.head_dim();
        let half = hd / 2;
        let n = x.len() / d;
        for r in 0..n {
            let pos = r % t;
            for h in 0..self.cfg.n_heads {
                for i in 0..half {
                    let c = self.cos[pos * half + i];
                    let s = if inverse { -self.sin[pos * half + i] } else { self.sin[pos * half + i] };
                    let ia = r * d + h * hd + 2 * i;
                    let (x0, x1) = (x[ia], x[ia + 1]);
                    x[ia] = x0 * c - x1 * s;
                    x[ia + 1] = x0 * s + x1 * c;
                }
            }
        }
    }

    /// Forward over `b` sequences of length `t` (tokens.len() == b*t). Returns a cache with logits.
    pub fn forward(&self, tokens: &[u32], b: usize, t: usize) -> Cache {
        let c = &self.cfg;
        let (d, f, v, nh, hd) = (c.dim, c.ff, c.vocab, c.n_heads, c.head_dim());
        assert!(t <= c.ctx && tokens.len() == b * t);
        let n = b * t;
        let mut x = vec![0.0f32; n * d];
        for (r, &tok) in tokens.iter().enumerate() {
            x[r * d..(r + 1) * d].copy_from_slice(self.p(self.lay.emb + tok as usize * d, d));
        }
        let mut layers = Vec::with_capacity(c.n_layers);
        let scale = 1.0 / (hd as f32).sqrt();
        for lo in &self.lay.layers {
            let (xn, inv1) = rmsnorm_fwd(&x, self.p(lo.attn_norm, d), d, c.eps);
            let mut q = linear(&xn, self.p(lo.wq, d * d), n, d, d);
            let mut k = linear(&xn, self.p(lo.wk, d * d), n, d, d);
            let vv = linear(&xn, self.p(lo.wv, d * d), n, d, d);
            self.rope_apply(&mut q, t, false);
            self.rope_apply(&mut k, t, false);
            let mut att = vec![0.0f32; b * nh * t * t];
            let mut o = vec![0.0f32; n * d];
            {
                let ap = SyncPtr(att.as_mut_ptr());
                let op = SyncPtr(o.as_mut_ptr());
                let (q, k, vv) = (&q, &k, &vv);
                par_ranges(b * nh, 1, |s0, s1| {
                    let (ap, op) = (ap, op);
                    for bh in s0..s1 {
                        let (bi, h) = (bh / nh, bh % nh);
                        // SAFETY: (bi, h) owns att block bh and columns h*hd.. of rows of sequence bi.
                        let a = unsafe { std::slice::from_raw_parts_mut(ap.0.add(bh * t * t), t * t) };
                        for i in 0..t {
                            let qi = &q[(bi * t + i) * d + h * hd..(bi * t + i) * d + h * hd + hd];
                            let row = &mut a[i * t..i * t + t];
                            let mut mx = f32::NEG_INFINITY;
                            for j in 0..=i {
                                let kj = &k[(bi * t + j) * d + h * hd..(bi * t + j) * d + h * hd + hd];
                                let s: f32 = qi.iter().zip(kj).map(|(a, b)| a * b).sum::<f32>() * scale;
                                row[j] = s;
                                mx = mx.max(s);
                            }
                            let mut sum = 0.0f32;
                            for rj in row.iter_mut().take(i + 1) {
                                *rj = (*rj - mx).exp();
                                sum += *rj;
                            }
                            let isum = 1.0 / sum;
                            let orow = unsafe { std::slice::from_raw_parts_mut(op.0.add((bi * t + i) * d + h * hd), hd) };
                            for j in 0..=i {
                                row[j] *= isum;
                                let p = row[j];
                                let vj = &vv[(bi * t + j) * d + h * hd..(bi * t + j) * d + h * hd + hd];
                                for e in 0..hd {
                                    orow[e] += p * vj[e];
                                }
                            }
                        }
                    }
                });
            }
            let a_out = linear(&o, self.p(lo.wo, d * d), n, d, d);
            let x_in = x;
            let x_mid: Vec<f32> = x_in.iter().zip(&a_out).map(|(a, b)| a + b).collect();
            let (xn2, inv2) = rmsnorm_fwd(&x_mid, self.p(lo.ffn_norm, d), d, c.eps);
            let g = linear(&xn2, self.p(lo.w_gate, f * d), n, d, f);
            let u = linear(&xn2, self.p(lo.w_up, f * d), n, d, f);
            let h: Vec<f32> = g.iter().zip(&u).map(|(&g, &u)| silu(g) * u).collect();
            let fo = linear(&h, self.p(lo.w_down, d * f), n, f, d);
            let mut s = vec![1.0f32; n];
            let mut x_out = x_mid.clone();
            for r in 0..n {
                let fr = &fo[r * d..(r + 1) * d];
                if c.ffn_clamp {
                    let xl2 = x_mid[r * d..(r + 1) * d].iter().map(|&v| v * v).sum::<f32>().sqrt().max(1.0);
                    let fl2 = fr.iter().map(|&v| v * v).sum::<f32>().sqrt();
                    let ceil = xl2 * 3.0;
                    if fl2 > ceil {
                        s[r] = ceil / fl2;
                    }
                }
                for i in 0..d {
                    x_out[r * d + i] += fr[i] * s[r];
                }
            }
            layers.push(LayerCache { x_in, inv1, xn, q, k, v: vv, att, o, x_mid, inv2, xn2, g, u, h, s });
            x = x_out;
        }
        let (xf, invf) = rmsnorm_fwd(&x, self.p(self.lay.out_norm, d), d, c.eps);
        let logits = linear(&xf, self.p(self.lay.out, v * d), n, d, v);
        Cache { b, t, tokens: tokens.to_vec(), layers, x_fin: x, invf, xf, logits }
    }

    /// Mean cross-entropy of `targets` (len b*t). Turns cache.logits into dL/dlogits.
    pub fn loss_and_dlogits(&self, cache: &mut Cache, targets: &[u32]) -> f32 {
        let v = self.cfg.vocab;
        let n = targets.len();
        let lp = SyncPtr(cache.logits.as_mut_ptr());
        let losses = std::sync::Mutex::new(vec![0.0f64; n]);
        par_ranges(n, 1, |r0, r1| {
            let lp = lp;
            let mut local = Vec::with_capacity(r1 - r0);
            for r in r0..r1 {
                // SAFETY: rows are disjoint across threads.
                let row = unsafe { std::slice::from_raw_parts_mut(lp.0.add(r * v), v) };
                let mx = row.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                let mut sum = 0.0f32;
                for x in row.iter_mut() {
                    *x = (*x - mx).exp();
                    sum += *x;
                }
                let tg = targets[r] as usize;
                local.push(-((row[tg] / sum).max(1e-30) as f64).ln());
                let sc = 1.0 / (sum * n as f32);
                for x in row.iter_mut() {
                    *x *= sc;
                }
                row[tg] -= 1.0 / n as f32;
            }
            losses.lock().unwrap()[r0..r1].copy_from_slice(&local);
        });
        let l = losses.into_inner().unwrap();
        (l.iter().sum::<f64>() / n as f64) as f32
    }

    /// Per-position cross-entropy without gradients (evaluation).
    pub fn nll(&self, tokens: &[u32], targets: &[u32], b: usize, t: usize) -> f64 {
        let mut cache = self.forward(tokens, b, t);
        self.loss_and_dlogits(&mut cache, targets) as f64 * targets.len() as f64
    }

    /// Backward pass; `cache.logits` must hold dL/dlogits. Accumulates into `grad`.
    pub fn backward(&self, cache: &Cache, grad: &mut [f32]) {
        let c = &self.cfg;
        let (d, f, v, nh, hd) = (c.dim, c.ff, c.vocab, c.n_heads, c.head_dim());
        let (b, t) = (cache.b, cache.t);
        let n = b * t;
        let scale = 1.0 / (hd as f32).sqrt();
        let lay = &self.lay;
        linear_bwd_w(&cache.logits, &cache.xf, &mut grad[lay.out..lay.out + v * d], n, d, v);
        let mut dxf = vec![0.0f32; n * d];
        linear_bwd_x(&cache.logits, self.p(lay.out, v * d), &mut dxf, n, d, v, false);
        let mut dx = vec![0.0f32; n * d];
        rmsnorm_bwd(&cache.x_fin, &cache.invf, self.p(lay.out_norm, d), &dxf, &mut dx, &mut grad[lay.out_norm..lay.out_norm + d], d);

        for (li, lo) in lay.layers.iter().enumerate().rev() {
            let lc = &cache.layers[li];
            // MLP: x_out = x_mid + s * down(h)
            let mut dfo = dx.clone();
            for r in 0..n {
                if lc.s[r] != 1.0 {
                    dfo[r * d..(r + 1) * d].iter_mut().for_each(|g| *g *= lc.s[r]);
                }
            }
            linear_bwd_w(&dfo, &lc.h, &mut grad[lo.w_down..lo.w_down + d * f], n, f, d);
            let mut dh = vec![0.0f32; n * f];
            linear_bwd_x(&dfo, self.p(lo.w_down, d * f), &mut dh, n, f, d, false);
            let mut dg = vec![0.0f32; n * f];
            let mut du = vec![0.0f32; n * f];
            for i in 0..n * f {
                let g = lc.g[i];
                let sg = 1.0 / (1.0 + (-g).exp());
                du[i] = dh[i] * g * sg;
                dg[i] = dh[i] * lc.u[i] * sg * (1.0 + g * (1.0 - sg));
            }
            linear_bwd_w(&dg, &lc.xn2, &mut grad[lo.w_gate..lo.w_gate + f * d], n, d, f);
            linear_bwd_w(&du, &lc.xn2, &mut grad[lo.w_up..lo.w_up + f * d], n, d, f);
            let mut dxn2 = vec![0.0f32; n * d];
            linear_bwd_x(&dg, self.p(lo.w_gate, f * d), &mut dxn2, n, d, f, false);
            linear_bwd_x(&du, self.p(lo.w_up, f * d), &mut dxn2, n, d, f, true);
            // dx currently = dL/dx_out = residual part of dL/dx_mid
            rmsnorm_bwd(&lc.x_mid, &lc.inv2, self.p(lo.ffn_norm, d), &dxn2, &mut dx, &mut grad[lo.ffn_norm..lo.ffn_norm + d], d);
            // Attention: x_mid = x_in + wo(o)
            linear_bwd_w(&dx, &lc.o, &mut grad[lo.wo..lo.wo + d * d], n, d, d);
            let mut d_o = vec![0.0f32; n * d];
            linear_bwd_x(&dx, self.p(lo.wo, d * d), &mut d_o, n, d, d, false);
            let mut dq = vec![0.0f32; n * d];
            let mut dk = vec![0.0f32; n * d];
            let mut dv = vec![0.0f32; n * d];
            {
                let (qp, kp, vp) = (SyncPtr(dq.as_mut_ptr()), SyncPtr(dk.as_mut_ptr()), SyncPtr(dv.as_mut_ptr()));
                let d_o = &d_o;
                par_ranges(b * nh, 1, |s0, s1| {
                    let (qp, kp, vp) = (qp, kp, vp);
                    let mut dp = vec![0.0f32; t];
                    for bh in s0..s1 {
                        let (bi, h) = (bh / nh, bh % nh);
                        let a = &lc.att[bh * t * t..(bh + 1) * t * t];
                        let col = |m: &[f32], r: usize| -> std::ops::Range<usize> {
                            let _ = m;
                            (bi * t + r) * d + h * hd..(bi * t + r) * d + h * hd + hd
                        };
                        for i in 0..t {
                            let doi = &d_o[col(d_o, i)];
                            let mut sdot = 0.0f32;
                            for j in 0..=i {
                                let vj = &lc.v[col(&lc.v, j)];
                                let x: f32 = doi.iter().zip(vj).map(|(a, b)| a * b).sum();
                                dp[j] = x;
                                sdot += x * a[i * t + j];
                            }
                            // SAFETY: (bi, h) owns these column ranges.
                            let dqi = unsafe { std::slice::from_raw_parts_mut(qp.0.add((bi * t + i) * d + h * hd), hd) };
                            let qi = &lc.q[col(&lc.q, i)];
                            for j in 0..=i {
                                let p = a[i * t + j];
                                let ds = p * (dp[j] - sdot) * scale;
                                let kj = &lc.k[col(&lc.k, j)];
                                let dkj = unsafe { std::slice::from_raw_parts_mut(kp.0.add((bi * t + j) * d + h * hd), hd) };
                                let dvj = unsafe { std::slice::from_raw_parts_mut(vp.0.add((bi * t + j) * d + h * hd), hd) };
                                for e in 0..hd {
                                    dqi[e] += ds * kj[e];
                                    dkj[e] += ds * qi[e];
                                    dvj[e] += p * doi[e];
                                }
                            }
                        }
                    }
                });
            }
            self.rope_apply(&mut dq, t, true);
            self.rope_apply(&mut dk, t, true);
            linear_bwd_w(&dq, &lc.xn, &mut grad[lo.wq..lo.wq + d * d], n, d, d);
            linear_bwd_w(&dk, &lc.xn, &mut grad[lo.wk..lo.wk + d * d], n, d, d);
            linear_bwd_w(&dv, &lc.xn, &mut grad[lo.wv..lo.wv + d * d], n, d, d);
            let mut dxn = vec![0.0f32; n * d];
            linear_bwd_x(&dq, self.p(lo.wq, d * d), &mut dxn, n, d, d, false);
            linear_bwd_x(&dk, self.p(lo.wk, d * d), &mut dxn, n, d, d, true);
            linear_bwd_x(&dv, self.p(lo.wv, d * d), &mut dxn, n, d, d, true);
            rmsnorm_bwd(&lc.x_in, &lc.inv1, self.p(lo.attn_norm, d), &dxn, &mut dx, &mut grad[lo.attn_norm..lo.attn_norm + d], d);
        }
        for (r, &tok) in cache.tokens.iter().enumerate() {
            let o = lay.emb + tok as usize * d;
            for i in 0..d {
                grad[o + i] += dx[r * d + i];
            }
        }
    }

    /// Logits for the next token after `ctx` (single sequence, full recompute).
    pub fn next_logits(&self, ctx: &[u32]) -> Vec<f32> {
        let start = ctx.len().saturating_sub(self.cfg.ctx);
        let c = &ctx[start..];
        let cache = self.forward(c, 1, c.len());
        let v = self.cfg.vocab;
        cache.logits[(c.len() - 1) * v..c.len() * v].to_vec()
    }

    /// Greedy decoding with the reference engine's repetition penalty (1.2 over the last 64
    /// generated tokens). Stops at `eos`.
    pub fn generate_greedy(&self, prompt: &[u32], max_new: usize, eos: u32) -> Vec<u32> {
        let mut ctx = prompt.to_vec();
        let mut out = Vec::new();
        let mut recent: Vec<u32> = Vec::new();
        for _ in 0..max_new {
            if ctx.len() >= self.cfg.ctx {
                break;
            }
            let mut l = self.next_logits(&ctx);
            for &tk in &recent {
                let x = &mut l[tk as usize];
                if *x > 0.0 {
                    *x /= 1.2;
                } else {
                    *x *= 1.2;
                }
            }
            let next = l
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(i, _)| i as u32)
                .unwrap();
            if next == eos {
                break;
            }
            out.push(next);
            if recent.len() >= 64 {
                recent.remove(0);
            }
            recent.push(next);
            ctx.push(next);
        }
        out
    }
}

/// AdamW with decoupled weight decay on matrices only.
pub struct AdamW {
    pub m: Vec<f32>,
    pub v: Vec<f32>,
    pub step: u64,
    decay_mask: Vec<(usize, usize, bool)>,
}

impl AdamW {
    pub fn new(lay: &Layout) -> Self {
        AdamW {
            m: vec![0.0; lay.total],
            v: vec![0.0; lay.total],
            step: 0,
            decay_mask: lay.tensors.iter().map(|(_, o, n, m)| (*o, *n, *m)).collect(),
        }
    }

    pub fn update(&mut self, w: &mut [f32], g: &[f32], lr: f32, wd: f32, b1: f32, b2: f32) {
        self.step += 1;
        let bc1 = 1.0 - b1.powi(self.step as i32);
        let bc2 = 1.0 - b2.powi(self.step as i32);
        for &(o, n, mat) in &self.decay_mask {
            let dec = if mat { lr * wd } else { 0.0 };
            for i in o..o + n {
                let gi = g[i];
                self.m[i] = b1 * self.m[i] + (1.0 - b1) * gi;
                self.v[i] = b2 * self.v[i] + (1.0 - b2) * gi * gi;
                let mh = self.m[i] / bc1;
                let vh = self.v[i] / bc2;
                w[i] -= lr * mh / (vh.sqrt() + 1e-8) + dec * w[i];
            }
        }
    }
}

/// Scale `g` so its global L2 norm is at most `max`; returns the norm before clipping.
pub fn clip_grad(g: &mut [f32], max: f32) -> f32 {
    let norm = g.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>().sqrt() as f32;
    if norm > max {
        let s = max / norm;
        g.iter_mut().for_each(|x| *x *= s);
    }
    norm
}

/// Key/value cache for incremental decoding of `b` sequences (docs/EXPERTS_V3.md sampling).
pub struct KvState {
    pub pos: usize,
    pub b: usize,
    k: Vec<Vec<f32>>,
    v: Vec<Vec<f32>>,
}

impl Model {
    fn rope_row(&self, x: &mut [f32], pos: usize) {
        let hd = self.cfg.head_dim();
        let half = hd / 2;
        for h in 0..self.cfg.n_heads {
            for i in 0..half {
                let (c, s) = (self.cos[pos * half + i], self.sin[pos * half + i]);
                let ia = h * hd + 2 * i;
                let (x0, x1) = (x[ia], x[ia + 1]);
                x[ia] = x0 * c - x1 * s;
                x[ia + 1] = x0 * s + x1 * c;
            }
        }
    }

    pub fn kv_new(&self, b: usize) -> KvState {
        let n = b * self.cfg.ctx * self.cfg.dim;
        KvState { pos: 0, b, k: vec![vec![0.0; n]; self.cfg.n_layers], v: vec![vec![0.0; n]; self.cfg.n_layers] }
    }

    /// Copy a 1-sequence state into `b` identical sequences (shared prompt).
    pub fn kv_expand(&self, st: &KvState, b: usize) -> KvState {
        assert_eq!(st.b, 1);
        let per = self.cfg.ctx * self.cfg.dim;
        let rep = |x: &Vec<f32>| -> Vec<f32> { (0..b).flat_map(|_| x[..per].iter().copied()).collect() };
        KvState { pos: st.pos, b, k: st.k.iter().map(rep).collect(), v: st.v.iter().map(rep).collect() }
    }

    /// Feed one token per sequence at `st.pos`; returns logits [b, vocab].
    pub fn kv_step(&self, st: &mut KvState, tokens: &[u32]) -> Vec<f32> {
        let c = &self.cfg;
        let (d, f, nv, nh, hd, b, ctx) = (c.dim, c.ff, c.vocab, c.n_heads, c.head_dim(), st.b, c.ctx);
        assert!(tokens.len() == b && st.pos < ctx);
        let pos = st.pos;
        let mut x = vec![0.0f32; b * d];
        for (r, &tok) in tokens.iter().enumerate() {
            x[r * d..(r + 1) * d].copy_from_slice(self.p(self.lay.emb + tok as usize * d, d));
        }
        let scale = 1.0 / (hd as f32).sqrt();
        for (li, lo) in self.lay.layers.iter().enumerate() {
            let (xn, _) = rmsnorm_fwd(&x, self.p(lo.attn_norm, d), d, c.eps);
            let mut q = linear(&xn, self.p(lo.wq, d * d), b, d, d);
            let mut k = linear(&xn, self.p(lo.wk, d * d), b, d, d);
            let vv = linear(&xn, self.p(lo.wv, d * d), b, d, d);
            for r in 0..b {
                self.rope_row(&mut q[r * d..(r + 1) * d], pos);
                self.rope_row(&mut k[r * d..(r + 1) * d], pos);
                let o = (r * ctx + pos) * d;
                st.k[li][o..o + d].copy_from_slice(&k[r * d..(r + 1) * d]);
                st.v[li][o..o + d].copy_from_slice(&vv[r * d..(r + 1) * d]);
            }
            let (kc, vc) = (&st.k[li], &st.v[li]);
            let mut o = vec![0.0f32; b * d];
            let mut sc = vec![0.0f32; pos + 1];
            for r in 0..b {
                for h in 0..nh {
                    let qi = &q[r * d + h * hd..r * d + h * hd + hd];
                    let mut mx = f32::NEG_INFINITY;
                    for j in 0..=pos {
                        let kj = &kc[(r * ctx + j) * d + h * hd..(r * ctx + j) * d + h * hd + hd];
                        let s: f32 = qi.iter().zip(kj).map(|(a, b)| a * b).sum::<f32>() * scale;
                        sc[j] = s;
                        mx = mx.max(s);
                    }
                    let mut sum = 0.0f32;
                    for s in sc.iter_mut() {
                        *s = (*s - mx).exp();
                        sum += *s;
                    }
                    let orow = &mut o[r * d + h * hd..r * d + h * hd + hd];
                    for j in 0..=pos {
                        let p = sc[j] / sum;
                        let vj = &vc[(r * ctx + j) * d + h * hd..(r * ctx + j) * d + h * hd + hd];
                        for e in 0..hd {
                            orow[e] += p * vj[e];
                        }
                    }
                }
            }
            let a_out = linear(&o, self.p(lo.wo, d * d), b, d, d);
            let x_mid: Vec<f32> = x.iter().zip(&a_out).map(|(a, b)| a + b).collect();
            let (xn2, _) = rmsnorm_fwd(&x_mid, self.p(lo.ffn_norm, d), d, c.eps);
            let g = linear(&xn2, self.p(lo.w_gate, f * d), b, d, f);
            let u = linear(&xn2, self.p(lo.w_up, f * d), b, d, f);
            let hh: Vec<f32> = g.iter().zip(&u).map(|(&g, &u)| silu(g) * u).collect();
            let fo = linear(&hh, self.p(lo.w_down, d * f), b, f, d);
            let mut x_out = x_mid.clone();
            for r in 0..b {
                let fr = &fo[r * d..(r + 1) * d];
                let mut s = 1.0f32;
                if c.ffn_clamp {
                    let xl2 = x_mid[r * d..(r + 1) * d].iter().map(|&v| v * v).sum::<f32>().sqrt().max(1.0);
                    let fl2 = fr.iter().map(|&v| v * v).sum::<f32>().sqrt();
                    if fl2 > xl2 * 3.0 {
                        s = xl2 * 3.0 / fl2;
                    }
                }
                for i in 0..d {
                    x_out[r * d + i] += fr[i] * s;
                }
            }
            x = x_out;
        }
        st.pos += 1;
        let (xf, _) = rmsnorm_fwd(&x, self.p(self.lay.out_norm, d), d, c.eps);
        linear(&xf, self.p(self.lay.out, nv * d), b, d, nv)
    }

    /// `k` completions of `prompt`: completion 0 is greedy, the others sample at `temp`.
    /// Each stops at `eos` (not included), at `max_new` tokens or at the context end.
    pub fn sample_k(&self, prompt: &[u32], k: usize, max_new: usize, eos: u32, temp: f32, seed: u64) -> Vec<Vec<u32>> {
        let v = self.cfg.vocab;
        let mut outs = vec![Vec::new(); k];
        if prompt.is_empty() || prompt.len() >= self.cfg.ctx {
            return outs;
        }
        let mut one = self.kv_new(1);
        let mut last = Vec::new();
        for &t in prompt {
            last = self.kv_step(&mut one, &[t]);
        }
        let mut st = self.kv_expand(&one, k);
        let mut logits: Vec<f32> = (0..k).flat_map(|_| last.iter().copied()).collect();
        let mut rng = Rng::new(seed);
        let mut done = vec![false; k];
        for _ in 0..max_new {
            let mut next = vec![eos; k];
            for r in 0..k {
                if done[r] {
                    continue;
                }
                let l = &logits[r * v..(r + 1) * v];
                let tok = if r == 0 || temp <= 0.0 {
                    l.iter().enumerate().max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal)).map(|(i, _)| i).unwrap()
                } else {
                    let mx = l.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                    let ps: Vec<f64> = l.iter().map(|&x| (((x - mx) / temp) as f64).exp()).collect();
                    let tot: f64 = ps.iter().sum();
                    let mut u = rng.uniform() * tot;
                    let mut pick = v - 1;
                    for (i, p) in ps.iter().enumerate() {
                        if u < *p {
                            pick = i;
                            break;
                        }
                        u -= p;
                    }
                    pick
                } as u32;
                if tok == eos {
                    done[r] = true;
                } else {
                    outs[r].push(tok);
                    next[r] = tok;
                }
            }
            if done.iter().all(|x| *x) || st.pos >= self.cfg.ctx {
                break;
            }
            logits = self.kv_step(&mut st, &next);
        }
        outs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny(clamp: bool) -> Config {
        Config { vocab: 11, dim: 8, n_layers: 2, n_heads: 2, ff: 12, ctx: 6, eps: 1e-5, rope_theta: 10000.0, ffn_clamp: clamp }
    }

    fn loss(m: &Model, x: &[u32], y: &[u32], b: usize, t: usize) -> f64 {
        let mut c = m.forward(x, b, t);
        m.loss_and_dlogits(&mut c, y) as f64
    }

    #[test]
    fn gradient_matches_finite_differences() {
        let cfg = tiny(false);
        let mut m = Model::new(cfg.clone(), 3, 0.4);
        // perturb norm weights so their gradients are non-trivial
        let mut rng = Rng::new(9);
        for (name, o, n, mat) in m.lay.tensors.clone() {
            if !mat {
                let _ = name;
                for i in o..o + n {
                    m.w[i] = 1.0 + 0.3 * rng.normal() as f32;
                }
            }
        }
        let (b, t) = (2, 5);
        let x: Vec<u32> = (0..b * t).map(|_| rng.below(cfg.vocab) as u32).collect();
        let y: Vec<u32> = (0..b * t).map(|_| rng.below(cfg.vocab) as u32).collect();
        let mut cache = m.forward(&x, b, t);
        m.loss_and_dlogits(&mut cache, &y);
        let mut g = vec![0.0f32; m.lay.total];
        m.backward(&cache, &mut g);
        let mut worst = 0.0f64;
        let mut checked = 0;
        let (mut dot, mut nn, mut na) = (0.0f64, 0.0f64, 0.0f64);
        for (name, o, n, _) in m.lay.tensors.clone() {
            for k in 0..n.min(12) {
                let i = o + (k * 7919) % n;
                let orig = m.w[i];
                let h = 3e-3f32;
                m.w[i] = orig + h;
                let lp = loss(&m, &x, &y, b, t);
                m.w[i] = orig - h;
                let lm = loss(&m, &x, &y, b, t);
                m.w[i] = orig;
                let num = (lp - lm) / (2.0 * h as f64);
                let ana = g[i] as f64;
                let err = (num - ana).abs() / (1e-3 + num.abs().max(ana.abs()));
                assert!(err < 3e-2 || (num - ana).abs() < 3e-4, "{name}[{i}] num={num} ana={ana}");
                dot += num * ana;
                nn += num * num;
                na += ana * ana;
                worst = worst.max(err);
                checked += 1;
            }
        }
        assert!(checked > 100, "checked {checked}");
        let cos = dot / (nn.sqrt() * na.sqrt());
        assert!(cos > 0.999, "cosine(num, ana) = {cos}");
        eprintln!("gradcheck: {checked} params, worst rel err {worst:.2e}");
    }

    #[test]
    fn training_reduces_loss_on_tiny_pattern() {
        let mut cfg = tiny(true);
        cfg.dim = 16;
        cfg.n_heads = 4;
        cfg.ff = 32;
        cfg.ctx = 8;
        let mut m = Model::new(cfg.clone(), 1, 0.05);
        let mut opt = AdamW::new(&m.lay);
        let seq: Vec<u32> = (0..9).map(|i| (i * 3 % 11) as u32).collect();
        let (x, y) = (&seq[..8], &seq[1..9]);
        let mut first = 0.0;
        let mut last = 0.0;
        for step in 0..150 {
            let mut c = m.forward(x, 1, 8);
            let l = m.loss_and_dlogits(&mut c, y);
            let mut g = vec![0.0f32; m.lay.total];
            m.backward(&c, &mut g);
            clip_grad(&mut g, 1.0);
            opt.update(&mut m.w, &g, 1e-2, 0.0, 0.9, 0.95);
            if step == 0 {
                first = l;
            }
            last = l;
        }
        assert!(last < first * 0.1, "first {first} last {last}");
        assert_eq!(m.generate_greedy(&seq[..2], 3, 999), seq[2..5].to_vec());
    }

    #[test]
    fn kv_decode_matches_full_forward() {
        let cfg = Config { vocab: 40, dim: 16, n_layers: 2, n_heads: 2, ff: 24, ctx: 12, eps: 1e-5, rope_theta: 10000.0, ffn_clamp: true };
        let m = Model::new(cfg, 7, 0.3);
        let toks = [3u32, 9, 1, 30, 7, 7, 2];
        let mut st = m.kv_new(1);
        for i in 0..toks.len() {
            let kv = m.kv_step(&mut st, &toks[i..i + 1]);
            let full = m.next_logits(&toks[..=i]);
            for (a, b) in kv.iter().zip(&full) {
                assert!((a - b).abs() < 1e-4, "pos {i}: {a} vs {b}");
            }
        }
        let outs = m.sample_k(&toks[..3], 4, 5, 39, 0.8, 1);
        assert_eq!(outs.len(), 4);
        let g = m.generate_greedy(&toks[..3], 1, 39);
        assert_eq!(outs[0].first(), g.first());
    }
}
