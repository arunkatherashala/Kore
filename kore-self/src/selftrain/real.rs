//! The real backend: `tinylm prep` + `tinylm train` as child processes, and a held-out score computed
//! in process with the kore-tinylm library (byte-level perplexity, so models with different tokenizers
//! compare fairly; for the sql corpus also a greedy pass rate on up to 30 held-out questions).

use super::{Backend, Example, Job, Metrics};
use crate::actions::Cmd;
use kore_tinylm::bpe::{Tokenizer, EOS_ID};
use kore_tinylm::model::{Config, Model};
use std::path::Path;

pub struct RealBackend;

fn load_ckpt(p: &Path) -> Result<Model, String> {
    let b = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let nl = b.iter().position(|&c| c == b'\n').ok_or("bad checkpoint header")?;
    let h: Vec<usize> = std::str::from_utf8(&b[..nl]).map_err(|e| e.to_string())?.split(' ').skip(1).map(|x| x.parse().map_err(|_| "bad checkpoint header".to_string())).collect::<Result<_, _>>()?;
    if h.len() < 6 {
        return Err("bad checkpoint header".into());
    }
    let cfg = Config { vocab: h[0], dim: h[1], n_layers: h[2], n_heads: h[3], ff: h[4], ctx: h[5], eps: 1e-5, rope_theta: 10000.0, ffn_clamp: true };
    let w: Vec<f32> = b[nl + 1..].chunks_exact(4).map(|x| f32::from_le_bytes([x[0], x[1], x[2], x[3]])).collect();
    Ok(Model::from_weights(cfg, w))
}

impl Backend for RealBackend {
    fn steps(&self, job: &Job) -> Vec<Cmd> {
        let s = |p: &Path| p.display().to_string();
        let cwd = job.stage.clone();
        vec![
            Cmd { program: job.trainer.clone(), args: vec!["prep".into(), "--out".into(), s(&job.out), "--repo".into(), s(&job.stage), "--engine-docs".into(), s(&job.stage.join("empty"))], cwd: cwd.clone() },
            Cmd { program: job.trainer.clone(), args: vec!["train".into(), "--out".into(), s(&job.out), "--minutes".into(), job.minutes.to_string()], cwd },
        ]
    }

    fn eval(&self, dir: &Path, held: &[Example], corpus: &str, threads: usize) -> Result<Metrics, String> {
        if std::env::var("TINYLM_THREADS").is_err() {
            std::env::set_var("TINYLM_THREADS", threads.to_string());
        }
        let tok = Tokenizer::load(&dir.join("tokenizer.txt"))?;
        let m = load_ckpt(&dir.join("ckpt.bin"))?;
        let t = m.cfg.ctx;
        let mut ids: Vec<u32> = Vec::new();
        let mut bytes = 0usize;
        for e in held {
            ids.extend(tok.encode(&e.text));
            ids.push(EOS_ID);
            bytes += e.text.len() + 1;
        }
        if ids.len() < t + 1 {
            return Err(format!("held-out set is too small ({} tokens, need {})", ids.len(), t + 1));
        }
        let nw = (ids.len() - 1) / t;
        let (mut tot, mut cnt, mut w) = (0.0f64, 0usize, 0usize);
        while w < nw {
            let nb = 8.min(nw - w);
            let (mut x, mut y) = (Vec::new(), Vec::new());
            for k in w..w + nb {
                x.extend_from_slice(&ids[k * t..k * t + t]);
                y.extend_from_slice(&ids[k * t + 1..k * t + t + 1]);
            }
            tot += m.nll(&x, &y, nb, t);
            cnt += nb * t;
            w += nb;
        }
        // total nll spread over the bytes of the scored windows
        let scored_bytes = bytes as f64 * cnt as f64 / (ids.len() - 1) as f64;
        let ppl = (tot / scored_bytes.max(1.0)).exp();
        let pass = if corpus == "sql" {
            let (mut ok, mut n) = (0usize, 0usize);
            for e in held.iter().take(30) {
                let Some((q, sql)) = e.text.split_once('\n') else { continue };
                let (prompt, want) = (tok.encode(&format!("{q}\n")), tok.encode(sql.trim_end()));
                if want.is_empty() || prompt.len() + want.len() >= t {
                    continue;
                }
                n += 1;
                let g = m.generate_greedy(&prompt, want.len(), EOS_ID);
                if g == want {
                    ok += 1;
                }
            }
            (n > 0).then(|| ok as f64 / n as f64)
        } else {
            None
        };
        Ok(Metrics { ppl, pass })
    }
}
