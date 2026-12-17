//! Minimal GGUF v3 writer/reader (F32 tensors only on the write side).

use std::collections::BTreeMap;
use std::io::{Read, Write};

pub const ALIGN: u64 = 32;

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    U32(u32),
    I32(i32),
    U64(u64),
    F32(f32),
    Bool(bool),
    Str(String),
    ArrStr(Vec<String>),
    ArrI32(Vec<i32>),
    ArrF32(Vec<f32>),
    Other,
}

pub struct TensorOut<'a> {
    pub name: String,
    /// GGUF dims (ne0 first = innermost / contiguous dimension).
    pub dims: Vec<u64>,
    pub data: &'a [f32],
}

fn wstr(w: &mut Vec<u8>, s: &str) {
    w.extend_from_slice(&(s.len() as u64).to_le_bytes());
    w.extend_from_slice(s.as_bytes());
}

fn wval(w: &mut Vec<u8>, v: &Val) {
    match v {
        Val::U32(x) => {
            w.extend_from_slice(&4u32.to_le_bytes());
            w.extend_from_slice(&x.to_le_bytes());
        }
        Val::I32(x) => {
            w.extend_from_slice(&5u32.to_le_bytes());
            w.extend_from_slice(&x.to_le_bytes());
        }
        Val::F32(x) => {
            w.extend_from_slice(&6u32.to_le_bytes());
            w.extend_from_slice(&x.to_le_bytes());
        }
        Val::Bool(x) => {
            w.extend_from_slice(&7u32.to_le_bytes());
            w.push(*x as u8);
        }
        Val::Str(s) => {
            w.extend_from_slice(&8u32.to_le_bytes());
            wstr(w, s);
        }
        Val::U64(x) => {
            w.extend_from_slice(&10u32.to_le_bytes());
            w.extend_from_slice(&x.to_le_bytes());
        }
        Val::ArrStr(a) => {
            w.extend_from_slice(&9u32.to_le_bytes());
            w.extend_from_slice(&8u32.to_le_bytes());
            w.extend_from_slice(&(a.len() as u64).to_le_bytes());
            for s in a {
                wstr(w, s);
            }
        }
        Val::ArrI32(a) => {
            w.extend_from_slice(&9u32.to_le_bytes());
            w.extend_from_slice(&5u32.to_le_bytes());
            w.extend_from_slice(&(a.len() as u64).to_le_bytes());
            for x in a {
                w.extend_from_slice(&x.to_le_bytes());
            }
        }
        Val::ArrF32(a) => {
            w.extend_from_slice(&9u32.to_le_bytes());
            w.extend_from_slice(&6u32.to_le_bytes());
            w.extend_from_slice(&(a.len() as u64).to_le_bytes());
            for x in a {
                w.extend_from_slice(&x.to_le_bytes());
            }
        }
        Val::Other => panic!("cannot write Val::Other"),
    }
}

/// Write a GGUF v3 file with the given metadata (in order) and F32 tensors.
pub fn write(path: &std::path::Path, meta: &[(String, Val)], tensors: &[TensorOut]) -> std::io::Result<()> {
    let mut h = Vec::new();
    h.extend_from_slice(b"GGUF");
    h.extend_from_slice(&3u32.to_le_bytes());
    h.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
    h.extend_from_slice(&(meta.len() as u64).to_le_bytes());
    for (k, v) in meta {
        wstr(&mut h, k);
        wval(&mut h, v);
    }
    let mut off = 0u64;
    for t in tensors {
        let n: u64 = t.dims.iter().product();
        assert_eq!(n as usize, t.data.len(), "{}", t.name);
        wstr(&mut h, &t.name);
        h.extend_from_slice(&(t.dims.len() as u32).to_le_bytes());
        for d in &t.dims {
            h.extend_from_slice(&d.to_le_bytes());
        }
        h.extend_from_slice(&0u32.to_le_bytes()); // GGML_TYPE_F32
        h.extend_from_slice(&off.to_le_bytes());
        off += n * 4;
        off = off.div_ceil(ALIGN) * ALIGN;
    }
    while h.len() as u64 % ALIGN != 0 {
        h.push(0);
    }
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(&h)?;
    let mut written = 0u64;
    for t in tensors {
        let mut buf = Vec::with_capacity(t.data.len() * 4);
        for x in t.data {
            buf.extend_from_slice(&x.to_le_bytes());
        }
        f.write_all(&buf)?;
        written += buf.len() as u64;
        let pad = written.div_ceil(ALIGN) * ALIGN - written;
        f.write_all(&vec![0u8; pad as usize])?;
        written += pad;
    }
    f.flush()
}

#[derive(Debug, Clone)]
pub struct TensorInfo {
    pub dims: Vec<u64>,
    pub dtype: u32,
    pub offset: u64,
}

