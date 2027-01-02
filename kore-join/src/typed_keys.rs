//! Typed key joins over borrowed columns and row-id vectors (docs/JOIN_SPEED.md).
//!
//! The probe and build keys are read in place from their source columns through optional row-id vectors
//! (`None` = rows 0..n; `u32::MAX` in a row-id vector = no row, i.e. a NULL key), so a join chain never copies a
//! key column. Text keys are matched by their bytes: every build row gets a dense key slot (hashed once per row, or
//! once per dictionary value for a dictionary column), and a dictionary probe column looks its values up once per
//! dictionary entry instead of once per row. The pairs and their order are exactly those of
//! [`crate::join_text_row_ids`] / [`crate::HashJoin::join_row_ids`] on the gathered keys.

use kore_core::{ColumnData, JoinType, DICT_NULL};
use rayon::prelude::*;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

const NONE: u32 = u32::MAX;
const PCHUNK: usize = 32_768;

static NO_TYPED_KEYS: crate::switches::Switch = crate::switches::Switch::new(4);

/// Switch the typed key kernels off: callers use the gathered-key kernels (`join_text_row_ids`) again.
pub fn set_no_typed_keys(on: bool) {
    NO_TYPED_KEYS.store(on, Ordering::Relaxed);
}
/// Current value of `set_no_typed_keys` (evidence records).
pub fn no_typed_keys_on() -> bool {
    NO_TYPED_KEYS.load(Ordering::Relaxed)
}

/// The typed key kernels are on (not switched off by `set_no_typed_keys`).
pub fn typed_keys_on() -> bool {
    !NO_TYPED_KEYS.load(Ordering::Relaxed)
}

/// A text column read in place: plain text or dictionary codes (code width = the `StrDict` code type).
#[derive(Clone, Copy)]
pub enum TextView<'a> {
    Str(&'a [Option<String>]),
    Dict(&'a [u32], &'a [String]),
}

impl<'a> TextView<'a> {
    /// The text view of a Str / StrDict column, None for other types.
    pub fn of(c: &'a ColumnData) -> Option<Self> {
        match c {
            ColumnData::Str(v) => Some(TextView::Str(v)),
            ColumnData::StrDict { codes, dict } => Some(TextView::Dict(codes, dict)),
            _ => None,
        }
    }
    fn len(&self) -> usize {
        match self {
            TextView::Str(v) => v.len(),
            TextView::Dict(c, _) => c.len(),
        }
    }
}

/// Source row of output position `i` through an optional row-id vector.
#[inline(always)]
fn src_row(rows: Option<&[u32]>, i: usize) -> u32 {
    match rows {
        Some(r) => r[i],
        None => i as u32,
    }
}

type StrMap<'a> = HashMap<&'a str, u32, std::hash::BuildHasherDefault<crate::hash_join::StrHasherPub>>;

/// Concatenate per-chunk pair lists in chunk order (parallel copy for long outputs).
fn concat(parts: Vec<(Vec<u32>, Vec<u32>)>) -> (Vec<u32>, Vec<u32>) {
    let total: usize = parts.iter().map(|p| p.0.len()).sum();
    let mut a: Vec<u32> = Vec::with_capacity(total);
    let mut b: Vec<u32> = Vec::with_capacity(total);
    if total < crate::hash_join::PAR_GATHER_MIN || crate::serial_join() {
        for (x, y) in &parts {
            a.extend_from_slice(x);
            b.extend_from_slice(y);
        }
        return (a, b);
    }
    let mut offs = Vec::with_capacity(parts.len());
    let mut acc = 0usize;
    for p in &parts {
        offs.push(acc);
        acc += p.0.len();
    }
    {
        let sa = &mut a.spare_capacity_mut()[..total];
        let sb = &mut b.spare_capacity_mut()[..total];
        // split the spare capacity into the parts' disjoint ranges
        let mut ra: Vec<&mut [std::mem::MaybeUninit<u32>]> = Vec::with_capacity(parts.len());
        let mut rb: Vec<&mut [std::mem::MaybeUninit<u32>]> = Vec::with_capacity(parts.len());
        let (mut ta, mut tb) = (sa, sb);
        for p in &parts {
            let (ha, rest_a) = ta.split_at_mut(p.0.len());
            let (hb, rest_b) = tb.split_at_mut(p.1.len());
            ra.push(ha);
            rb.push(hb);
            ta = rest_a;
            tb = rest_b;
        }
        ra.into_par_iter().zip(rb).zip(parts.par_iter()).for_each(|((da, db), (x, y))| {
            for (d, &v) in da.iter_mut().zip(x) {
                d.write(v);
            }
            for (d, &v) in db.iter_mut().zip(y) {
                d.write(v);
            }
        });
    }
    // SAFETY: the parts cover 0..total exactly once
    unsafe {
        a.set_len(total);
        b.set_len(total);
    }
    (a, b)
}

