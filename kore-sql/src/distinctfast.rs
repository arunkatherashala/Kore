//! Borrowed DISTINCT / COUNT(DISTINCT) / text MIN-MAX over a single table.
//!
//! The ordinary path clones every needed column out of the catalog first (a 1M-row text column is
//! 1M String allocations) and the general aggregate tail then clones the values again into
//! `ExprVal`s. For these shapes nothing needs copying: distinct counting hashes the borrowed
//! strings in parallel and sorts the hashes, MIN/MAX reduce over borrowed `&str`, and
//! SELECT DISTINCT gathers only the first-occurrence rows. Anything outside the supported
//! shapes returns None and the ordinary path runs.

use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use rayon::prelude::*;
use kore_core::{Column, ColumnData, DataBlock};
use crate::ast::*;
use crate::executor::{find_col, float_key, FxHasher};

const MIN_ROWS: usize = 4096;

/// 64-bit hash of a byte string, eight bytes per step (same mixer as executor::fnv64).
#[inline]
fn hash_str(s: &str) -> u64 {
    const M: u64 = 0x9E37_79B9_7F4A_7C15;
    let bytes = s.as_bytes();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64).wrapping_mul(M);
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = (h ^ w).wrapping_mul(M).rotate_left(29);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut w = 0u64;
        for (i, &b) in rem.iter().enumerate() { w |= (b as u64) << (8 * i); }
        h = (h ^ w).wrapping_mul(M).rotate_left(29);
    }
    h ^= h >> 32;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 29)
}

/// Hash of one non-NULL cell; None for NULL. Integer / float / bool / dictionary-code hashes are
/// exact value identities; text is reduced to 64 bits (the same equality the general GROUP BY
/// and the old COUNT(DISTINCT) already used).
#[inline]
fn cell_hash(data: &ColumnData, r: usize) -> Option<u64> {
    match data {
        ColumnData::Int64(v) => v[r].map(|x| x as u64),
        ColumnData::Float64(v) => v[r].map(float_key),
        ColumnData::Bool(v) => v[r].map(|b| b as u64),
        ColumnData::Str(v) => v[r].as_deref().map(hash_str),
        ColumnData::StrDict { codes, .. } => if codes[r] == u32::MAX { None } else { Some(codes[r] as u64) },
    }
}

fn is_star(e: &Expr) -> bool {
    matches!(e, Expr::Star) || matches!(e, Expr::Col(c) if c == "*")
}

fn is_textual(data: &ColumnData) -> bool {
    matches!(data, ColumnData::Str(_) | ColumnData::StrDict { .. } | ColumnData::Bool(_))
}

/// Plain column reference -> (written name, bare name, column).
fn plain_col<'a>(e: &Expr, src: &'a DataBlock, alias: &str) -> Option<(String, &'a Column)> {
    let (written, bare) = match e {
        Expr::Col(c) => (c.clone(), c.clone()),
        Expr::QualCol(t, c) => {
            if !t.eq_ignore_ascii_case(alias) { return None; }
            (format!("{t}.{c}"), c.clone())
        }
        _ => return None,
    };
    let col = find_col(src, &bare)?;
    Some((written, col))
}

fn count_distinct(col: &Column) -> i64 {
    // integer columns: a small value range is a bitset (parallel chunks, OR-merged);
    // a wide range is per-chunk hash sets merged once. Sorting 1M hashes for 100
    // distinct ints was the 80ms-vs-DuckDB-3.5ms hole in the full comparison.
    if let ColumnData::Int64(v) = &col.data {
        let (lo, hi) = v.par_iter().filter_map(|x| *x)
            .fold(|| (i64::MAX, i64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)))
            .reduce(|| (i64::MAX, i64::MIN), |(a, b), (c, d)| (a.min(c), b.max(d)));
        if lo > hi { return 0; }
        let range = (hi as i128 - lo as i128 + 1) as u128;
        if range <= (1 << 22) {
            let words = (range as usize).div_ceil(64);
            let bits: Vec<u64> = v.par_chunks(1 << 16).fold(|| vec![0u64; words], |mut acc, ch| {
                for x in ch.iter().flatten() {
                    let i = (*x as i128 - lo as i128) as usize;
                    acc[i >> 6] |= 1u64 << (i & 63);
                }
                acc
            }).reduce(|| vec![0u64; words], |mut a, b| {
                for (x, y) in a.iter_mut().zip(&b) { *x |= *y; }
                a
            });
            return bits.iter().map(|w| w.count_ones() as i64).sum();
        }
        let sets: Vec<std::collections::HashSet<i64, BuildHasherDefault<FxHasher>>> =
            v.par_chunks(1 << 16).map(|ch| ch.iter().flatten().copied().collect()).collect();
        let mut all: std::collections::HashSet<i64, BuildHasherDefault<FxHasher>> = Default::default();
        for s in sets { all.extend(s); }
        return all.len() as i64;
    }
    if let ColumnData::StrDict { codes, dict } = &col.data {
        let mut present = vec![false; dict.len()];
        for &c in codes { if c != u32::MAX { if let Some(p) = present.get_mut(c as usize) { *p = true; } } }
        return present.iter().filter(|&&p| p).count() as i64;
    }
    let n = col.data.len();
    let mut hashes: Vec<u64> = Vec::with_capacity(n);
    // parallel hash into per-chunk vectors, then one parallel sort; equal hashes are one value
    let chunks: Vec<Vec<u64>> = (0..n).into_par_iter().fold(Vec::new, |mut acc: Vec<u64>, r| {
        if let Some(h) = cell_hash(&col.data, r) { acc.push(h); }
        acc
    }).collect();
    for c in chunks { hashes.extend(c); }
    hashes.par_sort_unstable();
    hashes.dedup();
    hashes.len() as i64
}

