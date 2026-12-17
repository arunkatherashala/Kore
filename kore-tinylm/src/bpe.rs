//! Byte-level BPE (GPT-2 style), compatible with a GGUF `tokenizer.ggml.model = "gpt2"`,
//! `tokenizer.ggml.pre = "gpt2"` reader:
//! - every byte maps to one printable char (GPT-2 `bytes_to_unicode`), tokens are stored as
//!   those strings, merges as "left right";
//! - text is split into pre-tokens with the GPT-2 regex
//!   `'s|'t|'re|'ve|'m|'ll|'d| ?\p{L}+| ?\p{N}+| ?[^\s\p{L}\p{N}]+|\s+(?!\S)|\s+`;
//! - encoding repeatedly merges the adjacent pair with the lowest merge rank (leftmost on ties).
//!
//! Token ids: 0..=255 are the single bytes (id == byte value), 256 is `<|endoftext|>` (BOS/EOS),
//! learned merges follow.

use std::collections::HashMap;

pub const EOS_ID: u32 = 256;
pub const EOS_STR: &str = "<|endoftext|>";

/// GPT-2 `bytes_to_unicode`: printable bytes map to themselves, the rest to U+0100 onwards.
pub fn byte_to_unicode(b: u8) -> char {
    match b {
        33..=126 | 161..=172 | 174..=255 => b as char,
        _ => {
            let n = (0..b)
                .filter(|&x| !(33..=126).contains(&x) && !(161..=172).contains(&x) && !(174..=255).contains(&x))
                .count();
            char::from_u32(256 + n as u32).unwrap()
        }
    }
}

pub fn bytes_to_token_string(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| byte_to_unicode(b)).collect()
}

fn is_l(c: char) -> bool {
    c.is_alphabetic()
}
fn is_n(c: char) -> bool {
    c.is_numeric()
}
fn is_s(c: char) -> bool {
    c.is_whitespace()
}

/// End (char index, exclusive) of the GPT-2 regex match starting at char index `i`.
fn gpt2_match(cs: &[char], i: usize) -> usize {
    let n = cs.len();
    if cs[i] == '\'' && i + 1 < n {
        let c1 = cs[i + 1];
        if matches!(c1, 's' | 't' | 'm' | 'd') {
            return i + 2;
        }
        if i + 2 < n {
            let c2 = cs[i + 2];
            if (c1 == 'r' && c2 == 'e') || (c1 == 'v' && c2 == 'e') || (c1 == 'l' && c2 == 'l') {
                return i + 3;
            }
        }
    }
    let j = if cs[i] == ' ' { i + 1 } else { i };
    if j < n {
        let c = cs[j];
        let class: Option<fn(char) -> bool> = if is_l(c) {
            Some(is_l)
        } else if is_n(c) {
            Some(is_n)
        } else if !is_s(c) {
            Some(|c: char| !is_s(c) && !is_l(c) && !is_n(c))
        } else {
            None
        };
        if let Some(f) = class {
            let mut e = j + 1;
            while e < n && f(cs[e]) {
                e += 1;
            }
            return e;
        }
    }
    if is_s(cs[i]) {
        let mut e = i + 1;
        while e < n && is_s(cs[e]) {
            e += 1;
        }
        if e == n || e - i == 1 {
            return e;
        }
        return e - 1; // \s+(?!\S): leave the last space for the next word
    }
    i + 1
}

/// Split text into GPT-2 pre-tokens.
pub fn pretokenize(text: &str) -> Vec<&str> {
    let cs: Vec<char> = text.chars().collect();
    let mut offs = Vec::with_capacity(cs.len() + 1);
    let mut o = 0;
    for c in &cs {
        offs.push(o);
        o += c.len_utf8();
    }
    offs.push(o);
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let e = gpt2_match(&cs, i);
        out.push(&text[offs[i]..offs[e]]);
        i = e;
    }
    out
}