#[derive(Debug)]
pub struct Gguf {
    pub version: u32,
    pub meta: BTreeMap<String, Val>,
    pub tensors: BTreeMap<String, TensorInfo>,
    pub tensor_order: Vec<String>,
    pub data_start: u64,
    pub bytes: Vec<u8>,
}

struct Cur<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.p + n > self.b.len() {
            return Err("unexpected end of file".into());
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn str(&mut self) -> Result<String, String> {
        let n = self.u64()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|e| e.to_string())
    }
    fn scalar_size(t: u32) -> Option<usize> {
        match t {
            0 | 1 | 7 => Some(1),
            2 | 3 => Some(2),
            4..=6 => Some(4),
            10..=12 => Some(8),
            _ => None,
        }
    }
    fn val(&mut self, t: u32) -> Result<Val, String> {
        Ok(match t {
            4 => Val::U32(self.u32()?),
            5 => Val::I32(self.u32()? as i32),
            6 => Val::F32(f32::from_le_bytes(self.take(4)?.try_into().unwrap())),
            7 => Val::Bool(self.take(1)?[0] != 0),
            8 => Val::Str(self.str()?),
            10 => Val::U64(self.u64()?),
            9 => {
                let et = self.u32()?;
                let n = self.u64()? as usize;
                match et {
                    8 => Val::ArrStr((0..n).map(|_| self.str()).collect::<Result<_, _>>()?),
                    5 => Val::ArrI32((0..n).map(|_| self.u32().map(|x| x as i32)).collect::<Result<_, _>>()?),
                    6 => Val::ArrF32((0..n).map(|_| self.take(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()))).collect::<Result<_, _>>()?),
                    _ => {
                        let sz = Self::scalar_size(et).ok_or("nested array")?;
                        self.take(sz * n)?;
                        Val::Other
                    }
                }
            }
            _ => {
                let sz = Self::scalar_size(t).ok_or(format!("bad value type {t}"))?;
                self.take(sz)?;
                Val::Other
            }
        })
    }
}

