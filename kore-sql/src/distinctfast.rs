//! Borrowed DISTINCT / COUNT(DISTINCT) / text MIN-MAX over a single table.
//!
//! The ordinary path clones every needed column out of the catalog first (a 1M-row text column is
//! 1M String allocations) and the general aggregate tail then clones the values again into
//! `ExprVal`s. For these shapes nothing needs copying: distinct counting hashes the borrowed
//! strings in parallel and sorts the hashes, MIN/MAX reduce over borrowed `&str`, and
//! SELECT DISTINCT gathers only the first-occurrence rows. Anything outside the supported
//! shapes returns None and the ordinary path runs.

use crate::ast::*;
use crate::executor::{find_col, float_key, FxHasher};
use kore_core::{Column, ColumnData, DataBlock};
use rayon::prelude::*;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;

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
        for (i, &b) in rem.iter().enumerate() {
            w |= (b as u64) << (8 * i);
        }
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
        ColumnData::StrDict { codes, .. } => {
            if codes[r] == u32::MAX {
                None
            } else {
                Some(codes[r] as u64)
            }
        }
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
            if !t.eq_ignore_ascii_case(alias) {
                return None;
            }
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
        let (lo, hi) = v
            .par_iter()
            .filter_map(|x| *x)
            .fold(|| (i64::MAX, i64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)))
            .reduce(|| (i64::MAX, i64::MIN), |(a, b), (c, d)| (a.min(c), b.max(d)));
        if lo > hi {
            return 0;
        }
        let range = (hi as i128 - lo as i128 + 1) as u128;
        if range <= (1 << 22) {
            let words = (range as usize).div_ceil(64);
            let bits: Vec<u64> = v
                .par_chunks(1 << 16)
                .fold(
                    || vec![0u64; words],
                    |mut acc, ch| {
                        for x in ch.iter().flatten() {
                            let i = (*x as i128 - lo as i128) as usize;
                            acc[i >> 6] |= 1u64 << (i & 63);
                        }
                        acc
                    },
                )
                .reduce(
                    || vec![0u64; words],
                    |mut a, b| {
                        for (x, y) in a.iter_mut().zip(&b) {
                            *x |= *y;
                        }
                        a
                    },
                );
            return bits.iter().map(|w| w.count_ones() as i64).sum();
        }
        let sets: Vec<std::collections::HashSet<i64, BuildHasherDefault<FxHasher>>> =
            v.par_chunks(1 << 16).map(|ch| ch.iter().flatten().copied().collect()).collect();
        let mut all: std::collections::HashSet<i64, BuildHasherDefault<FxHasher>> = Default::default();
        for s in sets {
            all.extend(s);
        }
        return all.len() as i64;
    }
    if let ColumnData::StrDict { codes, dict } = &col.data {
        let mut present = vec![false; dict.len()];
        for &c in codes {
            if c != u32::MAX {
                if let Some(p) = present.get_mut(c as usize) {
                    *p = true;
                }
            }
        }
        return present.iter().filter(|&&p| p).count() as i64;
    }
    // Hash every row (NULL = 0, real hashes shifted by one), radix-scatter by the top
    // byte into 256 buckets, then count distinct per bucket with a small open-addressing
    // set in parallel. Sorting 1M hashes (half duplicates) plus a serial extend of the
    // per-chunk vectors was the COUNT(DISTINCT text) hole vs Polars.
    let n = col.data.len();
    const BUCKETS: usize = 256;
    let span = (n / (rayon::current_num_threads().max(1) * 4)).max(1 << 14);
    let keys: Vec<u64> = (0..n)
        .into_par_iter()
        .map(|r| match cell_hash(&col.data, r) {
            None => 0,
            Some(h) => h.wrapping_add(1).max(1),
        })
        .collect();
    let counts: Vec<[u32; BUCKETS]> = keys
        .par_chunks(span)
        .map(|ch| {
            let mut c = [0u32; BUCKETS];
            for &k in ch {
                if k != 0 {
                    c[(k >> 56) as usize] += 1;
                }
            }
            c
        })
        .collect();
    let nch = counts.len();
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
    let total = seg[BUCKETS * nch];
    let mut flat: Vec<u64> = Vec::with_capacity(total);
    struct Scatter(*mut u64);
    // SAFETY: chunks write disjoint segment ranges (see seg construction).
    unsafe impl Sync for Scatter {}
    impl Scatter {
        // SAFETY: caller guarantees the index is in bounds and written by one thread only.
        unsafe fn write(&self, at: usize, v: u64) {
            unsafe {
                *self.0.add(at) = v;
            }
        }
    }
    let scatter = Scatter(flat.as_mut_ptr());
    keys.par_chunks(span).enumerate().for_each(|(c, ch)| {
        let mut cur: [usize; BUCKETS] = std::array::from_fn(|b| seg[b * nch + c]);
        for &k in ch {
            if k == 0 {
                continue;
            }
            let b = (k >> 56) as usize;
            // SAFETY: cur[b] stays inside chunk c's segment of bucket b.
            unsafe {
                scatter.write(cur[b], k);
            }
            cur[b] += 1;
        }
    });
    // SAFETY: the scatter wrote every slot below `total` exactly once (segment sizes come
    // from counts of the same rows), so all total elements are initialised.
    unsafe {
        flat.set_len(total);
    }
    drop(keys);
    drop(counts);
    (0..BUCKETS)
        .into_par_iter()
        .map(|b| {
            let rows = &flat[seg[b * nch]..seg[(b + 1) * nch]];
            if rows.is_empty() {
                return 0i64;
            }
            let cap = (rows.len() * 2 + 16).next_power_of_two();
            let mask = cap - 1;
            let mut table = vec![0u64; cap];
            let mut distinct = 0i64;
            for &k in rows {
                let mut at = ((k >> 32) as usize) & mask;
                loop {
                    let t = table[at];
                    if t == 0 {
                        table[at] = k;
                        distinct += 1;
                        break;
                    }
                    if t == k {
                        break;
                    }
                    at = (at + 1) & mask;
                }
            }
            distinct
        })
        .sum()
}

