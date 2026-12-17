# TINY_LLM: our own tiny LLM (kore-tiny.gguf), pre-registration

Status: written and committed **before** the training run. The results section gets filled in after the run and does not change anything above it.

## What
`kore-tinylm/` is a standalone crate with no dependencies. It contains everything needed:
- **Tokenizer**: byte-level BPE trained from scratch (GPT-2 byte map and GPT-2 pre-tokenizer regex, written by hand). Vocabulary of 4096 = 256 bytes + `<|endoftext|>` + 3839 merges. It is stored in GGUF as `tokenizer.ggml.model = "gpt2"` and `tokenizer.ggml.pre = "gpt2"`, with tokens and merges.
- **Model**: llama architecture. RMSNorm (eps 1e-5), interleaved RoPE (theta 1e4), separate Q/K/V/O projections, causal attention, SwiGLU MLP, final norm, and an untied output head. The forward pass also copies the Killer engine's cap on MLP output (3x the residual L2), so training and inference compute the same function.
- **Training**: forward and backward passes written by hand (no autograd). Gradients are checked against finite differences in a unit test. AdamW uses betas 0.9/0.95, weight decay 0.1 on matrices only, and global gradient clipping at 1.0. Matrix multiplies run on std threads (AVX2/FMA when the CPU has them).
- **Export**: F32 GGUF v3 with llama metadata, written to `C:/Users/skathera/kw/models/kore-tiny.gguf` (outside git).

## Architecture (fixed)
| dim | layers | heads | head_dim | ff | ctx | vocab | params |
|---|---|---|---|---|---|---|---|
| 256 | 4 | 8 | 32 | 688 | 256 | 4096 | 5,261,568 |

This was picked from a 4-step speed benchmark on this machine (8 threads). The 4-layer model ran at about 650 tokens/s; 6 layers ran at about 290 tokens/s, which is too slow for the budget.

## Data (fixed)
Sources, all local:
- this repo: `README.md`, `GUIDE.md`, `docs/*.md`, `kore-self/src/**/*.rs` (as code text)
- `kw/brain-sources/docs/**/*.md` (engine docs)

No network, no other folders. E-mail addresses are replaced with `<email>`.
- Prep output: 354 files, 6.68 MB. Each file is cut into blocks of about 16 KiB at line breaks. Every 20th block is held out for validation (5%).
- Train: 2,123,239 tokens. Val: 105,309 tokens. About 3.0 bytes per token.
- BPE is trained on the train blocks only.

## Budget (fixed)
- Training wall time: 110 minutes on CPU. The LR schedule depends on time: 100 warmup steps, then cosine decay from 1e-3 down to 1e-4.
- Batch is 8 sequences x 256 tokens. Random windows from the train stream. Seed 1234.
- Logs: `target-brain-tinylm/tinylm/train.log` (outside git).

## Metrics (fixed before the run)
1. **Val perplexity**: computed on all non-overlapping 256-token val windows. It is compared on exactly the same target tokens against:
   - unigram (add-one smoothing, fitted on train),
   - bigram (interpolated absolute discounting, d = 0.75, fitted on train; nothing tuned on val).

   Hypothesis: model ppl < bigram ppl < unigram ppl.
2. **Killer load**: the Killer inference engine loads `kore-tiny.gguf` without errors and produces tokens. Our own GGUF reader must also re-read the header and every tensor bit-exactly.
3. **Samples**: greedy decoding with the same repetition penalty (1.2) as Killer, 40 new tokens, for these 3 prompts: `"KORE is"`, `"fn main() {"`, `"The brain"`.

## Honest expectations
A 5M-parameter model trained on 2M tokens for under 2 hours will write text that looks like KORE docs and Rust code. It will not be reliable on facts. Anything it says must go through the brain's verify gate. What this proves is that the whole pipeline (tokenizer, training, GGUF, inference) is ours, not that the model is smart.

## Results (run 2026-12-17)
- **Run**: the full 110 min budget, 5,766 steps, 11.8M tokens seen (about 5.6 epochs over 2.12M train tokens). The machine was shared with other builds, so throughput varied between about 160 and 3,000 tokens/s.
- **Val perplexity** (all 105,216 val targets, same targets for every model):

| model | val ppl |
|---|---|
| unigram (add-one) | 666.09 |
| bigram (abs. discount 0.75) | 67.56 |
| **kore-tiny (5.26M params)** | **12.50** (loss 2.526) |

  The hypothesis model < bigram < unigram **holds**. The model is 5.4x lower than bigram.
- **Overfitting**: train EMA loss reached 1.88 (ppl about 6.6) against 2.53 on val, so the model overfits somewhat. The val ppl over the first 48 windows, which was logged during training, ended at 37.9: those windows are harder than the val set average. Spot check: none of the 3 samples below appears verbatim in the sources.
- **Killer load**: **success**. The existing Killer release binary (not rebuilt) ran `llm_ask` on `kore-tiny.gguf` and reported `LLaMA | layers=4 heads=8 kv_heads=8 embd=256 vocab=4096`. It loaded all 39 tensors (25 dense + 14 large F32) and generated tokens. On an early checkpoint, Killer's greedy output matched our own greedy output byte for byte. On the final model it matched for all 3 prompts, apart from Killer trimming the leading space.
- **Own reader**: `tests/gguf_load.rs` re-reads the file and checks every key and tensor shape that Killer requires. All values are finite and round-trip bit-exactly.
- **File**: `C:/Users/skathera/kw/models/kore-tiny.gguf`, 21,175,936 bytes, SHA-256 `d653ab4db4d8af37610abc2adb7713e0c800d8f8b4498bae02b632ec47824b47`.
- **Samples** (greedy, 40 tokens, repetition penalty 1.2):
  - `KORE is` -> " not a memory limit.\n- **C3 PASS.** `cargo test --offline -p kore-self` (the brain's own tests pass\n  with the same harness as before; after the"
  - `fn main() {` -> "\n        let mut m = std::collections::HashMap::new();\n        for f in [\"\", \"System\", \"kore-self.exe\"] {\n            if let Some(f"
  - `The brain` -> "'s own-idea rule for the brain files (the `live_parallel_check` lines).\n* Tests: `live-replay` (default off, on/off) and"
- **Honest read**: the text has the right shape (KORE doc style, valid-looking Rust) but its meaning is not reliable ("KORE is not a memory limit"). Use it only behind the brain's verify gate.
