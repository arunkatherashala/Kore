//! `ASOF [LEFT] JOIN` (docs/DIRECTION.md T1).
//!
//! `l ASOF JOIN r ON l.k = r.k AND l.ts >= r.ts` pairs every left row with the right row of the same keys whose `ts`
//! is the nearest one on the inequality's side: `>=` / `>` (backward) the greatest `r.ts` <= / < `l.ts`, `<=` / `<`
//! (forward) the smallest `r.ts` >= / > `l.ts`. The plain form drops left rows without a match, `ASOF LEFT JOIN` keeps
//! them with NULL right columns. A NULL key or NULL timestamp never matches. When several right rows tie on the best
//! timestamp, the last one in input order is taken going backward and the first one going forward (both paths agree;
//! other engines leave the choice open).
//!
//! Fast path: the right rows are grouped by key, each group is sorted by `ts` once, and each left row finds its match
//! by binary search (O((n + m) log m)). Reference path (`testing::set_no_asof`, `KORE_NO_ASOF`): each left row scans
//! its whole group.
//!
//! The ON condition must be a conjunction of equalities and exactly one inequality (`>=`, `>`, `<=`, `<`), each
//! comparing an expression over the left input with one over the right input.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;

type Fx = std::hash::BuildHasherDefault<crate::executor::FxHasher>;

use crate::ast::*;
use crate::executor::{eval_expr, find_col_in_block, ExprVal};
use kore_core::{Column, ColumnData, DataBlock, KoreError};

const NONE: usize = usize::MAX;

fn err(m: impl Into<String>) -> KoreError {
    KoreError::InvalidArgument(format!("ASOF JOIN: {}", m.into()))
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    L,
    R,
}

fn side_of(e: &Expr, left: &DataBlock, right: &DataBlock) -> Option<Side> {
    let mut refs = Vec::new();
    if !crate::rewrite::referenced_cols(e, &mut refs) || refs.is_empty() {
        return None;
    }
    let in_l = refs.iter().all(|r| find_col_in_block(r, left).is_some());
    let in_r = refs.iter().all(|r| find_col_in_block(r, right).is_some());
    match (in_l, in_r) {
        (true, false) => Some(Side::L),
        (false, true) => Some(Side::R),
        _ => None,
    }
}

/// The values of `e` over `block`: the column itself for a plain column reference, else evaluated row by row.
fn values<'a>(e: &Expr, block: &'a DataBlock) -> std::borrow::Cow<'a, ColumnData> {
    if let Some(name) = crate::rewrite::col_ref(e).and_then(|c| find_col_in_block(&c, block)) {
        if let Some(c) = block.column(&name) {
            return std::borrow::Cow::Borrowed(&c.data);
        }
    }
    let vals: Vec<ExprVal> = (0..block.num_rows).map(|i| eval_expr(e, block, i)).collect();
    let is = |f: fn(&ExprVal) -> bool| vals.iter().any(f);
    let data = if is(|v| matches!(v, ExprVal::Str(_))) {
        ColumnData::Str(
            vals.into_iter()
                .map(|v| match v {
                    ExprVal::Null => None,
                    ExprVal::Str(s) => Some(s),
                    ExprVal::Int(i) => Some(i.to_string()),
                    ExprVal::Float(f) => Some(f.to_string()),
                    ExprVal::Bool(b) => Some(b.to_string()),
                })
                .collect(),
        )
    } else if is(|v| matches!(v, ExprVal::Float(_))) {
        ColumnData::Float64(
            vals.into_iter()
                .map(|v| match v {
                    ExprVal::Int(i) => Some(i as f64),
                    ExprVal::Float(f) => Some(f),
                    ExprVal::Bool(b) => Some(b as i64 as f64),
                    _ => None,
                })
                .collect(),
        )
    } else {
        ColumnData::Int64(
            vals.into_iter()
                .map(|v| match v {
                    ExprVal::Int(i) => Some(i),
                    ExprVal::Bool(b) => Some(b as i64),
                    _ => None,
                })
                .collect(),
        )
    };
    std::borrow::Cow::Owned(data)
}

/// Text of a string column, row by row (None for non-text columns).
fn texts_kind(c: &ColumnData) -> bool {
    matches!(c, ColumnData::Str(_) | ColumnData::StrDict { .. })
}

fn texts(c: &ColumnData) -> Option<Vec<Option<&str>>> {
    match c {
        ColumnData::Str(v) => Some(v.iter().map(|x| x.as_deref()).collect()),
        ColumnData::StrDict { codes, dict } => {
            Some(codes.iter().map(|&k| dict.get(k as usize).map(|s| s.as_str())).collect())
        }
        _ => None,
    }
}

