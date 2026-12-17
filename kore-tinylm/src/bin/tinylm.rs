//! tinylm CLI: prep | bench | train | eval | export | sample
//!
//!   tinylm prep   --out DIR --repo REPO --engine-docs DIR [--vocab 4096]
//!   tinylm bench  --out DIR [model flags] [--steps 3]
//!   tinylm train  --out DIR [model flags] --minutes M [--batch 8] [--lr 1e-3]
//!   tinylm eval   --out DIR              (full val ppl + baselines + samples -> DIR/results.txt)
//!   tinylm export --out DIR --gguf PATH
//!   tinylm sample --gguf PATH --prompt TEXT [--n 40]
//! model flags: --dim 256 --layers 4 --heads 8 --ff 688 --ctx 256

use kore_tinylm::baseline::Baselines;
use kore_tinylm::bpe::{Tokenizer, EOS_ID};
use kore_tinylm::model::{clip_grad, AdamW, Config, Model};
use kore_tinylm::rng::Rng;
use kore_tinylm::{data, gguf};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const PROMPTS: [&str; 3] = ["KORE is", "fn main() {", "The brain"];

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

fn read_u16s(p: &Path) -> Vec<u32> {
    std::fs::read(p).expect("read tokens").chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]) as u32).collect()
}

fn write_u16s(p: &Path, t: &[u32]) {
    let mut b = Vec::with_capacity(t.len() * 2);
    for &x in t {
        b.extend_from_slice(&(x as u16).to_le_bytes());
    }
    std::fs::write(p, b).unwrap();
}