fn min_max(col: &Column, is_min: bool) -> Option<ColumnData> {
    match &col.data {
        ColumnData::Str(v) => {
            let best = v.par_iter().filter_map(|x| x.as_deref()).reduce_with(|a, b| {
                if (is_min && b < a) || (!is_min && b > a) {
                    b
                } else {
                    a
                }
            });
            Some(ColumnData::Str(vec![best.map(|s| s.to_string())]))
        }
        ColumnData::StrDict { codes, dict } => {
            let mut present = vec![false; dict.len()];
            for &c in codes {
                if c != u32::MAX {
                    if let Some(p) = present.get_mut(c as usize) {
                        *p = true;
                    }
                }
            }
            let best = dict.iter().zip(&present).filter(|(_, &p)| p).map(|(s, _)| s.as_str()).reduce(|a, b| {
                if (is_min && b < a) || (!is_min && b > a) {
                    b
                } else {
                    a
                }
            });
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
        if !matches!(func, AggFunc::Count | AggFunc::CountDistinct | AggFunc::Min | AggFunc::Max) {
            return None;
        }
        let (written, col) = plain_col(inner, src, alias)?;
        let bare = written.rsplit('.').next().unwrap_or(&written);
        if is_textual(&col.data) {
            any_textual = true;
        }
        if matches!(func, AggFunc::CountDistinct) {
            any_count_distinct = true;
        } else if matches!(func, AggFunc::Min | AggFunc::Max) {
            return None;
        } // numeric extremes: fused path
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
    if !any_textual && !any_count_distinct {
        return None;
    }
    Some(DataBlock { columns: cols, num_rows: 1 })
}

/// First-occurrence rows of a narrow-range integer column via seen-bitsets: chunk c keeps
/// the rows whose value is absent from the OR of all earlier chunks' bitsets and first
/// inside c. O(n + chunks * range/64), no hashing — SELECT DISTINCT over 500k distinct
/// ints in 1M rows was ~120ms of hash-map inserts and a serial merge vs DuckDB ~24ms.
fn distinct_keep_int_narrow(v: &[Option<i64>]) -> Option<Vec<usize>> {
    let n = v.len();
    let (lo, hi) = v
        .par_iter()
        .filter_map(|x| *x)
        .fold(|| (i64::MAX, i64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)))
        .reduce(|| (i64::MAX, i64::MIN), |(a, b), (c, d)| (a.min(c), b.max(d)));
    if lo > hi {
        return Some(if n > 0 { vec![0] } else { vec![] });
    } // all NULL: one distinct row
    let range = (hi as i128 - lo as i128 + 1) as usize;
    if range > (1 << 22) || range > n.saturating_mul(4) {
        return None;
    }
    let words = range.div_ceil(64) + 1; // last word's bit 0 = NULL seen
    let null_bit = range;
    let nch = (rayon::current_num_threads() * 2).max(1);
    let span = n.div_ceil(nch).max(1);
    let bit = |x: &Option<i64>| match x {
        None => null_bit,
        Some(val) => val.wrapping_sub(lo) as usize,
    };
    let chunk_bits: Vec<Vec<u64>> = (0..nch)
        .into_par_iter()
        .map(|c| {
            let mut bits = vec![0u64; words];
            for x in &v[(c * span).min(n)..((c + 1) * span).min(n)] {
                let b = bit(x);
                bits[b / 64] |= 1u64 << (b % 64);
            }
            bits
        })
        .collect();
    // prefix ORs: bits seen in chunks before c
    let mut prefix: Vec<Vec<u64>> = Vec::with_capacity(nch);
    let mut acc = vec![0u64; words];
    for c in 0..nch {
        prefix.push(acc.clone());
        for (a, b) in acc.iter_mut().zip(&chunk_bits[c]) {
            *a |= b;
        }
    }
    let keeps: Vec<Vec<usize>> = (0..nch)
        .into_par_iter()
        .map(|c| {
            let mut seen = prefix[c].clone();
            let mut keep = Vec::new();
            for (i, x) in v[(c * span).min(n)..((c + 1) * span).min(n)].iter().enumerate() {
                let b = bit(x);
                let (w, m) = (b / 64, 1u64 << (b % 64));
                if seen[w] & m == 0 {
                    seen[w] |= m;
                    keep.push(c * span + i);
                }
            }
            keep
        })
        .collect();
    Some(keeps.into_iter().flatten().collect())
}

/// First-occurrence row indices of the distinct values of one column, in first-seen order.
///
/// Radix path (same shape as `count_distinct` / `group_highcard`): hash every row,
/// scatter (hash, row) into 256 top-byte buckets (rows stay in ascending order inside
/// a bucket), dedup per bucket with a small open-addressing table keeping the first
/// row per hash, then restore first-seen order through a bitmap scan. The previous
/// per-chunk HashMap tree-merge re-inserted every distinct value several times into
/// cache-cold tables and serially sorted the keep list: ~165ms for SELECT DISTINCT
/// over 500k distinct strings in 1M rows, where hashing itself is a few ms.
/// Hashes go through a bijective splitmix64 finalizer first, so bucket distribution
/// is uniform for every column type (wide ints, float keys, dictionary codes have
/// clustered top bytes) while hash equality is preserved exactly. NULLs are handled
/// out of band (first NULL row only), so no hash value is reserved as a sentinel.
fn distinct_keep_single(col: &Column) -> Vec<usize> {
    let n = col.data.len();
    if let ColumnData::Int64(v) = &col.data {
        if let Some(keep) = distinct_keep_int_narrow(v) {
            return keep;
        }
    }
    if n > u32::MAX as usize {
        // representative rows are u32 in the radix path; fall back to the hash-map merge
        return distinct_keep_single_slow(col);
    }
    #[inline]
    fn mix(mut h: u64) -> u64 {
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^ (h >> 31)
    }
    const BUCKETS: usize = 256;
    let nch = (rayon::current_num_threads() * 2).max(1);
    let span = n.div_ceil(nch).max(1);
    // phase 1: hash every row and count bucket sizes in the same pass
    let mut keys: Vec<u64> = vec![0; n];
    let mut nulls: Vec<u8> = vec![0; n];
    let chunk_info: Vec<([u32; BUCKETS], u32)> = keys
        .par_chunks_mut(span)
        .zip(nulls.par_chunks_mut(span))
        .enumerate()
        .map(|(c, (kch, nch_nulls))| {
            let lo = c * span;
            let mut counts = [0u32; BUCKETS];
            let mut first_null = u32::MAX;
            for (i, (k, is_null)) in kch.iter_mut().zip(nch_nulls.iter_mut()).enumerate() {
                match cell_hash(&col.data, lo + i) {
                    Some(h) => {
                        let m = mix(h);
                        *k = m;
                        counts[(m >> 56) as usize] += 1;
                    }
                    None => {
                        *is_null = 1;
                        if first_null == u32::MAX {
                            first_null = (lo + i) as u32;
                        }
                    }
                }
            }
            (counts, first_null)
        })
        .collect();
    let first_null = chunk_info.iter().map(|&(_, f)| f).min().unwrap_or(u32::MAX);
    let nch = chunk_info.len();
    let mut seg = vec![0usize; BUCKETS * nch + 1];
    {
        let mut at = 0usize;
        for b in 0..BUCKETS {
            for c in 0..nch {
                seg[b * nch + c] = at;
                at += chunk_info[c].0[b] as usize;
            }
        }
        seg[BUCKETS * nch] = at;
    }
    let total = seg[BUCKETS * nch];
    let mut flat: Vec<(u64, u32)> = Vec::with_capacity(total);
    struct Scatter(*mut (u64, u32));
    // SAFETY: chunks write disjoint segment ranges (see seg construction).
    unsafe impl Sync for Scatter {}
    impl Scatter {
        // SAFETY: caller guarantees the index is in bounds and written by one thread only.
        unsafe fn write(&self, at: usize, v: (u64, u32)) {
            unsafe {
                *self.0.add(at) = v;
            }
        }
    }
    let scatter = Scatter(flat.as_mut_ptr());
    keys.par_chunks(span).zip(nulls.par_chunks(span)).enumerate().for_each(|(c, (ch, nch_nulls))| {
        let mut cur: [usize; BUCKETS] = std::array::from_fn(|b| seg[b * nch + c]);
        let lo = c * span;
        for (i, (&k, &is_null)) in ch.iter().zip(nch_nulls).enumerate() {
            if is_null != 0 {
                continue;
            }
            let b = (k >> 56) as usize;
            // SAFETY: cur[b] stays inside chunk c's segment of bucket b.
            unsafe {
                scatter.write(cur[b], (k, (lo + i) as u32));
            }
            cur[b] += 1;
        }
    });
    // SAFETY: the scatter wrote every slot below `total` exactly once (segment sizes come
    // from counts of the same rows), so all total elements are initialised.
    unsafe {
        flat.set_len(total);
    }
    drop(keys);
    drop(nulls);
    drop(chunk_info);
    // phase 2: per bucket, first row per hash. Bucket rows arrive in ascending row
    // order, so the first insertion of a hash carries its first-seen row.
    let per_bucket: Vec<Vec<u32>> = (0..BUCKETS)
        .into_par_iter()
        .map(|b| {
            let rows = &flat[seg[b * nch]..seg[(b + 1) * nch]];
            if rows.is_empty() {
                return Vec::new();
            }
            let cap = (rows.len() * 2 + 16).next_power_of_two();
            let mask = cap - 1;
            let mut tkeys = vec![0u64; cap];
            let mut treps = vec![u32::MAX; cap];
            let mut reps: Vec<u32> = Vec::with_capacity(rows.len() / 2 + 16);
            for &(k, r) in rows {
                let mut at = ((k >> 32) as usize) & mask;
                loop {
                    if treps[at] == u32::MAX {
                        tkeys[at] = k;
                        treps[at] = r;
                        reps.push(r);
                        break;
                    }
                    if tkeys[at] == k {
                        break;
                    }
                    at = (at + 1) & mask;
                }
            }
            reps
        })
        .collect();
    drop(flat);
    drop(seg);
    // phase 3: first-seen order via bitmap + parallel compaction (no sort)
    let mut is_first = vec![0u8; n];
    for reps in &per_bucket {
        for &r in reps {
            is_first[r as usize] = 1;
        }
    }
    if first_null != u32::MAX {
        is_first[first_null as usize] = 1;
    }
    is_first
        .par_chunks(1 << 16)
        .enumerate()
        .flat_map_iter(|(ci, ch)| {
            let base = ci * (1 << 16);
            ch.iter().enumerate().filter(|(_, &x)| x != 0).map(move |(i, _)| base + i)
        })
        .collect()
}

/// Hash-map merge fallback for inputs too large for u32 representative rows.
fn distinct_keep_single_slow(col: &Column) -> Vec<usize> {
    let n = col.data.len();
    let nch = rayon::current_num_threads().max(1) * 2;
    let span = n.div_ceil(nch).max(1);
    let chunks: Vec<HashMap<(u64, bool), usize, BuildHasherDefault<FxHasher>>> = (0..nch)
        .into_par_iter()
        .map(|c| {
            let (lo, hi) = ((c * span).min(n), ((c + 1) * span).min(n));
            let mut map: HashMap<(u64, bool), usize, BuildHasherDefault<FxHasher>> = HashMap::default();
            for r in lo..hi {
                let k = match cell_hash(&col.data, r) {
                    Some(h) => (h, false),
                    None => (0, true),
                };
                map.entry(k).or_insert(r);
            }
            map
        })
        .collect();
    fn merge_maps(
        a: HashMap<(u64, bool), usize, BuildHasherDefault<FxHasher>>,
        b: HashMap<(u64, bool), usize, BuildHasherDefault<FxHasher>>,
    ) -> HashMap<(u64, bool), usize, BuildHasherDefault<FxHasher>> {
        let (mut big, small) = if a.len() >= b.len() { (a, b) } else { (b, a) };
        for (k, r) in small {
            let e = big.entry(k).or_insert(r);
            if r < *e {
                *e = r;
            }
        }
        big
    }
    let mut chunks = chunks;
    while chunks.len() > 1 {
        let mut pairs: Vec<_> = Vec::with_capacity(chunks.len() / 2);
        let mut it = chunks.into_iter();
        loop {
            match (it.next(), it.next()) {
                (Some(a), Some(b)) => pairs.push((a, b)),
                (Some(a), None) => {
                    pairs.push((a, HashMap::default()));
                    break;
                }
                _ => break,
            }
        }
        chunks = pairs.into_par_iter().map(|(a, b)| merge_maps(a, b)).collect();
    }
    let first = chunks.pop().unwrap_or_default();
    let mut keep: Vec<usize> = first.values().copied().collect();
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
        // the general tail names plain columns qualified (t.g), as load_table does
        chosen.push((
            col,
            pa.clone().unwrap_or_else(|| {
                if col.name.contains('.') {
                    col.name.clone()
                } else {
                    format!("{alias}.{}", col.name)
                }
            }),
        ));
    }
    let keep: Vec<usize> = if chosen.len() == 1 {
        distinct_keep_single(chosen[0].0)
    } else {
        // multi-column: 128-bit row hash in parallel, sort, first row per hash
        let n = src.num_rows;
        let mut pairs: Vec<(u128, u32)> = (0..n)
            .into_par_iter()
            .map(|r| {
                let mut h: u128 = 0xcbf29ce484222325_cbf29ce484222325u128;
                for (ci, (col, _)) in chosen.iter().enumerate() {
                    let v = cell_hash(&col.data, r).unwrap_or(0);
                    let tag = if cell_hash(&col.data, r).is_none() { 0u128 } else { (ci as u128) + 1 };
                    h = h
                        .wrapping_add(v as u128 | (tag << 64))
                        .wrapping_mul(0x9e3779b97f4a7c15_f39cc0605cedc835u128)
                        .rotate_left(((ci as u32 * 13 + 7) % 127) as u32);
                }
                (h, r as u32)
            })
            .collect();
        pairs.par_sort_unstable();
        let mut keep: Vec<usize> = Vec::new();
        let mut prev: Option<u128> = None;
        for (h, r) in pairs {
            if prev != Some(h) {
                keep.push(r as usize);
                prev = Some(h);
            }
        }
        keep.sort_unstable();
        keep
    };
    let columns =
        chosen.iter().map(|(col, name)| Column { name: name.clone(), data: gather_col(&col.data, &keep) }).collect();
    Some(DataBlock { columns, num_rows: keep.len() })
}

#[derive(Clone, Copy, PartialEq)]
enum SimpleKind {
    CountStar,
    CountCol,
    SumInt,
    MinInt,
    MaxInt,
}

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
                for (d, &i) in dst.iter_mut().zip(src) {
                    *d = v.get(i).and_then(|x| x.clone());
                }
            });
            ColumnData::Str(out)
        }
        _ => gcol.data.take_rows(keep),
    }
}

