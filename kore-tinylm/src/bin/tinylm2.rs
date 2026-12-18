//! tinylm2 CLI (kore-tiny v2, multi-language code model): prep | train | eval | export
//!
//!   tinylm2 prep   --out DIR --repo R --killer K --pylib L --java J [--scrub TERMS.txt] [--vocab 16384]
//!   tinylm2 train  --out DIR --ckpt-dir C [model flags] --minutes M [--resume 1]
//!   tinylm2 eval   --out DIR --ckpt-dir C --v1 V1.gguf   (-> DIR/results_v2.txt)
//!   tinylm2 export --out DIR --ckpt-dir C --gguf PATH
//! model flags: --dim 384 --layers 6 --heads 6 --ff 1024 --ctx 512 --batch 8 --lr 1e-3
//! Language sampling weights (per sequence): rust 0.35, python 0.25, java 0.25, markdown 0.15.

use kore_tinylm::baseline::Baselines;
use kore_tinylm::bpe::{Tokenizer, EOS_ID};
use kore_tinylm::corpus::{self, Item, LANGS};
use kore_tinylm::model::{clip_grad, AdamW, Config, Model};
use kore_tinylm::rng::Rng;
use kore_tinylm::gguf;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const WEIGHTS: [f64; 4] = [0.35, 0.25, 0.25, 0.15];
pub const CAPS: [usize; 4] = [0, 30_000_000, 30_000_000, 0];
pub const EVAL_BYTES: usize = 256 * 1024;
pub const NL_LINES: usize = 200;
pub const NL_CTX: usize = 128;
pub const NL_MAX_NEW: usize = 48;
pub const PROMPTS: [&str; 10] = [
    "fn main() {",
    "pub fn parse(input: &str) -> Result<",
    "impl fmt::Display for",
    "def fibonacci(n):",
    "import os\n\ndef read_file(path):",
    "class Stack:\n    def __init__(self):",
    "public static void main(String[] args) {",
    "public class LinkedList<E> {",
    "SELECT name, COUNT(*) FROM",
    "CREATE TABLE users (",
];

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

fn rel_key(src: &str, root: &Path, p: &Path) -> String {
    let r = p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/");
    format!("{src}/{r}")
}