/// Build side of a text join: every build row's key slot (NONE = NULL key), the slot map, and per-slot chains.
struct TextBuild<'a> {
    map: StrMap<'a>,
    head: Vec<u32>,
    next: Vec<u32>,
}

impl<'a> TextBuild<'a> {
    fn new(build: TextView<'a>, brows: Option<&[u32]>) -> Self {
        let n = brows.map_or(build.len(), |r| r.len());
        let mut map: StrMap<'a> = StrMap::with_capacity_and_hasher(n.min(1 << 20), Default::default());
        let mut slot_of_row: Vec<u32> = vec![NONE; n];
        match build {
            TextView::Str(v) => {
                for i in 0..n {
                    let r = src_row(brows, i);
                    if r == NONE {
                        continue;
                    }
                    if let Some(s) = v[r as usize].as_deref() {
                        let k = map.len() as u32;
                        slot_of_row[i] = *map.entry(s).or_insert(k);
                    }
                }
            }
            TextView::Dict(codes, dict) => {
                // one hash per dictionary entry (equal strings under two codes share a slot)
                let mut slot_of_code: Vec<u32> = Vec::with_capacity(dict.len());
                for s in dict {
                    let k = map.len() as u32;
                    slot_of_code.push(*map.entry(s.as_str()).or_insert(k));
                }
                for i in 0..n {
                    let r = src_row(brows, i);
                    if r == NONE {
                        continue;
                    }
                    let c = codes[r as usize];
                    if c != DICT_NULL {
                        if let Some(&s) = slot_of_code.get(c as usize) {
                            slot_of_row[i] = s;
                        }
                    }
                }
            }
        }
        let mut head = vec![NONE; map.len()];
        let mut next = vec![NONE; n];
        for i in (0..n).rev() {
            let s = slot_of_row[i];
            if s != NONE {
                next[i] = head[s as usize];
                head[s as usize] = i as u32;
            }
        }
        TextBuild { map, head, next }
    }
}