fn ints(c: &ColumnData) -> Option<Cow<'_, [Option<i64>]>> {
    match c {
        ColumnData::Int64(v) => Some(Cow::Borrowed(v.as_slice())),
        ColumnData::Bool(v) => Some(Cow::Owned(v.iter().map(|x| x.map(|b| b as i64)).collect())),
        _ => None,
    }
}

/// A text column whose non-NULL values are all canonical `YYYY-MM-DD` dates, as sortable numbers.
fn days(c: &ColumnData) -> Option<Vec<Option<i64>>> {
    use rayon::prelude::*;
    match c {
        ColumnData::StrDict { codes, dict } => {
            let d: Option<Vec<i64>> = dict.iter().map(|s| iso_day(s)).collect();
            let d = d?;
            Some(codes.par_iter().with_min_len(1 << 14).map(|&k| d.get(k as usize).copied()).collect())
        }
        ColumnData::Str(v) => v
            .par_iter()
            .with_min_len(1 << 14)
            .map(|x| match x {
                None => Some(None),
                Some(s) => iso_day(s).map(Some),
            })
            .collect(),
        _ => None,
    }
}

fn floats(c: &ColumnData) -> Option<Vec<Option<f64>>> {
    match c {
        ColumnData::Float64(v) => Some(v.clone()),
        _ => ints(c).map(|v| v.iter().map(|x| x.map(|i| i as f64)).collect()),
    }
}