#[derive(Clone, Debug)]
pub struct Tokenizer {
    /// Raw bytes of each token (EOS has its literal text bytes, but is never produced by encode).
    pub tokens: Vec<Vec<u8>>,
    /// Ordered merges (left id, right id) -> result id.
    pub merges: Vec<(u32, u32, u32)>,
    rank: HashMap<(u32, u32), (u32, u32)>,
}

impl Tokenizer {
    fn base() -> (Vec<Vec<u8>>, HashMap<Vec<u8>, u32>) {
        let mut tokens: Vec<Vec<u8>> = (0..=255u8).map(|b| vec![b]).collect();
        tokens.push(EOS_STR.as_bytes().to_vec());
        let mut by_bytes = HashMap::new();
        for (i, t) in tokens.iter().enumerate().take(256) {
            by_bytes.insert(t.clone(), i as u32);
        }
        (tokens, by_bytes)
    }

    pub fn from_parts(tokens: Vec<Vec<u8>>, merges: Vec<(u32, u32, u32)>) -> Self {
        let mut rank = HashMap::new();
        for (r, &(a, b, c)) in merges.iter().enumerate() {
            rank.entry((a, b)).or_insert((r as u32, c));
        }
        Tokenizer { tokens, merges, rank }
    }

    pub fn vocab_size(&self) -> usize {
        self.tokens.len()
    }

    /// Train on `texts` until the vocabulary has `vocab_size` tokens.
    pub fn train(texts: &[&str], vocab_size: usize) -> Self {
        let mut counts: HashMap<&str, u64> = HashMap::new();
        for t in texts {
            for w in pretokenize(t) {
                *counts.entry(w).or_insert(0) += 1;
            }
        }
        let mut keys: Vec<(&str, u64)> = counts.into_iter().collect();
        keys.sort();
        let mut words: Vec<Vec<u32>> = keys.iter().map(|(w, _)| w.bytes().map(|b| b as u32).collect()).collect();
        let freq: Vec<i64> = keys.iter().map(|&(_, c)| c as i64).collect();

        let (mut tokens, mut by_bytes) = Self::base();
        let mut merges = Vec::new();
        let mut pc: HashMap<(u32, u32), i64> = HashMap::new();
        let mut where_: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
        for (wi, w) in words.iter().enumerate() {
            for p in w.windows(2) {
                *pc.entry((p[0], p[1])).or_insert(0) += freq[wi];
                where_.entry((p[0], p[1])).or_default().push(wi as u32);
            }
        }
        while tokens.len() < vocab_size {
            let mut best: Option<((u32, u32), i64)> = None;
            for (&p, &c) in &pc {
                if c <= 0 {
                    continue;
                }
                match best {
                    None => best = Some((p, c)),
                    Some((bp, bc)) => {
                        if c > bc || (c == bc && p < bp) {
                            best = Some((p, c));
                        }
                    }
                }
            }
            let Some(((a, b), c)) = best else { break };
            if c < 2 {
                break;
            }
            let mut nb = tokens[a as usize].clone();
            nb.extend_from_slice(&tokens[b as usize]);
            let new_id = match by_bytes.get(&nb) {
                Some(&id) => id,
                None => {
                    let id = tokens.len() as u32;
                    tokens.push(nb.clone());
                    by_bytes.insert(nb, id);
                    id
                }
            };
            merges.push((a, b, new_id));
            let mut idxs = where_.remove(&(a, b)).unwrap_or_default();
            idxs.sort_unstable();
            idxs.dedup();
            for wi in idxs {
                let wi = wi as usize;
                let w = &words[wi];
                if !w.windows(2).any(|p| p[0] == a && p[1] == b) {
                    continue;
                }
                let f = freq[wi];
                for p in w.windows(2) {
                    *pc.get_mut(&(p[0], p[1])).unwrap() -= f;
                }
                let mut nw = Vec::with_capacity(w.len());
                let mut i = 0;
                while i < w.len() {
                    if i + 1 < w.len() && w[i] == a && w[i + 1] == b {
                        nw.push(new_id);
                        i += 2;
                    } else {
                        nw.push(w[i]);
                        i += 1;
                    }
                }
                for p in nw.windows(2) {
                    *pc.entry((p[0], p[1])).or_insert(0) += f;
                    if p[0] == new_id || p[1] == new_id {
                        where_.entry((p[0], p[1])).or_default().push(wi as u32);
                    }
                }
                words[wi] = nw;
            }
            pc.remove(&(a, b));
        }
        Self::from_parts(tokens, merges)
    }