fn min_max(col: &Column, is_min: bool) -> Option<ColumnData> {
    match &col.data {
        ColumnData::Str(v) => {
            let best = v.par_iter().filter_map(|x| x.as_deref()).reduce_with(|a, b| {
                if (is_min && b < a) || (!is_min && b > a) { b } else { a }
            });
            Some(ColumnData::Str(vec![best.map(|s| s.to_string())]))
        }
        ColumnData::StrDict { codes, dict } => {
            let mut present = vec![false; dict.len()];
            for &c in codes { if c != u32::MAX { if let Some(p) = present.get_mut(c as usize) { *p = true; } } }
            let best = dict.iter().zip(&present).filter(|(_, &p)| p).map(|(s, _)| s.as_str())
                .reduce(|a, b| if (is_min && b < a) || (!is_min && b > a) { b } else { a });
            Some(ColumnData::Str(vec![best.map(|s| s.to_string())]))
        }
        ColumnData::Bool(v) => {
            let best = v.iter().filter_map(|x| *x).reduce(|a, b| if is_min { a && b } else { a || b });
            Some(ColumnData::Bool(vec![best]))
        }
        _ => None,
    }
}

fn count_non_null(col: &Column) -> i64 {
    match &col.data {
        ColumnData::Int64(v) => v.par_iter().filter(|x| x.is_some()).count() as i64,
        ColumnData::Float64(v) => v.par_iter().filter(|x| x.is_some()).count() as i64,
        ColumnData::Bool(v) => v.par_iter().filter(|x| x.is_some()).count() as i64,
        ColumnData::Str(v) => v.par_iter().filter(|x| x.is_some()).count() as i64,
        ColumnData::StrDict { codes, .. } => codes.par_iter().filter(|&&c| c != u32::MAX).count() as i64,
    }
}

/// Global COUNT(DISTINCT) / MIN / MAX / COUNT over plain columns, at least one of them textual
/// (numeric-only shapes belong to the fused path), or a numeric COUNT(DISTINCT) shape: the fused
/// path took ~80ms for COUNT(DISTINCT int) where this borrowed bitset/hashset path takes ~1ms.
fn global_text_agg(stmt: &SelectStmt, src: &DataBlock, alias: &str) -> Option<DataBlock> {
    let mut cols: Vec<Column> = Vec::with_capacity(stmt.projections.len());
    let mut any_textual = false;
    let mut any_count_distinct = false;
    for p in &stmt.projections {
        let Projection::Expr { expr: Expr::Agg { func, expr: inner }, alias: pa } = p else { return None };
        if matches!(func, AggFunc::Count) && is_star(inner) {
            let name = pa.clone().unwrap_or_else(|| format!("{:?}(*)", func));
            cols.push(Column { name, data: ColumnData::Int64(vec![Some(src.num_rows as i64)]) });
            continue;
        }
        if !matches!(func, AggFunc::Count | AggFunc::CountDistinct | AggFunc::Min | AggFunc::Max) { return None; }
        let (written, col) = plain_col(inner, src, alias)?;
        let bare = written.rsplit('.').next().unwrap_or(&written);
        if is_textual(&col.data) { any_textual = true; }
        if matches!(func, AggFunc::CountDistinct) { any_count_distinct = true; }
        else if matches!(func, AggFunc::Min | AggFunc::Max) { return None; } // numeric extremes: fused path
        let name = pa.clone().unwrap_or_else(|| format!("{:?}({})", func, bare));
        let data = match func {
            AggFunc::Count => ColumnData::Int64(vec![Some(count_non_null(col))]),
            AggFunc::CountDistinct => ColumnData::Int64(vec![Some(count_distinct(col))]),
            AggFunc::Min => min_max(col, true)?,
            AggFunc::Max => min_max(col, false)?,
            _ => unreachable!(),
        };
        cols.push(Column { name, data });
    }
    if !any_textual && !any_count_distinct { return None; }
    Some(DataBlock { columns: cols, num_rows: 1 })
}

/// First-occurrence row indices of the distinct values of one column, in first-seen order.
fn distinct_keep_single(col: &Column) -> Vec<usize> {
    let n = col.data.len();
    // hash every row in parallel (NULL gets a sentinel hash), sort (hash, row), keep the
    // smallest row per hash, then restore first-seen order. Equal hashes are confirmed by the
    // caller only through the gathered rows; text hash collisions follow the same 64-bit
    // equality the general GROUP BY already accepts.
    // parallel chunk sets of value hashes (a sort of 1M pairs costs more than the hashing when
    // few values are distinct), merged keeping the smallest row per hash
    let nch = rayon::current_num_threads().max(1) * 2;
    let span = n.div_ceil(nch).max(1);
    let chunks: Vec<HashMap<(u64, bool), u32, BuildHasherDefault<FxHasher>>> = (0..nch).into_par_iter().map(|c| {
        let (lo, hi) = ((c * span).min(n), ((c + 1) * span).min(n));
        let mut map: HashMap<(u64, bool), u32, BuildHasherDefault<FxHasher>> = HashMap::default();
        for r in lo..hi {
            let k = match cell_hash(&col.data, r) { Some(h) => (h, false), None => (0, true) };
            map.entry(k).or_insert(r as u32);
        }
        map
    }).collect();
    let mut first: HashMap<(u64, bool), u32, BuildHasherDefault<FxHasher>> = HashMap::default();
    for chunk in chunks {
        for (k, r) in chunk {
            let e = first.entry(k).or_insert(r);
            if r < *e { *e = r; }
        }
    }
    let mut keep: Vec<usize> = first.values().map(|&r| r as usize).collect();
    keep.sort_unstable();
    keep
}

