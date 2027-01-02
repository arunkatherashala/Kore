//! Band join: `x BETWEEN lo AND hi` between two inputs with no equality between them (docs/WORKLOAD_BENCH.md).
//!
//! `accounts a JOIN calendar c ON c.d BETWEEN a.open_date AND COALESCE(a.close_date, DATE '..')` has no equi key,
//! so the comma-join planner built the cross product and filtered it (20,000 x 2,400 = 48 M candidate pairs for 2.9
//! M results). Here the side holding `x` (a plain column) is sorted once and every row of the other side finds its
//! `[lo, hi]` range by binary search. The pairs come out in the cross product's order (left row, then right row), so
//! the result is the filtered cross product row for row, and the BETWEEN is fully applied (it is removed from the
//! remaining conjuncts).
//!
//! Covered exactly: `x` a BIGINT column with BIGINT bounds, or a text column whose values and bounds are all
//! canonical `YYYY-MM-DD` dates (equal-length ISO text compares byte-wise, as `cmp_str` does). A NULL `x`, `lo` or
//! `hi` makes BETWEEN NULL: no pair. Anything else (other types, NOT BETWEEN, a non-canonical value) returns None and
//! the cross product runs as before.

use crate::ast::*;
use crate::executor::{eval_expr, find_col_in_block, ExprVal};
use kore_core::{Column, ColumnData, DataBlock};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum K {
    I(i64),
    D(u32),
}

/// `YYYY-MM-DD` with digits only, as a sortable number; None otherwise.
fn iso_day(s: &str) -> Option<u32> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let mut v = 0u32;
    for (i, &c) in b.iter().enumerate() {
        if i == 4 || i == 7 {
            continue;
        }
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (c - b'0') as u32;
    }
    Some(v)
}

fn all_in(e: &Expr, block: &DataBlock) -> bool {
    let mut refs = Vec::new();
    crate::rewrite::referenced_cols(e, &mut refs) && refs.iter().all(|r| find_col_in_block(r, block).is_some())
}

fn none_in(e: &Expr, block: &DataBlock) -> bool {
    let mut refs = Vec::new();
    crate::rewrite::referenced_cols(e, &mut refs) && refs.iter().all(|r| find_col_in_block(r, block).is_none())
}

/// Keys of the `x` column; None when a non-NULL value is outside the covered domain.
fn col_keys(c: &ColumnData) -> Option<Vec<Option<K>>> {
    match c {
        ColumnData::Int64(v) => Some(v.iter().map(|x| x.map(K::I)).collect()),
        ColumnData::Str(v) => v
            .iter()
            .map(|x| match x {
                None => Some(None),
                Some(s) => iso_day(s).map(|d| Some(K::D(d))),
            })
            .collect(),
        ColumnData::StrDict { codes, dict } => {
            let d: Option<Vec<u32>> = dict.iter().map(|s| iso_day(s)).collect();
            let d = d?;
            Some(codes.iter().map(|&c| d.get(c as usize).map(|&x| K::D(x))).collect())
        }
        _ => None,
    }
}

fn val_key(v: ExprVal, text: bool) -> Option<Option<K>> {
    match (v, text) {
        (ExprVal::Null, _) => Some(None),
        (ExprVal::Int(i), false) => Some(Some(K::I(i))),
        (ExprVal::Str(s), true) => iso_day(&s).map(|d| Some(K::D(d))),
        _ => None,
    }
}

