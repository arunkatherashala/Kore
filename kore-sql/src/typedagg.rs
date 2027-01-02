//! Typed grouping for the general path (docs/AGG_SPEED.md).
//!
//! The general aggregation used to turn every aggregate argument into one `Value` per row and every group into a
//! list of row numbers, then fold the Values group by group. Here, when every grouping key is a column (an input
//! column or an expression key computed as a column) and every aggregate is COUNT / COUNT(DISTINCT) / SUM / AVG /
//! MIN / MAX over a typed column, group ids are hashed from the typed column data and the aggregates are kept in
//! arrays indexed by group id. One pass over the rows in input order: every group sees its rows in the same order
//! as before, so sums are added in the same order and the results are bit-identical to the old path (the old
//! path's `0.0 + partial` merge step is reproduced where it ran).
//!
//! Anything else returns None and the old path runs. Dictionary codes are read as `u32` like the rest of the crate;
//! the NULL code is `u32::MAX`.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;

use kore_core::ColumnData;
use rayon::prelude::*;

use crate::ast::Expr;
use crate::executor::ExprVal;

type V = ExprVal;

/// Hasher that reads eight bytes per step (strings) and mixes integers in one multiply.
#[derive(Default, Clone, Copy)]
pub(crate) struct WordHasher(u64);

impl std::hash::Hasher for WordHasher {
    fn finish(&self) -> u64 {
        let h = self.0;
        (h ^ (h >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9) ^ (h >> 32)
    }
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            self.write_u64(u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]));
        }
        let rem = chunks.remainder();
        let mut w = 0u64;
        for (i, &b) in rem.iter().enumerate() {
            w |= (b as u64) << (8 * i);
        }
        self.write_u64(w ^ ((rem.len() as u64) << 59));
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64);
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

type Map<K> = HashMap<K, u32, BuildHasherDefault<WordHasher>>;

/// Grouping equality of `aggs::key_of` for one value: NULLs equal, integral floats equal the integer, one NaN.
#[derive(Hash, PartialEq, Eq, Clone, Copy)]
enum K<'a> {
    Null,
    I(i64),
    F(u64),
    Nan,
    S(&'a str),
    B(bool),
}

#[inline]
fn fkey<'a>(f: f64) -> K<'a> {
    if f.is_nan() {
        K::Nan
    } else if f.fract() == 0.0 && f.abs() < 9.0e15 {
        K::I(f as i64)
    } else {
        K::F(f.to_bits())
    }
}

/// Dense codes in order of first appearance (equal codes = equal `aggs::key_of`), and the number of codes.
/// A dictionary column is looked up once per dictionary entry (entries may repeat a string: by text).
pub(crate) fn codes(d: &ColumnData) -> (Vec<u32>, usize) {
    let mut map: Map<K<'_>> = Map::with_capacity_and_hasher(d.len().min(1 << 20), BuildHasherDefault::default());
    macro_rules! code {
        ($k:expr) => {{
            let k = $k;
            let next = map.len() as u32;
            *map.entry(k).or_insert(next)
        }};
    }
    let out: Vec<u32> = match d {
        ColumnData::Int64(v) => v.iter().map(|x| code!(x.map_or(K::Null, K::I))).collect(),
        ColumnData::Float64(v) => v.iter().map(|x| code!(x.map_or(K::Null, fkey))).collect(),
        ColumnData::Bool(v) => v.iter().map(|x| code!(x.map_or(K::Null, K::B))).collect(),
        ColumnData::Str(v) => v.iter().map(|x| code!(x.as_deref().map_or(K::Null, K::S))).collect(),
        ColumnData::StrDict { codes: cs, dict } => {
            let mut per: Vec<u32> = vec![u32::MAX; dict.len()];
            cs.iter()
                .map(|&c| {
                    let i = c as usize;
                    if c == u32::MAX || i >= dict.len() {
                        return code!(K::Null);
                    }
                    if per[i] == u32::MAX {
                        per[i] = code!(K::S(dict[i].as_str()));
                    }
                    per[i]
                })
                .collect()
        }
    };
    let cnt = map.len();
    (out, cnt)
}