fn prep(a: &Args) {
    let out = PathBuf::from(a.s("out", "."));
    std::fs::create_dir_all(&out).unwrap();
    let repo = PathBuf::from(a.s("repo", "."));
    let killer = PathBuf::from(a.s("killer", ""));
    let pylib = PathBuf::from(a.s("pylib", ""));
    let java = PathBuf::from(a.s("java", ""));
    let mut items: Vec<Item> = Vec::new();
    let mut add = |lang: usize, src: &str, lic: &str, root: &Path, exts: &[&str], skip_tests: bool, excl: Option<&str>| {
        let mut v = Vec::new();
        corpus::walk(root, exts, skip_tests, &mut v);
        v.sort();
        for p in v {
            if excl.is_some_and(|e| p.to_string_lossy().replace('\\', "/").contains(e)) {
                continue;
            }
            items.push(Item { lang, source: src.into(), license: lic.into(), key: rel_key(src, root, &p), path: p });
        }
    };
    add(0, "repo-rust", "own (repo)", &repo, &["rs"], false, None);
    add(0, "killer-rust", "own (Killer)", &killer, &["rs", "killer"], false, None);
    add(1, "python-stdlib", "PSF", &pylib, &["py"], true, Some("/site-packages/"));
    add(2, "jdk21-src", "GPLv2+CE", &java, &["java"], false, None);
    add(3, "repo-md", "own (repo)", &repo, &["md"], false, None);
    add(3, "killer-md", "own (Killer)", &killer, &["md"], false, None);
    let (sp, decisions) = corpus::site_packages(&pylib.join("site-packages"));
    items.extend(sp);
    // Local scrub list (one term per line, outside git); the account name is always added.
    let mut scrub: Vec<String> = std::fs::read_to_string(a.s("scrub", "")).unwrap_or_default().lines().map(|l| l.trim().to_string()).filter(|l| l.len() >= 4).collect();
    if let Ok(u) = std::env::var("USERNAME") {
        if u.len() >= 4 {
            scrub.push(u);
        }
    }
    let mut lic_log = String::new();
    for (d, l) in &decisions {
        lic_log.push_str(&format!("{d}\t{l}\n"));
    }
    std::fs::write(out.join("licenses.txt"), lic_log).unwrap();
    let (docs, stats, per_source) = corpus::collect(&items, &CAPS, &scrub);
    let mut log = Log::open(&out.join("prep.log"));
    for (i, s) in stats.iter().enumerate() {
        log.line(&format!("lang {} {:?}", LANGS[i], s));
    }
    for (src, lic, n, b) in &per_source {
        log.line(&format!("source {src} license={lic} files={n} bytes={b}"));
    }
    log.line(&format!("site-packages dists={} allowed={}", decisions.len(), decisions.iter().filter(|d| d.1 != "excluded").count()));
    let t0 = Instant::now();
    let train_texts: Vec<&str> = docs.iter().filter(|d| !d.val).map(|d| d.text.as_str()).collect();
    let tok = Tokenizer::train(&train_texts, a.n("vocab", 16384));
    tok.save(&out.join("tokenizer.txt")).unwrap();
    log.line(&format!("bpe vocab={} merges={} secs={:.0}", tok.vocab_size(), tok.merges.len(), t0.elapsed().as_secs_f64()));
    let mut cache = HashMap::new();
    for (li, lang) in LANGS.iter().enumerate() {
        for val in [false, true] {
            let mut v = Vec::new();
            let mut txt = String::new();
            let mut bytes = 0;
            let mut nf = 0;
            for d in docs.iter().filter(|d| d.lang == li && d.val == val) {
                tok.encode_cached(&d.text, &mut cache, &mut v);
                v.push(EOS_ID);
                bytes += d.text.len();
                nf += 1;
                if val {
                    txt.push_str(&d.text);
                    txt.push('\0');
                }
            }
            let name = if val { "val" } else { "train" };
            write_u16s(&out.join(format!("{name}_{lang}.bin")), &v);
            if val {
                std::fs::write(out.join(format!("val_{lang}.txt")), &txt).unwrap();
            }
            log.line(&format!("{name} {lang} files={nf} bytes={bytes} tokens={} bytes_per_token={:.2}", v.len(), bytes as f64 / v.len().max(1) as f64));
        }
    }
    log.line(&format!("prep done secs={:.0}", t0.elapsed().as_secs_f64()));
}

fn model_cfg(a: &Args, vocab: usize) -> Config {
    Config {
        vocab,
        dim: a.n("dim", 384),
        n_layers: a.n("layers", 6),
        n_heads: a.n("heads", 6),
        ff: a.n("ff", 1024),
        ctx: a.n("ctx", 512),
        eps: 1e-5,
        rope_theta: 10000.0,
        ffn_clamp: true,
    }
}

fn atomic_write(p: &Path, b: &[u8]) {
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, b).unwrap();
    std::fs::rename(&tmp, p).unwrap();
}

fn f32s(b: &mut Vec<u8>, v: &[f32]) {
    for x in v {
        b.extend_from_slice(&x.to_le_bytes());
    }
}

fn save_ckpt(dir: &Path, m: &Model, opt: &AdamW, step: usize, elapsed: f64, ema: f64, rng: &Rng) {
    let c = &m.cfg;
    let mut b = format!("tinylm-ckpt {} {} {} {} {} {}\n", c.vocab, c.dim, c.n_layers, c.n_heads, c.ff, c.ctx).into_bytes();
    f32s(&mut b, &m.w);
    atomic_write(&dir.join("model.bin"), &b);
    let mut o = format!("tinylm-opt {step} {elapsed} {ema} {} {}\n", rng.state(), opt.step).into_bytes();
    f32s(&mut o, &opt.m);
    f32s(&mut o, &opt.v);
    atomic_write(&dir.join("opt.bin"), &o);
}