    /// Encode one pre-token (bytes) with ranked merges, exactly like a GGUF gpt2 reader.
    pub fn encode_word(&self, w: &[u8], out: &mut Vec<u32>) {
        let mut syms: Vec<u32> = w.iter().map(|&b| b as u32).collect();
        loop {
            let mut best: Option<(u32, usize, u32)> = None;
            for i in 0..syms.len().saturating_sub(1) {
                if let Some(&(r, c)) = self.rank.get(&(syms[i], syms[i + 1])) {
                    if best.is_none_or(|(br, _, _)| r < br) {
                        best = Some((r, i, c));
                    }
                }
            }
            match best {
                Some((_, i, c)) => {
                    syms[i] = c;
                    syms.remove(i + 1);
                }
                None => break,
            }
        }
        out.extend_from_slice(&syms);
    }

    /// Encode text (no special tokens are parsed; no BOS is added).
    pub fn encode(&self, text: &str) -> Vec<u32> {
        let mut out = Vec::new();
        for w in pretokenize(text) {
            self.encode_word(w.as_bytes(), &mut out);
        }
        out
    }

    /// Encode with a word cache (fast for large corpora).
    pub fn encode_cached(&self, text: &str, cache: &mut HashMap<String, Vec<u32>>, out: &mut Vec<u32>) {
        for w in pretokenize(text) {
            if let Some(ids) = cache.get(w) {
                out.extend_from_slice(ids);
            } else {
                let mut ids = Vec::new();
                self.encode_word(w.as_bytes(), &mut ids);
                out.extend_from_slice(&ids);
                cache.insert(w.to_string(), ids);
            }
        }
    }