/// Group id of every row (order of first appearance of the key tuple) and the group count.
pub(crate) fn group_ids(keys: &[&ColumnData], n: usize) -> (Vec<u32>, usize) {
    let per: Vec<(Vec<u32>, usize)> = if n >= 50_000 && keys.len() > 1 {
        keys.par_iter().map(|d| codes(d)).collect()
    } else {
        keys.iter().map(|d| codes(d)).collect()
    };
    let mut it = per.into_iter();
    let Some((mut ids, mut cnt)) = it.next() else { return (vec![0; n], usize::from(n > 0)) };
    for (c, ccnt) in it {
        // pairs (current id, next column's code) -> new id, by first appearance
        let space = cnt as u128 * ccnt as u128;
        if space <= (1 << 22) && space <= 4 * n as u128 + 1024 {
            let mut slot: Vec<u32> = vec![u32::MAX; space as usize];
            let mut next = 0u32;
            for (i, id) in ids.iter_mut().enumerate() {
                let s = &mut slot[*id as usize * ccnt + c[i] as usize];
                if *s == u32::MAX {
                    *s = next;
                    next += 1;
                }
                *id = *s;
            }
            cnt = next as usize;
        } else {
            let mut map: Map<u64> = Map::default();
            for (i, id) in ids.iter_mut().enumerate() {
                let next = map.len() as u32;
                *id = *map.entry(((*id as u64) << 32) | c[i] as u64).or_insert(next);
            }
            cnt = map.len();
        }
    }
    (ids, cnt)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Kind {
    Count,
    CountDistinct,
    Sum,
    Avg,
    Min,
    Max,
}

/// One aggregate over a typed column (`None` = `COUNT(*)`).
pub(crate) struct TAgg<'a> {
    pub kind: Kind,
    pub col: Option<&'a ColumnData>,
}

/// The kind of an aggregate call this path covers (no FILTER, one argument; `COUNT(*)` has `star`).
/// Returns (kind, argument, star).
pub(crate) fn kind_of(e: &Expr) -> Option<(Kind, Option<Expr>)> {
    let (name, args, distinct, filter) = crate::aggs::agg_parts(e)?;
    if filter.is_some() || args.len() != 1 {
        return None;
    }
    let star = matches!(&args[0], Expr::Star) || matches!(&args[0], Expr::Col(c) if c == "*");
    let kind = match (name.as_str(), distinct) {
        ("COUNT", false) => Kind::Count,
        ("COUNT", true) => Kind::CountDistinct,
        ("SUM", false) => Kind::Sum,
        ("AVG", false) => Kind::Avg,
        // DISTINCT does not change a minimum or maximum
        ("MIN", _) => Kind::Min,
        ("MAX", _) => Kind::Max,
        _ => return None,
    };
    if star {
        return if kind == Kind::Count { Some((kind, None)) } else { None };
    }
    Some((kind, Some(args[0].clone())))
}

/// Does this path cover `kind` over a column of this type?
pub(crate) fn covers(kind: Kind, col: Option<&ColumnData>) -> bool {
    match (kind, col) {
        (Kind::Count, _) => true,
        (Kind::CountDistinct, Some(_)) => true,
        (Kind::Sum | Kind::Avg | Kind::Min | Kind::Max, Some(ColumnData::Int64(_) | ColumnData::Float64(_))) => true,
        // text MIN / MAX: same comparison as `aggs::total_cmp` of two strings (decimal-shaped text as numbers, else `scalar::cmp_str`)
        (Kind::Min | Kind::Max, Some(ColumnData::Str(_) | ColumnData::StrDict { .. })) => true,
        _ => false,
    }
}

/// `std::iter::Sum` of no floats: the start value of `xs.iter().sum()` in the old path.
fn sum_zero() -> f64 {
    std::iter::empty::<f64>().sum()
}

/// Aggregate values per group (`gid[row]` < `ng`), groups in id order. `merged`: the old path combined one partial per
/// group with `0.0 + partial` (rollup.rs `merge`); reproduced so the results are bit-identical.
pub(crate) fn aggregate(
    aggs: &[TAgg],
    gid: &[u32],
    ng: usize,
    merged: bool,
) -> Result<Vec<Vec<V>>, kore_core::KoreError> {
    let job = |a: &TAgg| -> Result<Vec<V>, kore_core::KoreError> { one(a, gid, ng, merged) };
    if gid.len() >= 100_000 && aggs.len() > 1 {
        aggs.par_iter().map(job).collect()
    } else {
        aggs.iter().map(job).collect()
    }
}

