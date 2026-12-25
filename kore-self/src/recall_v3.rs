//! Recall v3 (`self_recall_v3`): meaning-based recall over the versioned event log, no external model.
//!
//! Score = `w_bm25 * bm25_norm + w_e1 * cos_e1 + w_e2 * cos_e2 + w_rec * recency + w_imp * importance`.
//! - E1: hashed char 3-5-grams + word unigrams/bigrams, fixed +-1 random projection to 256 dims.
//! - E2: mean-pooled final hidden state of our own tiny LLM (`kore-tiny.gguf`, SHA-256 pinned),
//!   forward pass re-implemented read-only from the public weights. Skipped cleanly when missing.
//! Vectors live in typed `.kore` segment files under `<owner dir>/recall_v3/<space>/` and are added
//! incrementally (on `self_ingest` for E1, and for any missing event on every call).
//! See docs/RECALL_V3.md. `self_recall` and `self_recall_v2` are unchanged.

use crate::log_tools::{err, req_str, text};
use crate::recall_v2::{self, Doc};
use crate::safety;
use kore_core::{Column, ColumnData, DataBlock};
use kore_store::{KoreReader, KoreWriter};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub const TOOLS: [&str; 1] = ["self_recall_v3"];
pub const DIM: usize = 256;
pub const E1_MODEL: &str = "e1v1";
pub const TINYLM_SHA256: &str = "d653ab4db4d8af37610abc2adb7713e0c800d8f8b4498bae02b632ec47824b47";
pub const TINYLM_ENV: &str = "KORE_TINYLM_GGUF";
const MAX_SEGMENTS: usize = 32;

/// Default hybrid weights: chosen on the train split of the exit benchmark (docs/RECALL_V3.md).
pub const DEFAULT_W: Weights = Weights { bm25: 0.0, e1: 2.0, e2: 0.5, rec: 0.0, imp: 0.0 };