/// Dense codes of one key pair in a shared code space (right side first); None = NULL or a left value the right side
/// does not have.
fn key_codes(l: &ColumnData, r: &ColumnData) -> Result<(Vec<Option<u32>>, Vec<Option<u32>>), KoreError> {
    use rayon::prelude::*;
    fn codes<T: std::hash::Hash + Eq + Copy + Send + Sync>(
        l: &[Option<T>],
        r: &[Option<T>],
    ) -> (Vec<Option<u32>>, Vec<Option<u32>>) {
        let mut map: HashMap<T, u32, Fx> = HashMap::default();
        let rc = r
            .iter()
            .map(|x| {
                x.map(|v| {
                    let n = map.len() as u32;
                    *map.entry(v).or_insert(n)
                })
            })
            .collect();
        let lc = l.par_iter().with_min_len(1 << 14).map(|x| x.and_then(|v| map.get(&v).copied())).collect();
        (lc, rc)
    }
    if let (Some(a), Some(b)) = (ints(l), ints(r)) {
        // a narrow integer range: a direct table instead of a hash map
        let (lo, hi) = b.iter().flatten().fold((i64::MAX, i64::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
        if lo <= hi && ((hi as i128 - lo as i128) as u128) < (1u128 << 24).min(8 * (a.len() + b.len()) as u128 + 1024) {
            let mut table = vec![u32::MAX; (hi - lo) as usize + 1];
            let mut n = 0u32;
            let rc = b
                .iter()
                .map(|x| {
                    x.map(|v| {
                        let t = &mut table[(v - lo) as usize];
                        if *t == u32::MAX {
                            *t = n;
                            n += 1;
                        }
                        *t
                    })
                })
                .collect();
            let lc = a
                .par_iter()
                .with_min_len(1 << 14)
                .map(|x| {
                    x.and_then(|v| {
                        if v < lo || v > hi {
                            return None;
                        }
                        let t = table[(v - lo) as usize];
                        (t != u32::MAX).then_some(t)
                    })
                })
                .collect();
            return Ok((lc, rc));
        }
        return Ok(codes(&a, &b));
    }
    if let (Some(a), Some(b)) = (texts(l), texts(r)) {
        return Ok(codes(&a, &b));
    }
    if let (Some(a), Some(b)) = (floats(l), floats(r)) {
        let bits = |v: Vec<Option<f64>>| -> Vec<Option<u64>> {
            v.into_iter().map(|x| x.map(|f| if f == 0.0 { 0u64 } else { f.to_bits() })).collect()
        };
        return Ok(codes(&bits(a), &bits(b)));
    }
    Err(err("an equality compares text with a number"))
}

/// `YYYY-MM-DD` as a sortable number (same order as the text).
fn iso_day(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let mut v = 0i64;
    for (i, &c) in b.iter().enumerate() {
        if i == 4 || i == 7 {
            continue;
        }
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (c - b'0') as i64;
    }
    Some(v)
}

/// The match per left row (`NONE` = no match). `lg` / `rg`: group per row; `op`: left.ts `op` right.ts.
fn matches<T: Copy + Send + Sync>(
    lts: &[Option<T>],
    rts: &[Option<T>],
    lg: &[Option<u32>],
    rg: &[Option<u32>],
    ngroups: usize,
    op: BinOpKind,
    cmp: fn(&T, &T) -> Ordering,
) -> Vec<usize> {
    use rayon::prelude::*;
    // right rows per group, in input order
    let mut off = vec![0usize; ngroups + 1];
    for j in 0..rts.len() {
        if let (Some(g), Some(_)) = (rg[j], rts[j]) {
            off[g as usize + 1] += 1;
        }
    }
    for g in 0..ngroups {
        off[g + 1] += off[g];
    }
    let mut rows = vec![0usize; off[ngroups]];
    let mut fill = off.clone();
    for j in 0..rts.len() {
        if let (Some(g), Some(_)) = (rg[j], rts[j]) {
            rows[fill[g as usize]] = j;
            fill[g as usize] += 1;
        }
    }
    let ts = |j: usize| rts[j].unwrap();
    let backward = matches!(op, BinOpKind::Ge | BinOpKind::Gt);
    let strict = matches!(op, BinOpKind::Gt | BinOpKind::Lt);
    if crate::testing::no_asof() {
        return (0..lts.len())
            .into_par_iter()
            .map(|i| {
                let (Some(g), Some(t)) = (lg[i], lts[i]) else { return NONE };
                let mut best = NONE;
                for &j in &rows[off[g as usize]..off[g as usize + 1]] {
                    let c = cmp(&ts(j), &t);
                    let ok = if backward {
                        if strict {
                            c == Ordering::Less
                        } else {
                            c != Ordering::Greater
                        }
                    } else {
                        if strict {
                            c == Ordering::Greater
                        } else {
                            c != Ordering::Less
                        }
                    };
                    if !ok {
                        continue;
                    }
                    if best == NONE {
                        best = j;
                        continue;
                    }
                    let b = cmp(&ts(j), &ts(best));
                    if (backward && b != Ordering::Less) || (!backward && b == Ordering::Less) {
                        best = j;
                    }
                }
                best
            })
            .collect();
    }
    crate::testing::ASOF_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // sort each group by ts (stable: ties stay in input order)
    let mut groups: Vec<&mut [usize]> = Vec::with_capacity(ngroups);
    let mut rest: &mut [usize] = &mut rows;
    for g in 0..ngroups {
        let (a, b) = rest.split_at_mut(off[g + 1] - off[g]);
        groups.push(a);
        rest = b;
    }
    groups.par_iter_mut().for_each(|s| s.sort_by(|&a, &b| cmp(&ts(a), &ts(b))));
    let sts: Vec<T> = rows.iter().map(|&j| ts(j)).collect();
    (0..lts.len())
        .into_par_iter()
        .with_min_len(1 << 12)
        .map(|i| {
            let (Some(g), Some(t)) = (lg[i], lts[i]) else { return NONE };
            let (a, b) = (off[g as usize], off[g as usize + 1]);
            let (s, v) = (&rows[a..b], &sts[a..b]);
            // first position whose ts is > t (`le`) or >= t (`lt`)
            let after_le = || v.partition_point(|x| cmp(x, &t) != Ordering::Greater);
            let after_lt = || v.partition_point(|x| cmp(x, &t) == Ordering::Less);
            let pos = match (backward, strict) {
                (true, false) => after_le().checked_sub(1),
                (true, true) => after_lt().checked_sub(1),
                (false, false) => Some(after_lt()),
                (false, true) => Some(after_le()),
            };
            pos.and_then(|p| s.get(p).copied()).unwrap_or(NONE)
        })
        .collect()
}

/// `left ASOF [LEFT] JOIN right ON on`: left columns, then right columns.
pub(crate) fn asof_join(
    left: DataBlock,
    right: &DataBlock,
    on: &Expr,
    keep_unmatched: bool,
) -> Result<DataBlock, KoreError> {
    if left.num_rows == 0 || right.num_rows == 0 {
        // nothing can match (an empty input may also lack its columns, so the condition is not resolved)
        let ridx = if keep_unmatched { vec![NONE; left.num_rows] } else { Vec::new() };
        let mut columns: Vec<Column> = left
            .columns
            .into_iter()
            .map(|c| Column { name: c.name, data: if keep_unmatched { c.data } else { c.data.take_rows(&[]) } })
            .collect();
        columns.extend(right.columns.iter().map(|c| Column { name: c.name.clone(), data: c.data.take_rows(&ridx) }));
        return Ok(DataBlock { num_rows: ridx.len(), columns });
    }
    let mut conj = Vec::new();
    crate::rewrite::split_conjuncts(on, &mut conj);
    let mut keys: Vec<(Expr, Expr)> = Vec::new();
    let mut ineq: Option<(Expr, BinOpKind, Expr)> = None;
    for c in &conj {
        let Expr::BinOp { op, left: a, right: b } = c else {
            return Err(err("the ON condition must be equalities AND one inequality"));
        };
        let flip = match op {
            BinOpKind::Eq => BinOpKind::Eq,
            BinOpKind::Ge => BinOpKind::Le,
            BinOpKind::Gt => BinOpKind::Lt,
            BinOpKind::Le => BinOpKind::Ge,
            BinOpKind::Lt => BinOpKind::Gt,
            _ => return Err(err("the ON condition must be equalities AND one inequality")),
        };
        let (l, o, r) = match (side_of(a, &left, right), side_of(b, &left, right)) {
            (Some(Side::L), Some(Side::R)) => ((**a).clone(), op.clone(), (**b).clone()),
            (Some(Side::R), Some(Side::L)) => ((**b).clone(), flip, (**a).clone()),
            _ => return Err(err("each condition must compare a left-side expression with a right-side one")),
        };
        if o == BinOpKind::Eq {
            keys.push((l, r));
        } else if ineq.is_some() {
            return Err(err("exactly one inequality is allowed"));
        } else {
            ineq = Some((l, o, r));
        }
    }
    let Some((lt, op, rt)) = ineq else { return Err(err("the ON condition needs one inequality (>=, >, <=, <)")) };

    // groups: combined key codes
    let (n, m) = (left.num_rows, right.num_rows);
    let (mut lg, mut rg): (Vec<Option<u32>>, Vec<Option<u32>>) = (vec![Some(0); n], vec![Some(0); m]);
    let mut ngroups = 1usize;
    for (k, (le, re)) in keys.iter().enumerate() {
        let (lv, rv) = (values(le, &left), values(re, right));
        let (lc, rc) = key_codes(&lv, &rv)?;
        if k == 0 {
            lg = lc;
            rg = rc;
            ngroups = rg.iter().flatten().map(|&c| c as usize + 1).max().unwrap_or(0);
            continue;
        }
        let mut map: HashMap<(u32, u32), u32, Fx> = HashMap::default();
        for j in 0..m {
            rg[j] = match (rg[j], rc[j]) {
                (Some(a), Some(b)) => {
                    let n = map.len() as u32;
                    Some(*map.entry((a, b)).or_insert(n))
                }
                _ => None,
            };
        }
        for i in 0..n {
            lg[i] = match (lg[i], lc[i]) {
                (Some(a), Some(b)) => map.get(&(a, b)).copied(),
                _ => None,
            };
        }
        ngroups = map.len();
    }

    let (lv, rv) = (values(&lt, &left), values(&rt, right));
    let dd = if texts_kind(&lv) && texts_kind(&rv) { days(&lv).zip(days(&rv)) } else { None };
    let idx = if let Some((da, db)) = dd {
        matches(&da, &db, &lg, &rg, ngroups, op, |x, y| x.cmp(y))
    } else if let (Some(a), Some(b)) = (texts(&lv), texts(&rv)) {
        matches(&a, &b, &lg, &rg, ngroups, op, |x, y| x.cmp(y))
    } else if let (Some(a), Some(b)) = (ints(&lv), ints(&rv)) {
        matches(&a, &b, &lg, &rg, ngroups, op, |x, y| x.cmp(y))
    } else if let (Some(a), Some(b)) = (floats(&lv), floats(&rv)) {
        matches(&a, &b, &lg, &rg, ngroups, op, |x, y| crate::scalar::f64_cmp(*x, *y))
    } else {
        return Err(err("the inequality compares text with a number"));
    };
    drop((lv, rv));

    let (left_cols, ridx): (Vec<Column>, Vec<usize>) = if keep_unmatched {
        (left.columns, idx)
    } else {
        let keep: Vec<usize> = (0..n).filter(|&i| idx[i] != NONE).collect();
        let ridx = keep.iter().map(|&i| idx[i]).collect();
        (left.columns.into_iter().map(|c| Column { name: c.name, data: c.data.take_rows(&keep) }).collect(), ridx)
    };
    let num_rows = ridx.len();
    let mut columns = left_cols;
    columns.extend(right.columns.iter().map(|c| Column { name: c.name.clone(), data: c.data.take_rows(&ridx) }));
    Ok(DataBlock { num_rows, columns })
}