/// SELECT DISTINCT over plain columns: gather only the first-occurrence rows from the borrowed
/// table instead of cloning the whole column and deduplicating the copy.
fn select_distinct(stmt: &SelectStmt, src: &DataBlock, alias: &str) -> Option<DataBlock> {
    let mut chosen: Vec<(&Column, String)> = Vec::with_capacity(stmt.projections.len());
    for p in &stmt.projections {
        let Projection::Expr { expr, alias: pa } = p else { return None };
        let (_, col) = plain_col(expr, src, alias)?;
        chosen.push((col, pa.clone().unwrap_or_else(|| col.name.clone())));
    }
    let keep: Vec<usize> = if chosen.len() == 1 {
        distinct_keep_single(chosen[0].0)
    } else {
        // multi-column: 128-bit row hash in parallel, sort, first row per hash
        let n = src.num_rows;
        let mut pairs: Vec<(u128, u32)> = (0..n).into_par_iter().map(|r| {
            let mut h: u128 = 0xcbf29ce484222325_cbf29ce484222325u128;
            for (ci, (col, _)) in chosen.iter().enumerate() {
                let v = cell_hash(&col.data, r).unwrap_or(0);
                let tag = if cell_hash(&col.data, r).is_none() { 0u128 } else { (ci as u128) + 1 };
                h = h.wrapping_add(v as u128 | (tag << 64))
                    .wrapping_mul(0x9e3779b97f4a7c15_f39cc0605cedc835u128)
                    .rotate_left(((ci as u32 * 13 + 7) % 127) as u32);
            }
            (h, r as u32)
        }).collect();
        pairs.par_sort_unstable();
        let mut keep: Vec<usize> = Vec::new();
        let mut prev: Option<u128> = None;
        for (h, r) in pairs {
            if prev != Some(h) { keep.push(r as usize); prev = Some(h); }
        }
        keep.sort_unstable();
        keep
    };
    let columns = chosen.iter().map(|(col, name)| Column {
        name: name.clone(),
        data: col.data.take_rows(&keep),
    }).collect();
    Some(DataBlock { columns, num_rows: keep.len() })
}


#[derive(Clone, Copy, PartialEq)]
enum SimpleKind { CountStar, CountCol, SumInt, MinInt, MaxInt }

struct SimpleAgg<'a> {
    kind: SimpleKind,
    col: Option<&'a Column>,
    name: String,
}

/// Parallel gather of the group column at representative rows (500k string clones serially
/// cost more than the aggregation itself).
fn gather_group_col(gcol: &Column, keep: &[usize]) -> ColumnData {
    match &gcol.data {
        ColumnData::Str(v) => {
            let mut out: Vec<Option<String>> = vec![None; keep.len()];
            out.par_chunks_mut(8192).zip(keep.par_chunks(8192)).for_each(|(dst, src)| {
                for (d, &i) in dst.iter_mut().zip(src) { *d = v.get(i).and_then(|x| x.clone()); }
            });
            ColumnData::Str(out)
        }
        _ => gcol.data.take_rows(keep),
    }
}

