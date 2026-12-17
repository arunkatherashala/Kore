# Recall v3: meaning-based recall without an external model (pre-registered)

Written and committed before the code. The exit test and the win rule below are
fixed here; the numbers it produces are reported as measured, whatever they are.
`self_recall` and `self_recall_v2` stay unchanged.

## Problem

`self_recall_v2` is BM25 over exact lower-cased word tokens. A query that means
the same thing as a memory but shares few or no exact words (typo, other
inflection, Telugu-English mixed words such as "fast ga cheyyi" for "make it
faster", a synonym) scores 0 and is never returned.

## What gets built (`self_recall_v3 {query, top_k, mode}`)

Modes: `hybrid` (default), `bm25`, `e1`, `e2`. Read-only over the versioned event
log (same `load_docs` as v2); the only writes are the vector store files.

- **E1 baseline embedding** (deterministic, no dependencies, no training):
  lower-cased word tokens; tokens in a fixed function-word list (English
  stopwords plus romanized Telugu particles: ga, lo, ki, ni, ra, ee, aa, oka,
  kuda, ante, mama, la, tho, ku) are dropped. Features per remaining token:
  the word unigram, char 3/4/5-grams of `<token>` (with boundary marks), and
  word bigrams of consecutive kept tokens. Weight `1 + ln(tf)`, feature groups
  scaled (char 1.0, word 0.7, bigram 0.5). Each feature is hashed (FNV-1a 64) and
  projected with a fixed pseudo-random +-1 vector (splitmix64 of the hash) to
  256 dims, then L2-normalized. No IDF (it would change stored vectors on every
  ingest); instead, at query time the store mean is subtracted from document
  and query vectors before cosine (centering removes the shared component).
  No truncated SVD is used.
- **E2 own-model embedding**: our tiny LLM `kore-tiny.gguf` (crate
  `kore-tinylm`, path dependency; weights read with its GGUF reader, never
  modified). The file's SHA-256 must equal
  `d653ab4db4d8af37610abc2adb7713e0c800d8f8b4498bae02b632ec47824b47`, else E2 is
  unavailable. Path: `KORE_TINYLM_GGUF`, else `<user home>/kw/models/kore-tiny.gguf`.
  Embedding = mean over tokens of the final RMS-normed hidden state (forward
  pass re-implemented read-only in kore-self from the public weights, first 256
  tokens), L2-normalized, centered at query time like E1. If the file is
  missing or the hash differs, E2 is skipped cleanly (mode `e2` returns a clear
  error; `hybrid` runs without it and says so).
- **Hybrid score** over all events (not only BM25 > 0):
  `w_bm25 * bm25_norm + w_e1 * cos_e1 + w_e2 * cos_e2 + w_rec * recency + w_imp * importance`
  (bm25_norm, recency, importance exactly as v2). The default weights are the
  ones chosen on the **train split** of the benchmark below (grid search, best
  train recall@3, ties to the smaller total weight); the test split is never
  used for tuning.
- **Vector store**: typed `.kore` files only (KORE-only storage), one directory
  per space under `<owner dir>/recall_v3/<space>/`, segment files
  `seg-<n>.kore` with columns `event_id` (Str), `model` (Str: `e1v1` or
  `e2:<hash prefix>`) and `d000..d255` (Float64). Incremental: `self_ingest`
  appends one E1 segment for the new event only (no log scan); every
  `self_recall_v3` call embeds only events missing from the store; more than
  32 segments are compacted into one. Vectors whose `model` differs from the
  current one are ignored and re-embedded. Search is brute-force cosine.

## Exit test (temp home only, fixed before the code)

1. Synthetic benchmark, generated deterministically in the test: **320 memory
   items** ingested through `self_ingest` into a temp `KORE_SELF_HOME`. Each
   item is a sentence about a subject (two content words) and an action, from
   fixed word lists; subject words are shared by several items so both the
   subject and the action must match.
2. **160 queries**, 40 per category, one gold item each, built so the gold item
   shares few or no exact words with the query:
   - `typo`: every content word gets a character edit (drop, swap, double).
   - `morph`: inflection / derivation changes (plural, -ing, -ed, -er, -ion).
   - `telugu`: Telugu-English mix: content words inflected with an attached
     Telugu suffix (e.g. `readerlo`, `joinki`) and the action said with Telugu
     verbs/particles (e.g. "fast ga cheyyi").
   - `synonym`: content words replaced by synonyms with no shared stem (expected
     to be hard for every method without an external model; reported, not
     hidden).
3. Split: query index even = train (80), odd = test (80).
4. Metric: recall@3 on the test split for **v2** (`recall_v2::rank`, default
   params), **E1** (cosine only), **E2** (cosine only), **hybrid** (train-tuned
   weights). 95% percentile bootstrap CI, 2000 resamples of test queries,
   fixed seed. Per-category test recall@3 is also reported.
5. **Win rule (gate)**: hybrid beats v2 by a CI-separated margin: the lower
   bound of hybrid's 95% CI is above the upper bound of v2's 95% CI. The paired
   bootstrap CI of (hybrid - v2) is also reported.
6. E2 is not gated. If E2 adds nothing over E1 (hybrid with E2 vs hybrid
   without E2 on test, or E2 alone vs E1 alone), that is reported plainly.
7. Latency: brute-force top-10 cosine over 50,000 stored 256-dim vectors
   (in memory), plus load time of a 50,000-row segment, reported in ms (an
   ignored test, run once by hand).
8. Full `cargo test -p kore-self` stays at 0 failed; existing tests and goldens
   unchanged; README/GUIDE tool tables match the registry.

## Results

Measured 2026-12-17 (`recall_v3_exit_test`, temp home, release build). E2 ran
(hash verified). Test split n = 80; recall@3 with 95% bootstrap CI:

| method | recall@3 (test) | 95% CI |
|---|---|---|
| v2 (BM25) | 0.000 | [0.000, 0.000] |
| E1 | 0.562 | [0.450, 0.675] |
| E2 (tiny LLM) | 0.138 | [0.062, 0.212] |
| hybrid (E1 + E2) | 0.600 | [0.500, 0.700] |
| hybrid without E2 | 0.562 | [0.450, 0.675] |

- Paired hybrid - v2: +0.600 [0.487, 0.700]. **Win rule met** (hybrid CI lower
  0.500 > v2 CI upper 0.000).
- Train-tuned weights: bm25 0, e1 2.0, e2 0.5, recency 0, importance 0 (train
  recall@3 0.562). These are the tool defaults.
- E2 adds little: hybrid with E2 vs without, paired +0.037 [-0.025, 0.100] (CI
  includes 0); E2 alone (0.138) is far below E1 alone (0.562). The tiny LLM,
  trained only on repo text, gives no reliable gain over E1.
- Per category (test, n = 20 each), v2 / E1 / E2 / hybrid: typo 0 / 0.70 /
  0.25 / 0.75; morph 0 / 0.80 / 0.20 / 0.90; telugu 0 / 0.70 / 0.05 / 0.70;
  synonym 0 / 0.05 / 0.05 / 0.05. Synonyms with no shared stem stay unsolved
  without an external model, as expected.
- Latency (ignored test, 50,000 x 256 vectors, one segment): write 814 ms, load
  356 ms, brute-force top-10 cosine 10.1 ms per query.
- Fix made during the run (before any number was used): the first draft
  assigned categories by `q % 4`, which with the even/odd split put every typo
  and telugu query in train and every morph and synonym query in test. It was
  changed to `(q / 2) % 4` so each category has 20 train and 20 test queries,
  as the 40-per-category design intends. Under the first draft the win rule
  also held (hybrid 0.450 [0.338, 0.562] vs v2 0.000).
