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

use kore_core::{Column, ColumnData, DataBlock};
use crate::ast::*;
use crate::executor::{eval_expr, find_col_in_block, ExprVal};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum K { I(i64), D(u32) }

/// `YYYY-MM-DD` with digits only, as a sortable number; None otherwise.
fn iso_day(s: &str) -> Option<u32> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' { return None; }
    let mut v = 0u32;
    for (i, &c) in b.iter().enumerate() {
        if i == 4 || i == 7 { continue; }
        if !c.is_ascii_digit() { return None; }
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
        ColumnData::Str(v) => v.iter().map(|x| match x { None => Some(None), Some(s) => iso_day(s).map(|d| Some(K::D(d))) }).collect(),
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
    if crate::testing::no_band_join() || left.num_rows == 0 || right.num_rows == 0 { return None; }
    if (left.num_rows as u128) * (right.num_rows as u128) < 1 << 16 { return None; }
    for ci in 0..conjuncts.len() {
        let Expr::Between { expr, low, high, negated: false } = &conjuncts[ci] else { continue };
        let name = match expr.as_ref() { Expr::Col(c) => c.clone(), Expr::QualCol(t, c) => format!("{t}.{c}"), _ => continue };
        // `x` on one side, both bounds read only the other side
        let (xside, other, x_left) = match (find_col_in_block(&name, left), find_col_in_block(&name, right)) {
            (Some(n), None) => ((left, n), right, true),
            (None, Some(n)) => ((right, n), left, false),
            _ => continue,
        };
        if !(all_in(low, other) && all_in(high, other) && none_in(low, xside.0) && none_in(high, xside.0)) { continue; }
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
                _ => { ok = false; break; }
            }
        }
        let failed = crate::scalar::take_error();
        if let Some(e) = prior.or(failed.clone()) { crate::scalar::set_error(e); }
        if !ok || failed.is_some() { continue; }
        // `x` rows sorted by key (row number breaks ties), NULLs left out
        let mut sorted: Vec<(K, u32)> = xk.iter().enumerate().filter_map(|(i, k)| k.map(|k| (k, i as u32))).collect();
        sorted.sort_unstable();
        let mut pairs: Vec<(u32, u32)> = Vec::new(); // (other row, x row)
        for (r, b) in bounds.iter().enumerate() {
            let (Some(lo), Some(hi)) = *b else { continue };
            if lo > hi { continue; }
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
        let mut columns: Vec<Column> = left.columns.iter().map(|c| Column { name: c.name.clone(), data: c.data.take_rows(&li) }).collect();
        columns.extend(right.columns.iter().map(|c| Column { name: c.name.clone(), data: c.data.take_rows(&ri) }));
        conjuncts.remove(ci);
        crate::testing::BAND_JOIN_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Some(DataBlock { columns, num_rows: li.len() });
    }
    None
}