fn group_highcard(
    gcol: &Column,
    group_out: &str,
    aggs: &[Option<SimpleAgg>],
    n: usize,
) -> Option<DataBlock> {
    // StrDict codes are small integers: their hash top bits are all zero, so bucket
    // partitioning degenerates. Dictionary groups belong to the fused path.
    if matches!(gcol.data, ColumnData::StrDict { .. }) { return None; }
    // compact state width: only non-COUNT(*) aggregates need vals/cnts slots
    let slot: Vec<Option<usize>> = {
        let mut next = 0;
        aggs.iter().map(|a| match a {
            Some(sa) if sa.kind != SimpleKind::CountStar => { let s = next; next += 1; Some(s) }
            _ => None,
        }).collect()
    };
    let na = slot.iter().flatten().count();
    // compact aggregate plan: (kind, int column) per state slot, resolved once so the
    // per-row loop carries no Option/enumerate overhead
    let plan: Vec<(SimpleKind, &Vec<Option<i64>>)> = aggs.iter().zip(&slot)
        .filter_map(|(a, s)| match (a, s) {
            (Some(sa), Some(_)) => match sa.col {
                Some(col) => match &col.data {
                    ColumnData::Int64(v) => Some((sa.kind, v)),
                    _ => None,
                },
                None => None,
            },
            _ => None,
        }).collect();
    if plan.len() != na { return None; }
    let minmax_init: Vec<(usize, i64)> = plan.iter().enumerate().filter_map(|(sl, (k, _))| match k {
        SimpleKind::MinInt => Some((sl, i64::MAX)),
        SimpleKind::MaxInt => Some((sl, i64::MIN)),
        _ => None,
    }).collect();
    const BUCKETS: usize = 256;
    let nch = (rayon::current_num_threads() * 2).max(1);
    let span = n.div_ceil(nch).max(1);
    // key 0 = NULL group; real hashes shifted by one (u64::MAX remapped, one extra
    // 2^-64 collision class, same as the 64-bit text equality already accepted)
    let key_of = |r: usize| -> u64 {
        match cell_hash(&gcol.data, r) {
            None => 0,
            Some(h) => h.wrapping_add(1).max(1),
        }
    };
    // phase 1: hash every row, then scatter into one flat bucket-major array
    // (chunk segments inside each bucket stay in ascending row order). Two flat
    // allocations instead of nch x BUCKETS small vectors.
    let keys: Vec<u64> = (0..n).into_par_iter().map(&key_of).collect();
    let counts: Vec<[u32; BUCKETS]> = keys.par_chunks(span).map(|ch| {
        let mut c = [0u32; BUCKETS];
        for &k in ch { c[(k >> 56) as usize] += 1; }
        c
    }).collect();
    let nch = counts.len();
    // seg[b * nch + c] = start of chunk c's rows inside bucket b; seg[BUCKETS*nch] = n
    let mut seg = vec![0usize; BUCKETS * nch + 1];
    {
        let mut at = 0usize;
        for b in 0..BUCKETS {
            for c in 0..nch {
                seg[b * nch + c] = at;
                at += counts[c][b] as usize;
            }
        }
        seg[BUCKETS * nch] = at;
    }
    let mut flat: Vec<(u64, u32)> = Vec::with_capacity(n);
    // SAFETY: every slot is written exactly once by the scatter below (segment sizes
    // come from the counts of the same keys), before flat is read.
    unsafe { flat.set_len(n); }
    struct Scatter(*mut (u64, u32));
    // SAFETY: chunks write disjoint segment ranges (see seg construction).
    unsafe impl Sync for Scatter {}
    impl Scatter {
        // SAFETY: caller guarantees the index is in bounds and written by one thread only.
        unsafe fn write(&self, at: usize, v: (u64, u32)) { unsafe { *self.0.add(at) = v; } }
    }
    let scatter = Scatter(flat.as_mut_ptr());
    keys.par_chunks(span).enumerate().for_each(|(c, ch)| {
        let mut cur: [usize; BUCKETS] = std::array::from_fn(|b| seg[b * nch + c]);
        let lo = c * span;
        for (i, &k) in ch.iter().enumerate() {
            let b = (k >> 56) as usize;
            // SAFETY: cur[b] stays inside chunk c's segment of bucket b.
            unsafe { scatter.write(cur[b], (k, (lo + i) as u32)); }
            cur[b] += 1;
        }
    });
    drop(keys);
    drop(counts);
    // phase 2: per bucket, aggregate into flat arrays (rep, count) per group; vals/cnts are
    // groups x aggs, no per-group allocation. A small open-addressing table keyed by the
    // already-uniform group hash (no rehashing, no HashMap growth) maps key -> group.
    // Bucket rows arrive in ascending row order (chunks in order, rows ascending inside),
    // so a group's first row is its representative.
    type BucketOut = (Vec<(u32, u32)>, Vec<i64>, Vec<u32>, bool);
    let per_bucket: Vec<BucketOut> = (0..BUCKETS).into_par_iter().map(|b| {
        let rows = &flat[seg[b * nch]..seg[(b + 1) * nch]];
        let total = rows.len();
        // sized for the usual groups ~ total/2; grows if a bucket is near-unique
        let mut cap = (total + 16).next_power_of_two();
        let mut mask = cap - 1;
        let mut tkeys = vec![0u64; cap];
        let mut tgis = vec![u32::MAX; cap];
        let est = total / 2 + 16;
        let mut sum_overflow = false;
        let mut groups: Vec<(u32, u32)> = Vec::with_capacity(est);
        let mut vals: Vec<i64> = Vec::with_capacity(est * na);
        let mut cnts: Vec<u32> = Vec::with_capacity(est * na);
        {
            for &(k, r) in rows {
                let mut at = ((k >> 32) as usize) & mask;
                let gi = loop {
                    let g = tgis[at];
                    if g == u32::MAX {
                        let gi = groups.len();
                        tkeys[at] = k;
                        tgis[at] = gi as u32;
                        groups.push((r, 0));
                        if groups.len() * 20 > cap * 17 {
                            // near-unique bucket: double the table and reinsert
                            let ncap = cap * 2;
                            let nmask = ncap - 1;
                            let mut nk = vec![0u64; ncap];
                            let mut ng = vec![u32::MAX; ncap];
                            for (at2, &g2) in tgis.iter().enumerate() {
                                if g2 != u32::MAX {
                                    let k2 = tkeys[at2];
                                    let mut a2 = ((k2 >> 32) as usize) & nmask;
                                    while ng[a2] != u32::MAX { a2 = (a2 + 1) & nmask; }
                                    nk[a2] = k2;
                                    ng[a2] = g2;
                                }
                            }
                            tkeys = nk; tgis = ng; cap = ncap; mask = nmask;
                        }
                        vals.resize(vals.len() + na, 0);
                        cnts.resize(cnts.len() + na, 0);
                        for &(sl, init) in &minmax_init { vals[gi * na + sl] = init; }
                        break gi;
                    }
                    if tkeys[at] == k { break g as usize; }
                    at = (at + 1) & mask;
                };
                groups[gi].1 += 1;
                // single-aggregate shapes (SUM(v), COUNT(v), ...) skip the plan loop
                if na == 1 {
                    let (kind, col) = plan[0];
                    if let Some(x) = col[r as usize] {
                        cnts[gi] += 1;
                        match kind {
                            SimpleKind::SumInt => { match vals[gi].checked_add(x) { Some(v) => vals[gi] = v, None => sum_overflow = true } }
                            SimpleKind::MinInt => { if x < vals[gi] { vals[gi] = x; } }
                            SimpleKind::MaxInt => { if x > vals[gi] { vals[gi] = x; } }
                            _ => {}
                        }
                    }
                } else {
                    for (sl, (kind, col)) in plan.iter().enumerate() {
                        if let Some(x) = col[r as usize] {
                            cnts[gi * na + sl] += 1;
                            match kind {
                                SimpleKind::SumInt => { match vals[gi * na + sl].checked_add(x) { Some(v) => vals[gi * na + sl] = v, None => sum_overflow = true } }
                                SimpleKind::MinInt => { if x < vals[gi * na + sl] { vals[gi * na + sl] = x; } }
                                SimpleKind::MaxInt => { if x > vals[gi * na + sl] { vals[gi * na + sl] = x; } }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        let overflow = sum_overflow;
        (groups, vals, cnts, overflow)
    }).collect();
    drop(flat);
    drop(seg);
    if per_bucket.iter().any(|b| b.3) { return None; }
    // first-appearance order without flattening the buckets: scatter packed
    // (bucket, group) by representative row and scan in row order
    if per_bucket.iter().any(|b| b.0.len() >= (1 << 23)) { return None; }
    let mut by_rep: Vec<i32> = vec![-1; n];
    for (b, (groups, _, _, _)) in per_bucket.iter().enumerate() {
        for (gi, &(rep, _)) in groups.iter().enumerate() {
            by_rep[rep as usize] = ((b as i32) << 23) | gi as i32;
        }
    }
    let order: Vec<i32> = by_rep.par_chunks(1 << 16)
        .flat_map_iter(|ch| ch.iter().copied().filter(|&x| x >= 0))
        .collect();
    drop(by_rep);
    let keep: Vec<usize> = order.par_iter()
        .map(|&x| per_bucket[(x >> 23) as usize].0[(x & 0x7f_ffff) as usize].0 as usize).collect();
    let mut out: Vec<Column> = Vec::with_capacity(aggs.len());
    for (ai, a) in aggs.iter().enumerate() {
        match a {
            None => out.push(Column { name: group_out.to_string(), data: gather_group_col(gcol, &keep) }),
            Some(sa) => {
                let sl = slot[ai].unwrap_or(0);
                let data: Vec<Option<i64>> = order.par_iter().map(|&x| {
                    let (b, gi) = ((x >> 23) as usize, (x & 0x7f_ffff) as usize);
                    let (groups, vals, cnts, _) = &per_bucket[b];
                    match sa.kind {
                        SimpleKind::CountStar => Some(groups[gi].1 as i64),
                        SimpleKind::CountCol => Some(cnts[gi * na + sl] as i64),
                        SimpleKind::SumInt | SimpleKind::MinInt | SimpleKind::MaxInt => {
                            if cnts[gi * na + sl] == 0 { None } else { Some(vals[gi * na + sl]) }
                        }
                    }
                }).collect();
                out.push(Column { name: sa.name.clone(), data: ColumnData::Int64(data) });
            }
        }
    }
    Some(DataBlock { columns: out, num_rows: order.len() })
}

/// GROUP BY <one plain column> with COUNT(DISTINCT <plain column>) (and optionally COUNT(*)):
/// sort (group hash, value hash) pairs in parallel and count unique values per group.
fn group_count_distinct(stmt: &SelectStmt, src: &DataBlock, alias: &str) -> Option<DataBlock> {
    if stmt.group_by.len() != 1 { return None; }
    let gname = stmt.group_by[0].strip_prefix(&format!("{alias}.")).unwrap_or(&stmt.group_by[0]);
    let gcol = find_col(src, gname)?;
    // projections: the group column, one COUNT(DISTINCT col), optionally COUNT(*)
    let mut distinct_col: Option<(&Column, String)> = None;
    let mut count_star: Option<String> = None;
    let mut group_out: Option<String> = None;
    // simple aggregates for the high-cardinality path, in projection order
    let mut simple_aggs: Vec<Option<SimpleAgg>> = Vec::new();
    for p in &stmt.projections {
        let Projection::Expr { expr, alias: pa } = p else { return None };
        match expr {
            Expr::Col(_) | Expr::QualCol(..) => {
                let (_, col) = plain_col(expr, src, alias)?;
                if !std::ptr::eq(col, gcol) || group_out.is_some() { return None; }
                group_out = Some(pa.clone().unwrap_or_else(|| col.name.clone()));
                simple_aggs.push(None);
            }
            Expr::Agg { func: AggFunc::CountDistinct, expr: inner } => {
                if distinct_col.is_some() { return None; }
                let (written, col) = plain_col(inner, src, alias)?;
                let bare = written.rsplit('.').next().unwrap_or(&written);
                distinct_col = Some((col, pa.clone().unwrap_or_else(|| format!("CountDistinct({bare})"))));
                simple_aggs.push(None);
            }
            Expr::Agg { func: AggFunc::Count, expr: inner } if is_star(inner) => {
                if count_star.is_some() { return None; }
                let name = pa.clone().unwrap_or_else(|| "Count(*)".to_string());
                count_star = Some(name.clone());
                simple_aggs.push(Some(SimpleAgg { kind: SimpleKind::CountStar, col: None, name }));
            }
            Expr::Agg { func, expr: inner }
                if matches!(func, AggFunc::Count | AggFunc::Sum | AggFunc::Min | AggFunc::Max) =>
            {
                let (written, col) = plain_col(inner, src, alias)?;
                let bare = written.rsplit('.').next().unwrap_or(&written);
                // exact integer aggregates only: float SUM/AVG order would change result bits,
                // so those keep the general path
                if !matches!(col.data, ColumnData::Int64(_)) { return None; }
                let kind = match func {
                    AggFunc::Count => SimpleKind::CountCol,
                    AggFunc::Sum => SimpleKind::SumInt,
                    AggFunc::Min => SimpleKind::MinInt,
                    _ => SimpleKind::MaxInt,
                };
                let name = pa.clone().unwrap_or_else(|| format!("{:?}({})", func, bare));
                simple_aggs.push(Some(SimpleAgg { kind, col: Some(col), name }));
            }
            _ => return None,
        }
    }
    let group_out = group_out?;
    // COUNT(DISTINCT) path supports only COUNT(*) beside it
    if distinct_col.is_some()
        && simple_aggs.iter().flatten().any(|a| a.kind != SimpleKind::CountStar) {
        return None;
    }
    let n = src.num_rows;
    if distinct_col.is_none() && is_textual(&gcol.data) {
        // low-cardinality text groups belong to the fused path; sample to decide
        let sample = n.min(16384);
        let mut seen: std::collections::HashSet<(u64, bool), BuildHasherDefault<FxHasher>> = Default::default();
        for r in 0..sample {
            seen.insert(match cell_hash(&gcol.data, r) { Some(h) => (h, false), None => (0, true) });
        }
        if seen.len() <= 2048 { return None; }
        // High-cardinality GROUP BY <text col> with COUNT(*)/COUNT(col)/SUM/MIN/MAX over
        // integer columns: hash-partition rows into buckets in parallel, sort and scan each
        // bucket in parallel, then restore first-appearance order by representative row.
        // A single global sort of 1M (hash, row) pairs plus a serial 500k-string gather
        // was the bottleneck (~144ms on 1M rows / 500k groups).
        if simple_aggs.iter().all(|a| a.is_none()) { return None; }
        return group_highcard(gcol, &group_out, &simple_aggs, n);
    }
    let (vcol, distinct_name) = distinct_col?;
    // group hash per row (NULL group gets a sentinel that no real hash is remapped from:
    // cell_hash of a real value can be u64::MAX only for the integer -1 / float NaN key, so
    // carry the null flag in a second word of the pair key instead)
    let ghash: Vec<(u64, bool)> = (0..n).into_par_iter()
        .map(|r| match cell_hash(&gcol.data, r) { Some(h) => (h, false), None => (0, true) }).collect();
    // first-appearance order of groups + representative row + row count
    let mut order: Vec<(u64, bool)> = Vec::new();
    let mut rep: HashMap<(u64, bool), usize, BuildHasherDefault<FxHasher>> = HashMap::default();
    let mut rows_per: HashMap<(u64, bool), i64, BuildHasherDefault<FxHasher>> = HashMap::default();
    for (r, &g) in ghash.iter().enumerate() {
        if !rep.contains_key(&g) { rep.insert(g, r); order.push(g); }
        *rows_per.entry(g).or_insert(0) += 1;
    }
    // unique (group, value) pairs among non-NULL values
    let mut pairs: Vec<((u64, bool), u64)> = (0..n).into_par_iter()
        .filter_map(|r| cell_hash(&vcol.data, r).map(|vh| (ghash[r], vh))).collect();
    pairs.par_sort_unstable();
    pairs.dedup();
    let mut distinct_per: HashMap<(u64, bool), i64, BuildHasherDefault<FxHasher>> = HashMap::default();
    for (g, _) in &pairs { *distinct_per.entry(*g).or_insert(0) += 1; }
    let keep: Vec<usize> = order.iter().map(|g| rep[g]).collect();
    let mut columns = vec![Column { name: group_out, data: gcol.data.take_rows(&keep) }];
    // projection order in the result follows the select list
    let mut out: Vec<Column> = Vec::with_capacity(stmt.projections.len());
    for p in &stmt.projections {
        let Projection::Expr { expr, .. } = p else { unreachable!() };
        match expr {
            Expr::Col(_) | Expr::QualCol(..) => out.push(columns.remove(0)),
            Expr::Agg { func: AggFunc::CountDistinct, .. } => out.push(Column {
                name: distinct_name.clone(),
                data: ColumnData::Int64(order.iter().map(|g| Some(distinct_per.get(g).copied().unwrap_or(0))).collect()),
            }),
            Expr::Agg { func: AggFunc::Count, .. } => out.push(Column {
                name: count_star.clone().unwrap_or_else(|| "Count(*)".to_string()),
                data: ColumnData::Int64(order.iter().map(|g| Some(rows_per.get(g).copied().unwrap_or(0))).collect()),
            }),
            _ => unreachable!(),
        }
    }
    Some(DataBlock { columns: out, num_rows: order.len() })
}

/// Parallel gather of one column by row indices (the output-order gather).
fn gather_col(data: &ColumnData, idx: &[usize]) -> ColumnData {
    match data {
        ColumnData::Int64(v) => ColumnData::Int64(idx.par_iter().map(|&r| v[r]).collect()),
        ColumnData::Float64(v) => ColumnData::Float64(idx.par_iter().map(|&r| v[r]).collect()),
        ColumnData::Bool(v) => ColumnData::Bool(idx.par_iter().map(|&r| v[r]).collect()),
        ColumnData::Str(v) => ColumnData::Str(idx.par_iter().map(|&r| v[r].clone()).collect()),
        ColumnData::StrDict { codes, dict } => ColumnData::StrDict {
            codes: idx.par_iter().map(|&r| codes[r]).collect(),
            dict: dict.clone(),
        },
    }
}

/// SELECT <plain cols>, ROW_NUMBER() OVER (PARTITION BY <plain cols> ORDER BY <plain cols>)
/// FROM one table, computed on the borrowed table: the general path clones the needed
/// columns first, then clones/gathers/drops several 1M-row intermediates around the same
/// row_number_typed computation (~40ms of the window_top3 hole). Output rows leave in
/// last-window order, exactly as the general tail orders them. Anything else: None.
pub(crate) fn try_window_borrowed(stmt: &SelectStmt, src: &DataBlock, alias: &str, conjuncts: &[Expr]) -> Option<DataBlock> {
    if src.num_rows < MIN_ROWS || crate::testing::no_distinct_fast() || crate::testing::force_general()
        || crate::testing::no_fast_window() || crate::testing::no_typed_sort() || crate::testing::no_window_order() {
        return None;
    }
    if !stmt.joins.is_empty() || !conjuncts.is_empty() || stmt.where_clause.is_some()
        || stmt.having.is_some() || stmt.qualify.is_some() || !stmt.windows.is_empty()
        || stmt.pivot.is_some() || stmt.unpivot.is_some() || !stmt.lateral_views.is_empty()
        || !stmt.set_ops.is_empty() || stmt.grouping != Grouping::Plain || !stmt.group_exprs.is_empty()
        || stmt.distinct || !stmt.group_by.is_empty() || !stmt.order_by.is_empty()
        || stmt.limit.is_some() || stmt.offset.is_some() {
        return None;
    }
    let n = src.num_rows;
    enum Proj<'a> { Col(&'a Column, String), Rn(ColumnData, String) }
    let mut projs: Vec<Proj> = Vec::with_capacity(stmt.projections.len());
    let mut last_parts: Option<crate::window::FlatParts> = None;
    let mut last_spec: Option<&WindowSpec> = None;
    for p in &stmt.projections {
        let Projection::Expr { expr, alias: pa } = p else { return None };
        match expr {
            Expr::Col(_) | Expr::QualCol(..) => {
                let (_, col) = plain_col(expr, src, alias)?;
                // the general tail names plain columns qualified (t.id), as load_table does
                let qualified = if col.name.contains('.') { col.name.clone() } else { format!("{alias}.{}", col.name) };
                projs.push(Proj::Col(col, pa.clone().unwrap_or(qualified)));
            }
            Expr::Window { func: WindowFn::RowNumber, spec } => {
                if spec.base.is_some() || spec.frame.is_some() { return None; }
                let name = pa.clone()?;
                let pcols: Vec<Option<&ColumnData>> = spec.partition_by.iter()
                    .map(|e| plain_col(e, src, alias).map(|(_, c)| &c.data)).collect::<Option<Vec<_>>>()?
                    .into_iter().map(Some).collect();
                let ocols: Vec<Option<&ColumnData>> = spec.order_by.iter()
                    .map(|o| plain_col(&o.expr, src, alias).map(|(_, c)| &c.data)).collect::<Option<Vec<_>>>()?
                    .into_iter().map(Some).collect();
                let mut keep = None;
                let mut ev = |_: &Expr, _: usize| crate::executor::ExprVal::Null;
                let data = crate::window::row_number_typed(spec, n, &mut ev, &pcols, &ocols, &mut keep)?;
                last_parts = keep;
                last_spec = Some(spec);
                projs.push(Proj::Rn(data, name));
            }
            _ => return None,
        }
    }
    let (parts, spec) = last_parts.zip(last_spec)?;
    // output order: key-sorted partitions are already in it; otherwise the same
    // order_from_parts the general tail uses (None there = fall back to general)
    let order: Vec<usize> = if parts.key_sorted && parts.rows.len() == n {
        parts.rows
    } else {
        let items: Vec<OrderByItem> = spec.partition_by.iter()
            .map(|e| OrderByItem { expr: e.clone(), col: String::new(), desc: false, nulls_first: None }).collect();
        let pkeys: Vec<crate::window::KeyIn> = spec.partition_by.iter()
            .map(|e| plain_col(e, src, alias).map(|(_, c)| crate::window::KeyIn::Col(&c.data)))
            .collect::<Option<_>>()?;
        crate::window::order_from_parts(&parts, &pkeys, &items, items.len(), n)?
    };
    let columns: Vec<Column> = projs.into_iter().map(|p| match p {
        Proj::Col(col, name) => Column { name, data: gather_col(&col.data, &order) },
        Proj::Rn(data, name) => Column { name, data: gather_col(&data, &order) },
    }).collect();
    Some(DataBlock { columns, num_rows: n })
}

pub(crate) fn try_fast(stmt: &SelectStmt, src: &DataBlock, alias: &str, conjuncts: &[Expr]) -> Option<DataBlock> {
    if src.num_rows < MIN_ROWS || crate::testing::no_distinct_fast() || crate::testing::force_general() { return None; }
    // a lifted HAVING threshold belongs to the fused/typed aggregation, which drops groups early
    if crate::fusedagg::having_hint_for(stmt).is_some() { return None; }
    if !stmt.joins.is_empty() || !conjuncts.is_empty() || stmt.where_clause.is_some()
        || stmt.having.is_some() || stmt.qualify.is_some() || !stmt.windows.is_empty()
        || stmt.pivot.is_some() || stmt.unpivot.is_some() || !stmt.lateral_views.is_empty()
        || !stmt.set_ops.is_empty() || stmt.grouping != Grouping::Plain || !stmt.group_exprs.is_empty() {
        return None;
    }
    if stmt.distinct {
        if !stmt.group_by.is_empty() || !stmt.order_by.is_empty() || stmt.limit.is_some() || stmt.offset.is_some() {
            return None;
        }
        return select_distinct(stmt, src, alias);
    }
    if stmt.group_by.is_empty() {
        if !stmt.order_by.is_empty() || stmt.limit.is_some() || stmt.offset.is_some() { return None; }
        return global_text_agg(stmt, src, alias);
    }
    group_count_distinct(stmt, src, alias)
}

/// Hash of a join key cell, comparable across Str and StrDict columns.
#[inline]
fn join_key_hash(col: &Column, r: usize) -> Option<u64> {
    match &col.data {
        ColumnData::StrDict { codes, dict } => {
            if codes[r] == u32::MAX { None } else { dict.get(codes[r] as usize).map(|s| hash_str(s)) }
        }
        _ => cell_hash(&col.data, r),
    }
}

fn kind_of(data: &ColumnData) -> u8 {
    match data {
        ColumnData::Int64(_) => 1,
        ColumnData::Float64(_) => 2,
        ColumnData::Bool(_) => 3,
        ColumnData::Str(_) | ColumnData::StrDict { .. } => 4,
    }
}

/// SELECT COUNT(*) FROM a JOIN b ON a.k = b.k [WHERE <comparisons on a>]: count matches from
/// key frequencies instead of materialising the joined rows (a skewed join can be 10M rows
/// whose only use is being counted).
pub(crate) fn try_count_join(stmt: &SelectStmt, src: &DataBlock, alias: &str, ctx: &crate::executor::KqlContext) -> Option<DataBlock> {
    if src.num_rows < MIN_ROWS || crate::testing::no_distinct_fast() || crate::testing::force_general() { return None; }
    if stmt.joins.len() != 1 || stmt.distinct || !stmt.group_by.is_empty() || stmt.having.is_some()
        || stmt.qualify.is_some() || !stmt.windows.is_empty() || !stmt.order_by.is_empty()
        || stmt.limit.is_some() || stmt.offset.is_some() || stmt.pivot.is_some() || stmt.unpivot.is_some()
        || !stmt.lateral_views.is_empty() || !stmt.set_ops.is_empty() || stmt.grouping != Grouping::Plain
        || !stmt.group_exprs.is_empty() || stmt.projections.len() != 1 {
        return None;
    }
    let Projection::Expr { expr: Expr::Agg { func: AggFunc::Count, expr: inner }, alias: pa } = &stmt.projections[0] else { return None };
    if !is_star(inner) { return None; }
    let join = &stmt.joins[0];
    if !matches!(join.join_type, JoinKind::Inner | JoinKind::Implicit) || !join.using.is_empty() || join.natural
        || join.push_filter.is_some()
        || join.table.subquery.is_some() || join.table.values.is_some() {
        return None;
    }
    let right_alias = join.table.alias.as_deref().unwrap_or(join.table.name.as_str());
    let right = ctx.get(&join.table.name)?;
    if right.num_rows < MIN_ROWS { return None; }
    let strip = |name: &str, a: &str| name.strip_prefix(&format!("{a}.")).unwrap_or(name).to_string();
    // explicit JOIN .. ON a.k = b.k, or the implicit form where desugaring moved the
    // equality into WHERE (FROM a, b WHERE a.k = b.k AND ...)
    let mut key_conjunct: Option<usize> = None;
    // ON a.k = b.k may arrive as a general expression instead of left/right columns
    let on_pair = match &join.on.expr {
        None => None,
        Some(Expr::BinOp { op: BinOpKind::Eq, left, right: rhs }) => match (left.as_ref(), rhs.as_ref()) {
            (Expr::QualCol(t1, c1), Expr::QualCol(t2, c2))
                if t1.eq_ignore_ascii_case(alias) && t2.eq_ignore_ascii_case(right_alias) =>
                Some((c1.clone(), c2.clone())),
            (Expr::QualCol(t1, c1), Expr::QualCol(t2, c2))
                if t2.eq_ignore_ascii_case(alias) && t1.eq_ignore_ascii_case(right_alias) =>
                Some((c2.clone(), c1.clone())),
            (Expr::Col(c1), Expr::Col(c2)) => Some((c1.clone(), c2.clone())),
            _ => return None,
        },
        Some(_) => return None,
    };
    let (lname, rname) = if let Some(pair) = on_pair {
        pair
    } else if !join.on.left_col.is_empty() {
        (strip(&join.on.left_col, alias), strip(&join.on.right_col, right_alias))
    } else {
        let mut found = None;
        if let Some(w) = &stmt.where_clause {
            let mut conj = Vec::new();
            crate::rewrite::split_conjuncts(w, &mut conj);
            for (i, c) in conj.iter().enumerate() {
                if let Expr::BinOp { op: BinOpKind::Eq, left, right: rhs } = c {
                    let pair = match (left.as_ref(), rhs.as_ref()) {
                        (Expr::QualCol(t1, c1), Expr::QualCol(t2, c2))
                            if t1.eq_ignore_ascii_case(alias) && t2.eq_ignore_ascii_case(right_alias) =>
                            Some((c1.clone(), c2.clone())),
                        (Expr::QualCol(t1, c1), Expr::QualCol(t2, c2))
                            if t2.eq_ignore_ascii_case(alias) && t1.eq_ignore_ascii_case(right_alias) =>
                            Some((c2.clone(), c1.clone())),
                        _ => None,
                    };
                    if let Some(pair) = pair { found = Some(pair); key_conjunct = Some(i); break; }
                }
            }
        }
        found?
    };
    let lcol = find_col(src, &lname)?;
    let rcol = find_col(right, &rname)?;
    if kind_of(&lcol.data) != kind_of(&rcol.data) { return None; }
    // WHERE: comparisons of a plain left numeric column against a numeric literal, ANDed
    let mut preds: Vec<(&Column, BinOpKind, f64)> = Vec::new();
    if let Some(w) = &stmt.where_clause {
        let mut conj = Vec::new();
        crate::rewrite::split_conjuncts(w, &mut conj);
        for (ci, c) in conj.iter().enumerate() {
            if Some(ci) == key_conjunct { continue; }
            let Expr::BinOp { op, left, right: rhs } = c else { return None };
            if !matches!(op, BinOpKind::Eq | BinOpKind::Ne | BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge) { return None; }
            let (_, col) = plain_col(left, src, alias)?;
            if !matches!(col.data, ColumnData::Int64(_) | ColumnData::Float64(_)) { return None; }
            let lit = match rhs.as_ref() {
                Expr::Int(i) => *i as f64,
                Expr::Float(f) => *f,
                _ => return None,
            };
            preds.push((col, op.clone(), lit));
        }
    }
    // mostly-unique right keys belong to the ordinary hash join (building a 1M-entry
    // frequency table costs more than probing); sample to decide
    {
        let sample = right.num_rows.min(16384);
        let mut seen: std::collections::HashSet<u64, BuildHasherDefault<FxHasher>> = Default::default();
        for r in 0..sample {
            if let Some(h) = join_key_hash(rcol, r) { seen.insert(h); }
        }
        if seen.len() * 2 > sample { return None; }
    }
    // right key frequencies
    let mut rhashes: Vec<u64> = (0..right.num_rows).into_par_iter()
        .filter_map(|r| join_key_hash(rcol, r)).collect();
    rhashes.par_sort_unstable();
    let mut freq: HashMap<u64, i64, BuildHasherDefault<FxHasher>> = HashMap::default();
    let mut i = 0;
    while i < rhashes.len() {
        let mut j = i + 1;
        while j < rhashes.len() && rhashes[j] == rhashes[i] { j += 1; }
        freq.insert(rhashes[i], (j - i) as i64);
        i = j;
    }
    let total: i64 = (0..src.num_rows).into_par_iter().map(|r| {
        for (col, op, lit) in &preds {
            let v = match &col.data {
                ColumnData::Int64(v) => v[r].map(|x| x as f64),
                ColumnData::Float64(v) => v[r],
                _ => None,
            };
            let Some(v) = v else { return 0 };
            let ok = match op {
                BinOpKind::Eq => v == *lit,
                BinOpKind::Ne => v != *lit,
                BinOpKind::Lt => v < *lit,
                BinOpKind::Le => v <= *lit,
                BinOpKind::Gt => v > *lit,
                BinOpKind::Ge => v >= *lit,
                _ => unreachable!(),
            };
            if !ok { return 0; }
        }
        join_key_hash(lcol, r).and_then(|h| freq.get(&h).copied()).unwrap_or(0)
    }).sum();
    let name = pa.clone().unwrap_or_else(|| "Count(*)".to_string());
    Some(DataBlock { columns: vec![Column { name, data: ColumnData::Int64(vec![Some(total)]) }], num_rows: 1 })
}
