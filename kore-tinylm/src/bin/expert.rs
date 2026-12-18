//! expert CLI: train a specialist model on "prompt => answer" lines (docs/EXPERTS_V3.md).
//!
//!   expert train --train FILE --val FILE --out DIR --minutes M [--bench-steps N]
//!                [--vocab 2048 --dim 288 --layers 4 --heads 8 --ff 768 --ctx 192 --batch 8 --lr 1e-3 --seed 1234]
//!   expert export --out DIR --gguf PATH [--name expert-sql]
//!
//! Every line is one example; it is encoded and followed by EOS. A training window always starts at an example
//! boundary and runs on into the following examples, so every answer is seen with its whole prompt.
use kore_tinylm::bpe::{Tokenizer, EOS_ID};
use kore_tinylm::model::{clip_grad, AdamW, Config, Model};
use kore_tinylm::rng::Rng;
use kore_tinylm::{gemm, gguf};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

struct Args(HashMap<String, String>);
impl Args {
    fn parse() -> (String, Args) {
        let v: Vec<String> = std::env::args().skip(1).collect();
        let cmd = v.first().cloned().unwrap_or_default();
        let mut m = HashMap::new();
        let mut i = 1;
        while i < v.len() {
            if let Some(k) = v[i].strip_prefix("--") {
                m.insert(k.to_string(), v.get(i + 1).cloned().unwrap_or_default());
                i += 2;
            } else {
                i += 1;
            }
        }
        (cmd, Args(m))
    }
    fn s(&self, k: &str, d: &str) -> String {
        self.0.get(k).cloned().unwrap_or_else(|| d.to_string())
    }
    fn n(&self, k: &str, d: usize) -> usize {
        self.0.get(k).and_then(|x| x.parse().ok()).unwrap_or(d)
    }
    fn f(&self, k: &str, d: f32) -> f32 {
        self.0.get(k).and_then(|x| x.parse().ok()).unwrap_or(d)
    }
}

fn log(out: &Path, s: &str) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(out.join("train.log")).unwrap();
    writeln!(f, "{s}").unwrap();
}

fn lines(p: &str) -> Vec<String> {
    std::fs::read_to_string(p).expect("read corpus").lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()
}

fn encode_all(tok: &Tokenizer, ls: &[String]) -> Vec<Vec<u32>> {
    let mut cache = HashMap::new();
    ls.iter()
        .map(|l| {
            let mut v = Vec::new();
            tok.encode_cached(l, &mut cache, &mut v);
            v.push(EOS_ID);
            v
        })
        .collect()
}

/// Window of t+1 tokens starting at example `i` and running on into the next ones.
fn window(ex: &[Vec<u32>], mut i: usize, t: usize) -> Vec<u32> {
    let mut w = Vec::with_capacity(t + 1);
    while w.len() < t + 1 {
        let e = &ex[i % ex.len()];
        let need = t + 1 - w.len();
        w.extend_from_slice(&e[..need.min(e.len())]);
        i += 1;
    }
    w
}

fn save_ckpt(p: &Path, m: &Model) {
    let c = &m.cfg;
    let mut b = format!("tinylm-ckpt {} {} {} {} {} {}\n", c.vocab, c.dim, c.n_layers, c.n_heads, c.ff, c.ctx).into_bytes();
    for x in &m.w {
        b.extend_from_slice(&x.to_le_bytes());
    }
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, b).unwrap();
    std::fs::rename(&tmp, p).unwrap();
}

fn load_ckpt(p: &Path) -> Model {
    let b = std::fs::read(p).expect("read ckpt");
    let nl = b.iter().position(|&c| c == b'\n').unwrap();
    let h: Vec<usize> = std::str::from_utf8(&b[..nl]).unwrap().split(' ').skip(1).map(|x| x.parse().unwrap()).collect();
    let cfg = Config { vocab: h[0], dim: h[1], n_layers: h[2], n_heads: h[3], ff: h[4], ctx: h[5], eps: 1e-5, rope_theta: 10000.0, ffn_clamp: true };
    let w = b[nl + 1..].chunks_exact(4).map(|x| f32::from_le_bytes(x.try_into().unwrap())).collect();
    Model::from_weights(cfg, w)
}

fn val_loss(m: &Model, va: &[Vec<u32>], n: usize) -> f64 {
    let t = m.cfg.ctx;
    let (mut tot, mut cnt) = (0.0, 0usize);
    let step = (va.len() / n.max(1)).max(1);
    for k in 0..n.min(va.len()) {
        let w = window(va, k * step, t);
        tot += m.nll(&w[..t], &w[1..], 1, t);
        cnt += t;
    }
    tot / cnt.max(1) as f64
}

