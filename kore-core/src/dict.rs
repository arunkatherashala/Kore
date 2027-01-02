//! Dictionary encoding of text columns (docs/TEXT_STORAGE.md).
//!
//! Shared by the CSV and Parquet readers: a text column of at least
//! `DICT_MIN_ROWS` rows whose distinct non-NULL values are at most
//! `dict_max_distinct(rows)` is stored as `ColumnData::StrDict` (u32 codes).

use crate::types::{ColumnData, DICT_NULL};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Columns shorter than this stay plain `Str` (dictionary encoding pays off on larger columns).
pub const DICT_MIN_ROWS: usize = 65_536;
/// Default largest share of distinct values, in percent of the rows, for a dictionary column.
pub const DICT_MAX_PERCENT: usize = 50;

/// Largest number of distinct values a dictionary column of `rows` rows may have under the default rule
/// (0 when the column is too short to be encoded).
pub fn dict_max_distinct(rows: usize) -> usize {
    dict_max_distinct_pct(rows, DICT_MAX_PERCENT)
}

/// `dict_max_distinct` with an explicit percentage (for measurements; 0 turns dictionaries off).
pub fn dict_max_distinct_pct(rows: usize, pct: usize) -> usize {
    if rows < DICT_MIN_ROWS {
        0
    } else {
        (rows as u128 * pct.min(100) as u128 / 100) as usize
    }
}

/// Word-at-a-time string hasher for the dictionary build (SipHash is the slow part of a large build).
#[derive(Default, Clone, Copy)]
pub struct StrHasher(u64);

impl Hasher for StrHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let h = self.0;
        (h ^ (h >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9) ^ (h >> 32)
    }
    // hash loop kept as written; `unknown_lints` because older Clippy does not have this lint
    #[allow(unknown_lints, clippy::chunks_exact_to_as_chunks)]
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut h = self.0 ^ (bytes.len() as u64).wrapping_mul(K);
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
            h = (h ^ w).wrapping_mul(K).rotate_left(31);
        }
        let mut last = 0u64;
        for (i, &b) in chunks.remainder().iter().enumerate() {
            last |= (b as u64) << (8 * i);
        }
        self.0 = (h ^ last).wrapping_mul(K).rotate_left(27);
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.0 = (self.0 ^ i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// Early stop of `dict_encode`: share of distinct values in the first `DICT_MIN_ROWS` rows (percent).
const PROBE_PERCENT: usize = 90;

pub type StrBuildHasher = BuildHasherDefault<StrHasher>;

/// Dictionary-encode `n` text values (`get(i)`, None = NULL). Returns None when there are more than
/// `max_distinct` distinct non-NULL values, when every value is NULL, or when `max_distinct` is 0.
/// Codes are given in first-seen order. To give up early on near-unique columns (ids, e-mails), the build
/// stops when the first `DICT_MIN_ROWS` rows of a longer column are more than `PROBE_PERCENT` distinct.
pub fn dict_encode<'a>(n: usize, max_distinct: usize, get: impl Fn(usize) -> Option<&'a str>) -> Option<ColumnData> {
    if max_distinct == 0 || n == 0 {
        return None;
    }
    let cap = max_distinct.min(DICT_NULL as usize);
    let probe = if n > DICT_MIN_ROWS { DICT_MIN_ROWS } else { usize::MAX };
    let probe_cap = DICT_MIN_ROWS * PROBE_PERCENT / 100;
    let mut index: HashMap<&'a str, u32, StrBuildHasher> = HashMap::default();
    let mut dict: Vec<String> = Vec::new();
    let mut codes: Vec<u32> = Vec::with_capacity(n);
    for i in 0..n {
        if i == probe && dict.len() > probe_cap {
            return None;
        }
        let Some(v) = get(i) else {
            codes.push(DICT_NULL);
            continue;
        };
        let code = match index.get(v) {
            Some(&c) => c,
            None => {
                if dict.len() >= cap {
                    return None;
                }
                let c = dict.len() as u32;
                index.insert(v, c);
                dict.push(v.to_string());
                c
            }
        };
        codes.push(code);
    }
    if dict.is_empty() {
        return None;
    }
    Some(ColumnData::StrDict { codes, dict })
}

/// A text function applied to a dictionary column: `f` runs once per dictionary entry, equal results share
/// one code, NULL stays NULL. Same values as applying `f` to every row.
pub fn dict_map_text(codes: &[u32], dict: &[String], f: impl Fn(&str) -> String) -> ColumnData {
    let mut index: HashMap<String, u32, StrBuildHasher> = HashMap::default();
    let mut nd: Vec<String> = Vec::new();
    let mut remap: Vec<u32> = Vec::with_capacity(dict.len());
    for s in dict {
        let t = f(s);
        let k = match index.get(t.as_str()) {
            Some(&k) => k,
            None => {
                let k = nd.len() as u32;
                index.insert(t.clone(), k);
                nd.push(t);
                k
            }
        };
        remap.push(k);
    }
    let codes = codes
        .iter()
        .map(|&c| if c == DICT_NULL { DICT_NULL } else { remap.get(c as usize).copied().unwrap_or(DICT_NULL) })
        .collect();
    ColumnData::StrDict { codes, dict: nd }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_and_encode() {
        assert_eq!(dict_max_distinct(1000), 0);
        assert_eq!(dict_max_distinct(100_000), 50_000);
        let vals: Vec<Option<String>> =
            (0..100_000).map(|i| if i % 13 == 0 { None } else { Some(format!("v{}", i % 5000)) }).collect();
        let d = dict_encode(vals.len(), dict_max_distinct(vals.len()), |i| vals[i].as_deref()).unwrap();
        let ColumnData::StrDict { codes, dict } = &d else { panic!() };
        assert_eq!(dict.len(), 5000);
        assert!(codes.iter().any(|&c| c == DICT_NULL));
        for i in 0..vals.len() {
            assert_eq!(d.get_str(i), vals[i].as_deref());
        }
        // near-unique: no dictionary
        let uniq: Vec<String> = (0..100_000).map(|i| format!("u{i}")).collect();
        assert!(dict_encode(uniq.len(), dict_max_distinct(uniq.len()), |i| Some(uniq[i].as_str())).is_none());
        // a text function over the dictionary: same values as per row, equal results share a code
        let ColumnData::StrDict { codes, dict } = &d else { unreachable!() };
        let m = dict_map_text(codes, dict, |s| s[..2].to_string());
        for i in 0..vals.len() {
            assert_eq!(m.get_str(i).map(|s| s.to_string()), vals[i].as_ref().map(|s| s[..2].to_string()));
        }
        assert!(matches!(&m, ColumnData::StrDict { dict, .. } if dict.len() == 10));
        // all NULL: no dictionary
        assert!(dict_encode(70_000, 35_000, |_| None).is_none());
    }
}