fn model_cfg(a: &Args, vocab: usize) -> Config {
    Config {
        vocab,
        dim: a.n("dim", 256),
        n_layers: a.n("layers", 4),
        n_heads: a.n("heads", 8),
        ff: a.n("ff", 688),
        ctx: a.n("ctx", 256),
        eps: 1e-5,
        rope_theta: 10000.0,
        ffn_clamp: true,
    }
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

struct Log(std::fs::File);
impl Log {
    fn open(p: &Path) -> Log {
        Log(std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap())
    }
    fn line(&mut self, s: &str) {
        writeln!(self.0, "{s}").unwrap();
        self.0.flush().unwrap();
    }
}

fn prep(a: &Args) {
    let out = PathBuf::from(a.s("out", "."));
    std::fs::create_dir_all(&out).unwrap();
    let files = data::source_files(Path::new(&a.s("repo", ".")), Path::new(&a.s("engine-docs", "")));
    let corpus = data::build(&files);
    let t0 = Instant::now();
    let train_texts: Vec<&str> = corpus.train.iter().map(|(s, _)| s.as_str()).collect();
    let tok = Tokenizer::train(&train_texts, a.n("vocab", 4096));
    tok.save(&out.join("tokenizer.txt")).unwrap();
    let bpe_secs = t0.elapsed().as_secs_f64();
    let mut cache = HashMap::new();
    let enc = |blocks: &[(String, bool)], cache: &mut HashMap<String, Vec<u32>>| {
        let mut v = Vec::new();
        for (s, last) in blocks {
            tok.encode_cached(s, cache, &mut v);
            if *last {
                v.push(EOS_ID);
            }
        }
        v
    };
    let tr = enc(&corpus.train, &mut cache);
    let va = enc(&corpus.val, &mut cache);
    write_u16s(&out.join("train.bin"), &tr);
    write_u16s(&out.join("val.bin"), &va);
    let vb: usize = corpus.val.iter().map(|(s, _)| s.len()).sum();
    let msg = format!(
        "prep: files={} bytes={} train_blocks={} val_blocks={} val_bytes={} vocab={} merges={} bpe_secs={:.1} train_tokens={} val_tokens={} bytes_per_token={:.2}",
        corpus.n_files,
        corpus.bytes,
        corpus.train.len(),
        corpus.val.len(),
        vb,
        tok.vocab_size(),
        tok.merges.len(),
        bpe_secs,
        tr.len(),
        va.len(),
        corpus.bytes as f64 / (tr.len() + va.len()) as f64
    );
    Log::open(&out.join("prep.log")).line(&msg);
    println!("{msg}");
}

fn batch(train: &[u32], b: usize, t: usize, rng: &mut Rng) -> (Vec<u32>, Vec<u32>) {
    let mut x = Vec::with_capacity(b * t);
    let mut y = Vec::with_capacity(b * t);
    for _ in 0..b {
        let o = rng.below(train.len() - t - 1);
        x.extend_from_slice(&train[o..o + t]);
        y.extend_from_slice(&train[o + 1..o + t + 1]);
    }
    (x, y)
}

/// Mean NLL over the first `max_windows` non-overlapping val windows.
fn val_loss(m: &Model, val: &[u32], max_windows: usize) -> (f64, usize) {
    let t = m.cfg.ctx;
    let nw = ((val.len() - 1) / t).min(max_windows);
    let mut tot = 0.0;
    let mut cnt = 0;
    let bs = 8;
    let mut w = 0;
    while w < nw {
        let nb = bs.min(nw - w);
        let mut x = Vec::new();
        let mut y = Vec::new();
        for k in w..w + nb {
            x.extend_from_slice(&val[k * t..k * t + t]);
            y.extend_from_slice(&val[k * t + 1..k * t + t + 1]);
        }
        tot += m.nll(&x, &y, nb, t);
        cnt += nb * t;
        w += nb;
    }
    (tot / cnt as f64, cnt)
}

fn train(a: &Args, bench_only: bool) {
    let out = PathBuf::from(a.s("out", "."));
    let tok = Tokenizer::load(&out.join("tokenizer.txt")).unwrap();
    let tr = read_u16s(&out.join("train.bin"));
    let va = read_u16s(&out.join("val.bin"));
    let cfg = model_cfg(a, tok.vocab_size());
    let mut m = Model::new(cfg.clone(), a.n("seed", 1234) as u64, 0.02);
    let mut opt = AdamW::new(&m.lay);
    let (b, t) = (a.n("batch", 8), cfg.ctx);
    let peak = a.f("lr", 1e-3);
    let min_lr = peak * 0.1;
    let warm = a.n("warmup", 100) as f32;
    let budget = a.f("minutes", 1.0) as f64 * 60.0;
    let eval_every = a.f("eval-secs", 300.0) as f64;
    let mut rng = Rng::new(a.n("seed", 1234) as u64 ^ 77);
    let mut log = Log::open(&out.join(if bench_only { "bench.log" } else { "train.log" }));
    log.line(&format!(
        "config {:?} params={} batch={} tokens/step={} peak_lr={} budget_s={} threads={} train_tokens={} val_tokens={}",
        cfg,
        m.n_params(),
        b,
        b * t,
        peak,
        budget,
        kore_tinylm::gemm::n_threads(),
        tr.len(),
        va.len()
    ));
    let start = Instant::now();
    let mut grad = vec![0.0f32; m.lay.total];
    let mut last_eval = 0.0f64;
    let mut step = 0usize;
    let mut ema = 0.0f64;
    let max_steps = if bench_only { a.n("steps", 3) } else { usize::MAX };
    loop {
        let el = start.elapsed().as_secs_f64();
        if el >= budget || step >= max_steps {
            break;
        }
        let frac = (el / budget) as f32;
        let lr = if (step as f32) < warm {
            peak * (step as f32 + 1.0) / warm
        } else {
            min_lr + 0.5 * (peak - min_lr) * (1.0 + (std::f32::consts::PI * frac).cos())
        };
        let (x, y) = batch(&tr, b, t, &mut rng);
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
        if step % 10 == 0 || bench_only {
            log.line(&format!(
                "step {step} t={:.0}s loss={loss:.4} ema={ema:.4} lr={lr:.2e} gnorm={gn:.3} step_s={dt:.2} tok_s={:.0}",
                start.elapsed().as_secs_f64(),
                (b * t) as f64 / dt
            ));
        }
        if !bench_only && start.elapsed().as_secs_f64() - last_eval >= eval_every {
            last_eval = start.elapsed().as_secs_f64();
            let (vl, n) = val_loss(&m, &va, 48);
            log.line(&format!("eval step {step} t={last_eval:.0}s val_loss={vl:.4} val_ppl={:.2} (first {n} val targets) train_ema={ema:.4}", vl.exp()));
            save_ckpt(&out.join("ckpt.bin"), &m);
        }
    }
    if !bench_only {
        save_ckpt(&out.join("ckpt.bin"), &m);
        log.line(&format!("done steps={step} tokens_seen={} wall_s={:.0}", step * b * t, start.elapsed().as_secs_f64()));
    }
    println!("{} steps, last ema loss {ema:.4}", step);
}

fn eval(a: &Args) {
    let out = PathBuf::from(a.s("out", "."));
    let tok = Tokenizer::load(&out.join("tokenizer.txt")).unwrap();
    let tr = read_u16s(&out.join("train.bin"));
    let va = read_u16s(&out.join("val.bin"));
    let m = load_ckpt(&out.join("ckpt.bin"));
    let t = m.cfg.ctx;
    let (vl, n) = val_loss(&m, &va, usize::MAX);
    let nw = (va.len() - 1) / t;
    let mut pairs = Vec::with_capacity(nw * t);
    for k in 0..nw {
        for i in 0..t {
            pairs.push((va[k * t + i], va[k * t + i + 1]));
        }
    }
    let base = Baselines::fit(&tr, tok.vocab_size());
    let (pu, pb) = base.ppl(&pairs);
    let mut r = format!(
        "val_targets={n} model_val_loss={vl:.4} model_val_ppl={:.2} unigram_ppl={pu:.2} bigram_ppl={pb:.2} params={}\n",
        vl.exp(),
        m.n_params()
    );
    for p in PROMPTS {
        let ids = tok.encode(p);
        let g = m.generate_greedy(&ids, 40, EOS_ID);
        r.push_str(&format!("sample {p:?} -> {:?}\n", tok.decode(&g)));
    }
    std::fs::write(out.join("results.txt"), &r).unwrap();
    print!("{r}");
}

fn export(a: &Args) {
    let out = PathBuf::from(a.s("out", "."));
    let tok = Tokenizer::load(&out.join("tokenizer.txt")).unwrap();
    let m = load_ckpt(&out.join("ckpt.bin"));
    let path = PathBuf::from(a.s("gguf", "kore-tiny.gguf"));
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    gguf::export_llama(&path, &m, &tok, "kore-tiny").unwrap();
    // Verify the round trip immediately.
    let (m2, t2) = gguf::import_llama(&path).unwrap();
    assert_eq!(m2.w, m.w);
    assert_eq!(t2.encode("fn main() { KORE }"), tok.encode("fn main() { KORE }"));
    println!("exported {} bytes={}", path.display(), std::fs::metadata(&path).unwrap().len());
}

fn sample(a: &Args) {
    let (m, tok) = gguf::import_llama(Path::new(&a.s("gguf", "kore-tiny.gguf"))).unwrap();
    let p = a.s("prompt", "KORE is");
    let g = m.generate_greedy(&tok.encode(&p), a.n("n", 40), EOS_ID);
    println!("{}", tok.decode(&g));
}

fn main() {
    let (cmd, a) = Args::parse();
    match cmd.as_str() {
        "prep" => prep(&a),
        "bench" => train(&a, true),
        "train" => train(&a, false),
        "eval" => eval(&a),
        "export" => export(&a),
        "sample" => sample(&a),
        _ => eprintln!("usage: tinylm prep|bench|train|eval|export|sample (see source header)"),
    }
}