/// The band join of `left` x `right` on one BETWEEN conjunct (removed from `conjuncts`), or None (nothing changed).
pub(crate) fn try_band_join(left: &DataBlock, right: &DataBlock, conjuncts: &mut Vec<Expr>) -> Option<DataBlock> {
    if crate::testing::no_band_join() || left.num_rows == 0 || right.num_rows == 0 {
        return None;
    }
    if (left.num_rows as u128) * (right.num_rows as u128) < 1 << 16 {
        return None;
    }
    for ci in 0..conjuncts.len() {
        let Expr::Between { expr, low, high, negated: false } = &conjuncts[ci] else { continue };
        let name = match expr.as_ref() {
            Expr::Col(c) => c.clone(),
            Expr::QualCol(t, c) => format!("{t}.{c}"),
            _ => continue,
        };
        // `x` on one side, both bounds read only the other side
        let (xside, other, x_left) = match (find_col_in_block(&name, left), find_col_in_block(&name, right)) {
            (Some(n), None) => ((left, n), right, true),
            (None, Some(n)) => ((right, n), left, false),
            _ => continue,
        };
        if !(all_in(low, other) && all_in(high, other) && none_in(low, xside.0) && none_in(high, xside.0)) {
            continue;
        }
        let Some(xc) = xside.0.columns.iter().find(|c| c.name == xside.1) else { continue };
        let text = !matches!(xc.data, ColumnData::Int64(_));
        let Some(xk) = col_keys(&xc.data) else { continue };
        // bounds per row of the other side (the row interpreter: same values as the filter would see)
        let mut bounds: Vec<(Option<K>, Option<K>)> = Vec::with_capacity(other.num_rows);
        let prior = crate::scalar::take_error();
        let mut ok = true;
        for r in 0..other.num_rows {
            match (val_key(eval_expr(low, other, r), text), val_key(eval_expr(high, other, r), text)) {
                (Some(a), Some(b)) => bounds.push((a, b)),
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        let failed = crate::scalar::take_error();
        if let Some(e) = prior.or(failed.clone()) {
            crate::scalar::set_error(e);
        }
        if !ok || failed.is_some() {
            continue;
        }
        // `x` rows sorted by key (row number breaks ties), NULLs left out
        let mut sorted: Vec<(K, u32)> = xk.iter().enumerate().filter_map(|(i, k)| k.map(|k| (k, i as u32))).collect();
        sorted.sort_unstable();
        let mut pairs: Vec<(u32, u32)> = Vec::new(); // (other row, x row)
        for (r, b) in bounds.iter().enumerate() {
            let (Some(lo), Some(hi)) = *b else { continue };
            if lo > hi {
                continue;
            }
            let a = sorted.partition_point(|e| e.0 < lo);
            let z = sorted.partition_point(|e| e.0 <= hi);
            let start = pairs.len();
            pairs.extend(sorted[a..z].iter().map(|e| (r as u32, e.1)));
            pairs[start..].sort_unstable_by_key(|p| p.1);
        }
        // cross product order: left row, then right row
        let (li, ri): (Vec<usize>, Vec<usize>) = if x_left {
            pairs.sort_unstable_by_key(|p| (p.1, p.0));
            pairs.iter().map(|p| (p.1 as usize, p.0 as usize)).unzip()
        } else {
            pairs.iter().map(|p| (p.0 as usize, p.1 as usize)).unzip()
        };
        let mut columns: Vec<Column> =
            left.columns.iter().map(|c| Column { name: c.name.clone(), data: take_small(&c.data, &li) }).collect();
        columns.extend(right.columns.iter().map(|c| Column { name: c.name.clone(), data: take_small(&c.data, &ri) }));
        conjuncts.remove(ci);
        crate::testing::BAND_JOIN_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Some(DataBlock { columns, num_rows: li.len() });
    }
    None
}

/// `data.take_rows(idx)`; a text column of a small input repeated many times comes out dictionary-encoded (one
/// dictionary entry per distinct value, codes gathered) instead of one string copy per output row.
fn take_small(data: &ColumnData, idx: &[usize]) -> ColumnData {
    if let ColumnData::Str(v) = data {
        if !crate::testing::no_band_dict() && v.len() <= 1 << 16 && idx.len() >= 4 * v.len().max(1) {
            let mut map: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
            let mut dict: Vec<String> = Vec::new();
            let code: Vec<u32> = v
                .iter()
                .map(|x| match x {
                    None => u32::MAX,
                    Some(s) => *map.entry(s.as_str()).or_insert_with(|| {
                        dict.push(s.clone());
                        (dict.len() - 1) as u32
                    }),
                })
                .collect();
            return ColumnData::StrDict { codes: idx.iter().map(|&i| code[i]).collect(), dict };
        }
    }
    data.take_rows(idx)
}

fn plain_col(e: &Expr) -> Option<String> {
    match e {
        Expr::Col(c) => Some(c.clone()),
        Expr::QualCol(t, c) => Some(format!("{t}.{c}")),
        _ => None,
    }
}

/// A left-side column the join block does not hold yet: the payload column `src` of a deferred table, reached
/// through the block's row-id column `rid` (and the table's filter index `idx`).
pub(crate) struct Deferred<'a> {
    pub name: String,
    pub src: &'a ColumnData,
    pub rid: &'a [Option<i64>],
    pub idx: Option<&'a [usize]>,
}

/// Row keys of a BETWEEN operand column (BIGINT, or canonical ISO-date text).
enum Keyer<'a> {
    I(&'a [Option<i64>]),
    S(&'a [Option<String>]),
    D(&'a [u32], Vec<u32>),
}

impl<'a> Keyer<'a> {
    fn new(c: &'a ColumnData) -> Option<Keyer<'a>> {
        match c {
            ColumnData::Int64(v) => Some(Keyer::I(v)),
            ColumnData::Str(v) => Some(Keyer::S(v)),
            ColumnData::StrDict { codes, dict } => {
                Some(Keyer::D(codes, dict.iter().map(|s| iso_day(s)).collect::<Option<Vec<u32>>>()?))
            }
            _ => None,
        }
    }
    fn int(&self) -> bool {
        matches!(self, Keyer::I(_))
    }
    /// Ok(None) = NULL; Err = a value outside the covered domain.
    #[inline]
    fn key(&self, r: usize) -> Result<Option<K>, ()> {
        match self {
            Keyer::I(v) => Ok(v[r].map(K::I)),
            Keyer::S(v) => match &v[r] {
                None => Ok(None),
                Some(s) => iso_day(s).map(|d| Some(K::D(d))).ok_or(()),
            },
            Keyer::D(codes, d) => {
                let c = codes[r];
                Ok(d.get(c as usize).map(|&x| K::D(x)))
            }
        }
    }
}

#[derive(Default)]
struct IdHash(u64);
impl std::hash::Hasher for IdHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, b: &[u8]) {
        for &x in b {
            self.0 = (self.0.rotate_left(8) ^ x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    fn write_i64(&mut self, i: i64) {
        self.0 = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
    }
}

/// Equality join of `left` and `right` on the BIGINT key columns `lk` / `rk` plus one conjunct
/// `x BETWEEN lo AND hi` (plain columns; `x` on one side, both bounds on the other), which is removed from
/// `conjuncts` when it is applied here. Left-side operands may also come from `deferred` payload columns. The
/// bounds side is grouped by key and sorted by `lo`; each row of the `x` side scans only its key's intervals, so
/// non-matching pairs are never materialised. Pairs come out ordered by left row, then right row. A NULL key, `x`,
/// `lo` or `hi` gives no pair (equality and BETWEEN are not TRUE). None = not covered; nothing changed.
pub(crate) fn try_keyed_band(
    left: &DataBlock,
    right: &DataBlock,
    lk: &str,
    rk: &str,
    deferred: &[Deferred<'_>],
    conjuncts: &mut Vec<Expr>,
) -> Option<DataBlock> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    if crate::testing::no_keyed_band() || left.num_rows >= u32::MAX as usize || right.num_rows >= u32::MAX as usize {
        return None;
    }
    fn col<'b>(b: &'b DataBlock, n: &str) -> Option<&'b ColumnData> {
        let name = find_col_in_block(n, b)?;
        b.columns.iter().find(|c| c.name == name).map(|c| &c.data)
    }
    // a left-side operand: (data, row map) where row map = Some(rid, idx) for a deferred column
    type Op<'b> = (&'b ColumnData, Option<(&'b [Option<i64>], Option<&'b [usize]>)>);
    let lop = |n: &str| -> Option<Op<'_>> {
        if let Some(d) = col(left, n) {
            return Some((d, None));
        }
        deferred
            .iter()
            .find(|d| {
                d.name.eq_ignore_ascii_case(n)
                    || d.name.rsplit('.').next().map_or(false, |b| b.eq_ignore_ascii_case(n))
                    || n.rsplit('.').next().map_or(false, |b| b.eq_ignore_ascii_case(&d.name))
            })
            .map(|d| (d.src, Some((d.rid, d.idx))))
    };
    let (Some(ColumnData::Int64(lkv)), Some(ColumnData::Int64(rkv))) = (col(left, lk), col(right, rk)) else {
        return None;
    };
    for ci in 0..conjuncts.len() {
        let Expr::Between { expr, low, high, negated: false } = &conjuncts[ci] else { continue };
        let (Some(xn), Some(lon), Some(hin)) = (plain_col(expr), plain_col(low), plain_col(high)) else { continue };
        let side = |n: &str| -> Option<(bool, Op<'_>)> {
            match (lop(n), col(right, n)) {
                (Some(o), None) => Some((true, o)),
                (None, Some(d)) => Some((false, (d, None))),
                _ => None,
            }
        };
        let (Some((xl, xo)), Some((ll, lo_)), Some((hl, ho))) = (side(&xn), side(&lon), side(&hin)) else { continue };
        if ll != hl || xl == ll {
            continue;
        }
        let x_left = xl;
        let (xn_rows, bn_rows) = if x_left { (left.num_rows, right.num_rows) } else { (right.num_rows, left.num_rows) };
        let (xkv, bkv): (&[Option<i64>], &[Option<i64>]) = if x_left { (lkv, rkv) } else { (rkv, lkv) };
        let (Some(xk), Some(lok), Some(hik)) = (Keyer::new(xo.0), Keyer::new(lo_.0), Keyer::new(ho.0)) else {
            continue;
        };
        if xk.int() != lok.int() || xk.int() != hik.int() {
            continue;
        }
        let map = |m: &Option<(&[Option<i64>], Option<&[usize]>)>, r: usize| -> usize {
            match m {
                None => r,
                Some((rid, idx)) => {
                    let q = rid[r].unwrap_or(0) as usize;
                    match idx {
                        Some(ix) => ix[q],
                        None => q,
                    }
                }
            }
        };
        let t0 = std::time::Instant::now();
        let pr = |w: &str| {
            if crate::executor::prof_on() {
                eprintln!(
                    "[prof] {:>8.1} ms  keyed band {w} (x {:?})",
                    t0.elapsed().as_secs_f64() * 1000.0,
                    std::mem::discriminant(xo.0)
                );
            }
        };
        let bad = AtomicBool::new(false);
        // bounds side: (key, lo, hi, row) sorted by key, lo, row; per key the slice of its intervals
        let mut iv: Vec<(i64, K, K, u32)> = (0..bn_rows)
            .into_par_iter()
            .filter_map(|r| {
                let k = bkv[r]?;
                let (a, b) = match (lok.key(map(&lo_.1, r)), hik.key(map(&ho.1, r))) {
                    (Ok(a), Ok(b)) => (a?, b?),
                    _ => {
                        bad.store(true, Ordering::Relaxed);
                        return None;
                    }
                };
                if a <= b {
                    Some((k, a, b, r as u32))
                } else {
                    None
                }
            })
            .collect();
        if bad.load(Ordering::Relaxed) {
            continue;
        }
        iv.par_sort_unstable_by(|a, b| (a.0, a.1, a.3).cmp(&(b.0, b.1, b.3)));
        let mut slot: std::collections::HashMap<i64, (u32, u32), std::hash::BuildHasherDefault<IdHash>> =
            Default::default();
        slot.reserve(iv.len());
        let mut s = 0usize;
        while s < iv.len() {
            let mut e = s + 1;
            while e < iv.len() && iv[e].0 == iv[s].0 {
                e += 1;
            }
            slot.insert(iv[s].0, (s as u32, e as u32));
            s = e;
        }
        pr("built");
        // x side in parallel chunks, in row order
        const CH: usize = 1 << 15;
        let parts: Vec<(Vec<u32>, Vec<u32>)> = (0..xn_rows.div_ceil(CH))
            .into_par_iter()
            .map(|c| {
                let (mut xs, mut bs) = (Vec::new(), Vec::new());
                // runs of one key (a table clustered by key) look the key up once
                let mut last: Option<(i64, Option<(u32, u32)>)> = None;
                for r in c * CH..((c + 1) * CH).min(xn_rows) {
                    let Some(k) = xkv[r] else { continue };
                    let hit = match last {
                        Some((lk, h)) if lk == k => h,
                        _ => {
                            let h = slot.get(&k).copied();
                            last = Some((k, h));
                            h
                        }
                    };
                    let Some((a, z)) = hit else { continue };
                    let x = match xk.key(map(&xo.1, r)) {
                        Ok(Some(x)) => x,
                        Ok(None) => continue,
                        Err(()) => {
                            bad.store(true, Ordering::Relaxed);
                            break;
                        }
                    };
                    for e in &iv[a as usize..z as usize] {
                        if e.1 > x {
                            break;
                        }
                        if x <= e.2 {
                            xs.push(r as u32);
                            bs.push(e.3);
                        }
                    }
                }
                (xs, bs)
            })
            .collect();
        if bad.load(Ordering::Relaxed) {
            continue;
        }
        let n: usize = parts.iter().map(|p| p.0.len()).sum();
        let (mut xi, mut bi) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for (a, b) in parts {
            xi.extend(a);
            bi.extend(b);
        }
        pr("probed");
        let (li, ri) = if x_left {
            // within one left row the intervals come in `lo` order: order them by right row
            let mut s = 0usize;
            while s < xi.len() {
                let mut e = s + 1;
                while e < xi.len() && xi[e] == xi[s] {
                    e += 1;
                }
                if e - s > 1 {
                    bi[s..e].sort_unstable();
                }
                s = e;
            }
            (xi, bi)
        } else {
            let mut p: Vec<(u32, u32)> = bi.into_iter().zip(xi).collect();
            p.par_sort_unstable();
            p.into_iter().unzip()
        };
        let mut jobs: Vec<(&Column, &[u32])> = left.columns.iter().map(|c| (c, li.as_slice())).collect();
        jobs.extend(right.columns.iter().map(|c| (c, ri.as_slice())));
        let columns: Vec<Column> = jobs
            .into_par_iter()
            .map(|(c, ix)| Column { name: c.name.clone(), data: kore_join::gather_rows(&c.data, ix) })
            .collect();
        pr("gathered");
        conjuncts.remove(ci);
        crate::testing::KEYED_BAND_HITS.fetch_add(1, Ordering::Relaxed);
        return Some(DataBlock { columns, num_rows: li.len() });
    }
    None
}

/// Partial aggregate of one x-side column per bounds row (`try_band_group_join`).
#[derive(Clone, Copy)]
enum PAgg<'a> {
    CountStar,
    CountF(&'a [Option<f64>]),
    CountI(&'a [Option<i64>]),
    SumF(&'a [Option<f64>]),
    SumI(&'a [Option<i64>]),
    MinF(&'a [Option<f64>]),
    MaxF(&'a [Option<f64>]),
    MinI(&'a [Option<i64>]),
    MaxI(&'a [Option<i64>]),
}

/// One partial state: `f` / `i` the running value, `n` the number of non-NULL inputs (rows for COUNT(*)).
#[derive(Clone, Copy, Default)]
struct St {
    f: f64,
    i: i64,
    n: u64,
}

impl PAgg<'_> {
    /// Adds row `r`; false = not covered (an integer SUM overflow or a NaN under MIN / MAX).
    #[inline]
    fn add(&self, s: &mut St, r: usize) -> bool {
        match *self {
            PAgg::CountStar => s.n += 1,
            PAgg::CountF(v) => {
                if v[r].is_some() {
                    s.n += 1
                }
            }
            PAgg::CountI(v) => {
                if v[r].is_some() {
                    s.n += 1
                }
            }
            PAgg::SumF(v) => {
                if let Some(x) = v[r] {
                    s.f += x;
                    s.n += 1
                }
            }
            PAgg::SumI(v) => {
                if let Some(x) = v[r] {
                    match s.i.checked_add(x) {
                        Some(y) => s.i = y,
                        None => return false,
                    };
                    s.n += 1
                }
            }
            PAgg::MinF(v) | PAgg::MaxF(v) => {
                if let Some(x) = v[r] {
                    if x.is_nan() {
                        return false;
                    }
                    let min = matches!(self, PAgg::MinF(_));
                    if s.n == 0 || (min && x < s.f) || (!min && x > s.f) {
                        s.f = x;
                    }
                    s.n += 1;
                }
            }
            PAgg::MinI(v) | PAgg::MaxI(v) => {
                if let Some(x) = v[r] {
                    let min = matches!(self, PAgg::MinI(_));
                    if s.n == 0 || (min && x < s.i) || (!min && x > s.i) {
                        s.i = x;
                    }
                    s.n += 1;
                }
            }
        }
        true
    }
    /// Folds a later partial state `b` into `a`; false = not covered.
    #[inline]
    fn merge(&self, a: &mut St, b: &St) -> bool {
        if b.n == 0 {
            return true;
        }
        match self {
            PAgg::CountStar | PAgg::CountF(_) | PAgg::CountI(_) => {}
            PAgg::SumF(_) => a.f = if a.n == 0 { b.f } else { a.f + b.f },
            PAgg::SumI(_) => match a.i.checked_add(b.i) {
                Some(y) => a.i = y,
                None => return false,
            },
            PAgg::MinF(_) => {
                if a.n == 0 || b.f < a.f {
                    a.f = b.f
                }
            }
            PAgg::MaxF(_) => {
                if a.n == 0 || b.f > a.f {
                    a.f = b.f
                }
            }
            PAgg::MinI(_) => {
                if a.n == 0 || b.i < a.i {
                    a.i = b.i
                }
            }
            PAgg::MaxI(_) => {
                if a.n == 0 || b.i > a.i {
                    a.i = b.i
                }
            }
        }
        a.n += b.n;
        true
    }
}

/// GROUP BY over a keyed band join without materialising the join (docs/WORKLOAD_BENCH.md, round 4):
/// `SELECT <b columns>, <aggregates of x columns> FROM .. JOIN .. ON x.k = b.k AND x.v BETWEEN b.lo AND b.hi
/// GROUP BY <b columns>` with two stored tables, no other clause, and every aggregate COUNT(*) or COUNT / SUM / MIN /
/// MAX of a BIGINT or DOUBLE x-side column, under an alias. Each x row finds its intervals as `try_keyed_band` does
/// and adds itself to a partial state per matched bounds row; the result is the bounds rows that matched (in the
/// order their first pair appears in the join's pair order), their group columns and the partial states, with
/// the projections rewritten to re-aggregate them (COUNT -> SUM of counts, SUM -> SUM, MIN -> MIN, MAX -> MAX). The
/// caller groups that block with the unchanged GROUP BY. None = not covered; nothing changed.
pub(crate) fn try_band_group_join(
    stmt: &SelectStmt,
    ctx: &crate::executor::KqlContext,
) -> Option<(DataBlock, Vec<Projection>)> {
    use rayon::prelude::*;
    if crate::testing::no_band_groupjoin() || crate::testing::no_keyed_band() {
        return None;
    }
    if stmt.joins.len() != 1
        || stmt.where_clause.is_some()
        || stmt.having.is_some()
        || stmt.qualify.is_some()
        || stmt.distinct
        || !stmt.windows.is_empty()
        || stmt.grouping != Grouping::Plain
        || !stmt.group_sets.is_empty()
        || stmt.group_by.is_empty()
        || !stmt.order_by.is_empty()
        || stmt.limit.is_some()
        || stmt.offset.is_some()
        || stmt.scan_limit.is_some()
        || !stmt.lateral_views.is_empty()
        || stmt.pivot.is_some()
        || stmt.unpivot.is_some()
        || !stmt.set_ops.is_empty()
        || !stmt.hints.is_empty()
        || stmt.group_exprs.iter().any(|e| !matches!(e, Expr::Col(_) | Expr::QualCol(..)))
    {
        return None;
    }
    let j = &stmt.joins[0];
    if j.join_type != JoinKind::Inner || j.push_filter.is_some() || !j.using.is_empty() || j.natural {
        return None;
    }
    let base = |t: &TableExpr| -> Option<(&DataBlock, String)> {
        if t.subquery.is_some()
            || t.values.is_some()
            || t.push_filter.is_some()
            || !t.col_aliases.is_empty()
            || ctx.view_sql(&t.name).is_some()
        {
            return None;
        }
        Some((ctx.get(&t.name)?, t.alias.clone().unwrap_or_else(|| t.name.clone())))
    };
    let sides = [base(&stmt.from)?, base(&j.table)?];
    if sides[0].1.eq_ignore_ascii_case(&sides[1].1) || sides.iter().any(|s| s.0.num_rows >= u32::MAX as usize) {
        return None;
    }
    let pos = |b: &DataBlock, n: &str| -> Option<usize> {
        let mut it = b.columns.iter().enumerate().filter(|(_, c)| c.name.eq_ignore_ascii_case(n));
        let f = it.next()?.0;
        if it.next().is_some() {
            None
        } else {
            Some(f)
        }
    };
    // a plain column -> (side, column index)
    let res = |e: &Expr| -> Option<(usize, usize)> {
        let (q, c) = match e {
            Expr::QualCol(t, c) => (Some(t.as_str()), c.as_str()),
            Expr::Col(c) => match c.split_once('.') {
                Some((t, b)) => (Some(t), b),
                None => (None, c.as_str()),
            },
            _ => return None,
        };
        match q {
            Some(t) => {
                let s = sides.iter().position(|x| x.1.eq_ignore_ascii_case(t))?;
                Some((s, pos(sides[s].0, c)?))
            }
            None => match (pos(sides[0].0, c), pos(sides[1].0, c)) {
                (Some(i), None) => Some((0, i)),
                (None, Some(i)) => Some((1, i)),
                _ => None,
            },
        }
    };
    // ON: exactly one equality of two plain columns across the sides and one BETWEEN of plain columns
    let mut conj: Vec<&Expr> = Vec::new();
    fn split<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
        match e {
            Expr::BinOp { op: BinOpKind::And, left, right } => {
                split(left, out);
                split(right, out);
            }
            _ => out.push(e),
        }
    }
    split(j.on.expr.as_ref()?, &mut conj);
    if conj.len() != 2 {
        return None;
    }
    let (mut eq, mut bt) = (None, None);
    for c in conj {
        match c {
            Expr::BinOp { op: BinOpKind::Eq, left, right } => {
                let (a, b) = (res(left)?, res(right)?);
                if a.0 == b.0 {
                    return None;
                }
                eq = Some(if a.0 == 0 { (a, b) } else { (b, a) });
            }
            Expr::Between { expr, low, high, negated: false } => bt = Some((res(expr)?, res(low)?, res(high)?)),
            _ => return None,
        }
    }
    let (((_, k0), (_, k1)), (xc, loc, hic)) = (eq?, bt?);
    if loc.0 != hic.0 || xc.0 == loc.0 {
        return None;
    }
    let (xs, bs) = (xc.0, loc.0);
    let col = |s: usize, i: usize| &sides[s].0.columns[i].data;
    let (ColumnData::Int64(k0v), ColumnData::Int64(k1v)) = (col(0, k0), col(1, k1)) else { return None };
    let (xkv, bkv) = if xs == 0 { (k0v, k1v) } else { (k1v, k0v) };
    // group columns: bounds-side columns
    let mut gcols: Vec<usize> = Vec::new();
    for g in &stmt.group_by {
        let (s, i) = res(&Expr::Col(g.clone()))?;
        if s != bs {
            return None;
        }
        if !gcols.contains(&i) {
            gcols.push(i);
        }
    }
    let mut aggs: Vec<PAgg<'_>> = Vec::new();
    let mut projs: Vec<Projection> = Vec::new();
    for p in &stmt.projections {
        let Projection::Expr { expr, alias } = p else { return None };
        match expr {
            Expr::Col(_) | Expr::QualCol(..) => {
                let (s, i) = res(expr)?;
                if s != bs || !gcols.contains(&i) {
                    return None;
                }
                projs.push(p.clone());
            }
            Expr::Agg { func, expr: arg } => {
                alias.as_ref()?;
                let a = match (func, arg.as_ref()) {
                    (AggFunc::Count, Expr::Star) => PAgg::CountStar,
                    (AggFunc::Count, Expr::Col(c)) if c == "*" => PAgg::CountStar,
                    (f, e) => {
                        let (s, i) = res(e)?;
                        if s != xs {
                            return None;
                        }
                        match (f, col(s, i)) {
                            (AggFunc::Count, ColumnData::Float64(v)) => PAgg::CountF(v),
                            (AggFunc::Count, ColumnData::Int64(v)) => PAgg::CountI(v),
                            (AggFunc::Sum, ColumnData::Float64(v)) => PAgg::SumF(v),
                            (AggFunc::Sum, ColumnData::Int64(v)) => PAgg::SumI(v),
                            (AggFunc::Min, ColumnData::Float64(v)) => PAgg::MinF(v),
                            (AggFunc::Max, ColumnData::Float64(v)) => PAgg::MaxF(v),
                            (AggFunc::Min, ColumnData::Int64(v)) => PAgg::MinI(v),
                            (AggFunc::Max, ColumnData::Int64(v)) => PAgg::MaxI(v),
                            _ => return None,
                        }
                    }
                };
                let refunc = match func {
                    AggFunc::Min => AggFunc::Min,
                    AggFunc::Max => AggFunc::Max,
                    _ => AggFunc::Sum,
                };
                projs.push(Projection::Expr {
                    expr: Expr::Agg { func: refunc, expr: Box::new(Expr::Col(format!("__gj{}", aggs.len()))) },
                    alias: alias.clone(),
                });
                aggs.push(a);
            }
            _ => return None,
        }
    }
    let (Some(xk), Some(lok), Some(hik)) =
        (Keyer::new(col(xs, xc.1)), Keyer::new(col(bs, loc.1)), Keyer::new(col(bs, hic.1)))
    else {
        return None;
    };
    if xk.int() != lok.int() || xk.int() != hik.int() {
        return None;
    }
    let (xn, bn) = (sides[xs].0.num_rows, sides[bs].0.num_rows);
    let t0 = std::time::Instant::now();
    let pr = |w: &str| {
        if crate::executor::prof_on() {
            eprintln!("[prof] {:>8.1} ms  band group join {w}", t0.elapsed().as_secs_f64() * 1000.0);
        }
    };
    // bounds: (key, lo, hi, row) sorted by key, lo, row; per key its slice; running max of hi within the slice
    let bad = std::sync::atomic::AtomicBool::new(false);
    let mut iv: Vec<(i64, K, K, u32)> = (0..bn)
        .into_par_iter()
        .filter_map(|r| {
            let k = bkv[r]?;
            let (a, b) = match (lok.key(r), hik.key(r)) {
                (Ok(a), Ok(b)) => (a?, b?),
                _ => {
                    bad.store(true, std::sync::atomic::Ordering::Relaxed);
                    return None;
                }
            };
            if a <= b {
                Some((k, a, b, r as u32))
            } else {
                None
            }
        })
        .collect();
    if bad.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    iv.par_sort_unstable_by(|a, b| (a.0, a.1, a.3).cmp(&(b.0, b.1, b.3)));
    let mut maxhi: Vec<K> = Vec::with_capacity(iv.len());
    let mut slot: std::collections::HashMap<i64, (u32, u32), std::hash::BuildHasherDefault<IdHash>> =
        Default::default();
    slot.reserve(iv.len());
    let mut s = 0usize;
    while s < iv.len() {
        let mut e = s;
        while e < iv.len() && iv[e].0 == iv[s].0 {
            maxhi.push(if e == s { iv[e].2 } else { maxhi[e - 1].max(iv[e].2) });
            e += 1;
        }
        slot.insert(iv[s].0, (s as u32, e as u32));
        s = e;
    }
    pr("built");
    // x side in chunks: runs of consecutive contributions to one bounds row (row, first x row, states)
    const CH: usize = 1 << 16;
    let na = aggs.len();
    type Runs = (Vec<u32>, Vec<u32>, Vec<St>);
    let parts: Vec<Option<Runs>> = (0..xn.div_ceil(CH))
        .into_par_iter()
        .map(|c| {
            let (mut rb, mut rf, mut st): Runs = (Vec::new(), Vec::new(), Vec::new());
            let mut last: Option<(i64, Option<(u32, u32)>)> = None;
            for r in c * CH..((c + 1) * CH).min(xn) {
                let Some(k) = xkv[r] else { continue };
                let hit = match last {
                    Some((lk, h)) if lk == k => h,
                    _ => {
                        let h = slot.get(&k).copied();
                        last = Some((k, h));
                        h
                    }
                };
                let Some((a, z)) = hit else { continue };
                let x = match xk.key(r) {
                    Ok(Some(x)) => x,
                    Ok(None) => continue,
                    Err(()) => return None,
                };
                let (a, z) = (a as usize, z as usize);
                let mut i = a + iv[a..z].partition_point(|e| e.1 <= x);
                while i > a {
                    i -= 1;
                    if maxhi[i] < x {
                        break;
                    }
                    if iv[i].2 < x {
                        continue;
                    }
                    let b = iv[i].3;
                    if rb.last() != Some(&b) {
                        rb.push(b);
                        rf.push(r as u32);
                        st.extend(std::iter::repeat(St::default()).take(na));
                    }
                    let base = st.len() - na;
                    for (ai, ag) in aggs.iter().enumerate() {
                        if !ag.add(&mut st[base + ai], r) {
                            return None;
                        }
                    }
                }
            }
            Some((rb, rf, st))
        })
        .collect();
    pr("probed");
    let mut first = vec![u32::MAX; bn];
    let mut acc = vec![St::default(); bn * na];
    let mut cnt = vec![false; bn];
    for p in parts {
        let (rb, rf, st) = p?;
        for (q, (&b, &f)) in rb.iter().zip(&rf).enumerate() {
            let b = b as usize;
            if !cnt[b] {
                cnt[b] = true;
                first[b] = f;
            }
            for (ai, ag) in aggs.iter().enumerate() {
                if !ag.merge(&mut acc[b * na + ai], &st[q * na + ai]) {
                    return None;
                }
            }
        }
    }
    // the join's pair order: by x row when x is the FROM table, by bounds row otherwise
    let mut rows: Vec<u32> = (0..bn as u32).filter(|&b| cnt[b as usize]).collect();
    if xs == 0 {
        rows.sort_unstable_by_key(|&b| (first[b as usize], b));
    }
    let alias = &sides[bs].1;
    let mut columns: Vec<Column> = gcols
        .iter()
        .map(|&i| {
            let c = &sides[bs].0.columns[i];
            Column { name: format!("{alias}.{}", c.name), data: kore_join::gather_rows(&c.data, &rows) }
        })
        .collect();
    for (ai, ag) in aggs.iter().enumerate() {
        let get = |b: u32| acc[b as usize * na + ai];
        let data = match ag {
            PAgg::CountStar | PAgg::CountF(_) | PAgg::CountI(_) => {
                ColumnData::Int64(rows.iter().map(|&b| Some(get(b).n as i64)).collect())
            }
            PAgg::SumF(_) | PAgg::MinF(_) | PAgg::MaxF(_) => ColumnData::Float64(
                rows.iter()
                    .map(|&b| {
                        let s = get(b);
                        (s.n > 0).then_some(s.f)
                    })
                    .collect(),
            ),
            PAgg::SumI(_) | PAgg::MinI(_) | PAgg::MaxI(_) => ColumnData::Int64(
                rows.iter()
                    .map(|&b| {
                        let s = get(b);
                        (s.n > 0).then_some(s.i)
                    })
                    .collect(),
            ),
        };
        columns.push(Column { name: format!("__gj{ai}"), data });
    }
    pr("partials");
    crate::testing::BAND_GROUPJOIN_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // it is a keyed band join evaluation too (its pairs are aggregated instead of materialised)
    crate::testing::KEYED_BAND_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some((DataBlock { columns, num_rows: rows.len() }, projs))
}