impl Gguf {
    pub fn read(path: &std::path::Path) -> Result<Self, String> {
        let mut bytes = Vec::new();
        std::fs::File::open(path).and_then(|mut f| f.read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
        let mut c = Cur { b: &bytes, p: 0 };
        if c.take(4)? != b"GGUF" {
            return Err("bad magic".into());
        }
        let version = c.u32()?;
        let nt = c.u64()? as usize;
        let nkv = c.u64()? as usize;
        let mut meta = BTreeMap::new();
        for _ in 0..nkv {
            let k = c.str()?;
            let t = c.u32()?;
            let v = c.val(t)?;
            meta.insert(k, v);
        }
        let mut tensors = BTreeMap::new();
        let mut order = Vec::new();
        for _ in 0..nt {
            let name = c.str()?;
            let nd = c.u32()? as usize;
            let dims = (0..nd).map(|_| c.u64()).collect::<Result<Vec<_>, _>>()?;
            let dtype = c.u32()?;
            let offset = c.u64()?;
            order.push(name.clone());
            tensors.insert(name, TensorInfo { dims, dtype, offset });
        }
        let align = match meta.get("general.alignment") {
            Some(Val::U32(a)) => *a as u64,
            _ => ALIGN,
        };
        let data_start = (c.p as u64).div_ceil(align) * align;
        for (n, t) in &tensors {
            let len: u64 = t.dims.iter().product::<u64>() * 4;
            if t.dtype != 0 || data_start + t.offset + len > bytes.len() as u64 || t.offset % align != 0 {
                return Err(format!("tensor {n} out of range or not F32/aligned"));
            }
        }
        Ok(Gguf { version, meta, tensors, tensor_order: order, data_start, bytes })
    }

    pub fn tensor_f32(&self, name: &str) -> Result<Vec<f32>, String> {
        let t = self.tensors.get(name).ok_or(format!("missing tensor {name}"))?;
        let n = t.dims.iter().product::<u64>() as usize;
        let s = (self.data_start + t.offset) as usize;
        Ok(self.bytes[s..s + 4 * n].chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect())
    }

    pub fn u(&self, k: &str) -> Option<u64> {
        match self.meta.get(k)? {
            Val::U32(x) => Some(*x as u64),
            Val::U64(x) => Some(*x),
            Val::I32(x) => Some(*x as u64),
            _ => None,
        }
    }

    pub fn f(&self, k: &str) -> Option<f32> {
        match self.meta.get(k)? {
            Val::F32(x) => Some(*x),
            _ => None,
        }
    }

    pub fn s(&self, k: &str) -> Option<&str> {
        match self.meta.get(k)? {
            Val::Str(x) => Some(x),
            _ => None,
        }
    }

    pub fn strs(&self, k: &str) -> &[String] {
        match self.meta.get(k) {
            Some(Val::ArrStr(a)) => a,
            _ => &[],
        }
    }
}

/// Export a model + tokenizer as a llama-architecture F32 GGUF.
pub fn export_llama(path: &std::path::Path, m: &crate::model::Model, tok: &crate::bpe::Tokenizer, name: &str) -> std::io::Result<()> {
    let c = &m.cfg;
    let tokens = tok.gguf_tokens();
    let types: Vec<i32> = (0..tokens.len()).map(|i| if i as u32 == crate::bpe::EOS_ID { 3 } else { 1 }).collect();
    let s = |k: &str| k.to_string();
    let meta = vec![
        (s("general.architecture"), Val::Str("llama".into())),
        (s("general.name"), Val::Str(name.into())),
        (s("general.alignment"), Val::U32(ALIGN as u32)),
        (s("general.file_type"), Val::U32(0)),
        (s("llama.context_length"), Val::U32(c.ctx as u32)),
        (s("llama.embedding_length"), Val::U32(c.dim as u32)),
        (s("llama.block_count"), Val::U32(c.n_layers as u32)),
        (s("llama.feed_forward_length"), Val::U32(c.ff as u32)),
        (s("llama.attention.head_count"), Val::U32(c.n_heads as u32)),
        (s("llama.attention.head_count_kv"), Val::U32(c.n_heads as u32)),
        (s("llama.rope.dimension_count"), Val::U32(c.head_dim() as u32)),
        (s("llama.rope.freq_base"), Val::F32(c.rope_theta)),
        (s("llama.attention.layer_norm_rms_epsilon"), Val::F32(c.eps)),
        (s("llama.vocab_size"), Val::U32(c.vocab as u32)),
        (s("tokenizer.ggml.model"), Val::Str("gpt2".into())),
        (s("tokenizer.ggml.pre"), Val::Str("gpt2".into())),
        (s("tokenizer.ggml.tokens"), Val::ArrStr(tokens)),
        (s("tokenizer.ggml.token_type"), Val::ArrI32(types)),
        (s("tokenizer.ggml.merges"), Val::ArrStr(tok.gguf_merges())),
        (s("tokenizer.ggml.bos_token_id"), Val::U32(crate::bpe::EOS_ID)),
        (s("tokenizer.ggml.eos_token_id"), Val::U32(crate::bpe::EOS_ID)),
        (s("tokenizer.ggml.padding_token_id"), Val::U32(crate::bpe::EOS_ID)),
        (s("tokenizer.ggml.add_bos_token"), Val::Bool(false)),
    ];
    let mut ts = Vec::new();
    for (tname, o, n, _) in &m.lay.tensors {
        let data = &m.w[*o..*o + *n];
        // GGUF dims: [in, out]; vectors: [n].
        let dims = if tname.ends_with("norm.weight") {
            vec![*n as u64]
        } else if tname == "token_embd.weight" || tname == "output.weight" {
            vec![c.dim as u64, c.vocab as u64]
        } else if tname.ends_with("ffn_down.weight") {
            vec![c.ff as u64, c.dim as u64]
        } else if tname.ends_with("ffn_gate.weight") || tname.ends_with("ffn_up.weight") {
            vec![c.dim as u64, c.ff as u64]
        } else {
            vec![c.dim as u64, c.dim as u64]
        };
        ts.push(TensorOut { name: tname.clone(), dims, data });
    }
    write(path, &meta, &ts)
}

/// Load a model + tokenizer back from a GGUF written by `export_llama`.
pub fn import_llama(path: &std::path::Path) -> Result<(crate::model::Model, crate::bpe::Tokenizer), String> {
    let g = Gguf::read(path)?;
    if g.s("general.architecture") != Some("llama") {
        return Err("not llama".into());
    }
    let need = |k: &str| g.u(k).ok_or(format!("missing {k}"));
    let cfg = crate::model::Config {
        vocab: need("llama.vocab_size")? as usize,
        dim: need("llama.embedding_length")? as usize,
        n_layers: need("llama.block_count")? as usize,
        n_heads: need("llama.attention.head_count")? as usize,
        ff: need("llama.feed_forward_length")? as usize,
        ctx: need("llama.context_length")? as usize,
        eps: g.f("llama.attention.layer_norm_rms_epsilon").unwrap_or(1e-5),
        rope_theta: g.f("llama.rope.freq_base").unwrap_or(10000.0),
        ffn_clamp: true,
    };
    let lay = crate::model::Layout::new(&cfg);
    let mut w = vec![0.0f32; lay.total];
    for (name, o, n, _) in &lay.tensors {
        let d = g.tensor_f32(name)?;
        if d.len() != *n {
            return Err(format!("tensor {name} has {} values, want {n}", d.len()));
        }
        w[*o..*o + n].copy_from_slice(&d);
    }
    let tok = crate::bpe::Tokenizer::from_gguf_strings(g.strs("tokenizer.ggml.tokens"), g.strs("tokenizer.ggml.merges"))?;
    Ok((crate::model::Model::from_weights(cfg, w), tok))
}