/// Row-id pairs (probe position, build position) of a join on text keys, u32::MAX = no row. Equal to
/// `join_text_row_ids(lk, rk, join_type)` where `lk[i]` is the probe value at `prows[i]` and `rk[j]` the build value
/// at `brows[j]` (a row id of u32::MAX reads as NULL). Lengths must be below u32::MAX.
pub fn join_text_ids(
    probe: TextView<'_>,
    prows: Option<&[u32]>,
    build: TextView<'_>,
    brows: Option<&[u32]>,
    join_type: JoinType,
) -> (Vec<u32>, Vec<u32>) {
    let tb = TextBuild::new(build, brows);
    let n_build = brows.map_or(build.len(), |r| r.len());
    let n = prows.map_or(probe.len(), |r| r.len());
    let keep_unmatched = matches!(join_type, JoinType::Left | JoinType::Full);
    // a dictionary probe column: chain head per code, looked up once per dictionary entry
    let code_head: Option<Vec<u32>> = match probe {
        TextView::Dict(_, dict) => {
            Some(dict.iter().map(|s| tb.map.get(s.as_str()).map_or(NONE, |&k| tb.head[k as usize])).collect())
        }
        TextView::Str(_) => None,
    };
    let first = |p: usize| -> u32 {
        let r = src_row(prows, p);
        if r == NONE {
            return NONE;
        }
        match probe {
            TextView::Dict(codes, _) => {
                let c = codes[r as usize];
                if c == DICT_NULL {
                    NONE
                } else {
                    code_head.as_ref().unwrap().get(c as usize).copied().unwrap_or(NONE)
                }
            }
            TextView::Str(v) => match v[r as usize].as_deref() {
                Some(s) => tb.map.get(s).map_or(NONE, |&k| tb.head[k as usize]),
                None => NONE,
            },
        }
    };
    let run = |c: usize| -> (Vec<u32>, Vec<u32>) {
        let (lo, hi) = (c * PCHUNK, ((c + 1) * PCHUNK).min(n));
        let mut li: Vec<u32> = Vec::with_capacity(hi - lo);
        let mut ri: Vec<u32> = Vec::with_capacity(hi - lo);
        for p in lo..hi {
            let mut e = first(p);
            if e == NONE {
                if keep_unmatched {
                    li.push(p as u32);
                    ri.push(NONE);
                }
                continue;
            }
            while e != NONE {
                li.push(p as u32);
                ri.push(e);
                e = tb.next[e as usize];
            }
        }
        (li, ri)
    };
    let nch = n.div_ceil(PCHUNK);
    let parts: Vec<(Vec<u32>, Vec<u32>)> = if crate::serial_join() || nch <= 1 {
        (0..nch).map(run).collect()
    } else {
        (0..nch).into_par_iter().map(run).collect()
    };
    let (mut lidx, mut ridx) = concat(parts);
    if matches!(join_type, JoinType::Right | JoinType::Full) {
        let mut matched = vec![false; n_build];
        for &r in &ridx {
            if r != NONE {
                matched[r as usize] = true;
            }
        }
        for (r, m) in matched.iter().enumerate() {
            if !m {
                lidx.push(NONE);
                ridx.push(r as u32);
            }
        }
    }
    (lidx, ridx)
}

/// `join_text_row_ids(text_keys(l), text_keys(r) at rrows, jt)` read in place; None when either column is not text,
/// the text join or the typed kernels are switched off, or a side is too long for 32-bit row ids (the caller then
/// runs its gathered-key code).
pub fn join_text_cols(
    l: &ColumnData,
    r: &ColumnData,
    rrows: Option<&[u32]>,
    jt: JoinType,
) -> Option<(Vec<u32>, Vec<u32>)> {
    if !typed_keys_on() || !crate::text_join_on() || l.len() >= NONE as usize || r.len() >= NONE as usize {
        return None;
    }
    let (lt, rt) = (TextView::of(l)?, TextView::of(r)?);
    Some(join_text_ids(lt, None, rt, rrows, jt))
}

/// BIGINT keys of `v` at `rows` (u32::MAX = NULL); borrowed when `rows` is None.
pub fn int_keys_at<'a>(v: &'a [Option<i64>], rows: Option<&[u32]>) -> std::borrow::Cow<'a, [Option<i64>]> {
    match rows {
        None => std::borrow::Cow::Borrowed(v),
        Some(r) => {
            let f = |&i: &u32| if i == NONE { None } else { v[i as usize] };
            std::borrow::Cow::Owned(if r.len() >= crate::hash_join::PAR_GATHER_MIN && !crate::serial_join() {
                r.par_iter().map(f).collect()
            } else {
                r.iter().map(f).collect()
            })
        }
    }
}