fn one(a: &TAgg, gid: &[u32], ng: usize, merged: bool) -> Result<Vec<V>, kore_core::KoreError> {
    let n = gid.len();
    let null_at = |d: &ColumnData, r: usize| -> bool {
        match d {
            ColumnData::Int64(v) => v[r].is_none(),
            ColumnData::Float64(v) => v[r].is_none(),
            ColumnData::Bool(v) => v[r].is_none(),
            ColumnData::Str(v) => v[r].is_none(),
            ColumnData::StrDict { codes, dict } => codes[r] == u32::MAX || codes[r] as usize >= dict.len(),
        }
    };
    Ok(match a.kind {
        Kind::Count => {
            let mut c = vec![0i64; ng];
            match a.col {
                None => {
                    for &g in gid {
                        c[g as usize] += 1;
                    }
                }
                Some(d) => {
                    for r in 0..n {
                        if !null_at(d, r) {
                            c[gid[r] as usize] += 1;
                        }
                    }
                }
            }
            c.into_iter().map(V::Int).collect()
        }
        Kind::CountDistinct => {
            let d = a.col.expect("COUNT(DISTINCT) has an argument");
            // value codes with the equality of `aggs::row_key` on one value; NULL never counts
            let (vc, cnt) = codes(d);
            if ng == 1 {
                // one group: the distinct values are the codes, less the NULL code if there is one
                let has_null = (0..n).any(|r| null_at(d, r));
                return Ok(vec![V::Int((cnt - usize::from(has_null)) as i64)]);
            }
            let mut seen: HashSet<u64, BuildHasherDefault<WordHasher>> =
                HashSet::with_capacity_and_hasher(n.min(1 << 20), BuildHasherDefault::default());
            let mut c = vec![0i64; ng];
            for r in 0..n {
                if null_at(d, r) {
                    continue;
                }
                if seen.insert(((gid[r] as u64) << 32) | vc[r] as u64) {
                    c[gid[r] as usize] += 1;
                }
            }
            c.into_iter().map(V::Int).collect()
        }
        Kind::Sum => match a.col {
            Some(ColumnData::Int64(v)) => {
                let mut s = vec![0i128; ng];
                let mut any = vec![false; ng];
                for r in 0..n {
                    if let Some(x) = v[r] {
                        let g = gid[r] as usize;
                        s[g] += x as i128;
                        any[g] = true;
                    }
                }
                let mut out = Vec::with_capacity(ng);
                for (x, a) in s.into_iter().zip(any) {
                    if !a {
                        out.push(V::Null);
                    } else {
                        out.push(V::Int(i64::try_from(x).map_err(|_| {
                            kore_core::KoreError::InvalidArgument(format!(
                                "SUM overflow: integer sum {x} exceeds BIGINT range"
                            ))
                        })?));
                    }
                }
                out
            }
            Some(ColumnData::Float64(v)) => {
                let z = sum_zero();
                let mut s = vec![z; ng];
                let mut any = vec![false; ng];
                for r in 0..n {
                    if let Some(x) = v[r] {
                        let g = gid[r] as usize;
                        s[g] += x;
                        any[g] = true;
                    }
                }
                s.into_iter()
                    .zip(any)
                    .map(|(x, a)| {
                        if !a {
                            V::Null
                        } else if merged {
                            V::Float(0.0 + x)
                        } else {
                            V::Float(x)
                        }
                    })
                    .collect()
            }
            _ => unreachable!("covers() checked the type"),
        },
        Kind::Avg => {
            // old path: rollup `avg_part` starts at 0.0 and the merge adds the partial to 0.0; `aggregate` sums with Sum
            let z = if merged { 0.0 } else { sum_zero() };
            let mut s = vec![z; ng];
            let mut c = vec![0i64; ng];
            match a.col {
                // exact integer totals, rounded once
                Some(ColumnData::Int64(v)) => {
                    let mut t = vec![0i128; ng];
                    for r in 0..n {
                        if let Some(x) = v[r] {
                            let g = gid[r] as usize;
                            t[g] += x as i128;
                            c[g] += 1;
                        }
                    }
                    for (s, t) in s.iter_mut().zip(t) {
                        *s = t as f64;
                    }
                }
                Some(ColumnData::Float64(v)) => {
                    for r in 0..n {
                        if let Some(x) = v[r] {
                            let g = gid[r] as usize;
                            s[g] += x;
                            c[g] += 1;
                        }
                    }
                }
                _ => unreachable!("covers() checked the type"),
            }
            s.into_iter()
                .zip(c)
                .map(|(x, k)| {
                    if k == 0 {
                        V::Null
                    } else if merged {
                        V::Float((0.0 + x) / k as f64)
                    } else {
                        V::Float(x / k as f64)
                    }
                })
                .collect()
        }
        Kind::Min | Kind::Max => {
            let min = a.kind == Kind::Min;
            match a.col {
                Some(ColumnData::Int64(v)) => {
                    let mut b: Vec<Option<i64>> = vec![None; ng];
                    for r in 0..n {
                        let Some(x) = v[r] else { continue };
                        let g = &mut b[gid[r] as usize];
                        *g = Some(match *g {
                            None => x,
                            Some(y) => {
                                if (min && x < y) || (!min && x > y) {
                                    x
                                } else {
                                    y
                                }
                            }
                        });
                    }
                    b.into_iter().map(|x| x.map_or(V::Null, V::Int)).collect()
                }
                Some(ColumnData::Float64(v)) => {
                    // as `aggs::total_cmp` of two floats (`scalar::f64_cmp`); the first of equal values stays
                    let mut b: Vec<Option<f64>> = vec![None; ng];
                    for r in 0..n {
                        let Some(x) = v[r] else { continue };
                        let g = &mut b[gid[r] as usize];
                        *g = Some(match *g {
                            None => x,
                            Some(y) => {
                                let o = crate::scalar::f64_cmp(x, y);
                                if (min && o.is_lt()) || (!min && o.is_gt()) {
                                    x
                                } else {
                                    y
                                }
                            }
                        });
                    }
                    b.into_iter().map(|x| x.map_or(V::Null, V::Float)).collect()
                }
                Some(ColumnData::Str(v)) => {
                    // the first of values that compare equal stays (`cmp_str` treats a date and its midnight as equal)
                    let mut b: Vec<Option<&str>> = vec![None; ng];
                    for r in 0..n {
                        let Some(x) = v[r].as_deref() else { continue };
                        let g = &mut b[gid[r] as usize];
                        *g = Some(match *g {
                            None => x,
                            Some(y) => {
                                if better(
                                    min,
                                    crate::scalar::cmp_decimal_text(x, y)
                                        .unwrap_or_else(|| crate::scalar::cmp_str(x, y)),
                                ) {
                                    x
                                } else {
                                    y
                                }
                            }
                        });
                    }
                    b.into_iter().map(|x| x.map_or(V::Null, |s| V::Str(s.to_string()))).collect()
                }
                Some(ColumnData::StrDict { codes, dict }) => {
                    // compare dictionary entries; one code compares equal to itself without looking at the text
                    let mut b: Vec<u32> = vec![u32::MAX; ng];
                    for r in 0..n {
                        let c = codes[r];
                        if c as usize >= dict.len() {
                            continue;
                        }
                        let g = &mut b[gid[r] as usize];
                        if *g == u32::MAX
                            || (*g != c
                                && better(
                                    min,
                                    crate::scalar::cmp_decimal_text(&dict[c as usize], &dict[*g as usize])
                                        .unwrap_or_else(|| {
                                            crate::scalar::cmp_str(&dict[c as usize], &dict[*g as usize])
                                        }),
                                ))
                        {
                            *g = c;
                        }
                    }
                    b.into_iter()
                        .map(|c| if c == u32::MAX { V::Null } else { V::Str(dict[c as usize].clone()) })
                        .collect()
                }
                _ => unreachable!("covers() checked the type"),
            }
        }
    })
}

/// Does a value that compares `o` to the current best replace it (strictly smaller for MIN, larger for MAX)?
#[inline]
fn better(min: bool, o: std::cmp::Ordering) -> bool {
    (min && o.is_lt()) || (!min && o.is_gt())
}

/// First row of every group (groups in id order = order of first appearance).
pub(crate) fn first_rows(gid: &[u32], ng: usize) -> Vec<usize> {
    let mut f = vec![usize::MAX; ng];
    for (r, &g) in gid.iter().enumerate() {
        if f[g as usize] == usize::MAX {
            f[g as usize] = r;
        }
    }
    f
}