fn group_highcard(gcol: &Column, group_out: &str, aggs: &[Option<SimpleAgg>], n: usize) -> Option<DataBlock> {
    // StrDict codes are small integers: their hash top bits are all zero, so bucket
    // partitioning degenerates. Dictionary groups belong to the fused path.
    if matches!(gcol.data, ColumnData::StrDict { .. }) {
        return None;
    }
    // compact state width: only non-COUNT(*) aggregates need vals/cnts slots
    let slot: Vec<Option<usize>> = {
        let mut next = 0;
        aggs.iter()
            .map(|a| match a {
                Some(sa) if sa.kind != SimpleKind::CountStar => {
                    let s = next;
                    next += 1;
                    Some(s)
                }
                _ => None,
            })
            .collect()
    };
    let na = slot.iter().flatten().count();
    // compact aggregate plan: (kind, int column) per state slot, resolved once so the
    // per-row loop carries no Option/enumerate overhead
    let plan: Vec<(SimpleKind, &Vec<Option<i64>>)> = aggs
        .iter()
        .zip(&slot)
        .filter_map(|(a, s)| match (a, s) {
            (Some(sa), Some(_)) => match sa.col {
                Some(col) => match &col.data {
                    ColumnData::Int64(v) => Some((sa.kind, v)),
                    _ => None,
                },
                None => None,
            },
            _ => None,
        })
        .collect();
    if plan.len() != na {
        return None;
    }
    let minmax_init: Vec<(usize, i64)> = plan
        .iter()
        .enumerate()
        .filter_map(|(sl, (k, _))| match k {
            SimpleKind::MinInt => Some((sl, i64::MAX)),
            SimpleKind::MaxInt => Some((sl, i64::MIN)),
            _ => None,
        })
        .collect();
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
    let counts: Vec<[u32; BUCKETS]> = keys
        .par_chunks(span)
        .map(|ch| {
            let mut c = [0u32; BUCKETS];
            for &k in ch {
                c[(k >> 56) as usize] += 1;
            }
            c
        })
        .collect();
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
    struct Scatter(*mut (u64, u32));
    // SAFETY: chunks write disjoint segment ranges (see seg construction).
    unsafe impl Sync for Scatter {}
    impl Scatter {
        // SAFETY: caller guarantees the index is in bounds and written by one thread only.
        unsafe fn write(&self, at: usize, v: (u64, u32)) {
            unsafe {
                *self.0.add(at) = v;
            }
        }
    }
    let scatter = Scatter(flat.as_mut_ptr());
    keys.par_chunks(span).enumerate().for_each(|(c, ch)| {
        let mut cur: [usize; BUCKETS] = std::array::from_fn(|b| seg[b * nch + c]);
        let lo = c * span;
        for (i, &k) in ch.iter().enumerate() {
            let b = (k >> 56) as usize;
            // SAFETY: cur[b] stays inside chunk c's segment of bucket b.
            unsafe {
                scatter.write(cur[b], (k, (lo + i) as u32));
            }
            cur[b] += 1;
        }
    });
    // SAFETY: the scatter wrote every slot below `n` exactly once (segment sizes come
    // from counts of the same rows), so all n elements are initialised.
    unsafe {
        flat.set_len(n);
    }
    drop(keys);
    drop(counts);
    // phase 2: per bucket, aggregate into flat arrays (rep, count) per group; vals/cnts are
    // groups x aggs, no per-group allocation. A small open-addressing table keyed by the
    // already-uniform group hash (no rehashing, no HashMap growth) maps key -> group.
    // Bucket rows arrive in ascending row order (chunks in order, rows ascending inside),
    // so a group's first row is its representative.
    type BucketOut = (Vec<(u32, u32)>, Vec<i64>, Vec<u32>, bool);
    let per_bucket: Vec<BucketOut> = (0..BUCKETS)
        .into_par_iter()
        .map(|b| {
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
                                        while ng[a2] != u32::MAX {
                                            a2 = (a2 + 1) & nmask;
                                        }
                                        nk[a2] = k2;
                                        ng[a2] = g2;
                                    }
                                }
                                tkeys = nk;
                                tgis = ng;
                                cap = ncap;
                                mask = nmask;
                            }
                            vals.resize(vals.len() + na, 0);
                            cnts.resize(cnts.len() + na, 0);
                            for &(sl, init) in &minmax_init {
                                vals[gi * na + sl] = init;
                            }
                            break gi;
                        }
                        if tkeys[at] == k {
                            break g as usize;
                        }
                        at = (at + 1) & mask;
                    };
                    groups[gi].1 += 1;
                    // single-aggregate shapes (SUM(v), COUNT(v), ...) skip the plan loop
                    if na == 1 {
                        let (kind, col) = plan[0];
                        if let Some(x) = col[r as usize] {
                            cnts[gi] += 1;
                            match kind {
                                SimpleKind::SumInt => match vals[gi].checked_add(x) {
                                    Some(v) => vals[gi] = v,
                                    None => sum_overflow = true,
                                },
                                SimpleKind::MinInt => {
                                    if x < vals[gi] {
                                        vals[gi] = x;
                                    }
                                }
                                SimpleKind::MaxInt => {
                                    if x > vals[gi] {
                                        vals[gi] = x;
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else {
                        for (sl, (kind, col)) in plan.iter().enumerate() {
                            if let Some(x) = col[r as usize] {
                                cnts[gi * na + sl] += 1;
                                match kind {
                                    SimpleKind::SumInt => match vals[gi * na + sl].checked_add(x) {
                                        Some(v) => vals[gi * na + sl] = v,
                                        None => sum_overflow = true,
                                    },
                                    SimpleKind::MinInt => {
                                        if x < vals[gi * na + sl] {
                                            vals[gi * na + sl] = x;
                                        }
                                    }
                                    SimpleKind::MaxInt => {
                                        if x > vals[gi * na + sl] {
                                            vals[gi * na + sl] = x;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            let overflow = sum_overflow;
            (groups, vals, cnts, overflow)
        })
        .collect();
    drop(flat);
    drop(seg);
    if per_bucket.iter().any(|b| b.3) {
        return None;
    }
    // first-appearance order without flattening the buckets: scatter packed
    // (bucket, group) by representative row and scan in row order
    if per_bucket.iter().any(|b| b.0.len() >= (1 << 23)) {
        return None;
    }
    let mut by_rep: Vec<i32> = vec![-1; n];
    for (b, (groups, _, _, _)) in per_bucket.iter().enumerate() {
        for (gi, &(rep, _)) in groups.iter().enumerate() {
            by_rep[rep as usize] = ((b as i32) << 23) | gi as i32;
        }
    }
    let order: Vec<i32> =
        by_rep.par_chunks(1 << 16).flat_map_iter(|ch| ch.iter().copied().filter(|&x| x >= 0)).collect();
    drop(by_rep);
    let keep: Vec<usize> =
        order.par_iter().map(|&x| per_bucket[(x >> 23) as usize].0[(x & 0x7f_ffff) as usize].0 as usize).collect();
    let mut out: Vec<Column> = Vec::with_capacity(aggs.len());
    for (ai, a) in aggs.iter().enumerate() {
        match a {
            None => out.push(Column { name: group_out.to_string(), data: gather_group_col(gcol, &keep) }),
            Some(sa) => {
                let sl = slot[ai].unwrap_or(0);
                let data: Vec<Option<i64>> = order
                    .par_iter()
                    .map(|&x| {
                        let (b, gi) = ((x >> 23) as usize, (x & 0x7f_ffff) as usize);
                        let (groups, vals, cnts, _) = &per_bucket[b];
                        match sa.kind {
                            SimpleKind::CountStar => Some(groups[gi].1 as i64),
                            SimpleKind::CountCol => Some(cnts[gi * na + sl] as i64),
                            SimpleKind::SumInt | SimpleKind::MinInt | SimpleKind::MaxInt => {
                                if cnts[gi * na + sl] == 0 {
                                    None
                                } else {
                                    Some(vals[gi * na + sl])
                                }
                            }
                        }
                    })
                    .collect();
                out.push(Column { name: sa.name.clone(), data: ColumnData::Int64(data) });
            }
        }
    }
    Some(DataBlock { columns: out, num_rows: order.len() })
}

/// GROUP BY <one plain column> with COUNT(DISTINCT <plain column>) (and optionally COUNT(*)):
/// sort (group hash, value hash) pairs in parallel and count unique values per group.
/// GROUP BY <narrow int col> with COUNT(*)/COUNT(col)/SUM/MIN/MAX over int columns.
/// Bucket 0 is the NULL group, bucket b>0 is value lo+b-1. Per-chunk aggregate arrays
/// merge in parallel; group order is first appearance (first-occurrence rows from the
/// same bitset prefix trick as SELECT DISTINCT), matching the fused path's order.
fn group_narrow_int(
    gv: &[Option<i64>],
    group_out: &str,
    aggs: &[Option<SimpleAgg>],
    n: usize,
    lo: i64,
    hi: i64,
) -> Option<DataBlock> {
    let range = if lo > hi { 0 } else { (hi as i128 - lo as i128 + 1) as usize };
    if range > (1 << 15) {
        return None;
    }
    let nb = range + 1;
    // aggregate slots: (kind, values) for non-COUNT(*) projections
    let plan: Vec<(SimpleKind, &[Option<i64>])> = aggs
        .iter()
        .flatten()
        .filter(|a| a.kind != SimpleKind::CountStar)
        .map(|a| match a.col {
            Some(c) => match &c.data {
                ColumnData::Int64(v) => Some((a.kind, v.as_slice())),
                _ => None,
            },
            None => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if plan.len() > 4 {
        return None;
    }
    let na = plan.len();
    let bucket = |x: &Option<i64>| match x {
        None => 0,
        Some(v) => v.wrapping_sub(lo) as usize + 1,
    };
    let nch = (rayon::current_num_threads() * 2).max(1);
    let span = n.div_ceil(nch).max(1);
    // per chunk: row counts, per-slot (non-NULL count, i128 value), seen bitset
    let words = nb.div_ceil(64);
    let chunks: Vec<(Vec<u64>, Vec<(u64, i128)>, Vec<u64>)> = (0..nch)
        .into_par_iter()
        .map(|c| {
            let mut cnt = vec![0u64; nb];
            let mut vals = vec![(0u64, 0i128); nb * na];
            let mut bits = vec![0u64; words];
            for r in (c * span).min(n)..((c + 1) * span).min(n) {
                let b = bucket(&gv[r]);
                cnt[b] += 1;
                bits[b / 64] |= 1u64 << (b % 64);
                for (si, (kind, v)) in plan.iter().enumerate() {
                    if let Some(x) = v[r] {
                        let e = &mut vals[b * na + si];
                        match kind {
                            SimpleKind::CountCol => {}
                            SimpleKind::SumInt => e.1 += x as i128,
                            SimpleKind::MinInt => {
                                if e.0 == 0 || (x as i128) < e.1 {
                                    e.1 = x as i128;
                                }
                            }
                            SimpleKind::MaxInt => {
                                if e.0 == 0 || (x as i128) > e.1 {
                                    e.1 = x as i128;
                                }
                            }
                            SimpleKind::CountStar => unreachable!(),
                        }
                        e.0 += 1;
                    }
                }
            }
            (cnt, vals, bits)
        })
        .collect();
    // first-appearance order via prefix-OR bitsets
    let mut prefix: Vec<Vec<u64>> = Vec::with_capacity(nch);
    let mut acc = vec![0u64; words];
    for c in 0..nch {
        prefix.push(acc.clone());
        for (a, b) in acc.iter_mut().zip(&chunks[c].2) {
            *a |= b;
        }
    }
    let firsts: Vec<Vec<(usize, usize)>> = (0..nch)
        .into_par_iter()
        .map(|c| {
            let mut seen = prefix[c].clone();
            let mut out = Vec::new();
            for r in (c * span).min(n)..((c + 1) * span).min(n) {
                let b = bucket(&gv[r]);
                let (w, m) = (b / 64, 1u64 << (b % 64));
                if seen[w] & m == 0 {
                    seen[w] |= m;
                    out.push((r, b));
                }
            }
            out
        })
        .collect();
    let order: Vec<usize> = firsts.into_iter().flatten().map(|(_, b)| b).collect();
    // merge chunk aggregates for the groups that appear
    let mut cnt = vec![0u64; nb];
    let mut vals = vec![(0u64, 0i128); nb * na];
    for (ccnt, cvals, _) in &chunks {
        for b in 0..nb {
            cnt[b] += ccnt[b];
        }
        for (i, e) in cvals.iter().enumerate() {
            if e.0 == 0 {
                continue;
            }
            let m = &mut vals[i];
            match plan[i % na.max(1)].0 {
                SimpleKind::MinInt => {
                    if m.0 == 0 || e.1 < m.1 {
                        m.1 = e.1;
                    }
                }
                SimpleKind::MaxInt => {
                    if m.0 == 0 || e.1 > m.1 {
                        m.1 = e.1;
                    }
                }
                _ => m.1 += e.1,
            }
            m.0 += e.0;
        }
    }
    let mut si = 0usize;
    let mut out: Vec<Column> = Vec::with_capacity(aggs.len());
    for a in aggs {
        match a {
            None => out.push(Column {
                name: group_out.to_string(),
                data: ColumnData::Int64(
                    order.iter().map(|&b| if b == 0 { None } else { Some(lo + b as i64 - 1) }).collect(),
                ),
            }),
            Some(sa) => {
                let data: Vec<Option<i64>> = match sa.kind {
                    SimpleKind::CountStar => order.iter().map(|&b| Some(cnt[b] as i64)).collect(),
                    kind => {
                        let s = si;
                        si += 1;
                        let mut col = Vec::with_capacity(order.len());
                        for &b in &order {
                            let (c, v) = vals[b * na + s];
                            col.push(match kind {
                                SimpleKind::CountCol => Some(c as i64),
                                // SUM overflow / all-NULL semantics belong to the ordinary path
                                _ if c == 0 => None,
                                _ if v < i64::MIN as i128 || v > i64::MAX as i128 => return None,
                                _ => Some(v as i64),
                            });
                        }
                        col
                    }
                };
                out.push(Column { name: sa.name.clone(), data: ColumnData::Int64(data) });
            }
        }
    }
    Some(DataBlock { columns: out, num_rows: order.len() })
}

/// GROUP BY <wide-range integer col> (range past the narrow counting arrays, up to ~2 rows
/// per group slot) with COUNT(*)/COUNT(col)/SUM/MIN/MAX over integer columns. The fused
/// path hashes/interns every group and materialises 500k group rows through its general
/// output machinery; here rows are radix-scattered by key bucket into contiguous key
/// segments and each segment aggregates by direct array indexing — no hash table, no
/// per-group allocation. Group order is first appearance, as in the fused path.
/// SUM overflow returns None so the ordinary path keeps its exact semantics.
fn group_wide_int(
    gv: &[Option<i64>],
    group_out: &str,
    aggs: &[Option<SimpleAgg>],
    n: usize,
    lo: i64,
    hi: i64,
) -> Option<DataBlock> {
    if n > u32::MAX as usize {
        return None;
    }
    if lo > hi {
        return None;
    } // all-NULL key: the narrow path's single group
    let range = (hi as i128 - lo as i128 + 1) as usize;
    // sparse ranges belong to hashing: the counting arrays would dwarf the input
    if range <= (1 << 15) || range > (1 << 22) || range > n.saturating_mul(2) {
        return None;
    }
    let nb = range + 1; // bucket 0 = NULL group, bucket b>0 = value lo+b-1
    let plan: Vec<(SimpleKind, &[Option<i64>])> = aggs
        .iter()
        .flatten()
        .filter(|a| a.kind != SimpleKind::CountStar)
        .map(|a| match a.col {
            Some(c) => match &c.data {
                ColumnData::Int64(v) => Some((a.kind, v.as_slice())),
                _ => None,
            },
            None => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if plan.len() > 4 {
        return None;
    }
    let na = plan.len();
    let minmax_init: Vec<(usize, i64)> = plan
        .iter()
        .enumerate()
        .filter_map(|(sl, (k, _))| match k {
            SimpleKind::MinInt => Some((sl, i64::MAX)),
            SimpleKind::MaxInt => Some((sl, i64::MIN)),
            _ => None,
        })
        .collect();
    // scatter (bucket, row) bucket-major straight from the key column, in two passes
    // over it rather than materialising a packed copy first (chunk segments keep
    // ascending row order, so a group's first row in its segment is its first appearance)
    let bucket_of = |x: &Option<i64>| -> usize {
        match x {
            None => 0,
            Some(v) => v.wrapping_sub(lo) as usize + 1,
        }
    };
    let bits = 64 - (range as u64).leading_zeros();
    let shift = bits.saturating_sub(6);
    let nseg = ((range >> shift) + 1).min(64);
    let nch = (rayon::current_num_threads() * 2).max(1);
    let span = n.div_ceil(nch).max(1);
    let counts: Vec<[u32; 64]> = gv
        .par_chunks(span)
        .map(|ch| {
            let mut c = [0u32; 64];
            for x in ch {
                c[bucket_of(x) >> shift] += 1;
            }
            c
        })
        .collect();
    let nch = counts.len();
    let mut seg = vec![0usize; nseg * nch + 1];
    {
        let mut at = 0usize;
        for s in 0..nseg {
            for c in 0..nch {
                seg[s * nch + c] = at;
                at += counts[c][s] as usize;
            }
        }
        seg[nseg * nch] = at;
    }
    let mut flat: Vec<u64> = Vec::with_capacity(n);
    struct Scatter(*mut u64);
    // SAFETY: chunks write disjoint segment ranges (see seg construction).
    unsafe impl Sync for Scatter {}
    impl Scatter {
        // SAFETY: caller guarantees the index is in bounds and written by one thread only.
        unsafe fn write(&self, at: usize, v: u64) {
            unsafe {
                *self.0.add(at) = v;
            }
        }
    }
    let scatter = Scatter(flat.as_mut_ptr());
    gv.par_chunks(span).enumerate().for_each(|(c, ch)| {
        let mut cur: [usize; 64] = std::array::from_fn(|s| if s < nseg { seg[s * nch + c] } else { 0 });
        for (i, x) in ch.iter().enumerate() {
            let b = bucket_of(x);
            let s = b >> shift;
            // SAFETY: cur[s] stays inside chunk c's segment of bucket-segment s.
            unsafe {
                scatter.write(cur[s], ((b as u64) << 32) | (c * span + i) as u64);
            }
            cur[s] += 1;
        }
    });
    // SAFETY: the scatter wrote every slot below `n` exactly once (segment sizes come
    // from counts of the same rows), so all n elements are initialised.
    unsafe {
        flat.set_len(n);
    }
    drop(counts);
    // per segment: direct-indexed counting arrays over its contiguous bucket range
    type SegOut = (usize, Vec<u32>, Vec<u32>, Vec<i64>, Vec<u32>, bool);
    let per_seg: Vec<SegOut> = (0..nseg)
        .into_par_iter()
        .map(|s| {
            let bucket_lo = s << shift;
            let bucket_hi = ((s + 1) << shift).min(nb);
            let width = bucket_hi - bucket_lo;
            let mut cnt = vec![0u32; width];
            let mut first = vec![u32::MAX; width];
            let mut vals = vec![0i64; width * na];
            let mut cnts = vec![0u32; width * na];
            for local in 0..width {
                for &(sl, init) in &minmax_init {
                    vals[local * na + sl] = init;
                }
            }
            let mut overflow = false;
            for &p in &flat[seg[s * nch]..seg[(s + 1) * nch]] {
                let local = (p >> 32) as usize - bucket_lo;
                let r = p as u32;
                if cnt[local] == 0 {
                    first[local] = r;
                }
                cnt[local] += 1;
                if na == 1 {
                    let (kind, col) = plan[0];
                    if let Some(x) = col[r as usize] {
                        cnts[local] += 1;
                        match kind {
                            SimpleKind::SumInt => match vals[local].checked_add(x) {
                                Some(v) => vals[local] = v,
                                None => overflow = true,
                            },
                            SimpleKind::MinInt => {
                                if x < vals[local] {
                                    vals[local] = x;
                                }
                            }
                            SimpleKind::MaxInt => {
                                if x > vals[local] {
                                    vals[local] = x;
                                }
                            }
                            _ => {}
                        }
                    }
                } else {
                    for (sl, (kind, col)) in plan.iter().enumerate() {
                        if let Some(x) = col[r as usize] {
                            cnts[local * na + sl] += 1;
                            match kind {
                                SimpleKind::SumInt => match vals[local * na + sl].checked_add(x) {
                                    Some(v) => vals[local * na + sl] = v,
                                    None => overflow = true,
                                },
                                SimpleKind::MinInt => {
                                    if x < vals[local * na + sl] {
                                        vals[local * na + sl] = x;
                                    }
                                }
                                SimpleKind::MaxInt => {
                                    if x > vals[local * na + sl] {
                                        vals[local * na + sl] = x;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            (bucket_lo, cnt, first, vals, cnts, overflow)
        })
        .collect();
    drop(flat);
    drop(seg);
    if per_seg.iter().any(|s| s.5) {
        return None;
    }
    // first-appearance order: scatter bucket by representative row, scan in row order
    let mut by_rep: Vec<i32> = vec![-1; n];
    for (bucket_lo, cnt, first, _, _, _) in &per_seg {
        for (local, &c) in cnt.iter().enumerate() {
            if c > 0 {
                by_rep[first[local] as usize] = (bucket_lo + local) as i32;
            }
        }
    }
    let order: Vec<i32> =
        by_rep.par_chunks(1 << 16).flat_map_iter(|ch| ch.iter().copied().filter(|&x| x >= 0)).collect();
    drop(by_rep);
    let seg_at = |b: usize| -> (usize, usize) {
        let s = b >> shift;
        (s, b - per_seg[s].0)
    };
    let mut si = 0usize;
    let mut out: Vec<Column> = Vec::with_capacity(aggs.len());
    for a in aggs {
        match a {
            None => out.push(Column {
                name: group_out.to_string(),
                data: ColumnData::Int64(
                    order.par_iter().map(|&b| if b == 0 { None } else { Some(lo + b as i64 - 1) }).collect(),
                ),
            }),
            Some(sa) => {
                let data: Vec<Option<i64>> = match sa.kind {
                    SimpleKind::CountStar => order
                        .par_iter()
                        .map(|&b| {
                            let (s, local) = seg_at(b as usize);
                            Some(per_seg[s].1[local] as i64)
                        })
                        .collect(),
                    kind => {
                        let sl = si;
                        si += 1;
                        order
                            .par_iter()
                            .map(|&b| {
                                let (s, local) = seg_at(b as usize);
                                let (_, _, _, vals, cnts, _) = &per_seg[s];
                                match kind {
                                    SimpleKind::CountCol => Some(cnts[local * na + sl] as i64),
                                    _ if cnts[local * na + sl] == 0 => None,
                                    _ => Some(vals[local * na + sl]),
                                }
                            })
                            .collect()
                    }
                };
                out.push(Column { name: sa.name.clone(), data: ColumnData::Int64(data) });
            }
        }
    }
    crate::testing::WIDE_GROUP_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(DataBlock { columns: out, num_rows: order.len() })
}

fn group_count_distinct(stmt: &SelectStmt, src: &DataBlock, alias: &str) -> Option<DataBlock> {
    if stmt.group_by.len() != 1 {
        return None;
    }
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
                if !std::ptr::eq(col, gcol) || group_out.is_some() {
                    return None;
                }
                // the fused path names a plain group column qualified (t.g)
                group_out = Some(pa.clone().unwrap_or_else(|| {
                    if col.name.contains('.') {
                        col.name.clone()
                    } else {
                        format!("{alias}.{}", col.name)
                    }
                }));
                simple_aggs.push(None);
            }
            Expr::Agg { func: AggFunc::CountDistinct, expr: inner } => {
                if distinct_col.is_some() {
                    return None;
                }
                let (written, col) = plain_col(inner, src, alias)?;
                let bare = written.rsplit('.').next().unwrap_or(&written);
                distinct_col = Some((col, pa.clone().unwrap_or_else(|| format!("CountDistinct({bare})"))));
                simple_aggs.push(None);
            }
            Expr::Agg { func: AggFunc::Count, expr: inner } if is_star(inner) => {
                if count_star.is_some() {
                    return None;
                }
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
                if !matches!(col.data, ColumnData::Int64(_)) {
                    return None;
                }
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
    if distinct_col.is_some() && simple_aggs.iter().flatten().any(|a| a.kind != SimpleKind::CountStar) {
        return None;
    }
    let n = src.num_rows;
    if distinct_col.is_none() && is_textual(&gcol.data) {
        // low-cardinality text groups belong to the fused path; sample to decide
        let sample = n.min(16384);
        let mut seen: std::collections::HashSet<(u64, bool), BuildHasherDefault<FxHasher>> = Default::default();
        for r in 0..sample {
            seen.insert(match cell_hash(&gcol.data, r) {
                Some(h) => (h, false),
                None => (0, true),
            });
        }
        if seen.len() <= 2048 {
            return None;
        }
        // High-cardinality GROUP BY <text col> with COUNT(*)/COUNT(col)/SUM/MIN/MAX over
        // integer columns: hash-partition rows into buckets in parallel, sort and scan each
        // bucket in parallel, then restore first-appearance order by representative row.
        // A single global sort of 1M (hash, row) pairs plus a serial 500k-string gather
        // was the bottleneck (~144ms on 1M rows / 500k groups).
        if simple_aggs.iter().all(|a| a.is_none()) {
            return None;
        }
        return group_highcard(gcol, &group_out, &simple_aggs, n);
    }
    if distinct_col.is_none() {
        // GROUP BY one narrow-range integer column with COUNT/SUM/MIN/MAX over integer
        // columns: per-chunk counting arrays indexed by the key value, no hash interning
        // (the fused path hashes every row; 1000 groups over 1M rows was ~7ms vs DuckDB ~5)
        if let ColumnData::Int64(gv) = &gcol.data {
            if simple_aggs.iter().all(|a| a.is_none()) {
                return None;
            }
            let (lo, hi) = gv
                .par_iter()
                .filter_map(|x| *x)
                .fold(|| (i64::MAX, i64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)))
                .reduce(|| (i64::MAX, i64::MIN), |(a, b), (c, d)| (a.min(c), b.max(d)));
            return group_narrow_int(gv, &group_out, &simple_aggs, n, lo, hi)
                .or_else(|| group_wide_int(gv, &group_out, &simple_aggs, n, lo, hi));
        }
        return None;
    }
    let (vcol, distinct_name) = distinct_col?;
    // group hash per row (NULL group gets a sentinel that no real hash is remapped from:
    // cell_hash of a real value can be u64::MAX only for the integer -1 / float NaN key, so
    // carry the null flag in a second word of the pair key instead)
    let ghash: Vec<(u64, bool)> = (0..n)
        .into_par_iter()
        .map(|r| match cell_hash(&gcol.data, r) {
            Some(h) => (h, false),
            None => (0, true),
        })
        .collect();
    // first-appearance order of groups + representative row + row count
    let mut order: Vec<(u64, bool)> = Vec::new();
    let mut rep: HashMap<(u64, bool), usize, BuildHasherDefault<FxHasher>> = HashMap::default();
    let mut rows_per: HashMap<(u64, bool), i64, BuildHasherDefault<FxHasher>> = HashMap::default();
    for (r, &g) in ghash.iter().enumerate() {
        if !rep.contains_key(&g) {
            rep.insert(g, r);
            order.push(g);
        }
        *rows_per.entry(g).or_insert(0) += 1;
    }
    // unique (group, value) pairs among non-NULL values
    let mut pairs: Vec<((u64, bool), u64)> =
        (0..n).into_par_iter().filter_map(|r| cell_hash(&vcol.data, r).map(|vh| (ghash[r], vh))).collect();
    pairs.par_sort_unstable();
    pairs.dedup();
    let mut distinct_per: HashMap<(u64, bool), i64, BuildHasherDefault<FxHasher>> = HashMap::default();
    for (g, _) in &pairs {
        *distinct_per.entry(*g).or_insert(0) += 1;
    }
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
                data: ColumnData::Int64(
                    order.iter().map(|g| Some(distinct_per.get(g).copied().unwrap_or(0))).collect(),
                ),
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
        ColumnData::Str(v) => {
            // preallocated chunked gather: deterministic chunks, sequential writes,
            // no rayon collect machinery over hundreds of thousands of clones
            let mut out: Vec<Option<String>> = vec![None; idx.len()];
            out.par_chunks_mut(8192).zip(idx.par_chunks(8192)).for_each(|(dst, src)| {
                for (d, &i) in dst.iter_mut().zip(src) {
                    *d = v.get(i).and_then(|x| x.clone());
                }
            });
            ColumnData::Str(out)
        }
        ColumnData::StrDict { codes, dict } => {
            ColumnData::StrDict { codes: idx.par_iter().map(|&r| codes[r]).collect(), dict: dict.clone() }
        }
    }
}

/// SELECT <plain cols>, ROW_NUMBER() OVER (PARTITION BY <plain cols> ORDER BY <plain cols>)
/// FROM one table, computed on the borrowed table: the general path clones the needed
/// columns first, then clones/gathers/drops several 1M-row intermediates around the same
/// row_number_typed computation (~40ms of the window_top3 hole). Output rows leave in
/// last-window order, exactly as the general tail orders them. Anything else: None.
pub(crate) fn try_window_borrowed(
    stmt: &SelectStmt,
    src: &DataBlock,
    alias: &str,
    conjuncts: &[Expr],
) -> Option<DataBlock> {
    if src.num_rows < MIN_ROWS
        || crate::testing::no_distinct_fast()
        || crate::testing::force_general()
        || crate::testing::no_fast_window()
        || crate::testing::no_typed_sort()
        || crate::testing::no_window_order()
    {
        return None;
    }
    if !stmt.joins.is_empty()
        || !conjuncts.is_empty()
        || stmt.where_clause.is_some()
        || stmt.having.is_some()
        || stmt.qualify.is_some()
        || !stmt.windows.is_empty()
        || stmt.pivot.is_some()
        || stmt.unpivot.is_some()
        || !stmt.lateral_views.is_empty()
        || !stmt.set_ops.is_empty()
        || stmt.grouping != Grouping::Plain
        || !stmt.group_exprs.is_empty()
        || stmt.distinct
        || !stmt.group_by.is_empty()
        || !stmt.order_by.is_empty()
        || stmt.limit.is_some()
        || stmt.offset.is_some()
    {
        return None;
    }
    let n = src.num_rows;
    enum Proj<'a> {
        Col(&'a Column, String),
        Rn(ColumnData, String),
    }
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
                if spec.base.is_some() || spec.frame.is_some() {
                    return None;
                }
                let name = pa.clone()?;
                let pcols: Vec<Option<&ColumnData>> = spec
                    .partition_by
                    .iter()
                    .map(|e| plain_col(e, src, alias).map(|(_, c)| &c.data))
                    .collect::<Option<Vec<_>>>()?
                    .into_iter()
                    .map(Some)
                    .collect();
                let ocols: Vec<Option<&ColumnData>> = spec
                    .order_by
                    .iter()
                    .map(|o| plain_col(&o.expr, src, alias).map(|(_, c)| &c.data))
                    .collect::<Option<Vec<_>>>()?
                    .into_iter()
                    .map(Some)
                    .collect();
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
        let items: Vec<OrderByItem> = spec
            .partition_by
            .iter()
            .map(|e| OrderByItem { expr: e.clone(), col: String::new(), desc: false, nulls_first: None })
            .collect();
        let pkeys: Vec<crate::window::KeyIn> = spec
            .partition_by
            .iter()
            .map(|e| plain_col(e, src, alias).map(|(_, c)| crate::window::KeyIn::Col(&c.data)))
            .collect::<Option<_>>()?;
        crate::window::order_from_parts(&parts, &pkeys, &items, items.len(), n)?
    };
    let columns: Vec<Column> = projs
        .into_iter()
        .map(|p| match p {
            Proj::Col(col, name) => Column { name, data: gather_col(&col.data, &order) },
            Proj::Rn(data, name) => Column { name, data: gather_col(&data, &order) },
        })
        .collect();
    Some(DataBlock { columns, num_rows: n })
}

/// Top-k pushdown for a ROW_NUMBER derived table: `SELECT .. FROM (SELECT <plain cols>,
/// ROW_NUMBER() OVER (PARTITION BY <int col> ORDER BY <int col>) AS rn FROM t) w WHERE rn <= k ..`.
/// The ordinary path materialises the whole 1M-row window result (partition sort of every
/// partition, gather of every column) and then throws all but k rows per partition away;
/// DuckDB's window sort does the same work in ~10ms where ours took >100ms on a wide order
/// range. Here each partition is scanned once keeping only its k best rows (stable: ties keep
/// row order, exactly the ROW_NUMBER order), and the outer statement then runs unchanged on
/// the pruned block (its `rn <= k` conjunct re-applies harmlessly). The pruned block is the
/// derived table filtered by that conjunct, in the same row order (partitions NULL-first then
/// ascending, window order inside), so every outer shape sees the same rows. Anything outside
/// the supported shape returns None and the ordinary path runs.
pub(crate) fn try_window_topk(
    outer: &SelectStmt,
    inner: &SelectStmt,
    ctx: &crate::executor::KqlContext,
) -> Option<DataBlock> {
    if crate::testing::no_window_topk()
        || crate::testing::no_distinct_fast()
        || crate::testing::force_general()
        || crate::testing::no_fast_window()
        || crate::testing::no_typed_sort()
        || crate::testing::no_window_order()
    {
        return None;
    }
    // outer WHERE conjuncts bounding a plain column: rn <= k / rn < k / rn = k (either side)
    let outer_alias = outer.from.alias.as_deref().unwrap_or(outer.from.name.as_str());
    let mut conj = Vec::new();
    crate::rewrite::split_conjuncts(outer.where_clause.as_ref()?, &mut conj);
    let mut bounds: Vec<(String, i64)> = Vec::new();
    for c in &conj {
        let Expr::BinOp { op, left, right } = c else { continue };
        let flip = |o: &BinOpKind| match o {
            BinOpKind::Gt => BinOpKind::Lt,
            BinOpKind::Ge => BinOpKind::Le,
            x => x.clone(),
        };
        let (name, op, k) = match (left.as_ref(), right.as_ref()) {
            (Expr::Col(n), Expr::Int(k)) => (n.clone(), op.clone(), *k),
            (Expr::QualCol(t, n), Expr::Int(k)) if t.eq_ignore_ascii_case(outer_alias) => (n.clone(), op.clone(), *k),
            (Expr::Int(k), Expr::Col(n)) => (n.clone(), flip(op), *k),
            (Expr::Int(k), Expr::QualCol(t, n)) if t.eq_ignore_ascii_case(outer_alias) => (n.clone(), flip(op), *k),
            _ => continue,
        };
        let k = match op {
            BinOpKind::Le | BinOpKind::Eq => k,
            BinOpKind::Lt => k - 1,
            _ => continue,
        };
        if (1..=1024).contains(&k) {
            bounds.push((name, k));
        }
    }
    if bounds.is_empty() {
        return None;
    }
    // inner shape: the same restrictions as try_window_borrowed, one plain table
    if !inner.joins.is_empty()
        || inner.where_clause.is_some()
        || inner.having.is_some()
        || inner.qualify.is_some()
        || !inner.windows.is_empty()
        || inner.pivot.is_some()
        || inner.unpivot.is_some()
        || !inner.lateral_views.is_empty()
        || !inner.set_ops.is_empty()
        || inner.grouping != Grouping::Plain
        || !inner.group_exprs.is_empty()
        || inner.distinct
        || !inner.distinct_on.is_empty()
        || !inner.group_by.is_empty()
        || !inner.order_by.is_empty()
        || inner.limit.is_some()
        || inner.offset.is_some()
        || inner.from.subquery.is_some()
        || inner.from.values.is_some()
    {
        return None;
    }
    let src = ctx.get(&inner.from.name)?;
    if src.num_rows < MIN_ROWS {
        return None;
    }
    let alias = inner.from.alias.as_deref().unwrap_or(inner.from.name.as_str());
    let n = src.num_rows;
    enum Proj<'a> {
        Col(&'a Column, String),
        Rn(String),
    }
    let mut projs: Vec<Proj> = Vec::with_capacity(inner.projections.len());
    let mut rn_spec: Option<&WindowSpec> = None;
    let mut rn_k: Option<i64> = None;
    for p in &inner.projections {
        let Projection::Expr { expr, alias: pa } = p else { return None };
        match expr {
            Expr::Col(_) | Expr::QualCol(..) => {
                let (_, col) = plain_col(expr, src, alias)?;
                let name = pa.clone().unwrap_or_else(|| col.name.clone());
                projs.push(Proj::Col(col, crate::general::bare_name(&name)));
            }
            Expr::Window { func: WindowFn::RowNumber, spec } => {
                if rn_spec.is_some() || spec.base.is_some() || spec.frame.is_some() {
                    return None;
                }
                let name = pa.clone()?;
                // the bound must name this column (derived-table names are the bare alias)
                let k = bounds.iter().filter(|(bn, _)| bn.eq_ignore_ascii_case(&name)).map(|(_, k)| *k).min()?;
                rn_spec = Some(spec);
                rn_k = Some(k);
                projs.push(Proj::Rn(crate::general::bare_name(&name)));
            }
            _ => return None,
        }
    }
    let spec = rn_spec?;
    let k = rn_k? as usize;
    if spec.partition_by.len() != 1 || spec.order_by.len() != 1 {
        return None;
    }
    let (_, pcol) = plain_col(&spec.partition_by[0], src, alias)?;
    let ColumnData::Int64(pvals) = &pcol.data else { return None };
    let item = &spec.order_by[0];
    let (_, ocol) = plain_col(&item.expr, src, alias)?;
    let ColumnData::Int64(ovals) = &ocol.data else { return None };
    // partitions by counting sort (NULL bucket first, then ascending: the derived table's order)
    let (rows, off) = crate::window::counting_rows_by_int(pvals, n)?;
    let nparts = off.len().saturating_sub(1);
    if nparts.saturating_mul(k) * 2 >= n {
        return None;
    } // pruning would keep half the table
    let nulls_first = item.nulls_first.unwrap_or(!item.desc);
    let key_of = |r: usize| -> u128 {
        let (class, bits): (u128, u128) = match ovals[r] {
            None => (if nulls_first { 0 } else { 2 }, 0),
            Some(v) => {
                let b = (v as u64) ^ (1 << 63);
                (1, if item.desc { !b } else { b } as u128)
            }
        };
        (class << 64) | bits
    };
    // per partition keep the k smallest (key, position) — position order is row order, so
    // ties resolve exactly as the stable window sort does. Partitions run in parallel runs.
    let runs = 64usize.min(nparts).max(1);
    let target = n / runs + 1;
    let mut cuts = vec![0usize];
    for p in 1..nparts {
        if off[p] - off[*cuts.last().unwrap()] >= target {
            cuts.push(p);
        }
    }
    cuts.push(nparts);
    let kept: Vec<Vec<(usize, i64)>> = cuts
        .windows(2)
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|w| {
            let mut out: Vec<(usize, i64)> = Vec::new();
            // unsorted best-k with a cached worst slot: a monotonic order key (ORDER BY id
            // DESC scanned in row order) replaces the worst on every row, and insertion into
            // a sorted vec made that the dominant cost; here it is one compare + a k-scan
            let mut best: Vec<(u128, u32, usize)> = Vec::with_capacity(k);
            for p in w[0]..w[1] {
                best.clear();
                let mut worst = 0usize;
                for (pos, &r) in rows[off[p]..off[p + 1]].iter().enumerate() {
                    let key = key_of(r);
                    if best.len() < k {
                        if best.is_empty() || (key, pos as u32) > (best[worst].0, best[worst].1) {
                            worst = best.len();
                        }
                        best.push((key, pos as u32, r));
                    } else if key < best[worst].0 {
                        // pos increases along the scan, so a tie on key never displaces the worst
                        best[worst] = (key, pos as u32, r);
                        worst = (0..k).max_by_key(|&i| (best[i].0, best[i].1)).unwrap_or(0);
                    }
                }
                best.sort_unstable();
                out.extend(best.iter().enumerate().map(|(i, &(_, _, r))| (r, i as i64 + 1)));
            }
            out
        })
        .collect();
    let keep: Vec<usize> = kept.iter().flat_map(|v| v.iter().map(|&(r, _)| r)).collect();
    let ranks: Vec<Option<i64>> = kept.iter().flat_map(|v| v.iter().map(|&(_, rn)| Some(rn))).collect();
    let columns: Vec<Column> = projs
        .into_iter()
        .map(|p| match p {
            Proj::Col(col, name) => Column { name, data: gather_col(&col.data, &keep) },
            Proj::Rn(name) => Column { name, data: ColumnData::Int64(ranks.clone()) },
        })
        .collect();
    crate::testing::WINDOW_TOPK_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(DataBlock { columns, num_rows: keep.len() })
}

/// Distinct values of one column including the NULL row SELECT DISTINCT would emit.
fn distinct_count_incl_null(col: &Column) -> i64 {
    if let ColumnData::Int64(v) = &col.data {
        let (lo, hi) = v
            .par_iter()
            .filter_map(|x| *x)
            .fold(|| (i64::MAX, i64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)))
            .reduce(|| (i64::MAX, i64::MIN), |(a, b), (c, d)| (a.min(c), b.max(d)));
        if lo > hi {
            return if v.is_empty() { 0 } else { 1 };
        }
        let range = (hi as i128 - lo as i128 + 1) as u128;
        if range <= (1 << 22) {
            // seen-bitset with one extra bit for NULL, OR-merged over chunks, popcounted:
            // counting 500k distinct ints needs no 500k-row materialisation to count over
            let words = (range as usize + 1).div_ceil(64);
            let null_bit = range as usize;
            let bits: Vec<u64> = v
                .par_chunks(1 << 16)
                .fold(
                    || vec![0u64; words],
                    |mut acc, ch| {
                        for x in ch {
                            let i = match x {
                                None => null_bit,
                                Some(val) => val.wrapping_sub(lo) as usize,
                            };
                            acc[i >> 6] |= 1u64 << (i & 63);
                        }
                        acc
                    },
                )
                .reduce(
                    || vec![0u64; words],
                    |mut a, b| {
                        for (x, y) in a.iter_mut().zip(&b) {
                            *x |= *y;
                        }
                        a
                    },
                );
            return bits.iter().map(|w| w.count_ones() as i64).sum();
        }
    }
    let has_null = match &col.data {
        ColumnData::Int64(v) => v.par_iter().any(|x| x.is_none()),
        ColumnData::Float64(v) => v.par_iter().any(|x| x.is_none()),
        ColumnData::Bool(v) => v.par_iter().any(|x| x.is_none()),
        ColumnData::Str(v) => v.par_iter().any(|x| x.is_none()),
        ColumnData::StrDict { codes, .. } => codes.par_iter().any(|&c| c == u32::MAX),
    };
    count_distinct(col) + has_null as i64
}

/// Count-only pushdown for a SELECT DISTINCT derived table:
/// `SELECT COUNT(*) FROM (SELECT DISTINCT <plain col> FROM t) q` (COUNT(<col>) too).
/// The ordinary path materialises every distinct row (500k rows for the bench shape)
/// only for the outer aggregate to count them; here the distinct values are counted
/// directly on the borrowed table. Anything outside the shape returns None.
pub(crate) fn try_count_distinct_derived(
    outer: &SelectStmt,
    inner: &SelectStmt,
    ctx: &crate::executor::KqlContext,
) -> Option<DataBlock> {
    if crate::testing::no_distinct_count() || crate::testing::no_distinct_fast() || crate::testing::force_general() {
        return None;
    }
    let plain_shape = |s: &SelectStmt| {
        s.joins.is_empty()
            && s.where_clause.is_none()
            && s.having.is_none()
            && s.qualify.is_none()
            && s.windows.is_empty()
            && s.pivot.is_none()
            && s.unpivot.is_none()
            && s.lateral_views.is_empty()
            && s.set_ops.is_empty()
            && s.grouping == Grouping::Plain
            && s.group_exprs.is_empty()
            && s.group_by.is_empty()
            && s.order_by.is_empty()
            && s.limit.is_none()
            && s.offset.is_none()
            && s.distinct_on.is_empty()
    };
    if !plain_shape(outer) || outer.distinct || outer.projections.is_empty() || outer.projections.len() > 4 {
        return None;
    }
    if !plain_shape(inner)
        || !inner.distinct
        || inner.projections.len() != 1
        || inner.from.subquery.is_some()
        || inner.from.values.is_some()
    {
        return None;
    }
    if !outer.from.col_aliases.is_empty() && outer.from.col_aliases.len() != 1 {
        return None;
    }
    let src = ctx.get(&inner.from.name)?;
    if src.num_rows < MIN_ROWS {
        return None;
    }
    let alias = inner.from.alias.as_deref().unwrap_or(inner.from.name.as_str());
    let Projection::Expr { expr, alias: inner_alias } = &inner.projections[0] else { return None };
    let (_, col) = plain_col(expr, src, alias)?;
    // the derived table's column name: explicit col alias, inner alias, else bare name
    let out_name = outer
        .from
        .col_aliases
        .first()
        .cloned()
        .or_else(|| inner_alias.clone())
        .unwrap_or_else(|| crate::general::bare_name(&col.name).to_string());
    let outer_alias = outer.from.alias.as_deref().unwrap_or(outer.from.name.as_str());
    enum Want {
        Star(String),
        Col(String),
    }
    let mut wants: Vec<Want> = Vec::with_capacity(outer.projections.len());
    for p in &outer.projections {
        let Projection::Expr { expr: Expr::Agg { func: AggFunc::Count, expr: inner_e }, alias: pa } = p else {
            return None;
        };
        if is_star(inner_e) {
            wants.push(Want::Star(pa.clone().unwrap_or_else(|| "Count(*)".to_string())));
        } else {
            let written = match inner_e.as_ref() {
                Expr::Col(c) => c.clone(),
                Expr::QualCol(t, c) if t.eq_ignore_ascii_case(outer_alias) => c.clone(),
                _ => return None,
            };
            if !written.eq_ignore_ascii_case(&out_name) {
                return None;
            }
            wants.push(Want::Col(pa.clone().unwrap_or_else(|| format!("Count({written})"))));
        }
    }
    let total = distinct_count_incl_null(col);
    let non_null = if wants.iter().any(|w| matches!(w, Want::Col(_))) { count_distinct(col) } else { total };
    let columns = wants
        .into_iter()
        .map(|w| match w {
            Want::Star(name) => Column { name, data: ColumnData::Int64(vec![Some(total)]) },
            Want::Col(name) => Column { name, data: ColumnData::Int64(vec![Some(non_null)]) },
        })
        .collect();
    crate::testing::DISTINCT_COUNT_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(DataBlock { columns, num_rows: 1 })
}

pub(crate) fn try_fast(stmt: &SelectStmt, src: &DataBlock, alias: &str, conjuncts: &[Expr]) -> Option<DataBlock> {
    if src.num_rows < MIN_ROWS || crate::testing::no_distinct_fast() || crate::testing::force_general() {
        return None;
    }
    // a lifted HAVING threshold belongs to the fused/typed aggregation, which drops groups early
    if crate::fusedagg::having_hint_for(stmt).is_some() {
        return None;
    }
    if !stmt.joins.is_empty()
        || !conjuncts.is_empty()
        || stmt.where_clause.is_some()
        || stmt.having.is_some()
        || stmt.qualify.is_some()
        || !stmt.windows.is_empty()
        || stmt.pivot.is_some()
        || stmt.unpivot.is_some()
        || !stmt.lateral_views.is_empty()
        || !stmt.set_ops.is_empty()
        || stmt.grouping != Grouping::Plain
        || !stmt.group_exprs.is_empty()
    {
        return None;
    }
    if stmt.distinct {
        if !stmt.group_by.is_empty() || !stmt.order_by.is_empty() || stmt.limit.is_some() || stmt.offset.is_some() {
            return None;
        }
        return select_distinct(stmt, src, alias);
    }
    if stmt.group_by.is_empty() {
        if !stmt.order_by.is_empty() || stmt.limit.is_some() || stmt.offset.is_some() {
            return None;
        }
        return global_text_agg(stmt, src, alias);
    }
    group_count_distinct(stmt, src, alias)
}

/// Hash of a join key cell, comparable across Str and StrDict columns.
#[inline]
fn join_key_hash(col: &Column, r: usize) -> Option<u64> {
    match &col.data {
        ColumnData::StrDict { codes, dict } => {
            if codes[r] == u32::MAX {
                None
            } else {
                dict.get(codes[r] as usize).map(|s| hash_str(s))
            }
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

/// A comparison literal, kept exact for integer columns (f64 loses int64 > 2^53).
#[derive(Clone, Copy)]
enum Lit {
    I(i64),
    F(f64),
}

fn pred_ok(col: &Column, r: usize, op: &BinOpKind, lit: Lit) -> bool {
    let ord = match (&col.data, lit) {
        (ColumnData::Int64(v), Lit::I(i)) => match v[r] {
            Some(x) => x.cmp(&i),
            None => return false,
        },
        (ColumnData::Int64(v), Lit::F(f)) => match v[r] {
            Some(x) => crate::scalar::f64_cmp(x as f64, f),
            None => return false,
        },
        (ColumnData::Float64(v), Lit::I(i)) => match v[r] {
            Some(x) => crate::scalar::f64_cmp(x, i as f64),
            None => return false,
        },
        (ColumnData::Float64(v), Lit::F(f)) => match v[r] {
            Some(x) => crate::scalar::f64_cmp(x, f),
            None => return false,
        },
        _ => return false,
    };
    use std::cmp::Ordering::*;
    match op {
        BinOpKind::Eq => ord == Equal,
        BinOpKind::Ne => ord != Equal,
        BinOpKind::Lt => ord == Less,
        BinOpKind::Le => ord != Greater,
        BinOpKind::Gt => ord == Greater,
        BinOpKind::Ge => ord != Less,
        _ => false,
    }
}

/// Right-key frequencies for the join pushdowns: a plain array when both keys are
/// narrow-range integers, else a hash map from key hash to match count.
enum Freq {
    Array(i64, Vec<i64>),
    Map(HashMap<u64, i64, BuildHasherDefault<FxHasher>>),
}

impl Freq {
    fn of(&self, lcol: &Column, r: usize) -> i64 {
        match self {
            Freq::Array(lo, f) => match &lcol.data {
                ColumnData::Int64(v) => v[r].and_then(|x| f.get(x.wrapping_sub(*lo) as usize).copied()).unwrap_or(0),
                _ => 0,
            },
            Freq::Map(m) => join_key_hash(lcol, r).and_then(|h| m.get(&h).copied()).unwrap_or(0),
        }
    }
}

/// The parsed shape shared by the join aggregate pushdowns: one inner equi-join of the
/// borrowed left table against a registered right table, WHERE split into the key
/// equality plus plain-column-vs-literal comparisons on either side.
struct JoinShape<'a> {
    right: &'a DataBlock,
    right_alias: &'a str,
    lcol: &'a Column,
    rcol: &'a Column,
    lname: String,
    rname: String,
    left_preds: Vec<(&'a Column, BinOpKind, Lit)>,
    right_preds: Vec<(&'a Column, BinOpKind, Lit)>,
}

fn parse_join_shape<'a>(
    stmt: &'a SelectStmt,
    src: &'a DataBlock,
    alias: &'a str,
    ctx: &'a crate::executor::KqlContext,
) -> Option<JoinShape<'a>> {
    if stmt.joins.len() != 1
        || stmt.distinct
        || stmt.having.is_some()
        || stmt.qualify.is_some()
        || !stmt.windows.is_empty()
        || !stmt.order_by.is_empty()
        || stmt.limit.is_some()
        || stmt.offset.is_some()
        || stmt.pivot.is_some()
        || stmt.unpivot.is_some()
        || !stmt.lateral_views.is_empty()
        || !stmt.set_ops.is_empty()
        || stmt.grouping != Grouping::Plain
        || !stmt.group_exprs.is_empty()
        || stmt.projections.is_empty()
        || stmt.projections.len() > 4
    {
        return None;
    }
    let join = &stmt.joins[0];
    if !matches!(join.join_type, JoinKind::Inner | JoinKind::Implicit)
        || !join.using.is_empty()
        || join.natural
        || join.push_filter.is_some()
        || join.table.subquery.is_some()
        || join.table.values.is_some()
    {
        return None;
    }
    let right_alias = join.table.alias.as_deref().unwrap_or(join.table.name.as_str());
    let right = ctx.get(&join.table.name)?;
    let strip = |name: &str, a: &str| name.strip_prefix(&format!("{a}.")).unwrap_or(name).to_string();
    // explicit JOIN .. ON a.k = b.k, or the implicit form where desugaring moved the
    // equality into WHERE (FROM a, b WHERE a.k = b.k AND ...)
    let mut key_conjunct: Option<usize> = None;
    let on_pair = match &join.on.expr {
        None => None,
        Some(Expr::BinOp { op: BinOpKind::Eq, left, right: rhs }) => match (left.as_ref(), rhs.as_ref()) {
            (Expr::QualCol(t1, c1), Expr::QualCol(t2, c2))
                if t1.eq_ignore_ascii_case(alias) && t2.eq_ignore_ascii_case(right_alias) =>
            {
                Some((c1.clone(), c2.clone()))
            }
            (Expr::QualCol(t1, c1), Expr::QualCol(t2, c2))
                if t2.eq_ignore_ascii_case(alias) && t1.eq_ignore_ascii_case(right_alias) =>
            {
                Some((c2.clone(), c1.clone()))
            }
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
                        {
                            Some((c1.clone(), c2.clone()))
                        }
                        (Expr::QualCol(t1, c1), Expr::QualCol(t2, c2))
                            if t2.eq_ignore_ascii_case(alias) && t1.eq_ignore_ascii_case(right_alias) =>
                        {
                            Some((c2.clone(), c1.clone()))
                        }
                        _ => None,
                    };
                    if let Some(pair) = pair {
                        found = Some(pair);
                        key_conjunct = Some(i);
                        break;
                    }
                }
            }
        }
        found?
    };
    let lcol = find_col(src, &lname)?;
    let rcol = find_col(right, &rname)?;
    if kind_of(&lcol.data) != kind_of(&rcol.data) {
        return None;
    }
    // WHERE: comparisons of a plain numeric column (either side) against a numeric
    // literal, ANDed. An unqualified name present on both sides is ambiguous: bail.
    let side = |e: &Expr, mine: &DataBlock, my_alias: &str, other: &DataBlock| -> bool {
        match e {
            Expr::QualCol(t, c) => t.eq_ignore_ascii_case(my_alias) && find_col(mine, c).is_some(),
            Expr::Col(c) => find_col(mine, c).is_some() && find_col(other, c).is_none(),
            _ => false,
        }
    };
    let (mut left_preds, mut right_preds) = (Vec::new(), Vec::new());
    if let Some(w) = &stmt.where_clause {
        let mut conj = Vec::new();
        crate::rewrite::split_conjuncts(w, &mut conj);
        for (ci, c) in conj.iter().enumerate() {
            if Some(ci) == key_conjunct {
                continue;
            }
            let Expr::BinOp { op, left, right: rhs } = c else { return None };
            if !matches!(
                op,
                BinOpKind::Eq | BinOpKind::Ne | BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge
            ) {
                return None;
            }
            let lit = match rhs.as_ref() {
                Expr::Int(i) => Lit::I(*i),
                Expr::Float(f) => Lit::F(*f),
                _ => return None,
            };
            let (is_left, is_right) = (side(left, src, alias, right), side(left, right, right_alias, src));
            let (col, preds) = match (is_left, is_right) {
                (true, false) => (plain_col(left, src, alias)?.1, &mut left_preds),
                (false, true) => (plain_col(left, right, right_alias)?.1, &mut right_preds),
                _ => return None,
            };
            if !matches!(col.data, ColumnData::Int64(_) | ColumnData::Float64(_)) {
                return None;
            }
            preds.push((col, op.clone(), lit));
        }
    }
    // mostly-unique LARGE right keys belong to the ordinary hash join (building a 1M-entry
    // frequency table costs more than probing); a small right table is always worth it —
    // the skewed COUNT+SUM join against a 100-row dimension used to materialise 1M rows
    if right.num_rows >= MIN_ROWS {
        let sample = right.num_rows.min(16384);
        let mut seen: std::collections::HashSet<u64, BuildHasherDefault<FxHasher>> = Default::default();
        for r in 0..sample {
            if let Some(h) = join_key_hash(rcol, r) {
                seen.insert(h);
            }
        }
        if seen.len() * 2 > sample {
            return None;
        }
    }
    Some(JoinShape { right, right_alias, lcol, rcol, lname, rname, left_preds, right_preds })
}

/// Key frequencies of the right rows that pass the right-side predicates.
fn join_freq(shape: &JoinShape) -> Freq {
    let (lcol, rcol, right) = (shape.lcol, shape.rcol, shape.right);
    let right_ok = |r: usize| shape.right_preds.iter().all(|(col, op, lit)| pred_ok(col, r, op, *lit));
    match (&lcol.data, &rcol.data) {
        (ColumnData::Int64(_), ColumnData::Int64(rv)) => {
            let (lo, hi) = rv
                .iter()
                .enumerate()
                .filter(|(r, _)| right_ok(*r))
                .filter_map(|(_, x)| *x)
                .fold((i64::MAX, i64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
            if lo <= hi && (hi as i128 - lo as i128) < (1 << 20) {
                let mut f = vec![0i64; (hi - lo + 1) as usize];
                for (r, x) in rv.iter().enumerate() {
                    if let Some(x) = x {
                        if right_ok(r) {
                            f[(x - lo) as usize] += 1;
                        }
                    }
                }
                Freq::Array(lo, f)
            } else if lo > hi {
                Freq::Array(0, vec![]) // no right row passes / all-NULL keys: nothing matches
            } else {
                let mut freq: HashMap<u64, i64, BuildHasherDefault<FxHasher>> = HashMap::default();
                for (r, x) in rv.iter().enumerate() {
                    if let Some(x) = x {
                        if right_ok(r) {
                            *freq.entry(*x as u64).or_insert(0) += 1;
                        }
                    }
                }
                Freq::Map(freq)
            }
        }
        _ => {
            let mut rhashes: Vec<u64> = (0..right.num_rows)
                .into_par_iter()
                .filter(|&r| right_ok(r))
                .filter_map(|r| join_key_hash(rcol, r))
                .collect();
            rhashes.par_sort_unstable();
            let mut freq: HashMap<u64, i64, BuildHasherDefault<FxHasher>> = HashMap::default();
            let mut i = 0;
            while i < rhashes.len() {
                let mut j = i + 1;
                while j < rhashes.len() && rhashes[j] == rhashes[i] {
                    j += 1;
                }
                freq.insert(rhashes[i], (j - i) as i64);
                i = j;
            }
            Freq::Map(freq)
        }
    }
}

/// SELECT COUNT(*), SUM(a.x) FROM a JOIN b ON a.k = b.k [WHERE <comparisons on a>]: aggregate
/// matches from key frequencies instead of materialising the joined rows (a skewed join can
/// be 10M rows whose only use is being counted/summed; SUM(a.x) = sum over a of x * freq(k)).
pub(crate) fn try_count_join(
    stmt: &SelectStmt,
    src: &DataBlock,
    alias: &str,
    ctx: &crate::executor::KqlContext,
) -> Option<DataBlock> {
    if src.num_rows < MIN_ROWS || crate::testing::no_distinct_fast() || crate::testing::force_general() {
        return None;
    }
    if !stmt.group_by.is_empty() {
        return None;
    }
    let shape = parse_join_shape(stmt, src, alias, ctx)?;
    let right = shape.right;
    // projections: COUNT(*) and/or SUM(<plain left integer column>)
    enum Agg<'a> {
        Count(String),
        Sum(&'a [Option<i64>], String),
    }
    let mut aggs: Vec<Agg> = Vec::with_capacity(stmt.projections.len());
    for p in &stmt.projections {
        let Projection::Expr { expr, alias: pa } = p else { return None };
        match expr {
            Expr::Agg { func: AggFunc::Count, expr: inner } if is_star(inner) => {
                aggs.push(Agg::Count(pa.clone().unwrap_or_else(|| "Count(*)".to_string())));
            }
            Expr::Agg { func: AggFunc::Sum, expr: inner } => {
                // an unqualified name that also exists on the right could bind there
                if let Expr::Col(c) = inner.as_ref() {
                    if right
                        .columns
                        .iter()
                        .any(|rc| rc.name.rsplit('.').next().unwrap_or(&rc.name).eq_ignore_ascii_case(c))
                    {
                        return None;
                    }
                }
                let (_, col) = plain_col(inner, src, alias)?;
                let ColumnData::Int64(v) = &col.data else { return None };
                let bare = col.name.rsplit('.').next().unwrap_or(&col.name);
                aggs.push(Agg::Sum(v, pa.clone().unwrap_or_else(|| format!("Sum({bare})"))));
            }
            _ => return None,
        }
    }
    let freq = join_freq(&shape);
    let (lcol, preds) = (shape.lcol, &shape.left_preds);
    // (count, per-SUM (i128 total, non-NULL matched rows)) reduced over row chunks
    let nsum = aggs.iter().filter(|a| matches!(a, Agg::Sum(..))).count();
    let sum_cols: Vec<&[Option<i64>]> = aggs
        .iter()
        .filter_map(|a| match a {
            Agg::Sum(v, _) => Some(*v),
            _ => None,
        })
        .collect();
    let n = src.num_rows;
    let nch = (rayon::current_num_threads().max(1) * 2).min(n.div_ceil(1 << 16).max(1));
    let span = n.div_ceil(nch).max(1);
    let parts: Vec<(i64, Vec<(i128, i64)>)> = (0..nch)
        .into_par_iter()
        .map(|c| {
            let (lo, hi) = ((c * span).min(n), ((c + 1) * span).min(n));
            let (mut cnt, mut sums) = (0i64, vec![(0i128, 0i64); nsum]);
            for r in lo..hi {
                if !preds.iter().all(|(col, op, lit)| pred_ok(col, r, op, *lit)) {
                    continue;
                }
                let f = freq.of(lcol, r);
                if f != 0 {
                    cnt += f;
                    for (si, v) in sum_cols.iter().enumerate() {
                        if let Some(x) = v[r] {
                            sums[si].0 += x as i128 * f as i128;
                            sums[si].1 += f;
                        }
                    }
                }
            }
            (cnt, sums)
        })
        .collect();
    let mut total = 0i64;
    let mut sums = vec![(0i128, 0i64); nsum];
    for (c, s) in parts {
        total += c;
        for (a, b) in sums.iter_mut().zip(s) {
            a.0 += b.0;
            a.1 += b.1;
        }
    }
    let mut si = 0;
    let mut columns = Vec::with_capacity(aggs.len());
    for a in &aggs {
        match a {
            Agg::Count(name) => columns.push(Column { name: name.clone(), data: ColumnData::Int64(vec![Some(total)]) }),
            Agg::Sum(_, name) => {
                let (s, cnt) = sums[si];
                si += 1;
                // SUM overflow / all-NULL semantics belong to the ordinary path
                if cnt > 0 && (s < i64::MIN as i128 || s > i64::MAX as i128) {
                    return None;
                }
                columns.push(Column {
                    name: name.clone(),
                    data: ColumnData::Int64(vec![if cnt == 0 { None } else { Some(s as i64) }]),
                });
            }
        }
    }
    Some(DataBlock { columns, num_rows: 1 })
}

/// `SELECT <join key>, COUNT(*) / COUNT(a.x) / SUM(a.x) FROM a JOIN b ON a.k = b.k
/// [WHERE <comparisons either side>] GROUP BY <join key>` with integer keys: per-key
/// partials over the borrowed left table, scaled by the right key frequencies, instead
/// of materialising the joined rows and grouping them. Groups are emitted in
/// first-appearance order of the joined rows (first matched left row per key).
pub(crate) fn try_group_join(
    stmt: &SelectStmt,
    src: &DataBlock,
    alias: &str,
    ctx: &crate::executor::KqlContext,
) -> Option<DataBlock> {
    if src.num_rows < MIN_ROWS || crate::testing::no_distinct_fast() || crate::testing::force_general() {
        return None;
    }
    if stmt.group_by.len() != 1 {
        return None;
    }
    let shape = parse_join_shape(stmt, src, alias, ctx)?;
    let (right, right_alias) = (shape.right, shape.right_alias);
    let ColumnData::Int64(lkeys) = &shape.lcol.data else { return None };
    if !matches!(shape.rcol.data, ColumnData::Int64(_)) {
        return None;
    }
    // GROUP BY must name the join key (either side's spelling)
    let gname = stmt.group_by[0].rsplit('.').next().unwrap_or(&stmt.group_by[0]);
    let gqual = stmt.group_by[0].rsplit_once('.').map(|(t, _)| t);
    let key_ok = (gname.eq_ignore_ascii_case(&shape.lname) && gqual.map_or(true, |t| t.eq_ignore_ascii_case(alias)))
        || (gname.eq_ignore_ascii_case(&shape.rname) && gqual.map_or(true, |t| t.eq_ignore_ascii_case(right_alias)));
    if !key_ok {
        return None;
    }
    // projections: the key once, plus COUNT(*) / COUNT(left int) / SUM(left int)
    enum Agg<'a> {
        Key(String),
        CountStar(String),
        CountCol(&'a [Option<i64>], String),
        Sum(&'a [Option<i64>], String),
    }
    let mut aggs: Vec<Agg> = Vec::with_capacity(stmt.projections.len());
    let mut nkey = 0;
    for p in &stmt.projections {
        let Projection::Expr { expr, alias: pa } = p else { return None };
        match expr {
            Expr::Col(_) | Expr::QualCol(..) => {
                let (written, col) = plain_col(expr, src, alias).or_else(|| plain_col(expr, right, right_alias))?;
                let bare = written.rsplit('.').next().unwrap_or(&written);
                let is_key = (bare.eq_ignore_ascii_case(&shape.lname) && std::ptr::eq(col, shape.lcol))
                    || (bare.eq_ignore_ascii_case(&shape.rname) && std::ptr::eq(col, shape.rcol));
                if !is_key {
                    return None;
                }
                nkey += 1;
                aggs.push(Agg::Key(pa.clone().unwrap_or(written)));
            }
            Expr::Agg { func: AggFunc::Count, expr: inner } if is_star(inner) => {
                aggs.push(Agg::CountStar(pa.clone().unwrap_or_else(|| "Count(*)".to_string())));
            }
            Expr::Agg { func, expr: inner } if matches!(func, AggFunc::Count | AggFunc::Sum) => {
                if let Expr::Col(c) = inner.as_ref() {
                    if right
                        .columns
                        .iter()
                        .any(|rc| rc.name.rsplit('.').next().unwrap_or(&rc.name).eq_ignore_ascii_case(c))
                    {
                        return None;
                    }
                }
                let (_, col) = plain_col(inner, src, alias)?;
                let ColumnData::Int64(v) = &col.data else { return None };
                let bare = col.name.rsplit('.').next().unwrap_or(&col.name);
                aggs.push(match func {
                    AggFunc::Count => Agg::CountCol(v, pa.clone().unwrap_or_else(|| format!("Count({bare})"))),
                    _ => Agg::Sum(v, pa.clone().unwrap_or_else(|| format!("Sum({bare})"))),
                });
            }
            _ => return None,
        }
    }
    if nkey != 1 || aggs.len() < 2 {
        return None;
    }
    let freq = join_freq(&shape);
    // dense per-key partials when the matched key range is narrow (the dimension case);
    // a wide/sparse range belongs to the ordinary hash join + grouping
    let Freq::Array(lo, f) = &freq else { return None };
    if f.len() > (1 << 18) {
        return None;
    }
    let (lo, range) = (*lo, f.len());
    let nagg = aggs.iter().filter(|a| !matches!(a, Agg::Key(_))).count();
    let agg_cols: Vec<Option<&[Option<i64>]>> = aggs
        .iter()
        .filter_map(|a| match a {
            Agg::Key(_) => None,
            Agg::CountStar(_) => Some(None),
            Agg::CountCol(v, _) | Agg::Sum(v, _) => Some(Some(*v)),
        })
        .collect();
    // per chunk: first matched row, joined count, per-agg (i128 sum, non-NULL matched rows)
    struct Part {
        first: Vec<u32>,
        cnt: Vec<i64>,
        sums: Vec<Vec<(i128, i64)>>,
    }
    let n = src.num_rows;
    let nch = (rayon::current_num_threads().max(1) * 2).min(n.div_ceil(1 << 16).max(1));
    let span = n.div_ceil(nch).max(1);
    let preds = &shape.left_preds;
    let parts: Vec<Part> = (0..nch)
        .into_par_iter()
        .map(|c| {
            let mut part =
                Part { first: vec![u32::MAX; range], cnt: vec![0; range], sums: vec![vec![(0, 0); range]; nagg] };
            for r in (c * span).min(n)..((c + 1) * span).min(n) {
                let Some(k) = lkeys[r] else { continue };
                let Some(&fr) = k.wrapping_sub(lo).try_into().ok().and_then(|i: usize| f.get(i)) else { continue };
                if fr == 0 {
                    continue;
                }
                if !preds.iter().all(|(col, op, lit)| pred_ok(col, r, op, *lit)) {
                    continue;
                }
                let i = (k - lo) as usize;
                if part.first[i] == u32::MAX {
                    part.first[i] = r as u32;
                }
                part.cnt[i] += fr;
                for (ai, col) in agg_cols.iter().enumerate() {
                    match col {
                        None => {}
                        Some(v) => {
                            if let Some(x) = v[r] {
                                part.sums[ai][i].0 += x as i128 * fr as i128;
                                part.sums[ai][i].1 += fr;
                            }
                        }
                    }
                }
            }
            part
        })
        .collect();
    // merge chunks; groups in first-appearance order
    let mut groups: Vec<usize> = Vec::new();
    let mut first = vec![u32::MAX; range];
    let mut cnt = vec![0i64; range];
    let mut sums: Vec<Vec<(i128, i64)>> = vec![vec![(0, 0); range]; nagg];
    for part in &parts {
        for i in 0..range {
            if part.cnt[i] == 0 {
                continue;
            }
            if cnt[i] == 0 {
                groups.push(i);
            }
            first[i] = first[i].min(part.first[i]);
            cnt[i] += part.cnt[i];
            for ai in 0..nagg {
                sums[ai][i].0 += part.sums[ai][i].0;
                sums[ai][i].1 += part.sums[ai][i].1;
            }
        }
    }
    groups.sort_by_key(|&i| first[i]);
    let mut columns = Vec::with_capacity(aggs.len());
    let mut ai = 0;
    for a in &aggs {
        match a {
            Agg::Key(name) => columns.push(Column {
                name: name.clone(),
                data: ColumnData::Int64(groups.iter().map(|&i| Some(lo + i as i64)).collect()),
            }),
            Agg::CountStar(name) => {
                columns.push(Column {
                    name: name.clone(),
                    data: ColumnData::Int64(groups.iter().map(|&i| Some(cnt[i])).collect()),
                });
                ai += 1;
            }
            Agg::CountCol(_, name) => {
                columns.push(Column {
                    name: name.clone(),
                    data: ColumnData::Int64(groups.iter().map(|&i| Some(sums[ai][i].1)).collect()),
                });
                ai += 1;
            }
            Agg::Sum(_, name) => {
                let mut vals = Vec::with_capacity(groups.len());
                for &i in &groups {
                    let (s, c) = sums[ai][i];
                    // SUM overflow semantics belong to the ordinary path
                    if c > 0 && (s < i64::MIN as i128 || s > i64::MAX as i128) {
                        return None;
                    }
                    vals.push(if c == 0 { None } else { Some(s as i64) });
                }
                columns.push(Column { name: name.clone(), data: ColumnData::Int64(vals) });
                ai += 1;
            }
        }
    }
    Some(DataBlock { num_rows: groups.len(), columns })
}
