//! Load test: export a model to GGUF, re-read it with our own reader, and check every key and
//! tensor shape the Killer llama loader requires. If `KORE_TINY_GGUF` points at a real export,
//! that file is validated the same way.

use kore_tinylm::bpe::{Tokenizer, EOS_ID};
use kore_tinylm::gguf::{export_llama, import_llama, Gguf, Val};
use kore_tinylm::model::{Config, Model};
use std::path::Path;

/// Checks mirroring Killer's `ModelConfig::from_gguf` + `validate_model_shapes` + tokenizer load.
fn validate_like_killer(path: &Path) -> Gguf {
    let g = Gguf::read(path).expect("read gguf");
    assert_eq!(g.version, 3);
    assert_eq!(g.s("general.architecture"), Some("llama"));
    let n_layers = g.u("llama.block_count").expect("block_count") as usize;
    let n_heads = g.u("llama.attention.head_count").expect("head_count") as usize;
    let d = g.u("llama.embedding_length").expect("embedding_length") as usize;
    let kv = g.u("llama.attention.head_count_kv").unwrap() as usize;
    let ff = g.u("llama.feed_forward_length").unwrap() as usize;
    assert!(g.u("llama.context_length").is_some());
    assert!(g.f("llama.rope.freq_base").is_some());
    assert!(g.f("llama.attention.layer_norm_rms_epsilon").is_some());
    assert!(n_layers > 0 && d % n_heads == 0 && n_heads % kv == 0 && (d / n_heads) % 2 == 0);
    let toks = g.strs("tokenizer.ggml.tokens");
    assert!(!toks.is_empty());
    assert_eq!(g.s("tokenizer.ggml.model"), Some("gpt2"));
    assert_eq!(g.s("tokenizer.ggml.pre"), Some("gpt2"));
    assert!(!g.strs("tokenizer.ggml.merges").is_empty());
    assert_eq!(g.u("tokenizer.ggml.eos_token_id"), Some(EOS_ID as u64));
    assert_eq!(toks[EOS_ID as usize], "<|endoftext|>");
    assert!(matches!(g.meta.get("tokenizer.ggml.token_type"), Some(Val::ArrI32(v)) if v.len() == toks.len()));
    let shape = |n: &str| g.tensors.get(n).unwrap_or_else(|| panic!("missing {n}")).dims.clone();
    let vocab = toks.len() as u64;
    assert_eq!(shape("token_embd.weight"), vec![d as u64, vocab]);
    assert_eq!(shape("output.weight"), vec![d as u64, vocab]);
    assert_eq!(shape("output_norm.weight"), vec![d as u64]);
    let (d, ff) = (d as u64, ff as u64);
    for l in 0..n_layers {
        let b = |s: &str| format!("blk.{l}.{s}");
        assert_eq!(shape(&b("attn_norm.weight")), vec![d]);
        for t in ["attn_q", "attn_k", "attn_v", "attn_output"] {
            assert_eq!(shape(&b(&format!("{t}.weight"))), vec![d, d]);
        }
        assert_eq!(shape(&b("ffn_norm.weight")), vec![d]);
        assert_eq!(shape(&b("ffn_gate.weight")), vec![d, ff]);
        assert_eq!(shape(&b("ffn_up.weight")), vec![d, ff]);
        assert_eq!(shape(&b("ffn_down.weight")), vec![ff, d]);
    }
    assert_eq!(g.tensors.len(), 3 + 9 * n_layers);
    g
}

#[test]
fn export_reread_roundtrip_bit_exact() {
    let text = "KORE is a data engine. fn main() { let x = 1; } The brain proves facts.\n".repeat(30);
    let tok = Tokenizer::train(&[&text], 320);
    let cfg = Config { vocab: tok.vocab_size(), dim: 32, n_layers: 2, n_heads: 4, ff: 48, ctx: 32, eps: 1e-5, rope_theta: 10000.0, ffn_clamp: true };
    let m = Model::new(cfg.clone(), 5, 0.1);
    let path = std::env::temp_dir().join(format!("kore_tinylm_test_{}.gguf", std::process::id()));
    export_llama(&path, &m, &tok, "kore-tiny-test").unwrap();
    validate_like_killer(&path);
    let (m2, t2) = import_llama(&path).unwrap();
    assert_eq!(m2.cfg, cfg);
    assert_eq!(m2.w, m.w);
    let p = tok.encode("KORE is");
    assert_eq!(t2.encode("KORE is"), p);
    assert_eq!(m2.generate_greedy(&p, 8, EOS_ID), m.generate_greedy(&p, 8, EOS_ID));
    std::fs::remove_file(&path).ok();
}

#[test]
fn real_export_if_present() {
    let Ok(p) = std::env::var("KORE_TINY_GGUF") else { return };
    let g = validate_like_killer(Path::new(&p));
    for name in g.tensor_order.clone() {
        let v = g.tensor_f32(&name).unwrap();
        assert!(v.iter().all(|x| x.is_finite()), "{name} has non-finite values");
    }
    let (m, tok) = import_llama(Path::new(&p)).unwrap();
    assert!(!m.generate_greedy(&tok.encode("KORE is"), 5, EOS_ID).is_empty());
}