/// Compose row ids: `out[i] = base[idx[i]]` (base None = identity; u32::MAX stays u32::MAX).
pub fn compose_rows(base: Option<&[u32]>, idx: &[u32]) -> Vec<u32> {
    let f = |&i: &u32| {
        if i == NONE {
            NONE
        } else {
            match base {
                Some(b) => b[i as usize],
                None => i,
            }
        }
    };
    if idx.len() >= crate::hash_join::PAR_GATHER_MIN && !crate::serial_join() {
        idx.par_iter().map(f).collect()
    } else {
        idx.iter().map(f).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    fn gathered<'a>(v: TextView<'a>, rows: Option<&[u32]>) -> Vec<Option<&'a str>> {
        let n = rows.map_or(v.len(), |r| r.len());
        (0..n)
            .map(|i| {
                let r = src_row(rows, i);
                if r == NONE {
                    return None;
                }
                match v {
                    TextView::Str(s) => s[r as usize].as_deref(),
                    TextView::Dict(c, d) => {
                        let c = c[r as usize];
                        if c == DICT_NULL {
                            None
                        } else {
                            Some(d[c as usize].as_str())
                        }
                    }
                }
            })
            .collect()
    }

    #[test]
    fn typed_text_join_equals_gathered_kernel() {
        let mut g = Lcg(7);
        for &(np, nb, card) in
            &[(0usize, 5usize, 3u64), (10, 0, 3), (1000, 50, 20), (100_000, 3000, 2500), (70_000, 40, 30)]
        {
            let words: Vec<String> = (0..card).map(|i| format!("w{i}")).collect();
            let mk = |g: &mut Lcg, n: usize| -> Vec<Option<String>> {
                (0..n)
                    .map(|_| {
                        let x = g.next() % (card + 2);
                        if x >= card {
                            None
                        } else {
                            Some(words[x as usize].clone())
                        }
                    })
                    .collect()
            };
            let ps = mk(&mut g, np);
            let bs = mk(&mut g, nb);
            // dictionary forms (with a duplicated entry, so two codes carry the same text)
            let mut dict = words.clone();
            dict.push("w1".into());
            let to_codes = |v: &[Option<String>], g: &mut Lcg| -> Vec<u32> {
                v.iter()
                    .map(|s| match s {
                        None => DICT_NULL,
                        Some(s) => {
                            if s == "w1" && g.next() % 2 == 0 {
                                (dict.len() - 1) as u32
                            } else {
                                words.iter().position(|w| w == s).unwrap() as u32
                            }
                        }
                    })
                    .collect()
            };
            let pc = to_codes(&ps, &mut g);
            let bc = to_codes(&bs, &mut g);
            let prow: Vec<u32> = (0..np)
                .map(|_| {
                    let x = g.next() % (np as u64 + 1);
                    if x as usize == np {
                        NONE
                    } else {
                        x as u32
                    }
                })
                .collect();
            for jt in [JoinType::Inner, JoinType::Left, JoinType::Right, JoinType::Full] {
                for p in [TextView::Str(&ps), TextView::Dict(&pc, &dict)] {
                    for b in [TextView::Str(&bs), TextView::Dict(&bc, &dict)] {
                        for pr in [None, Some(&prow[..])] {
                            let want = crate::join_text_row_ids(&gathered(p, pr), &gathered(b, None), jt);
                            assert_eq!(join_text_ids(p, pr, b, None, jt), want, "np={np} nb={nb} {jt:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn compose_and_int_keys() {
        let v = vec![Some(5), None, Some(7)];
        assert_eq!(&*int_keys_at(&v, Some(&[2, NONE, 0])), &[Some(7), None, Some(5)]);
        assert_eq!(compose_rows(Some(&[4, 5, 6]), &[2, NONE, 0]), vec![6, NONE, 4]);
        assert_eq!(compose_rows(None, &[2, NONE]), vec![2, NONE]);
    }
}