fn load_model(dir: &Path) -> Model {
    let b = std::fs::read(dir.join("model.bin")).expect("read model.bin");
    let nl = b.iter().position(|&c| c == b'\n').unwrap();
    let h: Vec<usize> = std::str::from_utf8(&b[..nl]).unwrap().split(' ').skip(1).map(|x| x.parse().unwrap()).collect();
    let cfg = Config { vocab: h[0], dim: h[1], n_layers: h[2], n_heads: h[3], ff: h[4], ctx: h[5], eps: 1e-5, rope_theta: 10000.0, ffn_clamp: true };
    let w = b[nl + 1..].chunks_exact(4).map(|x| f32::from_le_bytes(x.try_into().unwrap())).collect();
    Model::from_weights(cfg, w)
}

fn window_loss(m: &Model, s: &[u32], windows: usize) -> f64 {
    let t = m.cfg.ctx;
    let nw = ((s.len() - 1) / t).min(windows);
    let mut tot = 0.0;
    for k in 0..nw {
        tot += m.nll(&s[k * t..k * t + t], &s[k * t + 1..k * t + t + 1], 1, t);
    }
    tot / (nw * t) as f64
}

fn train(a: &Args) {
    let out = PathBuf::from(a.s("out", "."));
    let cdir = PathBuf::from(a.s("ckpt-dir", "ckpt"));
    std::fs::create_dir_all(&cdir).unwrap();
    let tok = Tokenizer::load(&out.join("tokenizer.txt")).unwrap();
    let tr: Vec<Vec<u32>> = LANGS.iter().map(|l| read_u16s(&out.join(format!("train_{l}.bin")))).collect();
    let va: Vec<Vec<u32>> = LANGS.iter().map(|l| read_u16s(&out.join(format!("val_{l}.bin")))).collect();
    let cfg = model_cfg(a, tok.vocab_size());
    let mut m = Model::new(cfg.clone(), a.n("seed", 1234) as u64, 0.02);
    let mut opt = AdamW::new(&m.lay);
    let mut rng = Rng::new(a.n("seed", 1234) as u64 ^ 77);
    let (mut step, mut base_el, mut ema) = (0usize, 0.0f64, 0.0f64);
    let mut log = Log::open(&out.join("train_v2.log"));
    if a.n("resume", 0) == 1 && cdir.join("opt.bin").is_file() {
        m = load_model(&cdir);
        assert_eq!(m.cfg.dim, cfg.dim);
        let b = std::fs::read(cdir.join("opt.bin")).unwrap();
        let nl = b.iter().position(|&c| c == b'\n').unwrap();
        let h: Vec<&str> = std::str::from_utf8(&b[..nl]).unwrap().split(' ').collect();
        step = h[1].parse().unwrap();
        base_el = h[2].parse().unwrap();
        ema = h[3].parse().unwrap();
        rng = Rng::from_state(h[4].parse().unwrap());
        opt.step = h[5].parse().unwrap();
        let fl: Vec<f32> = b[nl + 1..].chunks_exact(4).map(|x| f32::from_le_bytes(x.try_into().unwrap())).collect();
        let n = m.lay.total;
        opt.m.copy_from_slice(&fl[..n]);
        opt.v.copy_from_slice(&fl[n..2 * n]);
        log.line(&format!("resume step={step} elapsed={base_el:.0}"));
    }
    let (b, t) = (a.n("batch", 8), cfg.ctx);
    let peak = a.f("lr", 1e-3);
    let min_lr = peak * 0.1;
    let warm = a.n("warmup", 200) as f32;
    let budget = a.f("minutes", 1.0) as f64 * 60.0;
    let eval_every = a.f("eval-secs", 900.0) as f64;
    let ckpt_every = a.f("ckpt-secs", 1800.0) as f64;
    let max_steps = a.n("steps", usize::MAX);
    let tot_w: f64 = WEIGHTS.iter().sum();
    log.line(&format!(
        "config {:?} params={} batch={b} tokens/step={} peak_lr={peak} warmup={warm} budget_s={budget} weights={WEIGHTS:?} threads={} train_tokens={:?} val_tokens={:?}",
        cfg,
        m.n_params(),
        b * t,
        kore_tinylm::gemm::n_threads(),
        tr.iter().map(|v| v.len()).collect::<Vec<_>>(),
        va.iter().map(|v| v.len()).collect::<Vec<_>>()
    ));
    let start = Instant::now();
    let el = |s: &Instant| base_el + s.elapsed().as_secs_f64();
    let mut grad = vec![0.0f32; m.lay.total];
    let mut last_eval = el(&start);
    let mut last_ckpt = el(&start);
    let mut steps_here = 0usize;
    loop {
        let e = el(&start);
        if e >= budget || steps_here >= max_steps {
            break;
        }
        let frac = (e / budget) as f32;
        let lr = if (step as f32) < warm { peak * (step as f32 + 1.0) / warm } else { min_lr + 0.5 * (peak - min_lr) * (1.0 + (std::f32::consts::PI * frac).cos()) };
        let mut x = Vec::with_capacity(b * t);
        let mut y = Vec::with_capacity(b * t);
        let mut mix = [0usize; 4];
        for _ in 0..b {
            let mut u = rng.uniform() * tot_w;
            let mut li = 0;
            while li < 3 && u >= WEIGHTS[li] {
                u -= WEIGHTS[li];
                li += 1;
            }
            mix[li] += 1;
            let s = &tr[li];
            let o = rng.below(s.len() - t - 1);
            x.extend_from_slice(&s[o..o + t]);
            y.extend_from_slice(&s[o + 1..o + t + 1]);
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
        steps_here += 1;
        if step % 10 == 0 {
            log.line(&format!("step {step} t={:.0}s loss={loss:.4} ema={ema:.4} lr={lr:.2e} gnorm={gn:.3} step_s={dt:.2} tok_s={:.0} mix={mix:?}", el(&start), (b * t) as f64 / dt));
        }
        if el(&start) - last_eval >= eval_every {
            last_eval = el(&start);
            let vs: Vec<String> = va.iter().map(|v| format!("{:.3}", window_loss(&m, v, 8))).collect();
            log.line(&format!("eval step {step} t={last_eval:.0}s val_loss(first 8 windows) rust/python/java/md={} train_ema={ema:.4}", vs.join("/")));
        }
        if el(&start) - last_ckpt >= ckpt_every {
            last_ckpt = el(&start);
            save_ckpt(&cdir, &m, &opt, step, el(&start), ema, &rng);
            log.line(&format!("ckpt step {step} t={last_ckpt:.0}s"));
        }
    }
    save_ckpt(&cdir, &m, &opt, step, el(&start), ema, &rng);
    log.line(&format!("done steps={step} tokens_seen={} wall_s={:.0}", step * b * t, el(&start)));
}

/// Val docs of one language (NUL separated in val_<lang>.txt).
fn val_docs(out: &Path, lang: &str) -> Vec<String> {
    let s = std::fs::read_to_string(out.join(format!("val_{lang}.txt"))).unwrap();
    s.split('\0').filter(|d| !d.is_empty()).map(|d| d.to_string()).collect()
}

/// Total NLL (nats) of `stream` under `m` over non-overlapping ctx windows (last window partial),
/// plus (inputs, targets) pairs used.
fn stream_nll(m: &Model, stream: &[u32]) -> (f64, Vec<(u32, u32)>) {
    let t = m.cfg.ctx;
    let mut tot = 0.0;
    let mut pairs = Vec::new();
    let mut s = 0;
    while s + 1 < stream.len() {
        let len = t.min(stream.len() - 1 - s);
        let x = &stream[s..s + len];
        let y = &stream[s + 1..s + len + 1];
        tot += m.nll(x, y, 1, len);
        pairs.extend(x.iter().copied().zip(y.iter().copied()));
        s += len;
    }
    (tot, pairs)
}

fn encode_docs(tok: &Tokenizer, docs: &[String]) -> Vec<u32> {
    let mut v = Vec::new();
    for d in docs {
        v.extend(tok.encode(d));
        v.push(EOS_ID);
    }
    v
}

fn argmax(l: &[f32]) -> u32 {
    let mut bi = 0;
    for i in 1..l.len() {
        if l[i] > l[bi] {
            bi = i;
        }
    }
    bi as u32
}

/// Next-line exact match: returns (model hits, copy-previous-line hits, n, examples).
fn next_line(m: &Model, tok: &Tokenizer, docs: &[String], n_lines: usize) -> (usize, usize, usize, Vec<(String, String)>) {
    // Candidates: (doc, byte end of previous line, target line, previous line).
    let mut cands = Vec::new();
    for (di, d) in docs.iter().enumerate() {
        let mut off = 0;
        let lines: Vec<&str> = d.split('\n').collect();
        for li in 0..lines.len() {
            if li >= 1 && off >= 600 {
                let prev = lines[li - 1];
                let cur = lines[li];
                // Target must be followed by a newline (not the last, unterminated line).
                if !prev.trim().is_empty() && cur.trim().len() >= 10 && li + 1 < lines.len() {
                    cands.push((di, off - 1, cur.to_string(), prev.to_string()));
                }
            }
            off += lines[li].len() + 1;
        }
    }
    let n = n_lines.min(cands.len());
    let pick: Vec<_> = (0..n).map(|i| cands[i * cands.len() / n].clone()).collect();
    let mut ctxs = Vec::new();
    for (di, end, _, _) in &pick {
        let d = &docs[*di];
        let mut st = end.saturating_sub(6000);
        while !d.is_char_boundary(st) {
            st += 1;
        }
        if let Some(p) = d[st..*end].find('\n') {
            if st > 0 {
                st += p + 1;
            }
        }
        let ids = tok.encode(&d[st..*end]);
        let mut c = vec![EOS_ID; NL_CTX.saturating_sub(ids.len())];
        c.extend_from_slice(&ids[ids.len().saturating_sub(NL_CTX)..]);
        ctxs.push(c);
    }
    let mut preds = vec![String::new(); n];
    let bs = 50;
    let mut i0 = 0;
    while i0 < n {
        let nb = bs.min(n - i0);
        let mut seqs: Vec<Vec<u32>> = ctxs[i0..i0 + nb].to_vec();
        let mut gen: Vec<Vec<u32>> = vec![Vec::new(); nb];
        let mut done = vec![false; nb];
        for _ in 0..NL_MAX_NEW {
            let t = seqs[0].len();
            let flat: Vec<u32> = seqs.iter().flatten().copied().collect();
            let lg = m.last_logits(&flat, nb, t);
            let v = m.cfg.vocab;
            for k in 0..nb {
                let nx = argmax(&lg[k * v..(k + 1) * v]);
                seqs[k].push(nx);
                if !done[k] {
                    gen[k].push(nx);
                    let g = tok.decode(&gen[k]);
                    if !g.starts_with('\n') || g[1..].contains('\n') || nx == EOS_ID {
                        done[k] = true;
                    }
                }
            }
            if done.iter().all(|&x| x) || seqs[0].len() >= m.cfg.ctx {
                break;
            }
        }
        for k in 0..nb {
            let g = tok.decode(&gen[k]);
            preds[i0 + k] = match g.strip_prefix('\n') {
                Some(r) => r.split('\n').next().unwrap_or("").to_string(),
                None => format!("<no newline> {}", g.split('\n').next().unwrap_or("")),
            };
        }
        i0 += nb;
    }
    let mut hits = 0;
    let mut copy = 0;
    let mut ex = Vec::new();
    for (k, (_, _, cur, prev)) in pick.iter().enumerate() {
        if preds[k].trim_end() == cur.trim_end() {
            hits += 1;
            if ex.len() < 3 {
                ex.push((cur.clone(), preds[k].clone()));
            }
        }
        if prev.trim_end() == cur.trim_end() {
            copy += 1;
        }
    }
    (hits, copy, n, ex)
}

fn eval(a: &Args) {
    let out = PathBuf::from(a.s("out", "."));
    let m = load_model(Path::new(&a.s("ckpt-dir", "ckpt")));
    let tok = Tokenizer::load(&out.join("tokenizer.txt")).unwrap();
    let v1 = gguf::import_llama(Path::new(&a.s("v1", ""))).ok();
    let quick = a.n("quick", 0) == 1; // smoke test of the eval code only
    let mut r = format!("params={} cfg={:?}\n", m.n_params(), m.cfg);
    let ln2 = std::f64::consts::LN_2;
    for (li, lang) in LANGS.iter().enumerate() {
        let t0 = Instant::now();
        let docs = val_docs(&out, lang);
        let mut set = Vec::new();
        let mut bytes = 0;
        for d in &docs {
            if bytes >= if quick { 8 * 1024 } else { EVAL_BYTES } {
                break;
            }
            bytes += d.len();
            set.push(d.clone());
        }
        let s2 = encode_docs(&tok, &set);
        let (nll2, pairs) = stream_nll(&m, &s2);
        let base = Baselines::fit(&read_u16s(&out.join(format!("train_{lang}.bin"))), tok.vocab_size());
        let (pu, pb) = base.ppl(&pairs);
        r.push_str(&format!(
            "val {lang}: files={} bytes={bytes} targets={} model_ppl={:.2} unigram_ppl={pu:.2} bigram_ppl={pb:.2} model_bpb={:.4}",
            set.len(),
            pairs.len(),
            (nll2 / pairs.len() as f64).exp(),
            nll2 / ln2 / bytes as f64
        ));
        if li == 0 || li == 3 {
            if let Some((m1, t1)) = &v1 {
                let s1 = encode_docs(t1, &set);
                let (nll1, p1) = stream_nll(m1, &s1);
                r.push_str(&format!(" v1_bpb={:.4} v1_token_ppl={:.2} (v1 tokens={})", nll1 / ln2 / bytes as f64, (nll1 / p1.len() as f64).exp(), p1.len()));
            }
        }
        let (hits, copy, n, ex) = next_line(&m, &tok, &docs, if quick { 10 } else { NL_LINES });
        r.push_str(&format!("\nnextline {lang}: exact={hits}/{n} ({:.1}%) copy_prev_baseline={copy}/{n} secs={:.0}\n", 100.0 * hits as f64 / n as f64, t0.elapsed().as_secs_f64()));
        for (c, p) in ex {
            r.push_str(&format!("  hit {c:?} == {p:?}\n"));
        }
        std::fs::write(out.join("results_v2.txt"), &r).unwrap();
    }
    for p in PROMPTS {
        let g = m.generate_greedy(&tok.encode(p), 48, EOS_ID);
        r.push_str(&format!("sample {p:?} -> {:?}\n", tok.decode(&g)));
    }
    std::fs::write(out.join("results_v2.txt"), &r).unwrap();
    print!("{r}");
}

fn export(a: &Args) {
    let out = PathBuf::from(a.s("out", "."));
    let tok = Tokenizer::load(&out.join("tokenizer.txt")).unwrap();
    let m = load_model(Path::new(&a.s("ckpt-dir", "ckpt")));
    let path = PathBuf::from(a.s("gguf", "kore-tiny-v2.gguf"));
    gguf::export_llama(&path, &m, &tok, "kore-tiny-v2").unwrap();
    let (m2, t2) = gguf::import_llama(&path).unwrap();
    assert_eq!(m2.w, m.w);
    assert_eq!(t2.encode("fn main() { let x = vec![1]; }"), tok.encode("fn main() { let x = vec![1]; }"));
    println!("exported {} bytes={}", path.display(), std::fs::metadata(&path).unwrap().len());
}

fn main() {
    let (cmd, a) = Args::parse();
    match cmd.as_str() {
        "prep" => prep(&a),
        "train" => train(&a),
        "eval" => eval(&a),
        "export" => export(&a),
        _ => eprintln!("usage: tinylm2 prep|train|eval|export (see source header)"),
    }
}