fn train(a: &Args) {
    let out = PathBuf::from(a.s("out", "."));
    std::fs::create_dir_all(&out).unwrap();
    let tr_l = lines(&a.s("train", "train.txt"));
    let va_l = lines(&a.s("val", "val.txt"));
    let tok_path = out.join("tokenizer.txt");
    let t0 = Instant::now();
    let tok = match Tokenizer::load(&tok_path) {
        Ok(t) => t,
        Err(_) => {
            // BPE on an evenly spaced sample of at most 30k train lines (train split only)
            let st = (tr_l.len() / 30000).max(1);
            let sample: Vec<&str> = tr_l.iter().step_by(st).map(String::as_str).collect();
            let t = Tokenizer::train(&sample, a.n("vocab", 2048));
            t.save(&tok_path).unwrap();
            t
        }
    };
    let tr = encode_all(&tok, &tr_l);
    let va = encode_all(&tok, &va_l);
    let ntok: usize = tr.iter().map(Vec::len).sum();
    let maxlen = tr.iter().map(Vec::len).max().unwrap_or(0);
    let cfg = Config {
        vocab: tok.vocab_size(),
        dim: a.n("dim", 288),
        n_layers: a.n("layers", 4),
        n_heads: a.n("heads", 8),
        ff: a.n("ff", 768),
        ctx: a.n("ctx", 192),
        eps: 1e-5,
        rope_theta: 10000.0,
        ffn_clamp: true,
    };
    let seed = a.n("seed", 1234) as u64;
    let ck = out.join("ckpt.bin");
    let mut m = Model::new(cfg.clone(), seed, 0.02);
    let mut opt = AdamW::new(&m.lay);
    let (b, t) = (a.n("batch", 8), cfg.ctx);
    let peak = a.f("lr", 1e-3);
    let min_lr = peak * 0.1;
    let warm = 100.0f32;
    let budget = a.f("minutes", 1.0) as f64 * 60.0;
    let bench = a.n("bench-steps", 0);
    log(&out, &format!(
        "config {cfg:?} params={} threads={} train_ex={} val_ex={} train_tokens={ntok} max_ex_tokens={maxlen} prep_s={:.0} budget_s={budget}",
        m.n_params(), gemm::n_threads(), tr.len(), va.len(), t0.elapsed().as_secs_f64()
    ));
    let mut rng = Rng::new(seed ^ 77);
    let mut grad = vec![0.0f32; m.lay.total];
    let start = Instant::now();
    let (mut step, mut ema, mut last_eval) = (0usize, 0.0f64, 0.0f64);
    loop {
        let el = start.elapsed().as_secs_f64();
        if el >= budget || (bench > 0 && step >= bench) {
            break;
        }
        let frac = (el / budget) as f32;
        let lr = if (step as f32) < warm { peak * (step as f32 + 1.0) / warm } else { min_lr + 0.5 * (peak - min_lr) * (1.0 + (std::f32::consts::PI * frac).cos()) };
        let (mut x, mut y) = (Vec::with_capacity(b * t), Vec::with_capacity(b * t));
        for _ in 0..b {
            let w = window(&tr, rng.below(tr.len()), t);
            x.extend_from_slice(&w[..t]);
            y.extend_from_slice(&w[1..]);
        }
        let ts = Instant::now();
        let mut cache = m.forward(&x, b, t);
        let loss = m.loss_and_dlogits(&mut cache, &y) as f64;
        grad.iter_mut().for_each(|g| *g = 0.0);
        m.backward(&cache, &mut grad);
        drop(cache);
        let gn = clip_grad(&mut grad, 1.0);
        opt.update(&mut m.w, &grad, lr, 0.1, 0.9, 0.95);
        let dt = ts.elapsed().as_secs_f64();
        ema = if step == 0 { loss } else { 0.98 * ema + 0.02 * loss };
        step += 1;
        if step % 20 == 0 || bench > 0 {
            log(&out, &format!("step {step} t={:.0}s loss={loss:.4} ema={ema:.4} lr={lr:.2e} gnorm={gn:.3} tok_s={:.0}", start.elapsed().as_secs_f64(), (b * t) as f64 / dt));
        }
        if bench == 0 && start.elapsed().as_secs_f64() - last_eval >= 600.0 {
            last_eval = start.elapsed().as_secs_f64();
            let vl = val_loss(&m, &va, 32);
            log(&out, &format!("eval step {step} t={last_eval:.0}s val_loss={vl:.4} train_ema={ema:.4}"));
            save_ckpt(&ck, &m);
        }
    }
    if bench == 0 {
        save_ckpt(&ck, &m);
        let vl = val_loss(&m, &va, 64);
        log(&out, &format!("done steps={step} tokens_seen={} wall_s={:.0} final_val_loss={vl:.4}", step * b * t, start.elapsed().as_secs_f64()));
    }
}

fn export(a: &Args) {
    let out = PathBuf::from(a.s("out", "."));
    let tok = Tokenizer::load(&out.join("tokenizer.txt")).unwrap();
    let m = load_ckpt(&out.join("ckpt.bin"));
    let path = PathBuf::from(a.s("gguf", "expert.gguf"));
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    gguf::export_llama(&path, &m, &tok, &a.s("name", "expert-sql")).unwrap();
    let (m2, t2) = gguf::import_llama(&path).unwrap();
    assert_eq!(m2.w, m.w);
    assert_eq!(t2.encode("SELECT SUM(x) FROM t"), tok.encode("SELECT SUM(x) FROM t"));
    println!("exported {} bytes={}", path.display(), std::fs::metadata(&path).unwrap().len());
}

fn main() {
    let (cmd, a) = Args::parse();
    match cmd.as_str() {
        "train" => train(&a),
        "export" => export(&a),
        _ => eprintln!("usage: expert train|export (see source header)"),
    }
}