const STOP: &[&str] = &[
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "at", "for", "with", "by", "from", "is", "are", "was",
    "were", "be", "been", "it", "its", "this", "that", "these", "those", "i", "we", "you", "he", "she", "they",
    "my", "our", "your", "me", "us", "do", "did", "does", "so", "as", "but", "if", "then", "than", "about",
    "into", "up", "out", "can", "could", "should", "would", "will",
    // romanized Telugu particles
    "ga", "lo", "ki", "ni", "ra", "ee", "aa", "oka", "kuda", "ante", "mama", "la", "tho", "ku",
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Weights {
    pub bm25: f64,
    pub e1: f64,
    pub e2: f64,
    pub rec: f64,
    pub imp: f64,
}

// ── E1 ───────────────────────────────────────────────────────────────────────

fn fnv(s: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in s {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn splitmix(z: &mut u64) -> u64 {
    *z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut x = *z;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn project(v: &mut [f32], feat: &str, w: f32) {
    let mut s = fnv(feat.as_bytes());
    for chunk in 0..DIM / 64 {
        let bits = splitmix(&mut s);
        for b in 0..64 {
            v[chunk * 64 + b] += if (bits >> b) & 1 == 1 { w } else { -w };
        }
    }
}

fn l2norm(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

/// Content tokens of a text (lower-cased words without the function-word list).
pub fn content_tokens(s: &str) -> Vec<String> {
    recall_v2::tokens(s).into_iter().filter(|t| !STOP.contains(&t.as_str())).collect()
}

/// E1 embedding: deterministic, no training. L2-normalized (zero vector for a text without content tokens).
pub fn e1_embed(s: &str) -> Vec<f32> {
    let toks = content_tokens(s);
    let mut feats: BTreeMap<String, (f32, f32)> = BTreeMap::new();
    let mut add = |f: String, g: f32| feats.entry(f).or_insert((g, 0.0)).1 += 1.0;
    for t in &toks {
        add(format!("w:{t}"), 0.7);
        let cs: Vec<char> = format!("<{t}>").chars().collect();
        for n in 3..=5 {
            if cs.len() >= n {
                for i in 0..=cs.len() - n {
                    add(format!("c:{}", cs[i..i + n].iter().collect::<String>()), 1.0);
                }
            }
        }
    }
    for p in toks.windows(2) {
        add(format!("b:{} {}", p[0], p[1]), 0.5);
    }
    let mut v = vec![0.0f32; DIM];
    for (f, (g, tf)) in &feats {
        project(&mut v, f, g * (1.0 + tf.ln()));
    }
    l2norm(&mut v);
    v
}

// ── E2: our own tiny LLM ─────────────────────────────────────────────────────

pub struct TinyLm {
    model: kore_tinylm::model::Model,
    tok: kore_tinylm::bpe::Tokenizer,
    cos: Vec<f32>,
    sin: Vec<f32>,
    /// `e2:<first 12 hex of the SHA-256>`
    pub tag: String,
}

pub fn tinylm_path() -> PathBuf {
    if let Some(p) = std::env::var_os(TINYLM_ENV).filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
    PathBuf::from(home).join("kw").join("models").join("kore-tiny.gguf")
}

fn sha256_hex(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
}

fn tiny_cache() -> &'static Mutex<HashMap<PathBuf, Result<Arc<TinyLm>, String>>> {
    static C: OnceLock<Mutex<HashMap<PathBuf, Result<Arc<TinyLm>, String>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The tiny LLM (loaded once per path and process), or why E2 is unavailable.
pub fn tinylm() -> Result<Arc<TinyLm>, String> {
    let path = tinylm_path();
    let mut c = tiny_cache().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(r) = c.get(&path) {
        return r.clone();
    }
    let r = load_tinylm(&path).map(Arc::new);
    c.insert(path, r.clone());
    r
}

fn load_tinylm(path: &Path) -> Result<TinyLm, String> {
    if !path.exists() {
        return Err(format!("E2 skipped: tiny LLM file not found ({})", path.display()));
    }
    let h = sha256_hex(path)?;
    if h != TINYLM_SHA256 {
        return Err(format!("E2 skipped: tiny LLM SHA-256 {h} does not match the pinned hash"));
    }
    let (model, tok) = kore_tinylm::gguf::import_llama(path)?;
    let c = &model.cfg;
    let (hd, half) = (c.head_dim(), c.head_dim() / 2);
    let mut cos = vec![0.0f32; c.ctx * half];
    let mut sin = vec![0.0f32; c.ctx * half];
    for pos in 0..c.ctx {
        for i in 0..half {
            let freq = 1.0 / c.rope_theta.powf(2.0 * i as f32 / hd as f32);
            let (s, co) = (pos as f32 * freq).sin_cos();
            cos[pos * half + i] = co;
            sin[pos * half + i] = s;
        }
    }
    Ok(TinyLm { model, tok, cos, sin, tag: format!("e2:{}", &h[..12]) })
}

fn rms(x: &[f32], w: &[f32], d: usize, eps: f32) -> Vec<f32> {
    let mut y = vec![0.0f32; x.len()];
    for (r, xr) in x.chunks(d).enumerate() {
        let iv = 1.0 / (xr.iter().map(|v| v * v).sum::<f32>() / d as f32 + eps).sqrt();
        for i in 0..d {
            y[r * d + i] = xr[i] * iv * w[i];
        }
    }
    y
}

impl TinyLm {
    fn p(&self, off: usize, n: usize) -> &[f32] {
        &self.model.w[off..off + n]
    }

    fn rope(&self, x: &mut [f32]) {
        let c = &self.model.cfg;
        let (d, hd) = (c.dim, c.head_dim());
        let half = hd / 2;
        for (pos, row) in x.chunks_mut(d).enumerate() {
            for h in 0..c.n_heads {
                for i in 0..half {
                    let (co, s) = (self.cos[pos * half + i], self.sin[pos * half + i]);
                    let ia = h * hd + 2 * i;
                    let (x0, x1) = (row[ia], row[ia + 1]);
                    row[ia] = x0 * co - x1 * s;
                    row[ia + 1] = x0 * s + x1 * co;
                }
            }
        }
    }

    /// Mean over tokens of the final RMS-normed hidden state (first `ctx` tokens), L2-normalized.
    pub fn embed(&self, s: &str) -> Vec<f32> {
        use kore_tinylm::gemm::linear;
        let c = &self.model.cfg;
        let (d, f, nh, hd) = (c.dim, c.ff, c.n_heads, c.head_dim());
        let mut ids = self.tok.encode(s);
        ids.truncate(c.ctx);
        let t = ids.len();
        if t == 0 {
            return vec![0.0; d];
        }
        let mut x = vec![0.0f32; t * d];
        for (r, &tok) in ids.iter().enumerate() {
            x[r * d..(r + 1) * d].copy_from_slice(self.p(self.model.lay.emb + tok as usize * d, d));
        }
        let scale = 1.0 / (hd as f32).sqrt();
        for lo in &self.model.lay.layers {
            let xn = rms(&x, self.p(lo.attn_norm, d), d, c.eps);
            let mut q = linear(&xn, self.p(lo.wq, d * d), t, d, d);
            let mut k = linear(&xn, self.p(lo.wk, d * d), t, d, d);
            let vv = linear(&xn, self.p(lo.wv, d * d), t, d, d);
            self.rope(&mut q);
            self.rope(&mut k);
            let mut o = vec![0.0f32; t * d];
            let mut row = vec![0.0f32; t];
            for h in 0..nh {
                for i in 0..t {
                    let qi = &q[i * d + h * hd..i * d + h * hd + hd];
                    let mut mx = f32::NEG_INFINITY;
                    for j in 0..=i {
                        let kj = &k[j * d + h * hd..j * d + h * hd + hd];
                        row[j] = qi.iter().zip(kj).map(|(a, b)| a * b).sum::<f32>() * scale;
                        mx = mx.max(row[j]);
                    }
                    let mut sum = 0.0f32;
                    for rj in row.iter_mut().take(i + 1) {
                        *rj = (*rj - mx).exp();
                        sum += *rj;
                    }
                    for j in 0..=i {
                        let pj = row[j] / sum;
                        for e in 0..hd {
                            o[i * d + h * hd + e] += pj * vv[j * d + h * hd + e];
                        }
                    }
                }
            }
            let a_out = linear(&o, self.p(lo.wo, d * d), t, d, d);
            let x_mid: Vec<f32> = x.iter().zip(&a_out).map(|(a, b)| a + b).collect();
            let xn2 = rms(&x_mid, self.p(lo.ffn_norm, d), d, c.eps);
            let g = linear(&xn2, self.p(lo.w_gate, f * d), t, d, f);
            let u = linear(&xn2, self.p(lo.w_up, f * d), t, d, f);
            let hh: Vec<f32> = g.iter().zip(&u).map(|(&g, &u)| g / (1.0 + (-g).exp()) * u).collect();
            let fo = linear(&hh, self.p(lo.w_down, d * f), t, f, d);
            let mut x_out = x_mid.clone();
            for r in 0..t {
                let fr = &fo[r * d..(r + 1) * d];
                let mut sc = 1.0f32;
                if c.ffn_clamp {
                    let xl2 = x_mid[r * d..(r + 1) * d].iter().map(|v| v * v).sum::<f32>().sqrt().max(1.0);
                    let fl2 = fr.iter().map(|v| v * v).sum::<f32>().sqrt();
                    if fl2 > xl2 * 3.0 {
                        sc = xl2 * 3.0 / fl2;
                    }
                }
                for i in 0..d {
                    x_out[r * d + i] += fr[i] * sc;
                }
            }
            x = x_out;
        }
        let xf = rms(&x, self.p(self.model.lay.out_norm, d), d, c.eps);
        let mut m = vec![0.0f32; d];
        for r in xf.chunks(d) {
            for i in 0..d {
                m[i] += r[i] / t as f32;
            }
        }
        l2norm(&mut m);
        m
    }
}

// ── Vector store (typed .kore segments) ──────────────────────────────────────

fn store_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

pub fn space_dir(owner: &str, space: &str) -> PathBuf {
    safety::owner_dir(owner).join("recall_v3").join(space)
}

fn segments(dir: &Path) -> Vec<(u64, PathBuf)> {
    let mut v: Vec<(u64, PathBuf)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    let num = n.strip_prefix("seg-")?.strip_suffix(".kore")?.parse::<u64>().ok()?;
                    Some((num, e.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Vectors of one space: ids in first-seen order, `vecs` flat (`ids.len() * DIM`).
#[derive(Default, Clone)]
pub struct Store {
    pub ids: Vec<String>,
    pub vecs: Vec<f32>,
    pub segments: usize,
}

impl Store {
    pub fn get(&self, i: usize) -> &[f32] {
        &self.vecs[i * DIM..(i + 1) * DIM]
    }
}

fn dcol(j: usize) -> String {
    format!("d{j:03}")
}

/// One segment as a typed block: `event_id` Str, `model` Str, `d000..d255` Float64.
pub fn segment_block(rows: &[(String, Vec<f32>)], model: &str) -> Result<DataBlock, String> {
    let mut cols = vec![
        Column::str_col("event_id", rows.iter().map(|r| Some(r.0.clone())).collect()),
        Column::str_col("model", rows.iter().map(|_| Some(model.to_string())).collect()),
    ];
    for j in 0..DIM {
        cols.push(Column::float64(&dcol(j), rows.iter().map(|r| Some(r.1[j] as f64)).collect()));
    }
    DataBlock::new(cols).map_err(|e| e.to_string())
}

fn read_segment(path: &Path, model: &str, out: &mut Store, seen: &mut HashSet<String>) -> Result<(), String> {
    let b = KoreReader::read_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let col = |n: &str| b.columns.iter().find(|c| c.name == n);
    let (ids, models) = match (col("event_id"), col("model")) {
        (Some(a), Some(m)) => (a, m),
        _ => return Err(format!("{}: not a recall_v3 segment", path.display())),
    };
    let ds: Vec<&Vec<Option<f64>>> = (0..DIM)
        .map(|j| match col(&dcol(j)).map(|c| &c.data) {
            Some(ColumnData::Float64(v)) => Ok(v),
            _ => Err(format!("{}: column {} missing", path.display(), dcol(j))),
        })
        .collect::<Result<_, _>>()?;
    for i in 0..b.num_rows {
        if models.data.get_str(i) != Some(model) {
            continue;
        }
        let id = ids.data.get_str(i).unwrap_or("").to_string();
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        out.ids.push(id);
        out.vecs.extend(ds.iter().map(|v| v[i].unwrap_or(0.0) as f32));
    }
    Ok(())
}

/// Every stored vector of `model` in a space (other models' rows are ignored).
pub fn read_store(dir: &Path, model: &str) -> Result<Store, String> {
    let mut st = Store::default();
    let mut seen = HashSet::new();
    let segs = segments(dir);
    for (_, p) in &segs {
        read_segment(p, model, &mut st, &mut seen)?;
    }
    st.segments = segs.len();
    Ok(st)
}

fn write_kore(path: &Path, b: &DataBlock) -> Result<(), String> {
    let tmp = path.with_extension("kore.tmp");
    KoreWriter::write_file(&tmp, b).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Append one segment; compact the space into one segment when it has more than `MAX_SEGMENTS`.
pub fn append_segment(dir: &Path, rows: &[(String, Vec<f32>)], model: &str) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let _g = store_lock().lock().unwrap_or_else(|p| p.into_inner());
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let segs = segments(dir);
    let next = segs.last().map_or(1, |s| s.0 + 1);
    write_kore(&dir.join(format!("seg-{next:08}.kore")), &segment_block(rows, model)?)?;
    if segs.len() + 1 > MAX_SEGMENTS {
        let st = read_store(dir, model)?;
        let all: Vec<(String, Vec<f32>)> = st.ids.iter().enumerate().map(|(i, id)| (id.clone(), st.get(i).to_vec())).collect();
        write_kore(&dir.join(format!("seg-{:08}.kore", next + 1)), &segment_block(&all, model)?)?;
        for (n, p) in segments(dir) {
            if n <= next {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Ok(())
}

/// Embed the events missing from a space and append them. Returns the store and how many were added.
pub fn sync(owner: &str, space: &str, model: &str, docs: &[Doc], embed: &dyn Fn(&str) -> Vec<f32>) -> Result<(Store, usize), String> {
    let dir = space_dir(owner, space);
    let mut st = read_store(&dir, model)?;
    let have: HashSet<&str> = st.ids.iter().map(|s| s.as_str()).collect();
    let missing: Vec<(String, Vec<f32>)> = docs.iter().filter(|d| !have.contains(d.event_id.as_str())).map(|d| (d.event_id.clone(), embed(&d.text))).collect();
    append_segment(&dir, &missing, model)?;
    for (id, v) in &missing {
        st.ids.push(id.clone());
        st.vecs.extend_from_slice(v);
    }
    Ok((st, missing.len()))
}

/// `self_ingest` hook: append the E1 vector of the new event only (no log scan). Best effort.
pub fn on_ingest(owner: &str, event_id: &str, content: &str) -> Result<(), String> {
    let red = crate::redact::Redactor::load(&safety::owner_dir(owner)).redact(content);
    append_segment(&space_dir(owner, "e1"), &[(event_id.to_string(), e1_embed(&red.text))], E1_MODEL)
}

// ── Scoring ──────────────────────────────────────────────────────────────────

/// Seconds since 1970 for `YYYY-MM-DD[THH:MM[:SS[.fff]]][Z]` (UTC); same rule as recall v2.
fn epoch_secs(s: &str) -> Option<f64> {
    let s = s.trim().trim_end_matches('Z');
    let (date, time) = s.split_once('T').unwrap_or((s, "00:00:00"));
    let mut dp = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, d) = (dp.next()??, dp.next()??, dp.next()??);
    let mut tp = time.split(':');
    let h: f64 = tp.next().unwrap_or("0").parse().ok()?;
    let mi: f64 = tp.next().unwrap_or("0").parse().ok()?;
    let se: f64 = tp.next().unwrap_or("0").parse().ok()?;
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) as f64 * 86_400.0 + h * 3600.0 + mi * 60.0 + se)
}

/// Score parts of every document for one query.
#[derive(Debug, Clone, Default)]
pub struct Parts {
    pub bm25_norm: f64,
    pub e1: f64,
    pub e2: f64,
    pub recency: f64,
    pub importance: f64,
}

impl Parts {
    pub fn score(&self, w: &Weights) -> f64 {
        w.bm25 * self.bm25_norm + w.e1 * self.e1 + w.e2 * self.e2 + w.rec * self.recency + w.imp * self.importance
    }
}

/// Doc vectors of a space aligned with `docs`, centered by their mean; and the centering mean.
pub struct Space {
    pub vecs: Vec<Vec<f32>>,
    pub mean: Vec<f32>,
}

pub fn space_for(docs: &[Doc], st: &Store) -> Space {
    let idx: HashMap<&str, usize> = st.ids.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
    let raw: Vec<Vec<f32>> = docs.iter().map(|d| idx.get(d.event_id.as_str()).map_or(vec![0.0; DIM], |&i| st.get(i).to_vec())).collect();
    let mut mean = vec![0.0f32; DIM];
    for v in &raw {
        for j in 0..DIM {
            mean[j] += v[j] / raw.len().max(1) as f32;
        }
    }
    let vecs = raw
        .into_iter()
        .map(|mut v| {
            v.iter_mut().zip(&mean).for_each(|(a, m)| *a -= m);
            l2norm(&mut v);
            v
        })
        .collect();
    Space { vecs, mean }
}

/// Cosine of the centered query vector with every centered doc vector.
pub fn cosines(sp: &Space, q: &[f32]) -> Vec<f64> {
    let mut qc: Vec<f32> = q.iter().zip(&sp.mean).map(|(a, m)| a - m).collect();
    l2norm(&mut qc);
    sp.vecs.iter().map(|v| v.iter().zip(&qc).map(|(a, b)| a * b).sum::<f32>() as f64).collect()
}

/// BM25 (normalized as v2), recency and importance of every document; E1/E2 cosines filled by the caller.
pub fn base_parts(docs: &[Doc], query: &str, half_life_days: f64) -> Vec<Parts> {
    let p = recall_v2::Params { top_k: docs.len().max(1), ..recall_v2::Params::default() };
    let rel: HashMap<String, f64> = recall_v2::rank(docs, query, &p).into_iter().map(|h| (h.doc.event_id.clone(), h.relevance)).collect();
    let now = docs.iter().filter_map(|d| epoch_secs(&d.recorded_at)).fold(f64::NEG_INFINITY, f64::max);
    docs.iter()
        .map(|d| {
            let age = epoch_secs(&d.recorded_at).map_or(0.0, |t| ((now - t) / 86_400.0).max(0.0));
            Parts {
                bm25_norm: rel.get(&d.event_id).copied().unwrap_or(0.0),
                e1: 0.0,
                e2: 0.0,
                recency: 0.5f64.powf(age / half_life_days),
                importance: recall_v2::importance(d),
            }
        })
        .collect()
}

/// Indices of the best `k` documents by `score`, ties broken by event id.
pub fn top_k(docs: &[Doc], scores: &[f64], k: usize) -> Vec<usize> {
    let mut ix: Vec<usize> = (0..docs.len()).collect();
    ix.sort_by(|&a, &b| scores[b].partial_cmp(&scores[a]).unwrap_or(std::cmp::Ordering::Equal).then_with(|| docs[a].event_id.cmp(&docs[b].event_id)));
    ix.truncate(k);
    ix
}

/// Brute-force top-k cosine over a flat store (latency measurement path).
pub fn brute_top_k(st: &Store, q: &[f32], k: usize) -> Vec<(usize, f32)> {
    let mut s: Vec<(usize, f32)> = (0..st.ids.len()).map(|i| (i, st.get(i).iter().zip(q).map(|(a, b)| a * b).sum::<f32>())).collect();
    let k = k.min(s.len());
    if k == 0 {
        return vec![];
    }
    s.select_nth_unstable_by(k - 1, |a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    s.truncate(k);
    s.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    s
}

// ── Tool ─────────────────────────────────────────────────────────────────────

fn r4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

/// Weights of a mode under the v3 ranking.
pub fn mode_weights(mode: &str) -> Weights {
    match mode {
        "bm25" => Weights { bm25: 1.0, e1: 0.0, e2: 0.0, rec: 0.3, imp: 0.2 },
        "e1" => Weights { bm25: 0.0, e1: 1.0, e2: 0.0, rec: 0.0, imp: 0.0 },
        "e2" => Weights { bm25: 0.0, e1: 0.0, e2: 1.0, rec: 0.0, imp: 0.0 },
        _ => DEFAULT_W,
    }
}

/// Every score part of every document; embeds missing events. Sets `w.e2` to 0 (with a note) when E2 is unavailable.
/// Returns the parts, the vectors added per space, and the notes.
pub fn all_parts(docs: &[Doc], query: &str, w: &mut Weights, mode: &str, owner: &str) -> Result<(Vec<Parts>, (usize, usize), Vec<String>), Value> {
    let mut parts = base_parts(docs, query, 7.0);
    let mut notes: Vec<String> = vec![];
    let mut added = (0usize, 0usize);
    if w.e1 > 0.0 && !docs.is_empty() {
        let (st, n) = sync(owner, "e1", E1_MODEL, docs, &e1_embed).map_err(err)?;
        added.0 = n;
        let cs = cosines(&space_for(docs, &st), &e1_embed(query));
        parts.iter_mut().zip(cs).for_each(|(p, c)| p.e1 = c);
    }
    if w.e2 > 0.0 && !docs.is_empty() {
        match tinylm() {
            Ok(lm) => {
                let (st, n) = sync(owner, "e2", &lm.tag, docs, &|s: &str| lm.embed(s)).map_err(err)?;
                added.1 = n;
                let cs = cosines(&space_for(docs, &st), &lm.embed(query));
                parts.iter_mut().zip(cs).for_each(|(p, c)| p.e2 = c);
            }
            Err(e) if mode == "e2" => return Err(err(e)),
            Err(e) => {
                notes.push(e);
                w.e2 = 0.0;
            }
        }
    }
    Ok((parts, added, notes))
}

pub fn handle(_name: &str, args: &Value, owner: &str) -> Result<Value, Value> {
    let query = req_str(args, "query")?;
    let k = match args.get("top_k") {
        None | Some(Value::Null) => 5,
        Some(v) => v.as_u64().filter(|x| (1..=100).contains(x)).ok_or_else(|| err("'top_k' must be an integer 1..100"))? as usize,
    };
    let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("hybrid");
    if !["hybrid", "bm25", "e1", "e2"].contains(&mode) {
        return Err(err("'mode' must be one of hybrid, bm25, e1, e2"));
    }
    match args.get("ranking").map(|v| v.as_str()) {
        None | Some(Some("r5")) => return crate::recall_r5::handle(args, owner, k, mode),
        Some(Some("v3")) => {}
        _ => return Err(err("'ranking' must be r5 or v3")),
    }
    let docs = recall_v2::load_docs(owner)?;
    let mut w = mode_weights(mode);
    let (parts, added, notes) = all_parts(&docs, query, &mut w, mode, owner)?;
    let scores: Vec<f64> = parts.iter().map(|p| p.score(&w)).collect();
    let mut ix = top_k(&docs, &scores, k);
    if mode == "bm25" {
        ix.retain(|&i| parts[i].bm25_norm > 0.0);
    }
    Ok(text(json!({
        "query": query,
        "mode": mode,
        "weights": { "bm25": w.bm25, "e1": w.e1, "e2": w.e2, "recency": w.rec, "importance": w.imp },
        "events_considered": docs.len(),
        "vectors_added": { "e1": added.0, "e2": added.1 },
        "notes": notes,
        "results": ix.iter().map(|&i| { let (d, p) = (&docs[i], &parts[i]); json!({
            "event_id": d.event_id, "kind": d.kind, "tags": d.tags, "recorded_at": d.recorded_at,
            "text": safety::trunc(&d.text, 400),
            "score": r4(scores[i]),
            "parts": { "bm25_norm": r4(p.bm25_norm), "e1": r4(p.e1), "e2": r4(p.e2), "recency": r4(p.recency), "importance": r4(p.importance) },
        })}).collect::<Vec<_>>(),
    })))
}

pub fn tool_defs() -> Vec<Value> {
    vec![json!({ "name": "self_recall_v3",
      "description": "Meaning-based recall over the versioned event log without an external model: BM25 plus cosine over our own embeddings (E1 hashed char n-gram and word features; E2 mean-pooled hidden states of the local tiny LLM when its pinned weights file is present) plus recency and importance. Finds memories that share meaning but few exact words (typos, other word forms, Telugu-English mixed words). Vectors are stored in typed .kore segments and added incrementally. mode: hybrid (default), bm25, e1, e2",
      "inputSchema": { "type": "object", "properties": {
        "query": { "type": "string" },
        "top_k": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Default 5" },
        "mode": { "type": "string", "enum": ["hybrid", "bm25", "e1", "e2"], "description": "Default hybrid" },
        "ranking": { "type": "string", "enum": ["r5", "v3"], "description": "Default r5: fact ranking; each result has fact_date, fact_date_basis and ingested_at; a fact stated again later is returned once, latest value first, with the earlier values under superseded; abstention says whether the top result is likely an answer (abstain true = treat as not known). v3: the previous ranking and output" }
      }, "required": ["query"] } })]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e1_is_deterministic_and_typo_tolerant() {
        let a = e1_embed("make the parquet reader faster");
        assert_eq!(a, e1_embed("make the parquet reader faster"));
        let cos = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(a, b)| a * b).sum::<f32>();
        let typo = e1_embed("parqeut raeder fastr");
        let other = e1_embed("garden watering every morning");
        assert!(cos(&a, &typo) > cos(&a, &other) + 0.2);
        assert!(e1_embed("the a of").iter().all(|x| *x == 0.0));
    }

    #[test]
    fn store_round_trip_compaction_and_model_filter() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("e1");
        for i in 0..(MAX_SEGMENTS + 3) {
            append_segment(&d, &[(format!("ev{i}"), e1_embed(&format!("note number {i}")))], E1_MODEL).unwrap();
        }
        append_segment(&d, &[("other".into(), vec![0.5; DIM])], "e2:x").unwrap();
        let st = read_store(&d, E1_MODEL).unwrap();
        assert_eq!(st.ids.len(), MAX_SEGMENTS + 3);
        assert!(st.segments < MAX_SEGMENTS);
        assert_eq!(st.get(3), e1_embed("note number 3").as_slice());
        assert!(!st.ids.contains(&"other".to_string()));
        let top = brute_top_k(&st, &e1_embed("note number 7"), 1);
        assert_eq!(st.ids[top[0].0], "ev7");
    }
}