    pub fn decode(&self, ids: &[u32]) -> String {
        let mut bytes = Vec::new();
        for &id in ids {
            if id == EOS_ID {
                continue;
            }
            if let Some(t) = self.tokens.get(id as usize) {
                bytes.extend_from_slice(t);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Token strings for GGUF (`tokenizer.ggml.tokens`).
    pub fn gguf_tokens(&self) -> Vec<String> {
        self.tokens
            .iter()
            .enumerate()
            .map(|(i, t)| if i as u32 == EOS_ID { EOS_STR.to_string() } else { bytes_to_token_string(t) })
            .collect()
    }

    /// Merge strings for GGUF (`tokenizer.ggml.merges`).
    pub fn gguf_merges(&self) -> Vec<String> {
        self.merges
            .iter()
            .map(|&(a, b, _)| format!("{} {}", bytes_to_token_string(&self.tokens[a as usize]), bytes_to_token_string(&self.tokens[b as usize])))
            .collect()
    }

    /// Rebuild from GGUF token and merge strings.
    pub fn from_gguf_strings(tokens: &[String], merges: &[String]) -> Result<Self, String> {
        let mut inv = HashMap::new();
        for b in 0..=255u8 {
            inv.insert(byte_to_unicode(b), b);
        }
        let mut toks = Vec::with_capacity(tokens.len());
        let mut by_str = HashMap::new();
        for (i, s) in tokens.iter().enumerate() {
            if i as u32 == EOS_ID {
                toks.push(s.as_bytes().to_vec());
            } else {
                let mut bs = Vec::new();
                for c in s.chars() {
                    bs.push(*inv.get(&c).ok_or_else(|| format!("token {i} has a non byte-level char"))?);
                }
                toks.push(bs);
                by_str.insert(s.clone(), i as u32);
            }
        }
        let mut ms = Vec::with_capacity(merges.len());
        for m in merges {
            let (a, b) = m.split_once(' ').ok_or("bad merge")?;
            let ia = *by_str.get(a).ok_or("merge left not in vocab")?;
            let ib = *by_str.get(b).ok_or("merge right not in vocab")?;
            let c = *by_str.get(&format!("{a}{b}")).ok_or("merge result not in vocab")?;
            ms.push((ia, ib, c));
        }
        Ok(Self::from_parts(toks, ms))
    }

    /// Serialize as a small text file (one token per line in hex, then merges).
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        let mut s = String::new();
        s.push_str(&format!("tokens {}\n", self.tokens.len()));
        for t in &self.tokens {
            for b in t {
                s.push_str(&format!("{b:02x}"));
            }
            s.push('\n');
        }
        s.push_str(&format!("merges {}\n", self.merges.len()));
        for (a, b, c) in &self.merges {
            s.push_str(&format!("{a} {b} {c}\n"));
        }
        std::fs::write(path, s)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let s = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let mut lines = s.lines();
        let nt: usize = lines.next().and_then(|l| l.strip_prefix("tokens ")).and_then(|v| v.parse().ok()).ok_or("bad header")?;
        let mut tokens = Vec::with_capacity(nt);
        for _ in 0..nt {
            let l = lines.next().ok_or("short")?;
            let bs: Result<Vec<u8>, _> = (0..l.len() / 2).map(|i| u8::from_str_radix(&l[2 * i..2 * i + 2], 16)).collect();
            tokens.push(bs.map_err(|e| e.to_string())?);
        }
        let nm: usize = lines.next().and_then(|l| l.strip_prefix("merges ")).and_then(|v| v.parse().ok()).ok_or("bad merges")?;
        let mut merges = Vec::with_capacity(nm);
        for _ in 0..nm {
            let v: Vec<u32> = lines.next().ok_or("short")?.split(' ').filter_map(|x| x.parse().ok()).collect();
            merges.push((v[0], v[1], v[2]));
        }
        Ok(Self::from_parts(tokens, merges))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_map_is_bijective_and_matches_gpt2() {
        let mut seen = std::collections::HashSet::new();
        for b in 0..=255u8 {
            assert!(seen.insert(byte_to_unicode(b)));
        }
        assert_eq!(byte_to_unicode(b' '), 'Ġ');
        assert_eq!(byte_to_unicode(b'\n'), 'Ċ');
        assert_eq!(byte_to_unicode(b'A'), 'A');
    }

    #[test]
    fn pretokenize_gpt2_rules() {
        assert_eq!(pretokenize("Hello world's  end\n\n  x1 23!!"), vec!["Hello", " world", "'s", " ", " end", "\n\n ", " x", "1", " 23", "!!"]);
        assert_eq!(pretokenize("a  "), vec!["a", "  "]);
        assert_eq!(pretokenize("fn main() {"), vec!["fn", " main", "()", " {"]);
    }

    #[test]
    fn train_encode_decode_roundtrip() {
        let text = "the cat sat on the mat. the cat ate the rat. SELECT * FROM t WHERE x = 1;\n".repeat(20);
        let tok = Tokenizer::train(&[&text], 300);
        assert!(tok.vocab_size() <= 300 && tok.vocab_size() > 257);
        let ids = tok.encode(&text);
        assert!(ids.len() < text.len() / 2);
        assert_eq!(tok.decode(&ids), text);
        let odd = "naïve ✓ 日本 \t\r\n x";
        assert_eq!(tok.decode(&tok.encode(odd)), odd);
        // GGUF string round trip gives the same encoder.
        let t2 = Tokenizer::from_gguf_strings(&tok.gguf_tokens(), &tok.gguf_merges()).unwrap();
        assert_eq!(t2.encode(&text), ids);
    }
}
