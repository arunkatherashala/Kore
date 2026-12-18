//! kore-tinylm: a tiny llama-architecture language model trained from scratch on CPU.
//!
//! Everything is hand written with zero dependencies:
//! - `bpe`: byte-level BPE tokenizer (GPT-2 byte mapping + GPT-2 pre-tokenizer), trainer and encoder.
//! - `gemm`: multi-threaded f32 matrix multiply (std threads, AVX2/FMA when the CPU has it).
//! - `model`: llama forward + manual backward (RMSNorm, RoPE, causal attention, SwiGLU), AdamW.
//! - `gguf`: F32 GGUF writer and reader (llama metadata, tokenizer in metadata).
//! - `data`: training text assembly and the train/val split (v1).
//! - `corpus`: v2 multi-language code corpus (filters, licenses, dedup, per-language split).
//! - `baseline`: unigram and bigram perplexity baselines.

pub mod baseline;
pub mod bpe;
pub mod corpus;
pub mod data;
pub mod gemm;
pub mod gguf;
pub mod model;
pub mod rng;
