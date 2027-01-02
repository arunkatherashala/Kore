//! Window functions with Spark SQL semantics: partitions, ORDER BY with NULLS FIRST/LAST, peers, the default
//! frame (`RANGE UNBOUNDED PRECEDING .. CURRENT ROW` when ordered, the whole partition otherwise), explicit
//! `ROWS` and `RANGE` frames (numeric offsets), ranking / distribution functions, LAG/LEAD with defaults,
//! FIRST/LAST/NTH_VALUE and every aggregate. All of it works on `ExprVal` through an evaluation callback.

use std::cmp::Ordering;
use std::collections::HashMap;

use kore_core::{ColumnData, KoreError};

use crate::aggs::{self, AggInput};
use crate::ast::{Expr, FrameBound, FrameMode, OrderByItem, WindowFn, WindowSpec};
use crate::executor::ExprVal;
use crate::scalar::num;

type V = ExprVal;

fn err(msg: impl Into<String>) -> KoreError {
    KoreError::InvalidArgument(msg.into())
}
fn sum_overflow() -> KoreError {
    err("SUM overflow: integer sum exceeds BIGINT range")
}
/// An exact frame total as BIGINT.
fn int_sum(x: i128) -> Result<i64, KoreError> {
    i64::try_from(x).map_err(|_| sum_overflow())
}

/// Compare two sort-key values honouring DESC and the NULL placement (default: NULLs first ascending, last descending).
pub fn cmp_keys(a: &V, b: &V, item: &OrderByItem) -> Ordering {
    let nulls_first = item.nulls_first.unwrap_or(!item.desc);
    match (matches!(a, V::Null), matches!(b, V::Null)) {
        (true, true) => Ordering::Equal,
        (true, false) => {
            if nulls_first {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (false, true) => {
            if nulls_first {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (false, false) => {
            let o = aggs::order_cmp(a, b);
            if item.desc {
                o.reverse()
            } else {
                o
            }
        }
    }
}

/// Ranks (0 for NULL) of text sort keys that are exact decimals too wide for a double; `None` for other keys.
fn wide_keys(k: &[V], item: &OrderByItem) -> Option<Vec<i64>> {
    if !k.iter().any(|v| matches!(v, V::Str(_))) {
        return None;
    }
    let col = kore_core::ColumnData::Str(k.iter().map(crate::scalar::to_str).collect());
    match crate::deckeys::sort_ranks(&col, crate::deckeys::item_name(item)) {
        Some(kore_core::ColumnData::Int64(r)) => Some(r.into_iter().map(|x| x.unwrap_or(0)).collect()),
        _ => None,
    }
}

/// Sort-key values with such decimals replaced by their rank (they compare as numbers).
pub(crate) fn numeric_keys(k: Vec<V>, item: &OrderByItem) -> Vec<V> {
    match wide_keys(&k, item) {
        Some(r) => k.iter().zip(r).map(|(v, r)| if matches!(v, V::Null) { V::Null } else { V::Int(r) }).collect(),
        None => k,
    }
}

fn const_i64(e: &Expr, ev: &mut dyn FnMut(&Expr, usize) -> V) -> Result<i64, KoreError> {
    match ev(e, 0) {
        V::Int(i) if i >= 0 => Ok(i),
        V::Float(f) if f >= 0.0 && f.fract() == 0.0 => Ok(f as i64),
        other => Err(err(format!("window frame offset must be a non-negative integer, got {:?}", other))),
    }
}

struct SlowPart {
    /// original row indices in window order
    rows: Vec<usize>,
    /// peer group start / end (positions, inclusive) for each position
    peer_lo: Vec<usize>,
    peer_hi: Vec<usize>,
}

/// Reference (original, quadratic) implementation, kept for A/B testing (`testing::set_slow_window`).
fn evaluate_slow(
    func: &WindowFn,
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
) -> Result<Vec<V>, KoreError> {
    // ── partitions ──
    let mut part_index: HashMap<String, usize> = HashMap::new();
    let mut part_rows: Vec<Vec<usize>> = Vec::new();
    for r in 0..n {
        let key = if spec.partition_by.is_empty() {
            String::new()
        } else {
            let vals: Vec<V> = spec.partition_by.iter().map(|e| ev(e, r)).collect();
            aggs::row_key(&vals)
        };
        let idx = *part_index.entry(key).or_insert_with(|| {
            part_rows.push(Vec::new());
            part_rows.len() - 1
        });
        part_rows[idx].push(r);
    }

    // ── ordering ──
    let okeys: Vec<Vec<V>> = spec.order_by.iter().map(|o| (0..n).map(|r| ev(&o.expr, r)).collect()).collect();
    let skeys: Vec<Vec<V>> = okeys.iter().zip(&spec.order_by).map(|(k, o)| numeric_keys(k.clone(), o)).collect();
    let cmp_rows = |a: usize, b: usize| -> Ordering {
        for (k, item) in spec.order_by.iter().enumerate() {
            let o = cmp_keys(&skeys[k][a], &skeys[k][b], item);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    };
    let mut parts: Vec<SlowPart> = Vec::with_capacity(part_rows.len());
    for mut rows in part_rows {
        if !spec.order_by.is_empty() {
            rows.sort_by(|&a, &b| cmp_rows(a, b));
        }
        let m = rows.len();
        let mut peer_lo = vec![0usize; m];
        let mut peer_hi = vec![m.saturating_sub(1); m];
        if !spec.order_by.is_empty() {
            for p in 1..m {
                peer_lo[p] = if cmp_rows(rows[p - 1], rows[p]) == Ordering::Equal { peer_lo[p - 1] } else { p };
            }
            for p in (0..m.saturating_sub(1)).rev() {
                peer_hi[p] = if cmp_rows(rows[p], rows[p + 1]) == Ordering::Equal { peer_hi[p + 1] } else { p };
            }
        }
        parts.push(SlowPart { rows, peer_lo, peer_hi });
    }

    let mut out: Vec<V> = vec![V::Null; n];

    // ── frame helper ──
    let frame_spec = spec.frame.clone();
    let ordered = !spec.order_by.is_empty();
    // RANGE offsets are numbers (`10 PRECEDING`) or calendar intervals (`INTERVAL 7 DAYS PRECEDING` over a date)
    #[derive(Clone, Copy)]
    enum Off {
        None,
        Num(i64),
        Interval(i64, &'static str),
    }
    let parse_off = |b: &FrameBound, ev: &mut dyn FnMut(&Expr, usize) -> V| -> Result<Off, KoreError> {
        match b {
            FrameBound::Preceding(e) | FrameBound::Following(e) => match e.as_ref() {
                Expr::FuncCall { name, args } if name == "INTERVAL" => {
                    let k = const_i64_f(&args[0], ev)?;
                    let unit = match args.get(1) {
                        Some(Expr::Str(u)) => crate::datetime::norm_unit(u),
                        _ => None,
                    }
                    .ok_or_else(|| err("unsupported interval unit in window frame"))?;
                    Ok(Off::Interval(k, unit))
                }
                other => Ok(Off::Num(const_i64_f(other, ev)?)),
            },
            _ => Ok(Off::None),
        }
    };
    let (start_off, end_off) = match &frame_spec {
        Some(f) => (parse_off(&f.start, ev)?, parse_off(&f.end, ev)?),
        None => (Off::None, Off::None),
    };
    let interval_frame = matches!(start_off, Off::Interval(..)) || matches!(end_off, Off::Interval(..));
    // dates behind an interval frame, per row
    let range_dts: Vec<Option<crate::datetime::Dt>> = if interval_frame && spec.order_by.len() == 1 {
        okeys[0].iter().map(crate::scalar::to_dt).collect()
    } else {
        Vec::new()
    };
    // order key transformed so that it ascends in window order (descending keys are negated)
    let range_keys: Option<Vec<Option<f64>>> = match &frame_spec {
        Some(f)
            if f.mode == FrameMode::Range
                && !matches!(
                    (&f.start, &f.end),
                    (
                        FrameBound::UnboundedPreceding | FrameBound::CurrentRow,
                        FrameBound::UnboundedFollowing | FrameBound::CurrentRow
                    )
                ) =>
        {
            if spec.order_by.len() != 1 {
                return Err(err("RANGE frame with an offset needs exactly one ORDER BY expression"));
            }
            let desc = spec.order_by[0].desc;
            let mut ks = Vec::with_capacity(n);
            for (r, v) in okeys[0].iter().enumerate() {
                match v {
                    V::Null => ks.push(None),
                    other => {
                        let x = if interval_frame {
                            range_dts[r].map(|d| d.epoch_secs() as f64).ok_or_else(|| {
                                err("an INTERVAL RANGE frame needs a date or timestamp ORDER BY expression")
                            })?
                        } else {
                            num(other)
                                .ok_or_else(|| err("RANGE frame with an offset needs a numeric ORDER BY expression"))?
                        };
                        ks.push(Some(if desc { -x } else { x }));
                    }
                }
            }
            Some(ks)
        }
        _ => None,
    };
    // frame boundary value (in the transformed key space) `off` before / after the current row
    let desc_key = spec.order_by.first().is_some_and(|o| o.desc);
    let shift = |off: Off, preceding: bool, row: usize, c: f64| -> f64 {
        match off {
            Off::None => c,
            Off::Num(k) => {
                if preceding {
                    c - k as f64
                } else {
                    c + k as f64
                }
            }
            Off::Interval(k, unit) => {
                let Some(d) = range_dts.get(row).copied().flatten() else { return c };
                let sign = if preceding { -1 } else { 1 };
                let signed = if desc_key { -sign } else { sign };
                let moved = crate::datetime::add_unit(&d, unit, signed * k).unwrap_or(d);
                let secs = moved.epoch_secs() as f64;
                if desc_key {
                    -secs
                } else {
                    secs
                }
            }
        }
    };
    let rows_off = |o: Off| -> i64 {
        match o {
            Off::Num(k) => k,
            _ => 0,
        }
    };

    // Frame [lo, hi] (positions) of position p in partition `part`; None when empty.
    let frame_of = |part: &SlowPart, p: usize| -> Option<(usize, usize)> {
        let m = part.rows.len() as i64;
        let pi = p as i64;
        let (lo, hi) = match &frame_spec {
            None => {
                if ordered {
                    (0, part.peer_hi[p] as i64)
                } else {
                    (0, m - 1)
                }
            }
            Some(f) => match f.mode {
                FrameMode::Rows => {
                    let lo = match &f.start {
                        FrameBound::UnboundedPreceding => 0,
                        FrameBound::Preceding(_) => pi - rows_off(start_off),
                        FrameBound::CurrentRow => pi,
                        FrameBound::Following(_) => pi + rows_off(start_off),
                        FrameBound::UnboundedFollowing => m,
                    };
                    let hi = match &f.end {
                        FrameBound::UnboundedPreceding => -1,
                        FrameBound::Preceding(_) => pi - rows_off(end_off),
                        FrameBound::CurrentRow => pi,
                        FrameBound::Following(_) => pi + rows_off(end_off),
                        FrameBound::UnboundedFollowing => m - 1,
                    };
                    (lo, hi)
                }
                FrameMode::Groups => {
                    // frame measured in peer groups (rows with equal ORDER BY keys): walk group by group from the current one
                    let mi = m as usize;
                    let back = |start: usize, k: i64| -> Option<usize> {
                        let mut x = start;
                        for _ in 0..k {
                            if x == 0 {
                                return None;
                            }
                            x = part.peer_lo[x - 1];
                        }
                        Some(x)
                    };
                    let fwd = |end: usize, k: i64| -> Option<usize> {
                        let mut x = end;
                        for _ in 0..k {
                            if x + 1 >= mi {
                                return None;
                            }
                            x = part.peer_hi[x + 1];
                        }
                        Some(x)
                    };
                    let lo = match &f.start {
                        FrameBound::UnboundedPreceding => 0,
                        FrameBound::CurrentRow => part.peer_lo[p] as i64,
                        FrameBound::Preceding(_) => back(part.peer_lo[p], rows_off(start_off)).map_or(0, |x| x as i64),
                        FrameBound::Following(_) => {
                            fwd(part.peer_hi[p], rows_off(start_off)).map_or(m, |x| part.peer_lo[x] as i64)
                        }
                        FrameBound::UnboundedFollowing => m,
                    };
                    let hi = match &f.end {
                        FrameBound::UnboundedPreceding => -1,
                        FrameBound::CurrentRow => part.peer_hi[p] as i64,
                        FrameBound::Preceding(_) => {
                            back(part.peer_lo[p], rows_off(end_off)).map_or(-1, |x| part.peer_hi[x] as i64)
                        }
                        FrameBound::Following(_) => fwd(part.peer_hi[p], rows_off(end_off)).map_or(m - 1, |x| x as i64),
                        FrameBound::UnboundedFollowing => m - 1,
                    };
                    (lo, hi)
                }
                FrameMode::Range => match &range_keys {
                    None => {
                        let lo = match &f.start {
                            FrameBound::UnboundedPreceding => 0,
                            FrameBound::CurrentRow => part.peer_lo[p] as i64,
                            _ => 0,
                        };
                        let hi = match &f.end {
                            FrameBound::UnboundedFollowing => m - 1,
                            FrameBound::CurrentRow => part.peer_hi[p] as i64,
                            _ => m - 1,
                        };
                        (lo, hi)
                    }
                    Some(ks) => {
                        let cur = ks[part.rows[p]];
                        match cur {
                            // a NULL key only has the NULL peers in its frame
                            None => (part.peer_lo[p] as i64, part.peer_hi[p] as i64),
                            Some(c) => {
                                // non-NULL positions form one contiguous run
                                let keys: Vec<Option<f64>> = part.rows.iter().map(|&r| ks[r]).collect();
                                let nn_lo = keys.iter().position(|k| k.is_some()).unwrap_or(0);
                                let nn_hi = keys.iter().rposition(|k| k.is_some()).unwrap_or(0);
                                let kv = |i: usize| keys[i].unwrap_or(0.0);
                                let first_ge = |bound: f64| -> i64 {
                                    let (mut a, mut b) = (nn_lo, nn_hi + 1);
                                    while a < b {
                                        let mid = (a + b) / 2;
                                        if kv(mid) >= bound {
                                            b = mid
                                        } else {
                                            a = mid + 1
                                        }
                                    }
                                    a as i64
                                };
                                let last_le = |bound: f64| -> i64 {
                                    let (mut a, mut b) = (nn_lo, nn_hi + 1);
                                    while a < b {
                                        let mid = (a + b) / 2;
                                        if kv(mid) > bound {
                                            b = mid
                                        } else {
                                            a = mid + 1
                                        }
                                    }
                                    a as i64 - 1
                                };
                                let lo = match &f.start {
                                    FrameBound::UnboundedPreceding => 0,
                                    FrameBound::CurrentRow => part.peer_lo[p] as i64,
                                    FrameBound::Preceding(_) => first_ge(shift(start_off, true, part.rows[p], c)),
                                    FrameBound::Following(_) => first_ge(shift(start_off, false, part.rows[p], c)),
                                    FrameBound::UnboundedFollowing => m,
                                };
                                let hi = match &f.end {
                                    FrameBound::UnboundedFollowing => m - 1,
                                    FrameBound::CurrentRow => part.peer_hi[p] as i64,
                                    FrameBound::Preceding(_) => last_le(shift(end_off, true, part.rows[p], c)),
                                    FrameBound::Following(_) => last_le(shift(end_off, false, part.rows[p], c)),
                                    FrameBound::UnboundedPreceding => -1,
                                };
                                (lo, hi)
                            }
                        }
                    }
                },
            },
        };
        let (lo, hi) = (lo.max(0), hi.min(m - 1));
        if lo > hi {
            None
        } else {
            Some((lo as usize, hi as usize))
        }
    };

    match func {
        WindowFn::RowNumber => {
            for part in &parts {
                for (p, &r) in part.rows.iter().enumerate() {
                    out[r] = V::Int(p as i64 + 1);
                }
            }
        }
        WindowFn::Rank => {
            for part in &parts {
                for (p, &r) in part.rows.iter().enumerate() {
                    out[r] = V::Int(part.peer_lo[p] as i64 + 1);
                }
            }
        }
        WindowFn::DenseRank => {
            for part in &parts {
                let mut dense = 0i64;
                for (p, &r) in part.rows.iter().enumerate() {
                    if part.peer_lo[p] == p {
                        dense += 1;
                    }
                    out[r] = V::Int(dense);
                }
            }
        }
        WindowFn::PercentRank => {
            for part in &parts {
                let m = part.rows.len();
                for (p, &r) in part.rows.iter().enumerate() {
                    out[r] = V::Float(if m <= 1 { 0.0 } else { part.peer_lo[p] as f64 / (m - 1) as f64 });
                }
            }
        }
        WindowFn::CumeDist => {
            for part in &parts {
                let m = part.rows.len() as f64;
                for (p, &r) in part.rows.iter().enumerate() {
                    out[r] = V::Float((part.peer_hi[p] + 1) as f64 / m);
                }
            }
        }
        WindowFn::Ntile(k) => {
            let k = match ev(k, 0) {
                V::Int(i) if i > 0 => i as usize,
                _ => return Err(err("NTILE needs a positive integer")),
            };
            for part in &parts {
                let m = part.rows.len();
                let (base, extra) = (m / k, m % k);
                for (p, &r) in part.rows.iter().enumerate() {
                    let bucket = if base == 0 {
                        p + 1
                    } else if p < extra * (base + 1) {
                        p / (base + 1) + 1
                    } else {
                        extra + (p - extra * (base + 1)) / base + 1
                    };
                    out[r] = V::Int(bucket as i64);
                }
            }
        }
        WindowFn::Lag { expr, offset, default } | WindowFn::Lead { expr, offset, default } => {
            let lag = matches!(func, WindowFn::Lag { .. });
            let k = match ev(offset, 0) {
                V::Int(i) => i,
                V::Float(f) => f as i64,
                _ => 1,
            };
            let vals: Vec<V> = (0..n).map(|r| ev(expr, r)).collect();
            for part in &parts {
                let m = part.rows.len() as i64;
                for (p, &r) in part.rows.iter().enumerate() {
                    let q = if lag { p as i64 - k } else { p as i64 + k };
                    out[r] = if q >= 0 && q < m {
                        vals[part.rows[q as usize]].clone()
                    } else {
                        default.as_ref().map(|d| ev(d, r)).unwrap_or(V::Null)
                    };
                }
            }
        }
        WindowFn::FirstValue(e)
        | WindowFn::LastValue(e)
        | WindowFn::FirstValueIgnoreNulls(e)
        | WindowFn::LastValueIgnoreNulls(e) => {
            let first = matches!(func, WindowFn::FirstValue(_) | WindowFn::FirstValueIgnoreNulls(_));
            let ignore = matches!(func, WindowFn::FirstValueIgnoreNulls(_) | WindowFn::LastValueIgnoreNulls(_));
            let vals: Vec<V> = (0..n).map(|r| ev(e, r)).collect();
            for part in &parts {
                for (p, &r) in part.rows.iter().enumerate() {
                    let Some((lo, hi)) = frame_of(part, p) else { continue };
                    let pick = |i: usize| &vals[part.rows[i]];
                    out[r] = if ignore {
                        let found = if first {
                            (lo..=hi).map(pick).find(|v| !matches!(v, V::Null))
                        } else {
                            (lo..=hi).rev().map(pick).find(|v| !matches!(v, V::Null))
                        };
                        found.cloned().unwrap_or(V::Null)
                    } else {
                        pick(if first { lo } else { hi }).clone()
                    };
                }
            }
        }
        WindowFn::NthValue { expr, n: nth } => {
            let k = match ev(nth, 0) {
                V::Int(i) if i > 0 => i as usize,
                _ => return Err(err("NTH_VALUE needs a positive integer")),
            };
            let vals: Vec<V> = (0..n).map(|r| ev(expr, r)).collect();
            for part in &parts {
                for (p, &r) in part.rows.iter().enumerate() {
                    if let Some((lo, hi)) = frame_of(part, p) {
                        if lo + k - 1 <= hi {
                            out[r] = vals[part.rows[lo + k - 1]].clone();
                        }
                    }
                }
            }
        }
        WindowFn::CumSum(e) => {
            let agg = Expr::Agg { func: crate::ast::AggFunc::Sum, expr: e.clone() };
            let inp = aggs::prepare(&agg, n, ev).ok_or_else(|| err("bad CUMSUM"))?;
            for part in &parts {
                for (p, &r) in part.rows.iter().enumerate() {
                    out[r] = aggs::aggregate(&inp, &part.rows[..=p])?;
                }
            }
        }
        WindowFn::Agg { .. } | WindowFn::AggX { .. } => {
            let agg_expr = match func {
                WindowFn::Agg { func: f, expr } => Expr::Agg { func: f.clone(), expr: expr.clone() },
                WindowFn::AggX { name, args, filter } => {
                    Expr::AggX { name: name.clone(), args: args.clone(), distinct: false, filter: filter.clone() }
                }
                _ => unreachable!(),
            };
            let inp = aggs::prepare(&agg_expr, n, ev).ok_or_else(|| err("bad window aggregate"))?;
            let fast = !inp.distinct
                && inp.filter.is_none()
                && inp.args.len() <= 1
                && matches!(inp.name.as_str(), "SUM" | "AVG" | "COUNT")
                && inp.decimal_scale.is_none()
                && !inp.decimal_text; // exact decimal SUM/AVG goes through aggs::aggregate
            for part in &parts {
                let m = part.rows.len();
                // prefix sums over the partition in window order
                let (mut ps, mut pc, mut pni) = (vec![0.0f64; m + 1], vec![0usize; m + 1], vec![0usize; m + 1]);
                // exact integer prefix sums for SUM over BIGINT values
                let mut pi = vec![0i128; m + 1];
                if fast {
                    for (i, &r) in part.rows.iter().enumerate() {
                        let iv = if inp.star {
                            0
                        } else if let V::Int(x) = &inp.args[0][r] {
                            *x
                        } else {
                            0
                        };
                        pi[i + 1] = pi[i] + iv as i128;
                        let (x, is_int) = if inp.star {
                            (Some(1.0), true)
                        } else {
                            let v = &inp.args[0][r];
                            (
                                if inp.name == "COUNT" {
                                    if matches!(v, V::Null) {
                                        None
                                    } else {
                                        Some(1.0)
                                    }
                                } else {
                                    num(v)
                                },
                                matches!(v, V::Int(_)),
                            )
                        };
                        ps[i + 1] = ps[i] + x.unwrap_or(0.0);
                        pc[i + 1] = pc[i] + x.is_some() as usize;
                        pni[i + 1] = pni[i] + (x.is_some() && !is_int) as usize;
                    }
                }
                for (p, &r) in part.rows.iter().enumerate() {
                    let Some((lo, hi)) = frame_of(part, p) else {
                        out[r] = if inp.name == "COUNT" { V::Int(0) } else { V::Null };
                        continue;
                    };
                    out[r] = if fast {
                        let cnt = pc[hi + 1] - pc[lo];
                        let sum = ps[hi + 1] - ps[lo];
                        match inp.name.as_str() {
                            "COUNT" => V::Int(cnt as i64),
                            _ if cnt == 0 => V::Null,
                            "SUM" => {
                                if pni[hi + 1] - pni[lo] == 0 {
                                    V::Int(int_sum(pi[hi + 1] - pi[lo])?)
                                } else {
                                    V::Float(sum)
                                }
                            }
                            _ => V::Float(sum / cnt as f64),
                        }
                    } else {
                        aggs::aggregate(&inp, &part.rows[lo..=hi])?
                    };
                }
            }
        }
    }
    Ok(out)
}

// ───────────────────────── fast implementation ─────────────────────────

use rayon::prelude::*;

/// Below this many rows everything runs on the calling thread.
const PAR_MIN_ROWS: usize = 4096;
/// A partition at least this big is sorted with the parallel stable sort.
const PAR_SORT_MIN: usize = 32768;

/// Typed, allocation-free grouping key (same equivalence as `aggs::key_of`: integral floats equal ints, NULLs equal each other).
#[derive(PartialEq, Eq, Hash)]
enum K<'a> {
    Null,
    I(i64),
    F(u64),
    NaN,
    S(&'a str),
    B(bool),
}

#[inline]
fn kof(v: &V) -> K<'_> {
    match v {
        V::Null => K::Null,
        V::Int(i) => K::I(*i),
        V::Float(f) => {
            if f.is_nan() {
                K::NaN
            } else if f.fract() == 0.0 && f.abs() < 9.0e15 {
                K::I(*f as i64)
            } else {
                K::F(f.to_bits())
            }
        }
        V::Str(s) => K::S(s),
        V::Bool(b) => K::B(*b),
    }
}

/// `kof` of a float value.
#[inline]
fn fkof(f: f64) -> K<'static> {
    if f.is_nan() {
        K::NaN
    } else if f.fract() == 0.0 && f.abs() < 9.0e15 {
        K::I(f as i64)
    } else {
        K::F(f.to_bits())
    }
}

/// Dictionary codes (first-appearance order) of a column, equal where `dict_codes` of the values `eval_expr`
/// reads from it would be equal (same `kof` key), without a value per row.
fn col_codes(c: &ColumnData) -> (Vec<u32>, usize) {
    let mut map: HashMap<K<'_>, u32> = HashMap::new();
    let mut out: Vec<u32> = Vec::with_capacity(c.len());
    macro_rules! code {
        ($k:expr) => {{
            let k = $k;
            let next = map.len() as u32;
            *map.entry(k).or_insert(next)
        }};
    }
    match c {
        ColumnData::Int64(v) => {
            for x in v {
                out.push(code!(x.map_or(K::Null, K::I)));
            }
        }
        ColumnData::Float64(v) => {
            for x in v {
                out.push(code!(x.map_or(K::Null, fkof)));
            }
        }
        ColumnData::Bool(v) => {
            for x in v {
                out.push(code!(x.map_or(K::Null, K::B)));
            }
        }
        ColumnData::Str(v) => {
            for x in v {
                out.push(code!(x.as_deref().map_or(K::Null, K::S)));
            }
        }
        ColumnData::StrDict { codes, dict } => {
            // one lookup per dictionary entry (entries may repeat a string: the lookup is by text)
            let mut per: Vec<u32> = vec![u32::MAX; dict.len()];
            for &k in codes {
                let id = if k == u32::MAX || (k as usize) >= dict.len() {
                    code!(K::Null)
                } else {
                    if per[k as usize] == u32::MAX {
                        per[k as usize] = code!(K::S(dict[k as usize].as_str()));
                    }
                    per[k as usize]
                };
                out.push(id);
            }
        }
    }
    let cnt = map.len();
    (out, cnt)
}

/// Dictionary codes of a column in first-appearance order.
fn dict_codes(col: &[V]) -> (Vec<u32>, usize) {
    let mut map: HashMap<K, u32> = HashMap::new();
    let mut codes = Vec::with_capacity(col.len());
    for v in col {
        let next = map.len() as u32;
        codes.push(*map.entry(kof(v)).or_insert(next));
    }
    (codes, map.len())
}

enum KData<'a> {
    Int(Vec<i64>),
    Flt(Vec<f64>),
    Txt(Vec<&'a str>),
    Gen(&'a [V]),
    IntCol(&'a [Option<i64>]),
    Rank(Vec<u32>),
}

/// One ORDER BY key with a typed comparator (NULL placement and DESC identical to `cmp_keys`).
pub(crate) struct KCol<'a> {
    d: KData<'a>,
    nulls: Option<Vec<bool>>,
    desc: bool,
    nulls_first: bool,
}

impl<'a> KCol<'a> {
    pub(crate) fn new(col: &'a [V], item: &OrderByItem) -> KCol<'a> {
        let nulls_first = item.nulls_first.unwrap_or(!item.desc);
        let has_null = col.iter().any(|v| matches!(v, V::Null));
        let nulls = if has_null { Some(col.iter().map(|v| matches!(v, V::Null)).collect()) } else { None };
        let all_int = col.iter().all(|v| matches!(v, V::Int(_) | V::Null));
        let all_flt = col.iter().all(|v| matches!(v, V::Float(_) | V::Null));
        // text only: `aggs::total_cmp` of two strings is `scalar::cmp_str`
        let all_txt = !crate::testing::no_typed_sort() && col.iter().all(|v| matches!(v, V::Str(_) | V::Null));
        let d = if all_int {
            KData::Int(col.iter().map(|v| if let V::Int(i) = v { *i } else { 0 }).collect())
        } else if all_flt {
            KData::Flt(col.iter().map(|v| if let V::Float(f) = v { *f } else { 0.0 }).collect())
        } else if let Some(ranks) = all_txt.then_some(()).and_then(|_| wide_keys(col, item)) {
            KData::Int(ranks)
        } else if all_txt {
            KData::Txt(col.iter().map(|v| if let V::Str(s) = v { s.as_str() } else { "" }).collect())
        } else {
            KData::Gen(col)
        };
        KCol { d, nulls, desc: item.desc, nulls_first }
    }
    /// The KCol `new` builds from this column's values (as `eval_expr` reads them), built from the column itself:
    /// no value per row. None for types it does not cover (Bool) or when typed sorting is switched off.
    pub(crate) fn from_col(c: &'a ColumnData, item: &OrderByItem) -> Option<KCol<'a>> {
        if crate::testing::no_typed_sort() {
            return None;
        }
        let nulls_first = item.nulls_first.unwrap_or(!item.desc);
        let wide = crate::deckeys::sort_ranks(c, crate::deckeys::item_name(item));
        let (d, nulls): (KData<'a>, Vec<bool>) = match c {
            // read in place (docs/SYNTH_SPEED.md): NULL placement and DESC as in `cmp`
            ColumnData::Int64(v) if !crate::testing::no_window_cols() => {
                return Some(KCol { d: KData::IntCol(v), nulls: None, desc: item.desc, nulls_first })
            }
            ColumnData::Int64(v) => {
                (KData::Int(v.iter().map(|x| x.unwrap_or(0)).collect()), v.iter().map(|x| x.is_none()).collect())
            }
            ColumnData::Float64(v) => {
                (KData::Flt(v.iter().map(|x| x.unwrap_or(0.0)).collect()), v.iter().map(|x| x.is_none()).collect())
            }
            // decimals too wide for a double are ordered by value
            _ if wide.is_some() => match &wide {
                Some(ColumnData::Int64(k)) => {
                    (KData::Int(k.iter().map(|x| x.unwrap_or(0)).collect()), k.iter().map(|x| x.is_none()).collect())
                }
                _ => return None,
            },
            ColumnData::Str(v) => (
                KData::Txt(v.iter().map(|x| x.as_deref().unwrap_or("")).collect()),
                v.iter().map(|x| x.is_none()).collect(),
            ),
            // every dictionary value the same length (ISO dates): `cmp_str` is the byte order, so rows compare by
            // the rank of their dictionary entry (equal texts share a rank)
            ColumnData::StrDict { codes, dict }
                if !crate::testing::no_dict_rank_sort()
                    && dict.len() >= 2
                    && dict.iter().all(|s| s.len() == dict[0].len()) =>
            {
                let mut ix: Vec<u32> = (0..dict.len() as u32).collect();
                ix.sort_unstable_by(|&a, &b| dict[a as usize].as_bytes().cmp(dict[b as usize].as_bytes()));
                let mut rank = vec![0u32; dict.len()];
                let mut cur = 0u32;
                for (i, &e) in ix.iter().enumerate() {
                    if i > 0 && dict[e as usize] != dict[ix[i - 1] as usize] {
                        cur += 1;
                    }
                    rank[e as usize] = cur;
                }
                let nd = dict.len();
                let r: Vec<u32> = codes
                    .par_iter()
                    .with_min_len(1 << 14)
                    .map(|&k| if (k as usize) < nd { rank[k as usize] } else { 0 })
                    .collect();
                let nl: Vec<bool> = codes.par_iter().with_min_len(1 << 14).map(|&k| (k as usize) >= nd).collect();
                (KData::Rank(r), nl)
            }
            ColumnData::StrDict { codes, dict } => (
                KData::Txt(
                    codes
                        .iter()
                        .map(|&k| if k == u32::MAX { "" } else { dict.get(k as usize).map_or("", |s| s.as_str()) })
                        .collect(),
                ),
                codes.iter().map(|&k| k == u32::MAX || dict.get(k as usize).is_none()).collect(),
            ),
            ColumnData::Bool(_) => return None,
        };
        // (an all-NULL column compares Equal everywhere, whichever representation holds the placeholders)
        let nulls = if nulls.iter().any(|&b| b) { Some(nulls) } else { None };
        Some(KCol { d, nulls, desc: item.desc, nulls_first })
    }
    #[inline]
    fn cmp(&self, a: usize, b: usize) -> Ordering {
        if let Some(nl) = &self.nulls {
            match (nl[a], nl[b]) {
                (true, true) => return Ordering::Equal,
                (true, false) => return if self.nulls_first { Ordering::Less } else { Ordering::Greater },
                (false, true) => return if self.nulls_first { Ordering::Greater } else { Ordering::Less },
                _ => {}
            }
        }
        let o = match &self.d {
            KData::IntCol(v) => match (v[a], v[b]) {
                (None, None) => return Ordering::Equal,
                (None, Some(_)) => return if self.nulls_first { Ordering::Less } else { Ordering::Greater },
                (Some(_), None) => return if self.nulls_first { Ordering::Greater } else { Ordering::Less },
                (Some(x), Some(y)) => x.cmp(&y),
            },
            KData::Int(v) => v[a].cmp(&v[b]),
            KData::Flt(v) => aggs::order_cmp_f64(v[a], v[b]),
            KData::Txt(v) => crate::scalar::cmp_str(v[a], v[b]),
            KData::Rank(v) => v[a].cmp(&v[b]),
            KData::Gen(v) => aggs::order_cmp(&v[a], &v[b]),
        };
        if self.desc {
            o.reverse()
        } else {
            o
        }
    }
}

/// Stable sort of the row numbers `order` by the key columns `keys[k][row]` (each compared like `cmp_keys` with
/// `items[k]`), the same order as `order.sort_by(cmp_keys ...)`: typed comparators, and the parallel stable sort
/// for long inputs (stable, so ties keep their input order exactly as the serial sort does).
/// One sort key: the values of every row, or a resolved input column (read in place).
pub(crate) enum KeyIn<'a> {
    Vals(Vec<V>),
    Col(&'a ColumnData),
}

/// `sort_rows` over keys given as values or as columns. A column key sorts exactly as the values
/// `eval_expr` reads from it would (see `KCol::from_col`).
pub(crate) fn sort_rows_in(order: &mut [usize], keys: &[KeyIn], items: &[OrderByItem]) {
    let typed: Option<Vec<KCol>> = keys
        .iter()
        .zip(items)
        .map(|(k, it)| match k {
            KeyIn::Vals(v) => {
                if crate::testing::no_typed_sort() {
                    None
                } else {
                    Some(KCol::new(v, it))
                }
            }
            KeyIn::Col(c) => KCol::from_col(c, it),
        })
        .collect();
    let Some(kcols) = typed else {
        // old path: the values of every key and the generic comparator
        let vals: Vec<Vec<V>> = keys
            .iter()
            .map(|k| match k {
                KeyIn::Vals(v) => v.clone(),
                KeyIn::Col(c) => (0..c.len()).map(|r| crate::executor::cell_of_data(c, r)).collect(),
            })
            .collect();
        return sort_rows(order, &vals, items);
    };
    let cmp = |a: &usize, b: &usize| -> Ordering {
        for k in &kcols {
            let o = k.cmp(*a, *b);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    };
    if order.len() >= PAR_SORT_MIN {
        order.par_sort_by(cmp)
    } else {
        order.sort_by(cmp)
    }
}

pub(crate) fn sort_rows(order: &mut [usize], keys: &[Vec<V>], items: &[OrderByItem]) {
    if crate::testing::no_typed_sort() {
        let ranked: Vec<Vec<V>> = keys.iter().zip(items).map(|(k, o)| numeric_keys(k.clone(), o)).collect();
        let keys = &ranked;
        order.sort_by(|&a, &b| {
            for (k, item) in items.iter().enumerate() {
                let o = cmp_keys(&keys[k][a], &keys[k][b], item);
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        });
        return;
    }
    let kcols: Vec<KCol> = keys.iter().zip(items).map(|(c, it)| KCol::new(c, it)).collect();
    let cmp = |a: &usize, b: &usize| -> Ordering {
        for k in &kcols {
            let o = k.cmp(*a, *b);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    };
    let t = std::time::Instant::now();
    if order.len() >= PAR_SORT_MIN {
        order.par_sort_by(cmp)
    } else {
        order.sort_by(cmp)
    }
    if crate::executor::prof_on() {
        eprintln!(
            "[prof] {:>8.1} ms  sort_rows n={} keys={}",
            t.elapsed().as_secs_f64() * 1000.0,
            order.len(),
            kcols.len()
        );
    }
}

struct NPart {
    /// original row indices in window order
    rows: Vec<usize>,
    peer_lo: Vec<usize>,
    peer_hi: Vec<usize>,
}

/// The rows of every partition in window order, one flat array: partition `p` is `rows[off[p]..off[p + 1]]`
/// (partitions in order of first appearance). One allocation instead of one list per partition.
pub(crate) struct FlatParts {
    pub rows: Vec<usize>,
    pub off: Vec<usize>,
    pub key_sorted: bool,
}

impl FlatParts {
    fn from_nparts(parts: &[NPart]) -> FlatParts {
        let mut off = Vec::with_capacity(parts.len() + 1);
        let mut rows = Vec::with_capacity(parts.iter().map(|p| p.rows.len()).sum());
        off.push(0);
        for p in parts {
            rows.extend_from_slice(&p.rows);
            off.push(rows.len());
        }
        FlatParts { rows, off, key_sorted: false }
    }
    pub(crate) fn len(&self) -> usize {
        self.off.len().saturating_sub(1)
    }
    pub(crate) fn part(&self, p: usize) -> &[usize] {
        &self.rows[self.off[p]..self.off[p + 1]]
    }
}

/// Partition id of every row (order of first appearance) and the partition count, from the typed group ids
/// (`typedagg::group_ids`: same key equality as `kof`, same first-appearance numbering as the hash maps here).
/// None unless every PARTITION BY key is a resolved column.
fn fast_pids(spec: &WindowSpec, n: usize, pcols: &[Option<&ColumnData>]) -> Option<(Vec<u32>, usize)> {
    if crate::testing::no_fast_window()
        || crate::testing::no_typed_sort()
        || spec.partition_by.is_empty()
        || n >= u32::MAX as usize
    {
        return None;
    }
    let cols: Vec<&ColumnData> = (0..spec.partition_by.len())
        .map(|k| pcols.get(k).copied().flatten().filter(|c| c.len() == n))
        .collect::<Option<_>>()?;
    Some(crate::typedagg::group_ids(&cols, n))
}

/// The rows of every partition in row order, partitions by id (a counting sort of the row numbers by `pids`).
fn flat_by_pid(pids: &[u32], nparts: usize) -> FlatParts {
    let mut off = vec![0usize; nparts + 1];
    for &p in pids {
        off[p as usize + 1] += 1;
    }
    for p in 0..nparts {
        off[p + 1] += off[p];
    }
    let mut next = off.clone();
    let mut rows = vec![0usize; pids.len()];
    for (r, &p) in pids.iter().enumerate() {
        let s = &mut next[p as usize];
        rows[*s] = r;
        *s += 1;
    }
    FlatParts { rows, off, key_sorted: false }
}

/// Stable sort of every segment `rows[off[s]..off[s + 1]]` with `cmp`: about 64 runs of whole segments with similar
/// row counts, the runs in parallel.
fn sort_segments(rows: &mut [usize], off: &[usize], cmp: &(dyn Fn(&usize, &usize) -> Ordering + Sync)) {
    let nseg = off.len().saturating_sub(1);
    if nseg == 0 {
        return;
    }
    let n = rows.len();
    let runs = 64usize.min(nseg).max(1);
    let target = n / runs + 1;
    let mut cuts = vec![0usize];
    for p in 1..nseg {
        if off[p] - off[*cuts.last().unwrap()] >= target {
            cuts.push(p);
        }
    }
    cuts.push(nseg);
    let mut slices: Vec<(&mut [usize], usize, usize)> = Vec::with_capacity(cuts.len());
    let mut rest: &mut [usize] = rows;
    for w in cuts.windows(2) {
        let (a, b) = std::mem::take(&mut rest).split_at_mut(off[w[1]] - off[w[0]]);
        slices.push((a, w[0], w[1]));
        rest = b;
    }
    slices.into_par_iter().for_each(|(s, p0, p1)| {
        let base = off[p0];
        for p in p0..p1 {
            let part = &mut s[off[p] - base..off[p + 1] - base];
            if part.len() < 2 {
                continue;
            }
            if part.len() >= PAR_SORT_MIN {
                part.par_sort_by(cmp)
            } else {
                part.sort_by(cmp)
            }
        }
    });
}

/// (min, max) of the non-NULL values, in parallel; None when every value is NULL.
fn int_min_max(v: &[Option<i64>]) -> Option<(i64, i64)> {
    let (lo, hi) = v
        .par_iter()
        .filter_map(|x| *x)
        .fold(|| (i64::MAX, i64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)))
        .reduce(|| (i64::MAX, i64::MIN), |(a, b), (c, d)| (a.min(c), b.max(d)));
    if lo > hi {
        None
    } else {
        Some((lo, hi))
    }
}

/// Rows stably counting-sorted by an integer column (NULL bucket first, then ascending),
/// with the run offsets of the non-empty buckets. None when the value range is too wide
/// for counting (the caller falls back to a comparison sort). Sorting 1M tuples to
/// partition by 100 integer values was ~60ms of the window_top3 hole.
pub(crate) fn counting_rows_by_int(first: &[Option<i64>], n: usize) -> Option<(Vec<usize>, Vec<usize>)> {
    let (lo, hi) = int_min_max(first).unwrap_or((0, -1));
    let range = if lo > hi { 0 } else { (hi as i128 - lo as i128 + 1) as u128 };
    if range > (1 << 20) {
        return None;
    }
    let nb = range as usize + 1; // bucket 0 = NULL
    let bucket = |x: &Option<i64>| match x {
        None => 0,
        Some(v) => v.wrapping_sub(lo) as usize + 1,
    };
    // parallel count + scatter when the bucket table is small enough to replicate per chunk:
    // chunk c writes bucket b at start_b + (rows of b in earlier chunks), ranges disjoint,
    // and chunks in row order keep the sort stable. The serial scatter was ~half the
    // remaining window_top3 cost once the partition sort itself was counting.
    if n >= PAR_MIN_ROWS && nb <= 65536 {
        let nch = (rayon::current_num_threads() * 2).max(1);
        let span = n.div_ceil(nch).max(1);
        let counts: Vec<Vec<u32>> = (0..nch)
            .into_par_iter()
            .map(|c| {
                let mut cnt = vec![0u32; nb];
                for x in &first[(c * span).min(n)..((c + 1) * span).min(n)] {
                    cnt[bucket(x)] += 1;
                }
                cnt
            })
            .collect();
        let mut runs: Vec<usize> = vec![0];
        // next[c][b]: write cursor of chunk c in bucket b
        let mut next: Vec<Vec<usize>> = vec![vec![0usize; nb]; nch];
        let mut at = 0usize;
        for b in 0..nb {
            let mut total_b = 0usize;
            for c in 0..nch {
                next[c][b] = at + total_b;
                total_b += counts[c][b] as usize;
            }
            at += total_b;
            if total_b > 0 && at < n {
                runs.push(at);
            }
        }
        runs.push(n);
        let mut rows = vec![0usize; n];
        struct Scatter(*mut usize);
        // SAFETY: (chunk, bucket) write ranges are disjoint and cover every row once.
        unsafe impl Sync for Scatter {}
        let scatter = Scatter(rows.as_mut_ptr());
        let scatter = &scatter;
        (0..nch).into_par_iter().for_each(|c| {
            let mut cur = next[c].clone();
            for (i, x) in first[(c * span).min(n)..((c + 1) * span).min(n)].iter().enumerate() {
                let b = bucket(x);
                // SAFETY: cur[b] is inside chunk c's disjoint range for bucket b.
                unsafe {
                    *scatter.0.add(cur[b]) = c * span + i;
                }
                cur[b] += 1;
            }
        });
        return Some((rows, runs));
    }
    let mut counts = vec![0usize; nb];
    for x in first {
        counts[bucket(x)] += 1;
    }
    let mut runs: Vec<usize> = vec![0];
    let mut next = vec![0usize; nb];
    let mut at = 0usize;
    for b in 0..nb {
        next[b] = at;
        at += counts[b];
        if counts[b] > 0 && at < n {
            runs.push(at);
        }
    }
    runs.push(n);
    let mut rows = vec![0usize; n];
    for (r, x) in first.iter().enumerate() {
        let b = bucket(x);
        rows[next[b]] = r;
        next[b] += 1;
    }
    Some((rows, runs))
}

/// Stable sort of every segment by one integer ORDER BY column, honouring DESC and NULL
/// placement, via packed (class, key, position) u128 keys sorted in parallel per segment.
/// The generic comparator sort of 100 segments x 10k rows through column indirection was
/// ~110ms of the window_top3 hole; packed keys compare as plain integers.
fn sort_segments_int(rows: &mut [usize], off: &[usize], col: &[Option<i64>], item: &OrderByItem) {
    let nulls_first = item.nulls_first.unwrap_or(!item.desc);
    let key_of = |r: usize, pos: usize| -> u128 {
        let (class, k): (u128, u128) = match col[r] {
            None => (if nulls_first { 0 } else { 2 }, 0),
            Some(v) => {
                let bits = (v as u64) ^ (1 << 63);
                (1, if item.desc { !bits } else { bits } as u128)
            }
        };
        (class << 96) | (k << 32) | pos as u128
    };
    let nseg = off.len().saturating_sub(1);
    if nseg == 0 {
        return;
    }
    let n = rows.len();
    let runs = 64usize.min(nseg).max(1);
    let target = n / runs + 1;
    let mut cuts = vec![0usize];
    for p in 1..nseg {
        if off[p] - off[*cuts.last().unwrap()] >= target {
            cuts.push(p);
        }
    }
    cuts.push(nseg);
    let mut slices: Vec<(&mut [usize], usize, usize)> = Vec::with_capacity(cuts.len());
    let mut rest: &mut [usize] = rows;
    for w in cuts.windows(2) {
        let (a, b) = std::mem::take(&mut rest).split_at_mut(off[w[1]] - off[w[0]]);
        slices.push((a, w[0], w[1]));
        rest = b;
    }
    // narrow order range: (class, offset, position) packs into one u64, half the sort
    // traffic of the u128 keys and no per-segment allocation (buffers reused per slice)
    let narrow = int_min_max(col).filter(|(lo, hi)| (*hi as i128 - *lo as i128) < (1 << 30));
    slices.into_par_iter().for_each(|(s, p0, p1)| {
        let base = off[p0];
        let mut packed64: Vec<u64> = Vec::new();
        let mut packed: Vec<u128> = Vec::new();
        let mut old: Vec<usize> = Vec::new();
        for p in p0..p1 {
            let part = &mut s[off[p] - base..off[p + 1] - base];
            if part.len() < 2 {
                continue;
            }
            old.clear();
            old.extend_from_slice(part);
            match narrow {
                Some((lo, hi)) => {
                    packed64.clear();
                    packed64.extend(old.iter().enumerate().map(|(i, &r)| {
                        let (class, k): (u64, u64) = match col[r] {
                            None => (if nulls_first { 0 } else { 2 }, 0),
                            Some(v) => (1, if item.desc { (hi - v) as u64 } else { (v - lo) as u64 }),
                        };
                        (class << 62) | (k << 32) | i as u64
                    }));
                    packed64.sort_unstable();
                    for (i, pk) in packed64.iter().enumerate() {
                        part[i] = old[(*pk as u32) as usize];
                    }
                }
                None => {
                    packed.clear();
                    packed.extend(old.iter().enumerate().map(|(i, &r)| key_of(r, i)));
                    packed.sort_unstable();
                    for (i, pk) in packed.iter().enumerate() {
                        part[i] = old[(*pk as u32) as usize];
                    }
                }
            }
        }
    });
}

/// Partitions already in the order `order_from_parts` gives (partition keys ascending, NULLs first, as the general
/// path asks for them), each partition's rows in row order: when the first PARTITION BY key is an Int64 column and
/// the others Int64 / text columns. The rows are sorted by the integer key (ties by row number, so the order is
/// stable), each run of one integer value by the other keys (stable, in parallel), and a partition ends where two
/// neighbouring rows differ in a key (`kof` equality). None (use the hash partitions) when switched off, for other
/// key types, or when two different partitions compare equal (the date / timestamp text rule of `cmp_str`), where
/// `order_from_parts` would not apply either.
fn key_sorted_parts(spec: &WindowSpec, n: usize, pcols: &[Option<&ColumnData>]) -> Option<FlatParts> {
    if crate::testing::no_fast_window()
        || crate::testing::no_typed_sort()
        || crate::testing::no_window_order()
        || spec.partition_by.is_empty()
        || n >= u32::MAX as usize
    {
        return None;
    }
    let cols: Vec<&ColumnData> = (0..spec.partition_by.len())
        .map(|k| pcols.get(k).copied().flatten().filter(|c| c.len() == n))
        .collect::<Option<_>>()?;
    let ColumnData::Int64(first) = cols[0] else { return None };
    if cols[1..].iter().any(|c| !matches!(c, ColumnData::Int64(_) | ColumnData::Str(_) | ColumnData::StrDict { .. })) {
        return None;
    }
    let asc = OrderByItem { expr: Expr::Int(0), col: String::new(), desc: false, nulls_first: None };
    let __tk = std::time::Instant::now();
    let kp = |w: &str| {
        if crate::executor::prof_on() {
            eprintln!("[prof] {:>8.1} ms    key_sorted_parts {w}", __tk.elapsed().as_secs_f64() * 1000.0);
        }
    };
    // NULL first (ascending default), then the value; counting sort when the range is
    // narrow, else the order-preserving bits of an i64 in a parallel tuple sort
    let (mut rows, runs) = match counting_rows_by_int(first, n) {
        Some(x) => x,
        None => {
            let mut t: Vec<(u8, u64, u32)> = first
                .par_iter()
                .enumerate()
                .map(|(r, x)| match x {
                    None => (0, 0, r as u32),
                    Some(v) => (1, (*v as u64) ^ (1 << 63), r as u32),
                })
                .collect();
            t.par_sort_unstable();
            let rows: Vec<usize> = t.par_iter().map(|x| x.2 as usize).collect();
            let mut runs: Vec<usize> = vec![0];
            for i in 1..n {
                if (t[i].0, t[i].1) != (t[i - 1].0, t[i - 1].1) {
                    runs.push(i);
                }
            }
            runs.push(n);
            (rows, runs)
        }
    };
    kp(&format!("integer key sorted, {} runs", runs.len() - 1));
    let rest = &cols[1..];
    let cmp_rest = |a: &usize, b: &usize| -> Ordering {
        for c in rest {
            let o = cmp_cell(cell(c, *a).unwrap_or(Cell::Null), cell(c, *b).unwrap_or(Cell::Null), &asc);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    };
    if !rest.is_empty() {
        sort_segments(&mut rows, &runs, &cmp_rest);
    }
    kp("other keys sorted");
    // partition ends: a key differs (exact equality of `kof`); keys that differ but compare equal: not covered
    let same = |a: usize, b: usize| -> bool {
        rest.iter().all(|c| match (cell(c, a).unwrap_or(Cell::Null), cell(c, b).unwrap_or(Cell::Null)) {
            (Cell::Null, Cell::Null) => true,
            (Cell::I(x), Cell::I(y)) => x == y,
            (Cell::S(x), Cell::S(y)) => x == y,
            _ => false,
        })
    };
    // boundary flags in parallel: 1 = a new partition starts here, 2 = two different keys compare equal (not covered)
    let mut is_run = vec![false; n];
    for &r in &runs[..runs.len() - 1] {
        is_run[r] = true;
    }
    let flags: Vec<u8> = (0..n)
        .into_par_iter()
        .with_min_len(1 << 14)
        .map(|i| {
            if i == 0 || is_run[i] {
                return 1;
            }
            if same(rows[i - 1], rows[i]) {
                return 0;
            }
            if cmp_rest(&rows[i - 1], &rows[i]) == Ordering::Equal {
                2
            } else {
                1
            }
        })
        .collect();
    if flags.par_iter().any(|&f| f == 2) {
        return None;
    }
    let mut off: Vec<usize> = flags.iter().enumerate().filter(|(_, &f)| f == 1).map(|(i, _)| i).collect();
    off.push(n);
    kp("partition ends");
    Some(FlatParts { rows, off, key_sorted: true })
}

/// ROW_NUMBER partitions for PARTITION BY <int col> ORDER BY <int col> when both value
/// ranges are narrow: one stable counting sort by the combined (partition, order) bucket
/// gives every partition's rows in window order (ties keep row order) in O(n + buckets),
/// partitions in key order (NULL first) like `key_sorted_parts`. None when a range is
/// too wide or the bucket product would dwarf n.
fn row_number_counting_parts(
    spec: &WindowSpec,
    n: usize,
    pcols: &[Option<&ColumnData>],
    ocols: &[Option<&ColumnData>],
) -> Option<FlatParts> {
    if spec.frame.is_some() || spec.partition_by.len() != 1 || spec.order_by.len() != 1 {
        return None;
    }
    if crate::testing::no_window_order() {
        return None;
    }
    let Some(ColumnData::Int64(pcol)) = pcols.first().copied().flatten().filter(|c| c.len() == n) else { return None };
    let Some(ColumnData::Int64(ocol)) = ocols.first().copied().flatten().filter(|c| c.len() == n) else { return None };
    let item = &spec.order_by[0];
    let nulls_first = item.nulls_first.unwrap_or(!item.desc);
    let (plo, phi) = int_min_max(pcol).unwrap_or((0, -1));
    let (olo, ohi) = int_min_max(ocol).unwrap_or((0, -1));
    let prange = if plo > phi { 0u128 } else { (phi as i128 - plo as i128 + 1) as u128 };
    let orange = if olo > ohi { 0u128 } else { (ohi as i128 - olo as i128 + 1) as u128 };
    let nob = orange as usize + 1;
    if prange > (1 << 20) || orange > (1 << 16) {
        return None;
    }
    // two stable counting stages: by partition (NULL first, ascending), then inside
    // every partition by the order key, partitions in parallel. One combined
    // (partition x order) bucket array needed megabytes of zeroed segment tables.
    let (mut rows, off) = counting_rows_by_int(pcol, n)?;
    let nparts = off.len().saturating_sub(1);
    if nob.saturating_mul(nparts) > n.saturating_mul(4) + (1 << 20) {
        // too many partitions for per-partition counting arrays: packed-key sort
        sort_segments_int(&mut rows, &off, ocol, item);
        return Some(FlatParts { rows, off, key_sorted: true });
    }
    let obucket = |x: &Option<i64>| match x {
        None => {
            if nulls_first {
                0
            } else {
                nob - 1
            }
        }
        Some(v) => {
            let i = v.wrapping_sub(olo) as usize;
            let i = if item.desc { orange as usize - 1 - i } else { i };
            i + if nulls_first { 1 } else { 0 }
        }
    };
    let mut aux = vec![0usize; n];
    // partition segments of rows/aux in parallel (about 64 runs of whole partitions)
    let runs = 64usize.min(nparts).max(1);
    let target = n / runs + 1;
    let mut cuts = vec![0usize];
    for p in 1..nparts {
        if off[p] - off[*cuts.last().unwrap()] >= target {
            cuts.push(p);
        }
    }
    cuts.push(nparts);
    let mut slices: Vec<(&mut [usize], &mut [usize], usize, usize)> = Vec::with_capacity(cuts.len());
    let (mut rest_r, mut rest_a): (&mut [usize], &mut [usize]) = (&mut rows, &mut aux);
    for w in cuts.windows(2) {
        let len = off[w[1]] - off[w[0]];
        let (a, r2) = std::mem::take(&mut rest_r).split_at_mut(len);
        let (b, a2) = std::mem::take(&mut rest_a).split_at_mut(len);
        slices.push((a, b, w[0], w[1]));
        rest_r = r2;
        rest_a = a2;
    }
    slices.into_par_iter().for_each(|(seg_r, seg_a, p0, p1)| {
        let base = off[p0];
        let mut counts = vec![0u32; nob];
        let mut next = vec![0usize; nob];
        for p in p0..p1 {
            let (lo, hi) = (off[p] - base, off[p + 1] - base);
            if hi - lo < 2 {
                continue;
            }
            counts.iter_mut().for_each(|c| *c = 0);
            for &r in &seg_r[lo..hi] {
                counts[obucket(&ocol[r])] += 1;
            }
            let mut at = lo;
            for b in 0..nob {
                next[b] = at;
                at += counts[b] as usize;
            }
            for &r in &seg_r[lo..hi] {
                let b = obucket(&ocol[r]);
                seg_a[next[b]] = r;
                next[b] += 1;
            }
            seg_r[lo..hi].copy_from_slice(&seg_a[lo..hi]);
        }
    });
    Some(FlatParts { rows, off, key_sorted: true })
}

/// `ROW_NUMBER() OVER (spec)` as an Int64 column, without one value or one list per row / partition (the same numbers
/// as `evaluate_cols_keep`: rows of a partition in row order, stably sorted by the ORDER BY keys). Hands the
/// partitions back in `keep` like `evaluate_cols_keep`. None (use `evaluate_cols_keep`) when switched off, when a
/// PARTITION BY key is not a resolved column, or for no rows.
pub(crate) fn row_number_typed(
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    pcols: &[Option<&ColumnData>],
    ocols: &[Option<&ColumnData>],
    keep: &mut Option<FlatParts>,
) -> Option<ColumnData> {
    *keep = None;
    if crate::testing::slow_window() || crate::testing::no_fast_window() || crate::testing::no_typed_sort() || n == 0 {
        return None;
    }
    let __tw = std::time::Instant::now();
    macro_rules! wprof { ($($a:tt)*) => { if crate::executor::prof_on() { eprintln!("[prof] {:>8.1} ms  row_number: {}", __tw.elapsed().as_secs_f64()*1000.0, format!($($a)*)); } } }
    let mut already_ordered = false;
    let mut fp = match row_number_counting_parts(spec, n, pcols, ocols) {
        Some(fp) => {
            already_ordered = true;
            wprof!("counting partitions n={}", fp.len());
            fp
        }
        // one narrow integer PARTITION BY key: counting partitions even when the ORDER BY
        // range is too wide for the two-stage counting sort above — key_sorted_parts would
        // comparison-sort all 1M rows by the partition key instead (~10-30ms of window_top3
        // with a wide order range, where the counting path used to give up entirely)
        None if spec.frame.is_none() && spec.partition_by.len() == 1 && !crate::testing::no_window_order() => {
            match pcols.first().copied().flatten() {
                Some(ColumnData::Int64(pcol)) if pcol.len() == n => match counting_rows_by_int(pcol, n) {
                    Some((rows, off)) => {
                        wprof!("counting partition, wide order n={}", off.len() - 1);
                        FlatParts { rows, off, key_sorted: true }
                    }
                    None => match key_sorted_parts(spec, n, pcols) {
                        Some(fp) => {
                            wprof!("key-sorted partitions n={}", fp.len());
                            fp
                        }
                        None => {
                            let (pids, nparts) = fast_pids(spec, n, pcols)?;
                            wprof!("partition ids n={nparts}");
                            flat_by_pid(&pids, nparts)
                        }
                    },
                },
                _ => match key_sorted_parts(spec, n, pcols) {
                    Some(fp) => {
                        wprof!("key-sorted partitions n={}", fp.len());
                        fp
                    }
                    None => {
                        let (pids, nparts) = fast_pids(spec, n, pcols)?;
                        wprof!("partition ids n={nparts}");
                        flat_by_pid(&pids, nparts)
                    }
                },
            }
        }
        None => match key_sorted_parts(spec, n, pcols) {
            Some(fp) => {
                wprof!("key-sorted partitions n={}", fp.len());
                fp
            }
            None => {
                let (pids, nparts) =
                    if spec.partition_by.is_empty() { (vec![0u32; n], 1) } else { fast_pids(spec, n, pcols)? };
                wprof!("partition ids n={nparts}");
                flat_by_pid(&pids, nparts)
            }
        },
    };
    let nparts = fp.len();
    wprof!("flat partitions");
    if !already_ordered && !spec.order_by.is_empty() {
        // ORDER BY keys as in `sorted_parts_p`: a resolved column in place, anything else one value per row
        let ocol = |k: usize| -> Option<&ColumnData> {
            if spec.frame.is_some() {
                return None;
            }
            ocols.get(k).copied().flatten().filter(|c| c.len() == n && !matches!(c, ColumnData::Bool(_)))
        };
        let okeys: Vec<Vec<V>> = spec
            .order_by
            .iter()
            .enumerate()
            .map(|(k, o)| if ocol(k).is_some() { Vec::new() } else { (0..n).map(|r| ev(&o.expr, r)).collect() })
            .collect();
        let kcols: Vec<KCol> = okeys
            .iter()
            .zip(spec.order_by.iter())
            .enumerate()
            .map(|(k, (c, it))| match ocol(k).and_then(|col| KCol::from_col(col, it)) {
                Some(kc) => kc,
                None => KCol::new(c, it),
            })
            .collect();
        let cmp = |a: &usize, b: &usize| -> Ordering {
            for k in &kcols {
                let o = k.cmp(*a, *b);
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        };
        // every partition sorted in place (stable, like `build` in `sorted_parts_p`);
        // one integer ORDER BY column sorts by packed keys instead of the comparator
        let FlatParts { rows, off, .. } = &mut fp;
        match if spec.order_by.len() == 1 { ocol(0) } else { None } {
            Some(ColumnData::Int64(col)) => sort_segments_int(rows, off, col, &spec.order_by[0]),
            _ => sort_segments(rows, off, &cmp),
        }
    }
    wprof!("partitions sorted");
    let mut out: Vec<Option<i64>> = vec![None; n];
    if n >= PAR_MIN_ROWS && nparts > 1 {
        // partitions write disjoint rows, in parallel
        struct OutScatter(*mut Option<i64>);
        // SAFETY: every row belongs to exactly one partition, written once.
        unsafe impl Sync for OutScatter {}
        impl OutScatter {
            // SAFETY: caller guarantees the index is in bounds and written by one thread only.
            unsafe fn write(&self, at: usize, v: Option<i64>) {
                unsafe {
                    *self.0.add(at) = v;
                }
            }
        }
        let scatter = OutScatter(out.as_mut_ptr());
        (0..nparts).into_par_iter().for_each(|p| {
            let (lo, hi) = (fp.off[p], fp.off[p + 1]);
            for (i, &r) in fp.rows[lo..hi].iter().enumerate() {
                // SAFETY: r is in this partition only (see above).
                unsafe {
                    scatter.write(r, Some(i as i64 + 1));
                }
            }
        });
    } else {
        for p in 0..nparts {
            let (lo, hi) = (fp.off[p], fp.off[p + 1]);
            for (i, &r) in fp.rows[lo..hi].iter().enumerate() {
                out[r] = Some(i as i64 + 1);
            }
        }
    }
    if !crate::testing::no_window_order() {
        *keep = Some(fp);
    }
    crate::testing::FAST_WINDOW_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(ColumnData::Int64(out))
}

/// Per-partition lookup tables for RANGE-with-offset and GROUPS frames.
#[derive(Default)]
struct Ctx {
    keys: Vec<Option<f64>>,
    nn_lo: usize,
    nn_hi: usize,
    gid: Vec<usize>,
    gstart: Vec<usize>,
    gend: Vec<usize>,
}

fn pmap<R: Send, F: Fn(&NPart) -> R + Sync + Send>(parts: &[NPart], n: usize, f: F) -> Vec<R> {
    if n >= PAR_MIN_ROWS && parts.len() > 1 {
        parts.par_iter().map(f).collect()
    } else {
        parts.iter().map(f).collect()
    }
}

/// MIN/MAX are only evaluated with sliding structures when the comparison is a genuine total order on this column.
fn homogeneous(col: &[V]) -> bool {
    let (mut ints, mut flts, mut strs, mut bools) = (false, false, false, false);
    let mut date_len: Option<usize> = None;
    let mut date_mixed = false;
    for v in col {
        match v {
            V::Null => {}
            V::Int(_) => ints = true,
            V::Float(_) => flts = true,
            V::Bool(_) => bools = true,
            V::Str(s) => {
                strs = true;
                if s.len() >= 8 && s.as_bytes()[4] == b'-' {
                    match date_len {
                        None => date_len = Some(s.len()),
                        Some(l) if l != s.len() => date_mixed = true,
                        _ => {}
                    }
                }
            }
        }
    }
    (ints as u8 + flts as u8 + strs as u8 + bools as u8) <= 1 && !date_mixed
}

fn monotone(frames: &[(usize, usize)]) -> bool {
    let (mut pl, mut ph) = (0usize, 0usize);
    for &(l, h) in frames {
        if l > h {
            continue;
        }
        if l < pl || h < ph {
            return false;
        }
        pl = l;
        ph = h;
    }
    true
}

/// Evaluate `func` OVER `spec` for each of `n` rows. `ev(expr, row)` evaluates an expression for a row.
/// Linear / n log n: typed partition keys, typed sorts, per-partition parallelism, sliding frames.
pub fn evaluate(
    func: &WindowFn,
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
) -> Result<Vec<V>, KoreError> {
    evaluate_cols(func, spec, n, ev, &[], &[])
}

/// `evaluate`, with some PARTITION BY / ORDER BY expressions given as resolved input columns
/// (`pcols[k]` / `ocols[k]`; None = evaluate through `ev`): their keys are read from the column in place
/// instead of as one value per row. Same result as `evaluate`.
pub(crate) fn evaluate_cols(
    func: &WindowFn,
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    pcols: &[Option<&ColumnData>],
    ocols: &[Option<&ColumnData>],
) -> Result<Vec<V>, KoreError> {
    evaluate_cols_keep(func, spec, n, ev, pcols, ocols, &mut None)
}

/// `evaluate_cols` that also hands back, in `keep`, the rows of every partition in window order (partitions in
/// order of first appearance), for `order_from_parts`. `keep` stays None on the reference path.
pub(crate) fn evaluate_cols_keep(
    func: &WindowFn,
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    pcols: &[Option<&ColumnData>],
    ocols: &[Option<&ColumnData>],
    keep: &mut Option<FlatParts>,
) -> Result<Vec<V>, KoreError> {
    *keep = None;
    if crate::testing::slow_window() {
        return evaluate_slow(func, spec, n, ev);
    }
    let (parts, okeys) = sorted_parts(spec, n, ev, pcols, ocols);
    let ordered = !spec.order_by.is_empty();
    let __tw = std::time::Instant::now();
    macro_rules! wprof { ($($a:tt)*) => { if crate::executor::prof_on() { eprintln!("[prof] {:>8.1} ms  window: {}", __tw.elapsed().as_secs_f64()*1000.0, format!($($a)*)); } } }
    let _ = || wprof!("");
    if !crate::testing::no_window_order() {
        *keep = Some(FlatParts::from_nparts(&parts));
    }

    let mut out: Vec<V> = vec![V::Null; n];

    // ── frame helper ──
    let frame_spec = spec.frame.clone();
    #[derive(Clone, Copy)]
    enum Off {
        None,
        Num(i64),
        Interval(i64, &'static str),
    }
    let parse_off = |b: &FrameBound, ev: &mut dyn FnMut(&Expr, usize) -> V| -> Result<Off, KoreError> {
        match b {
            FrameBound::Preceding(e) | FrameBound::Following(e) => match e.as_ref() {
                Expr::FuncCall { name, args } if name == "INTERVAL" => {
                    let k = const_i64_f(&args[0], ev)?;
                    let unit = match args.get(1) {
                        Some(Expr::Str(u)) => crate::datetime::norm_unit(u),
                        _ => None,
                    }
                    .ok_or_else(|| err("unsupported interval unit in window frame"))?;
                    Ok(Off::Interval(k, unit))
                }
                other => Ok(Off::Num(const_i64_f(other, ev)?)),
            },
            _ => Ok(Off::None),
        }
    };
    let (start_off, end_off) = match &frame_spec {
        Some(f) => (parse_off(&f.start, ev)?, parse_off(&f.end, ev)?),
        None => (Off::None, Off::None),
    };
    let interval_frame = matches!(start_off, Off::Interval(..)) || matches!(end_off, Off::Interval(..));
    let range_dts: Vec<Option<crate::datetime::Dt>> = if interval_frame && spec.order_by.len() == 1 {
        okeys[0].iter().map(crate::scalar::to_dt).collect()
    } else {
        Vec::new()
    };
    let range_keys: Option<Vec<Option<f64>>> = match &frame_spec {
        Some(f)
            if f.mode == FrameMode::Range
                && !matches!(
                    (&f.start, &f.end),
                    (
                        FrameBound::UnboundedPreceding | FrameBound::CurrentRow,
                        FrameBound::UnboundedFollowing | FrameBound::CurrentRow
                    )
                ) =>
        {
            if spec.order_by.len() != 1 {
                return Err(err("RANGE frame with an offset needs exactly one ORDER BY expression"));
            }
            let desc = spec.order_by[0].desc;
            let mut ks = Vec::with_capacity(n);
            for (r, v) in okeys[0].iter().enumerate() {
                match v {
                    V::Null => ks.push(None),
                    other => {
                        let x = if interval_frame {
                            range_dts[r].map(|d| d.epoch_secs() as f64).ok_or_else(|| {
                                err("an INTERVAL RANGE frame needs a date or timestamp ORDER BY expression")
                            })?
                        } else {
                            num(other)
                                .ok_or_else(|| err("RANGE frame with an offset needs a numeric ORDER BY expression"))?
                        };
                        ks.push(Some(if desc { -x } else { x }));
                    }
                }
            }
            Some(ks)
        }
        _ => None,
    };
    let desc_key = spec.order_by.first().is_some_and(|o| o.desc);
    let shift = |off: Off, preceding: bool, row: usize, c: f64| -> f64 {
        match off {
            Off::None => c,
            Off::Num(k) => {
                if preceding {
                    c - k as f64
                } else {
                    c + k as f64
                }
            }
            Off::Interval(k, unit) => {
                let Some(d) = range_dts.get(row).copied().flatten() else { return c };
                let sign = if preceding { -1 } else { 1 };
                let signed = if desc_key { -sign } else { sign };
                let moved = crate::datetime::add_unit(&d, unit, signed * k).unwrap_or(d);
                let secs = moved.epoch_secs() as f64;
                if desc_key {
                    -secs
                } else {
                    secs
                }
            }
        }
    };
    let rows_off = |o: Off| -> i64 {
        match o {
            Off::Num(k) => k,
            _ => 0,
        }
    };
    let groups_mode = matches!(&frame_spec, Some(f) if f.mode == FrameMode::Groups);

    let make_ctx = |part: &NPart| -> Ctx {
        let mut c = Ctx::default();
        let m = part.rows.len();
        if let Some(ks) = &range_keys {
            c.keys = part.rows.iter().map(|&r| ks[r]).collect();
            c.nn_lo = c.keys.iter().position(|k| k.is_some()).unwrap_or(0);
            c.nn_hi = c.keys.iter().rposition(|k| k.is_some()).unwrap_or(0);
        }
        if groups_mode {
            c.gid = vec![0; m];
            for p in 0..m {
                if part.peer_lo[p] == p {
                    c.gstart.push(p);
                    c.gend.push(part.peer_hi[p]);
                }
                c.gid[p] = c.gstart.len() - 1;
            }
        }
        c
    };

    // Frame [lo, hi] (positions) of position p; None when empty.
    let frame_of = |part: &NPart, ctx: &Ctx, p: usize| -> Option<(usize, usize)> {
        let m = part.rows.len() as i64;
        let pi = p as i64;
        let (lo, hi) = match &frame_spec {
            None => {
                if ordered {
                    (0, part.peer_hi[p] as i64)
                } else {
                    (0, m - 1)
                }
            }
            Some(f) => match f.mode {
                FrameMode::Rows => {
                    let lo = match &f.start {
                        FrameBound::UnboundedPreceding => 0,
                        FrameBound::Preceding(_) => pi.saturating_sub(rows_off(start_off)),
                        FrameBound::CurrentRow => pi,
                        FrameBound::Following(_) => pi.saturating_add(rows_off(start_off)),
                        FrameBound::UnboundedFollowing => m,
                    };
                    let hi = match &f.end {
                        FrameBound::UnboundedPreceding => -1,
                        FrameBound::Preceding(_) => pi.saturating_sub(rows_off(end_off)),
                        FrameBound::CurrentRow => pi,
                        FrameBound::Following(_) => pi.saturating_add(rows_off(end_off)),
                        FrameBound::UnboundedFollowing => m - 1,
                    };
                    (lo, hi)
                }
                FrameMode::Groups => {
                    let ng = ctx.gstart.len() as i64;
                    let g = ctx.gid[p] as i64;
                    // `k` groups back / forward from the current one
                    let back = |k: i64| -> Option<usize> {
                        if k > g {
                            None
                        } else {
                            Some((g - k) as usize)
                        }
                    };
                    let fwd = |k: i64| -> Option<usize> {
                        if k >= ng - g {
                            None
                        } else {
                            Some((g + k) as usize)
                        }
                    };
                    let lo = match &f.start {
                        FrameBound::UnboundedPreceding => 0,
                        FrameBound::CurrentRow => part.peer_lo[p] as i64,
                        FrameBound::Preceding(_) => back(rows_off(start_off)).map_or(0, |x| ctx.gstart[x] as i64),
                        FrameBound::Following(_) => fwd(rows_off(start_off)).map_or(m, |x| ctx.gstart[x] as i64),
                        FrameBound::UnboundedFollowing => m,
                    };
                    let hi = match &f.end {
                        FrameBound::UnboundedPreceding => -1,
                        FrameBound::CurrentRow => part.peer_hi[p] as i64,
                        FrameBound::Preceding(_) => back(rows_off(end_off)).map_or(-1, |x| ctx.gend[x] as i64),
                        FrameBound::Following(_) => fwd(rows_off(end_off)).map_or(m - 1, |x| ctx.gend[x] as i64),
                        FrameBound::UnboundedFollowing => m - 1,
                    };
                    (lo, hi)
                }
                FrameMode::Range => match &range_keys {
                    None => {
                        let lo = match &f.start {
                            FrameBound::UnboundedPreceding => 0,
                            FrameBound::CurrentRow => part.peer_lo[p] as i64,
                            _ => 0,
                        };
                        let hi = match &f.end {
                            FrameBound::UnboundedFollowing => m - 1,
                            FrameBound::CurrentRow => part.peer_hi[p] as i64,
                            _ => m - 1,
                        };
                        (lo, hi)
                    }
                    Some(_) => {
                        let cur = ctx.keys[p];
                        match cur {
                            None => (part.peer_lo[p] as i64, part.peer_hi[p] as i64),
                            Some(c) => {
                                let keys = &ctx.keys;
                                let (nn_lo, nn_hi) = (ctx.nn_lo, ctx.nn_hi);
                                let kv = |i: usize| keys[i].unwrap_or(0.0);
                                let first_ge = |bound: f64| -> i64 {
                                    let (mut a, mut b) = (nn_lo, nn_hi + 1);
                                    while a < b {
                                        let mid = (a + b) / 2;
                                        if kv(mid) >= bound {
                                            b = mid
                                        } else {
                                            a = mid + 1
                                        }
                                    }
                                    a as i64
                                };
                                let last_le = |bound: f64| -> i64 {
                                    let (mut a, mut b) = (nn_lo, nn_hi + 1);
                                    while a < b {
                                        let mid = (a + b) / 2;
                                        if kv(mid) > bound {
                                            b = mid
                                        } else {
                                            a = mid + 1
                                        }
                                    }
                                    a as i64 - 1
                                };
                                let row = part.rows[p];
                                let lo = match &f.start {
                                    FrameBound::UnboundedPreceding => 0,
                                    FrameBound::CurrentRow => part.peer_lo[p] as i64,
                                    FrameBound::Preceding(_) => first_ge(shift(start_off, true, row, c)),
                                    FrameBound::Following(_) => first_ge(shift(start_off, false, row, c)),
                                    FrameBound::UnboundedFollowing => m,
                                };
                                let hi = match &f.end {
                                    FrameBound::UnboundedFollowing => m - 1,
                                    FrameBound::CurrentRow => part.peer_hi[p] as i64,
                                    FrameBound::Preceding(_) => last_le(shift(end_off, true, row, c)),
                                    FrameBound::Following(_) => last_le(shift(end_off, false, row, c)),
                                    FrameBound::UnboundedPreceding => -1,
                                };
                                (lo, hi)
                            }
                        }
                    }
                },
            },
        };
        let (lo, hi) = (lo.max(0), hi.min(m - 1));
        if lo > hi {
            None
        } else {
            Some((lo as usize, hi as usize))
        }
    };
    // all frames of a partition; (1, 0) marks an empty one
    let frames_of = |part: &NPart, ctx: &Ctx| -> Vec<(usize, usize)> {
        (0..part.rows.len()).map(|p| frame_of(part, ctx, p).unwrap_or((1, 0))).collect()
    };

    // write per-position results back to the original row order
    fn scatter(out: &mut [V], parts: &[NPart], res: Vec<Vec<V>>) {
        for (part, vs) in parts.iter().zip(res) {
            for (&r, v) in part.rows.iter().zip(vs) {
                out[r] = v;
            }
        }
    }

    match func {
        WindowFn::RowNumber => {
            let res = pmap(&parts, n, |part| (0..part.rows.len()).map(|p| V::Int(p as i64 + 1)).collect::<Vec<_>>());
            scatter(&mut out, &parts, res);
        }
        WindowFn::Rank => {
            let res = pmap(&parts, n, |part| {
                (0..part.rows.len()).map(|p| V::Int(part.peer_lo[p] as i64 + 1)).collect::<Vec<_>>()
            });
            scatter(&mut out, &parts, res);
        }
        WindowFn::DenseRank => {
            let res = pmap(&parts, n, |part| {
                let mut dense = 0i64;
                (0..part.rows.len())
                    .map(|p| {
                        if part.peer_lo[p] == p {
                            dense += 1;
                        }
                        V::Int(dense)
                    })
                    .collect::<Vec<_>>()
            });
            scatter(&mut out, &parts, res);
        }
        WindowFn::PercentRank => {
            let res = pmap(&parts, n, |part| {
                let m = part.rows.len();
                (0..m)
                    .map(|p| V::Float(if m <= 1 { 0.0 } else { part.peer_lo[p] as f64 / (m - 1) as f64 }))
                    .collect::<Vec<_>>()
            });
            scatter(&mut out, &parts, res);
        }
        WindowFn::CumeDist => {
            let res = pmap(&parts, n, |part| {
                let m = part.rows.len() as f64;
                (0..part.rows.len()).map(|p| V::Float((part.peer_hi[p] + 1) as f64 / m)).collect::<Vec<_>>()
            });
            scatter(&mut out, &parts, res);
        }
        WindowFn::Ntile(k) => {
            let k = match ev(k, 0) {
                V::Int(i) if i > 0 => i as usize,
                _ => return Err(err("NTILE needs a positive integer")),
            };
            let res = pmap(&parts, n, |part| {
                let m = part.rows.len();
                let (base, extra) = (m / k, m % k);
                (0..m)
                    .map(|p| {
                        let bucket = if base == 0 {
                            p + 1
                        } else if p < extra * (base + 1) {
                            p / (base + 1) + 1
                        } else {
                            extra + (p - extra * (base + 1)) / base + 1
                        };
                        V::Int(bucket as i64)
                    })
                    .collect::<Vec<_>>()
            });
            scatter(&mut out, &parts, res);
        }
        WindowFn::Lag { expr, offset, default } | WindowFn::Lead { expr, offset, default } => {
            let lag = matches!(func, WindowFn::Lag { .. });
            let k = match ev(offset, 0) {
                V::Int(i) => i,
                V::Float(f) => f as i64,
                _ => 1,
            };
            let vals: Vec<V> = (0..n).map(|r| ev(expr, r)).collect();
            for part in &parts {
                let m = part.rows.len() as i64;
                for (p, &r) in part.rows.iter().enumerate() {
                    let q = if lag { (p as i64).saturating_sub(k) } else { (p as i64).saturating_add(k) };
                    out[r] = if q >= 0 && q < m {
                        vals[part.rows[q as usize]].clone()
                    } else {
                        default.as_ref().map(|d| ev(d, r)).unwrap_or(V::Null)
                    };
                }
            }
        }
        WindowFn::FirstValue(e)
        | WindowFn::LastValue(e)
        | WindowFn::FirstValueIgnoreNulls(e)
        | WindowFn::LastValueIgnoreNulls(e) => {
            let first = matches!(func, WindowFn::FirstValue(_) | WindowFn::FirstValueIgnoreNulls(_));
            let ignore = matches!(func, WindowFn::FirstValueIgnoreNulls(_) | WindowFn::LastValueIgnoreNulls(_));
            let vals: Vec<V> = (0..n).map(|r| ev(e, r)).collect();
            let res = pmap(&parts, n, |part| {
                let m = part.rows.len();
                let ctx = make_ctx(part);
                let pick = |i: usize| &vals[part.rows[i]];
                // next / previous non-NULL position
                let (mut nn_next, mut nn_prev) = (Vec::new(), Vec::new());
                if ignore {
                    nn_next = vec![m; m + 1];
                    for i in (0..m).rev() {
                        nn_next[i] = if matches!(pick(i), V::Null) { nn_next[i + 1] } else { i };
                    }
                    nn_prev = vec![-1i64; m];
                    for i in 0..m {
                        nn_prev[i] = if matches!(pick(i), V::Null) {
                            if i > 0 {
                                nn_prev[i - 1]
                            } else {
                                -1
                            }
                        } else {
                            i as i64
                        };
                    }
                }
                (0..m)
                    .map(|p| {
                        let Some((lo, hi)) = frame_of(part, &ctx, p) else { return V::Null };
                        if ignore {
                            if first {
                                let j = nn_next[lo];
                                if j <= hi {
                                    pick(j).clone()
                                } else {
                                    V::Null
                                }
                            } else {
                                let j = nn_prev[hi];
                                if j >= lo as i64 {
                                    pick(j as usize).clone()
                                } else {
                                    V::Null
                                }
                            }
                        } else {
                            pick(if first { lo } else { hi }).clone()
                        }
                    })
                    .collect::<Vec<_>>()
            });
            scatter(&mut out, &parts, res);
        }
        WindowFn::NthValue { expr, n: nth } => {
            let k = match ev(nth, 0) {
                V::Int(i) if i > 0 => i as usize,
                _ => return Err(err("NTH_VALUE needs a positive integer")),
            };
            let vals: Vec<V> = (0..n).map(|r| ev(expr, r)).collect();
            let res = pmap(&parts, n, |part| {
                let ctx = make_ctx(part);
                (0..part.rows.len())
                    .map(|p| match frame_of(part, &ctx, p) {
                        Some((lo, hi)) if lo.saturating_add(k - 1) <= hi => vals[part.rows[lo + k - 1]].clone(),
                        _ => V::Null,
                    })
                    .collect::<Vec<_>>()
            });
            scatter(&mut out, &parts, res);
        }
        WindowFn::CumSum(e) => {
            let agg = Expr::Agg { func: crate::ast::AggFunc::Sum, expr: e.clone() };
            let inp = aggs::prepare(&agg, n, ev).ok_or_else(|| err("bad CUMSUM"))?;
            let zero = std::iter::empty::<f64>().sum::<f64>();
            let decimal = inp.decimal_scale.is_some() || inp.decimal_text;
            let overflow = std::sync::atomic::AtomicBool::new(false);
            let res = pmap(&parts, n, |part| {
                if decimal {
                    return (0..part.rows.len())
                        .map(|p| aggs::aggregate(&inp, &part.rows[..=p]).unwrap_or(V::Null))
                        .collect::<Vec<_>>();
                }
                let (mut live, mut all_int, mut isum, mut fsum) = (0usize, true, 0i128, zero);
                part.rows
                    .iter()
                    .map(|&r| {
                        let v = &inp.args[0][r];
                        if !matches!(v, V::Null) {
                            live += 1;
                            if let V::Int(i) = v {
                                isum += *i as i128;
                            } else {
                                all_int = false;
                            }
                            if let Some(x) = num(v) {
                                fsum += x;
                            }
                        }
                        if live == 0 {
                            V::Null
                        } else if all_int {
                            V::Int(i64::try_from(isum).unwrap_or_else(|_| {
                                overflow.store(true, std::sync::atomic::Ordering::Relaxed);
                                0
                            }))
                        } else {
                            V::Float(fsum)
                        }
                    })
                    .collect::<Vec<_>>()
            });
            if overflow.into_inner() {
                return Err(sum_overflow());
            }
            scatter(&mut out, &parts, res);
        }
        WindowFn::Agg { .. } | WindowFn::AggX { .. } => {
            let agg_expr = match func {
                WindowFn::Agg { func: f, expr } => Expr::Agg { func: f.clone(), expr: expr.clone() },
                WindowFn::AggX { name, args, filter } => {
                    Expr::AggX { name: name.clone(), args: args.clone(), distinct: false, filter: filter.clone() }
                }
                _ => unreachable!(),
            };
            let inp = aggs::prepare(&agg_expr, n, ev).ok_or_else(|| err("bad window aggregate"))?;
            let plain = !inp.distinct && inp.filter.is_none() && inp.args.len() <= 1;
            let fast = plain
                && matches!(inp.name.as_str(), "SUM" | "AVG" | "COUNT")
                && inp.decimal_scale.is_none()
                && !inp.decimal_text; // exact decimal SUM/AVG via aggs::aggregate
            let minmax = !inp.distinct
                && inp.filter.is_none()
                && !inp.args.is_empty()
                && matches!(inp.name.as_str(), "MIN" | "MAX");
            let is_min = inp.name == "MIN";
            let homog = minmax && homogeneous(&inp.args[0]);
            let cdist = inp.distinct && inp.name == "COUNT" && inp.filter.is_none() && !inp.star && inp.args.len() == 1;
            let res: Vec<Result<Vec<V>, KoreError>> = pmap(&parts, n, |part| {
                let m = part.rows.len();
                let ctx = make_ctx(part);
                let frames = frames_of(part, &ctx);
                if fast {
                    // prefix sums over the partition in window order
                    let (mut ps, mut pc, mut pni) = (vec![0.0f64; m + 1], vec![0usize; m + 1], vec![0usize; m + 1]);
                    // exact integer prefix sums for SUM over BIGINT values
                    let mut pi = vec![0i128; m + 1];
                    for (i, &r) in part.rows.iter().enumerate() {
                        let iv = if inp.star {
                            0
                        } else if let V::Int(x) = &inp.args[0][r] {
                            *x
                        } else {
                            0
                        };
                        pi[i + 1] = pi[i] + iv as i128;
                        let (x, is_int) = if inp.star {
                            (Some(1.0), true)
                        } else {
                            let v = &inp.args[0][r];
                            (
                                if inp.name == "COUNT" {
                                    if matches!(v, V::Null) {
                                        None
                                    } else {
                                        Some(1.0)
                                    }
                                } else {
                                    num(v)
                                },
                                matches!(v, V::Int(_)),
                            )
                        };
                        ps[i + 1] = ps[i] + x.unwrap_or(0.0);
                        pc[i + 1] = pc[i] + x.is_some() as usize;
                        pni[i + 1] = pni[i] + (x.is_some() && !is_int) as usize;
                    }
                    return frames
                        .iter()
                        .map(|&(lo, hi)| {
                            if lo > hi {
                                return Ok(if inp.name == "COUNT" { V::Int(0) } else { V::Null });
                            }
                            let cnt = pc[hi + 1] - pc[lo];
                            let sum = ps[hi + 1] - ps[lo];
                            Ok(match inp.name.as_str() {
                                "COUNT" => V::Int(cnt as i64),
                                _ if cnt == 0 => V::Null,
                                "SUM" => {
                                    if pni[hi + 1] - pni[lo] == 0 {
                                        V::Int(int_sum(pi[hi + 1] - pi[lo])?)
                                    } else {
                                        V::Float(sum)
                                    }
                                }
                                _ => V::Float(sum / cnt as f64),
                            })
                        })
                        .collect();
                }
                if minmax {
                    let col = &inp.args[0];
                    let at = |i: usize| &col[part.rows[i]];
                    let better = |v: &V, b: &V| {
                        let o = aggs::total_cmp(v, b);
                        if is_min {
                            o == Ordering::Less
                        } else {
                            o == Ordering::Greater
                        }
                    };
                    if homog && monotone(&frames) {
                        // monotonic deque: strictly-better pops only, so the front is the first extreme in the frame
                        let mut dq: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
                        let mut next = 0usize;
                        return Ok(frames
                            .iter()
                            .map(|&(lo, hi)| {
                                if lo > hi {
                                    return V::Null;
                                }
                                while next <= hi {
                                    let v = at(next);
                                    if !matches!(v, V::Null) {
                                        while let Some(&b) = dq.back() {
                                            if better(v, at(b)) {
                                                dq.pop_back();
                                            } else {
                                                break;
                                            }
                                        }
                                        dq.push_back(next);
                                    }
                                    next += 1;
                                }
                                while let Some(&f) = dq.front() {
                                    if f < lo {
                                        dq.pop_front();
                                    } else {
                                        break;
                                    }
                                }
                                dq.front().map_or(V::Null, |&i| at(i).clone())
                            })
                            .collect());
                    }
                    // exact left fold per frame; a frame that only grows to the right is extended from the previous one
                    let mut prev: Option<(usize, usize, Option<usize>)> = None;
                    return Ok(frames
                        .iter()
                        .map(|&(lo, hi)| {
                            if lo > hi {
                                return V::Null;
                            }
                            let (mut best, from) = match prev {
                                Some((pl, ph, pb)) if pl == lo && ph <= hi => (pb, ph + 1),
                                _ => (None, lo),
                            };
                            for i in from..=hi {
                                let v = at(i);
                                if matches!(v, V::Null) {
                                    continue;
                                }
                                best = match best {
                                    None => Some(i),
                                    Some(b) => {
                                        if better(v, at(b)) {
                                            Some(i)
                                        } else {
                                            Some(b)
                                        }
                                    }
                                };
                            }
                            prev = Some((lo, hi, best));
                            best.map_or(V::Null, |i| at(i).clone())
                        })
                        .collect());
                }
                if cdist && monotone(&frames) {
                    let col = &inp.args[0];
                    let mut map: HashMap<K, u32> = HashMap::new();
                    let (mut cl, mut ch) = (0usize, 0usize);
                    let mut distinct = 0i64;
                    return Ok(frames
                        .iter()
                        .map(|&(lo, hi)| {
                            if lo > hi {
                                return V::Int(0);
                            }
                            while ch <= hi {
                                let v = &col[part.rows[ch]];
                                if !matches!(v, V::Null) {
                                    let c = map.entry(kof(v)).or_insert(0);
                                    *c += 1;
                                    if *c == 1 {
                                        distinct += 1;
                                    }
                                }
                                ch += 1;
                            }
                            while cl < lo {
                                let v = &col[part.rows[cl]];
                                if !matches!(v, V::Null) {
                                    let c = map.get_mut(&kof(v)).expect("present");
                                    *c -= 1;
                                    if *c == 0 {
                                        distinct -= 1;
                                    }
                                }
                                cl += 1;
                            }
                            V::Int(distinct)
                        })
                        .collect());
                }
                // generic aggregates: frames equal to the previous one reuse its result
                let mut res: Vec<V> = Vec::with_capacity(m);
                let mut prev: Option<((usize, usize), V)> = None;
                for &(lo, hi) in &frames {
                    let v = if lo > hi {
                        if inp.name == "COUNT" {
                            V::Int(0)
                        } else {
                            V::Null
                        }
                    } else if let Some((f, pv)) = &prev {
                        if *f == (lo, hi) {
                            pv.clone()
                        } else {
                            aggs::aggregate(&inp, &part.rows[lo..=hi])?
                        }
                    } else {
                        aggs::aggregate(&inp, &part.rows[lo..=hi])?
                    };
                    if lo <= hi {
                        prev = Some(((lo, hi), v.clone()));
                    }
                    res.push(v);
                }
                Ok(res)
            });
            let mut all = Vec::with_capacity(res.len());
            for r in res {
                all.push(r?);
            }
            scatter(&mut out, &parts, all);
        }
    }
    Ok(out)
}

fn const_i64_f(e: &Expr, ev: &mut dyn FnMut(&Expr, usize) -> V) -> Result<i64, KoreError> {
    const_i64(e, ev)
}

/// Merge a `WINDOW w AS (..)` definition into a spec that refers to it (`OVER w` / `OVER (w ORDER BY ..)`).
pub fn resolve_spec(spec: &WindowSpec, defs: &[(String, WindowSpec)]) -> Result<WindowSpec, KoreError> {
    let Some(base) = &spec.base else { return Ok(spec.clone()) };
    let def = defs
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(base))
        .ok_or_else(|| err(format!("window '{base}' is not defined")))?;
    let mut merged = resolve_spec(&def.1, defs)?;
    if !spec.partition_by.is_empty() {
        merged.partition_by = spec.partition_by.clone();
    }
    if !spec.order_by.is_empty() {
        merged.order_by = spec.order_by.clone();
    }
    if spec.frame.is_some() {
        merged.frame = spec.frame.clone();
    }
    merged.base = None;
    Ok(merged)
}

/// The partitions of `spec` over `n` rows (first-appearance order), each with its rows in window order and its peer
/// ranges, plus the ORDER BY key values that were evaluated per row (empty for keys read from a column in place).
fn sorted_parts(
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    pcols: &[Option<&ColumnData>],
    ocols: &[Option<&ColumnData>],
) -> (Vec<NPart>, Vec<Vec<V>>) {
    sorted_parts_p(spec, n, ev, pcols, ocols, true)
}

/// `sorted_parts`; without `peers` the peer ranges are left empty (for functions that do not read them).
fn sorted_parts_p(
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    pcols: &[Option<&ColumnData>],
    ocols: &[Option<&ColumnData>],
    peers: bool,
) -> (Vec<NPart>, Vec<Vec<V>>) {
    let typed_cols = !crate::testing::no_typed_sort();
    let pcol = |k: usize| -> Option<&ColumnData> {
        if typed_cols {
            pcols.get(k).copied().flatten().filter(|c| c.len() == n)
        } else {
            None
        }
    };

    // ── partitions: typed dictionary codes, first-appearance order ──
    let __tw = std::time::Instant::now();
    let (pids, nparts): (Vec<u32>, usize) = if spec.partition_by.is_empty() {
        (Vec::new(), usize::from(n > 0))
    } else if let Some(x) = fast_pids(spec, n, pcols) {
        x
    } else {
        let mut cols: Vec<Vec<V>> = spec.partition_by.iter().map(|_| Vec::with_capacity(n)).collect();
        for r in 0..n {
            for (k, e) in spec.partition_by.iter().enumerate() {
                if pcol(k).is_none() {
                    cols[k].push(ev(e, r));
                }
            }
        }
        let codes_of = |k: usize| -> (Vec<u32>, usize) {
            match pcol(k) {
                Some(c) => col_codes(c),
                None => dict_codes(&cols[k]),
            }
        };
        let (mut ids, mut cnt) = codes_of(0);
        for k in 1..cols.len() {
            let (codes, _) = codes_of(k);
            let mut map: HashMap<(u32, u32), u32> = HashMap::new();
            for (i, id) in ids.iter_mut().enumerate() {
                let next = map.len() as u32;
                *id = *map.entry((*id, codes[i])).or_insert(next);
            }
            cnt = map.len();
        }
        (ids, cnt)
    };
    let part_rows: Vec<Vec<usize>> = if spec.partition_by.is_empty() {
        if n == 0 {
            Vec::new()
        } else {
            vec![(0..n).collect()]
        }
    } else {
        let mut counts = vec![0usize; nparts];
        for &p in &pids {
            counts[p as usize] += 1;
        }
        let mut v: Vec<Vec<usize>> = counts.iter().map(|&c| Vec::with_capacity(c)).collect();
        for (r, &p) in pids.iter().enumerate() {
            v[p as usize].push(r);
        }
        v
    };

    macro_rules! wprof { ($($a:tt)*) => { if crate::executor::prof_on() { eprintln!("[prof] {:>8.1} ms  window: {}", __tw.elapsed().as_secs_f64()*1000.0, format!($($a)*)); } } }
    wprof!("partitions done n={}", nparts);
    // ── ordering ──
    // a column key is read in place only without a frame clause (RANGE / interval frames read the key values)
    let ocol = |k: usize| -> Option<&ColumnData> {
        if !typed_cols || spec.frame.is_some() {
            return None;
        }
        ocols.get(k).copied().flatten().filter(|c| c.len() == n && !matches!(c, ColumnData::Bool(_)))
    };
    let okeys: Vec<Vec<V>> = spec
        .order_by
        .iter()
        .enumerate()
        .map(|(k, o)| if ocol(k).is_some() { Vec::new() } else { (0..n).map(|r| ev(&o.expr, r)).collect() })
        .collect();
    let kcols: Vec<KCol> = okeys
        .iter()
        .zip(spec.order_by.iter())
        .enumerate()
        .map(|(k, (c, it))| match ocol(k).and_then(|col| KCol::from_col(col, it)) {
            Some(kc) => kc,
            None => KCol::new(c, it),
        })
        .collect();
    let cmp_rows = |a: usize, b: usize| -> Ordering {
        for k in &kcols {
            let o = k.cmp(a, b);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    };
    let ordered = !spec.order_by.is_empty();
    let build = |mut rows: Vec<usize>| -> NPart {
        if ordered {
            if rows.len() >= PAR_SORT_MIN {
                rows.par_sort_by(|&a, &b| cmp_rows(a, b));
            } else {
                rows.sort_by(|&a, &b| cmp_rows(a, b));
            }
        }
        let m = rows.len();
        if !peers {
            return NPart { rows, peer_lo: Vec::new(), peer_hi: Vec::new() };
        }
        let mut peer_lo = vec![0usize; m];
        let mut peer_hi = vec![m.saturating_sub(1); m];
        if ordered {
            for p in 1..m {
                peer_lo[p] = if cmp_rows(rows[p - 1], rows[p]) == Ordering::Equal { peer_lo[p - 1] } else { p };
            }
            for p in (0..m.saturating_sub(1)).rev() {
                peer_hi[p] = if cmp_rows(rows[p], rows[p + 1]) == Ordering::Equal { peer_hi[p + 1] } else { p };
            }
        }
        NPart { rows, peer_lo, peer_hi }
    };
    let parts: Vec<NPart> = if n >= PAR_MIN_ROWS && part_rows.len() > 1 {
        part_rows.into_par_iter().map(build).collect()
    } else {
        part_rows.into_iter().map(build).collect()
    };
    wprof!("partitions sorted");
    (parts, okeys)
}

/// `evaluate_cols_keep` for `LAG` / `LEAD(col, k)` without a default over an Int64 / Float64 column `arg` read in
/// place (docs/SYNTH_SPEED.md): the same partitions and order, the values moved without one `V` per row, returned
/// as the column `general::vals_to_column(.., None)` would build from `evaluate_cols_keep`'s values.
pub(crate) fn lag_lead_typed(
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    pcols: &[Option<&ColumnData>],
    ocols: &[Option<&ColumnData>],
    arg: &ColumnData,
    k: i64,
    lag: bool,
    keep: &mut Option<FlatParts>,
) -> Option<ColumnData> {
    *keep = None;
    if crate::testing::slow_window() || arg.len() != n {
        return None;
    }
    fn shift<T: Copy + Send + Sync>(parts: &[NPart], n: usize, v: &[Option<T>], k: i64, lag: bool) -> Vec<Option<T>> {
        let mut out: Vec<Option<T>> = vec![None; n];
        for part in parts {
            let m = part.rows.len() as i64;
            for (p, &r) in part.rows.iter().enumerate() {
                let q = if lag { (p as i64).saturating_sub(k) } else { (p as i64).saturating_add(k) };
                if q >= 0 && q < m {
                    out[r] = v[part.rows[q as usize]];
                }
            }
        }
        out
    }
    let out = match arg {
        ColumnData::Int64(v) => {
            let (parts, _) = sorted_parts_p(spec, n, ev, pcols, ocols, false);
            let o = shift(&parts, n, v, k, lag);
            if !crate::testing::no_window_order() {
                *keep = Some(FlatParts::from_nparts(&parts));
            }
            if o.iter().all(|x| x.is_none()) {
                ColumnData::Str(vec![None; n])
            } else {
                ColumnData::Int64(o)
            }
        }
        ColumnData::Float64(v) => {
            let (parts, _) = sorted_parts_p(spec, n, ev, pcols, ocols, false);
            let o = shift(&parts, n, v, k, lag);
            if !crate::testing::no_window_order() {
                *keep = Some(FlatParts::from_nparts(&parts));
            }
            if o.iter().all(|x| x.is_none()) {
                ColumnData::Str(vec![None; n])
            } else {
                ColumnData::Float64(o)
            }
        }
        _ => return None,
    };
    Some(out)
}

/// Aggregate input type re-exported for the general path.
pub type WindowAggInput = AggInput;

/// The order `sort_rows_in(order, keys, items)` gives when `items` are a window's PARTITION BY keys (`np` of them)
/// followed by its ORDER BY keys and `parts` are that window's partitions (rows already in window order): the
/// partitions sorted by their key, concatenated. None (sort instead) unless every partition key is an integer or
/// text column read in place, so that rows of one partition compare equal, and no two partitions compare equal.
pub(crate) fn order_from_parts(
    parts: &FlatParts,
    keys: &[KeyIn],
    items: &[OrderByItem],
    np: usize,
    n: usize,
) -> Option<Vec<usize>> {
    if np == 0 || keys.len() < np || parts.rows.len() != n {
        return None;
    }
    let fast = !crate::testing::no_fast_window();
    // partitions built in key order (key_sorted_parts): already the order this function gives; `np` is the window's
    // PARTITION BY count and every key was an Int64 / text column there
    if fast
        && parts.key_sorted
        && keys[..np]
            .iter()
            .all(|k| matches!(k, KeyIn::Col(ColumnData::Int64(_) | ColumnData::Str(_) | ColumnData::StrDict { .. })))
        && items[..np].iter().all(|it| !it.desc && it.nulls_first.is_none())
    {
        return Some(parts.rows.clone());
    }
    let firsts: Vec<usize> =
        (0..parts.len()).filter(|&p| parts.off[p] < parts.off[p + 1]).map(|p| parts.rows[parts.off[p]]).collect();
    // only the first row of every partition is compared: with `small` the key columns are cut down to those rows
    // first (the same values, so the same comparisons) instead of building a key per row of the whole input. When
    // most rows are partitions of their own, the cut copies nearly every text value, so the columns are read in place.
    let small = !(crate::testing::no_window_cols() || fast && firsts.len() * 2 > n);
    let mut cut: Vec<ColumnData> = Vec::new();
    for k in &keys[..np] {
        match k {
            KeyIn::Col(c @ (ColumnData::Int64(_) | ColumnData::Str(_) | ColumnData::StrDict { .. }))
                if c.len() == n =>
            {
                if small {
                    cut.push(c.take_rows(&firsts));
                }
            }
            _ => return None,
        }
    }
    let mut kcols: Vec<KCol> = Vec::with_capacity(np);
    for (k, (key, it)) in keys[..np].iter().zip(&items[..np]).enumerate() {
        let KeyIn::Col(c) = key else { return None };
        kcols.push(if small { KCol::from_col(&cut[k], it)? } else { KCol::from_col(c, it)? });
    }
    // `a`, `b`: positions in `firsts`
    let cmp = |a: usize, b: usize| -> Ordering {
        let (a, b) = if small { (a, b) } else { (firsts[a], firsts[b]) };
        for k in &kcols {
            let o = k.cmp(a, b);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    };
    let mut idx: Vec<usize> = (0..firsts.len()).collect();
    if fast && idx.len() >= PAR_SORT_MIN && !small && np <= 2 {
        if let Some(v) = sort_part_keys(&keys[..np], &items[..np], &firsts) {
            idx = v?;
            let nonempty: Vec<usize> = (0..parts.len()).filter(|&p| parts.off[p] < parts.off[p + 1]).collect();
            let mut out = Vec::with_capacity(n);
            for i in idx {
                out.extend_from_slice(parts.part(nonempty[i]));
            }
            return Some(out);
        }
    }
    if fast && idx.len() >= PAR_SORT_MIN {
        idx.par_sort_by(|&a, &b| cmp(a, b));
        if idx.par_windows(2).any(|w| cmp(w[0], w[1]) != Ordering::Less) {
            return None;
        }
    } else {
        idx.sort_by(|&a, &b| cmp(a, b));
        if idx.windows(2).any(|w| cmp(w[0], w[1]) != Ordering::Less) {
            return None;
        }
    }
    // position in `firsts` -> partition number (empty partitions skipped)
    let nonempty: Vec<usize> = (0..parts.len()).filter(|&p| parts.off[p] < parts.off[p + 1]).collect();
    let mut out = Vec::with_capacity(n);
    for i in idx {
        out.extend_from_slice(parts.part(nonempty[i]));
    }
    Some(out)
}

/// One partition key value for `sort_part_keys` (an Int64 column read as `KData::IntCol`, text as `KData::Txt`).
#[derive(Clone, Copy)]
enum Cell<'a> {
    Null,
    I(i64),
    S(&'a str),
}

fn cell<'a>(c: &'a ColumnData, r: usize) -> Option<Cell<'a>> {
    Some(match c {
        ColumnData::Int64(v) => v[r].map_or(Cell::Null, Cell::I),
        ColumnData::Str(v) => v[r].as_deref().map_or(Cell::Null, Cell::S),
        ColumnData::StrDict { codes, dict } => {
            let k = codes[r];
            if k == u32::MAX {
                Cell::Null
            } else {
                dict.get(k as usize).map_or(Cell::Null, |s| Cell::S(s.as_str()))
            }
        }
        _ => return None,
    })
}

/// `KCol::cmp` of two cells of one key (NULL placement first, then the value order, then DESC).
#[inline]
fn cmp_cell(a: Cell, b: Cell, it: &OrderByItem) -> Ordering {
    let nulls_first = it.nulls_first.unwrap_or(!it.desc);
    let o = match (a, b) {
        (Cell::Null, Cell::Null) => return Ordering::Equal,
        (Cell::Null, _) => return if nulls_first { Ordering::Less } else { Ordering::Greater },
        (_, Cell::Null) => return if nulls_first { Ordering::Greater } else { Ordering::Less },
        (Cell::I(x), Cell::I(y)) => x.cmp(&y),
        (Cell::S(x), Cell::S(y)) => crate::scalar::cmp_str(x, y),
        _ => return Ordering::Equal,
    };
    if it.desc {
        o.reverse()
    } else {
        o
    }
}

/// The partition order of `order_from_parts` for one or two Int64 / text keys, sorting (key, key, position) tuples
/// instead of positions that point into the key columns (no lookups through two arrays per comparison). The same
/// comparisons, the same stable order. None: not covered; Some(None): two partitions compare equal (sort instead).
fn sort_part_keys(keys: &[KeyIn], items: &[OrderByItem], firsts: &[usize]) -> Option<Option<Vec<usize>>> {
    let cols: Vec<&ColumnData> = keys
        .iter()
        .map(|k| match k {
            KeyIn::Col(c) => Some(*c),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let get = |k: usize, r: usize| -> Cell { cell(cols[k], r).unwrap_or(Cell::Null) };
    if cols.iter().any(|c| cell(c, 0).is_none() && !c.is_empty()) || firsts.len() >= u32::MAX as usize {
        return None;
    }
    let idx: Vec<usize> = match cols.len() {
        1 => {
            let mut v: Vec<(Cell, u32)> = firsts.par_iter().enumerate().map(|(i, &r)| (get(0, r), i as u32)).collect();
            v.par_sort_by(|a, b| cmp_cell(a.0, b.0, &items[0]));
            if v.par_windows(2).any(|w| cmp_cell(w[0].0, w[1].0, &items[0]) != Ordering::Less) {
                return Some(None);
            }
            v.into_iter().map(|x| x.1 as usize).collect()
        }
        2 => {
            let c2 = |a: &(Cell, Cell, u32), b: &(Cell, Cell, u32)| {
                cmp_cell(a.0, b.0, &items[0]).then_with(|| cmp_cell(a.1, b.1, &items[1]))
            };
            let mut v: Vec<(Cell, Cell, u32)> =
                firsts.par_iter().enumerate().map(|(i, &r)| (get(0, r), get(1, r), i as u32)).collect();
            v.par_sort_by(c2);
            if v.par_windows(2).any(|w| c2(&w[0], &w[1]) != Ordering::Less) {
                return Some(None);
            }
            v.into_iter().map(|x| x.2 as usize).collect()
        }
        _ => return None,
    };
    Some(Some(idx))
}

// ───────────────────────── typed one-pass windows (docs/WORKLOAD_BENCH.md, round 2) ─────────────────────────

/// Where the frame of position `p` ends (the frame always starts at the partition's first row here).
#[derive(Clone, Copy)]
enum FrameEnd {
    Cur,
    Prec(usize),
    Foll(usize),
    All,
    Peer,
}

/// The frame end of `spec` for a function that reads its frame, when the frame starts at UNBOUNDED PRECEDING and ends
/// at a constant (ROWS) / peer (RANGE) position; None for anything else (the general path takes it).
fn frame_end(spec: &WindowSpec) -> Option<FrameEnd> {
    let ordered = !spec.order_by.is_empty();
    let Some(f) = &spec.frame else { return Some(if ordered { FrameEnd::Peer } else { FrameEnd::All }) };
    if !matches!(f.start, FrameBound::UnboundedPreceding) {
        return None;
    }
    let k = |e: &Expr| match e {
        Expr::Int(k) if *k >= 0 => Some(*k as usize),
        _ => None,
    };
    match f.mode {
        FrameMode::Rows => match &f.end {
            FrameBound::CurrentRow => Some(FrameEnd::Cur),
            FrameBound::Preceding(e) => k(e).map(FrameEnd::Prec),
            FrameBound::Following(e) => k(e).map(FrameEnd::Foll),
            FrameBound::UnboundedFollowing => Some(FrameEnd::All),
            FrameBound::UnboundedPreceding => None,
        },
        FrameMode::Range => match &f.end {
            FrameBound::CurrentRow => Some(if ordered { FrameEnd::Peer } else { FrameEnd::All }),
            FrameBound::UnboundedFollowing => Some(FrameEnd::All),
            _ => None,
        },
        FrameMode::Groups => None,
    }
}

/// What a typed window computes.
#[derive(Clone, Copy, PartialEq)]
enum TFn {
    RowNumber,
    Rank,
    DenseRank,
    Lag(i64),
    Lead(i64),
    First(bool),
    Last(bool),
    Sum,
    Avg,
    Count,
    CountStar,
    Min,
    Max,
}

/// The partitions of `spec` with every partition's rows in window order (the rows `evaluate_cols_keep` gives each
/// partition: row order, stably sorted by the ORDER BY keys). None unless every PARTITION BY key is a resolved column.
fn typed_parts(
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    pcols: &[Option<&ColumnData>],
    ocols: &[Option<&ColumnData>],
) -> Option<FlatParts> {
    let mut fp = match key_sorted_parts(spec, n, pcols) {
        Some(fp) => fp,
        None => {
            let (pids, nparts) =
                if spec.partition_by.is_empty() { (vec![0u32; n], 1) } else { fast_pids(spec, n, pcols)? };
            flat_by_pid(&pids, nparts)
        }
    };
    if !spec.order_by.is_empty() {
        let okeys = order_values(spec, n, ev, ocols);
        let kcols = order_kcols(spec, n, ocols, &okeys);
        let cmp = |a: &usize, b: &usize| -> Ordering {
            for k in &kcols {
                let o = k.cmp(*a, *b);
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        };
        // a partition already in order stays as it is (the stable sort would not move it either)
        let FlatParts { rows, off, .. } = &mut fp;
        let sorted = (0..off.len().saturating_sub(1))
            .into_par_iter()
            .all(|p| rows[off[p]..off[p + 1]].windows(2).all(|w| cmp(&w[0], &w[1]) != Ordering::Greater));
        if !sorted {
            match if spec.order_by.len() == 1 && spec.frame.is_none() { ocol_of(n, ocols, 0) } else { None } {
                Some(ColumnData::Int64(col)) => sort_segments_int(rows, off, col, &spec.order_by[0]),
                _ => sort_segments(rows, off, &cmp),
            }
        }
    }
    Some(fp)
}

/// ORDER BY keys that are not resolved columns, one value per row (empty for column keys).
fn order_values(
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    ocols: &[Option<&ColumnData>],
) -> Vec<Vec<V>> {
    spec.order_by
        .iter()
        .enumerate()
        .map(
            |(k, o)| if ocol_of(n, ocols, k).is_some() { Vec::new() } else { (0..n).map(|r| ev(&o.expr, r)).collect() },
        )
        .collect()
}

fn ocol_of<'a>(n: usize, ocols: &[Option<&'a ColumnData>], k: usize) -> Option<&'a ColumnData> {
    ocols.get(k).copied().flatten().filter(|c| c.len() == n && !matches!(c, ColumnData::Bool(_)))
}

fn order_kcols<'a>(
    spec: &WindowSpec,
    n: usize,
    ocols: &[Option<&'a ColumnData>],
    okeys: &'a [Vec<V>],
) -> Vec<KCol<'a>> {
    okeys
        .iter()
        .zip(spec.order_by.iter())
        .enumerate()
        .map(|(k, (c, it))| match ocol_of(n, ocols, k).and_then(|col| KCol::from_col(col, it)) {
            Some(kc) => kc,
            None => KCol::new(c, it),
        })
        .collect()
}

/// Run `f(partition, positions)` for every partition, partitions in parallel (about 64 runs of whole partitions);
/// `res` holds one slot per position of `fp.rows`.
fn per_part<T: Send>(fp: &FlatParts, res: &mut [T], f: &(dyn Fn(usize, &mut [T]) + Sync)) {
    let off = &fp.off;
    let nseg = off.len().saturating_sub(1);
    if nseg == 0 {
        return;
    }
    let n = res.len();
    if n < PAR_MIN_ROWS {
        for p in 0..nseg {
            f(p, &mut res[off[p]..off[p + 1]]);
        }
        return;
    }
    let target = n / 64 + 1;
    let mut cuts = vec![0usize];
    for p in 1..nseg {
        if off[p] - off[*cuts.last().unwrap()] >= target {
            cuts.push(p);
        }
    }
    cuts.push(nseg);
    let mut slices: Vec<(&mut [T], usize, usize)> = Vec::with_capacity(cuts.len());
    let mut rest: &mut [T] = res;
    for w in cuts.windows(2) {
        let (a, b) = std::mem::take(&mut rest).split_at_mut(off[w[1]] - off[w[0]]);
        slices.push((a, w[0], w[1]));
        rest = b;
    }
    slices.into_par_iter().for_each(|(s, p0, p1)| {
        let base = off[p0];
        for p in p0..p1 {
            f(p, &mut s[off[p] - base..off[p + 1] - base]);
        }
    });
}

/// `res[position]` moved to `out[row]` (positions in `fp.rows` order).
fn scatter_pos<T: Default + Clone + Send>(fp: &FlatParts, mut res: Vec<T>, n: usize) -> Vec<T> {
    let mut out: Vec<T> = vec![T::default(); n];
    for (i, &r) in fp.rows.iter().enumerate() {
        out[r] = std::mem::take(&mut res[i]);
    }
    out
}

/// A window function over typed columns in one pass: ROW_NUMBER, RANK, DENSE_RANK, LAG / LEAD (constant offset, no
/// default), FIRST_VALUE / LAST_VALUE (also IGNORE NULLS), SUM / AVG / COUNT / COUNT(*) / MIN / MAX over a frame that
/// starts at the partition's first row and ends at a constant ROWS offset, the current row's last peer (RANGE / the
/// default frame) or the partition's end. The argument is an Int64 / Float64 column (text too for the value functions
/// and COUNT) read in place, no value per row. `parts` may hold the partitions of an earlier window with the same
/// PARTITION BY / ORDER BY (`reuse`); on success it holds this window's partitions (the `keep` of
/// `evaluate_cols_keep`). Returns the column `general::vals_to_column(.., None)` builds from `evaluate_cols_keep`'s
/// values, or None (nothing changed) when not covered or switched off (`testing::set_no_typed_window`).
pub(crate) fn window_typed(
    func: &WindowFn,
    spec: &WindowSpec,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    pcols: &[Option<&ColumnData>],
    ocols: &[Option<&ColumnData>],
    arg: Option<&ColumnData>,
    parts: &mut Option<FlatParts>,
    reuse: bool,
) -> Option<ColumnData> {
    if crate::testing::no_typed_window()
        || crate::testing::slow_window()
        || crate::testing::no_fast_window()
        || crate::testing::no_typed_sort()
        || n == 0
        || n >= u32::MAX as usize
    {
        return None;
    }
    let num_arg = matches!(arg, Some(ColumnData::Int64(_) | ColumnData::Float64(_)));
    let txt_arg = matches!(arg, Some(ColumnData::Str(_) | ColumnData::StrDict { .. }));
    if arg.is_some_and(|a| a.len() != n) {
        return None;
    }
    let int_lit = |e: &Expr| match e {
        Expr::Int(k) => Some(*k),
        _ => None,
    };
    let tf = match func {
        WindowFn::RowNumber => TFn::RowNumber,
        WindowFn::Rank => TFn::Rank,
        WindowFn::DenseRank => TFn::DenseRank,
        WindowFn::Lag { offset, default: None, .. } if num_arg || txt_arg => TFn::Lag(int_lit(offset)?),
        WindowFn::Lead { offset, default: None, .. } if num_arg || txt_arg => TFn::Lead(int_lit(offset)?),
        WindowFn::FirstValue(_) if num_arg || txt_arg => TFn::First(false),
        WindowFn::FirstValueIgnoreNulls(_) if num_arg || txt_arg => TFn::First(true),
        WindowFn::LastValue(_) if num_arg || txt_arg => TFn::Last(false),
        WindowFn::LastValueIgnoreNulls(_) if num_arg || txt_arg => TFn::Last(true),
        WindowFn::Agg { func: crate::ast::AggFunc::Count, expr }
            if matches!(expr.as_ref(), Expr::Star) || matches!(expr.as_ref(), Expr::Col(c) if c == "*") =>
        {
            TFn::CountStar
        }
        WindowFn::Agg { func, .. } => match func {
            crate::ast::AggFunc::Count if num_arg || txt_arg => TFn::Count,
            crate::ast::AggFunc::Sum if num_arg => TFn::Sum,
            crate::ast::AggFunc::Avg if num_arg => TFn::Avg,
            crate::ast::AggFunc::Min if num_arg => TFn::Min,
            crate::ast::AggFunc::Max if num_arg => TFn::Max,
            _ => return None,
        },
        _ => return None,
    };
    // a ROW_NUMBER that cannot reuse earlier partitions is left to row_number_typed (the same numbers)
    if tf == TFn::RowNumber && !(reuse && parts.is_some()) {
        return None;
    }
    let reads_frame = matches!(
        tf,
        TFn::First(_) | TFn::Last(_) | TFn::Sum | TFn::Avg | TFn::Count | TFn::CountStar | TFn::Min | TFn::Max
    );
    let fe = if reads_frame { frame_end(spec)? } else { FrameEnd::All };
    let needs_peers = matches!(tf, TFn::Rank | TFn::DenseRank) || (reads_frame && matches!(fe, FrameEnd::Peer));
    let __tw = std::time::Instant::now();
    macro_rules! wprof { ($($a:tt)*) => { if crate::executor::prof_on() { eprintln!("[prof] {:>8.1} ms  typed window: {}", __tw.elapsed().as_secs_f64()*1000.0, format!($($a)*)); } } }
    let fp = match (reuse, parts.take()) {
        (true, Some(fp)) if fp.rows.len() == n => {
            wprof!("partitions reused");
            fp
        }
        _ => {
            let fp = typed_parts(spec, n, ev, pcols, ocols)?;
            wprof!("partitions built n={}", fp.len());
            fp
        }
    };
    // peer starts (a position whose ORDER BY keys differ from the previous one's, or a partition start)
    let newpeer: Vec<bool> = if needs_peers && !spec.order_by.is_empty() {
        let okeys = order_values(spec, n, ev, ocols);
        let kcols = order_kcols(spec, n, ocols, &okeys);
        let mut starts = vec![false; n];
        for p in 0..fp.len() {
            if fp.off[p] < n {
                starts[fp.off[p]] = true;
            }
        }
        let rows = &fp.rows;
        (0..n)
            .into_par_iter()
            .with_min_len(1 << 14)
            .map(|i| {
                starts[i] || kcols.iter().map(|k| k.cmp(rows[i - 1], rows[i])).find(|o| *o != Ordering::Equal).is_some()
            })
            .collect()
    } else if needs_peers {
        // no ORDER BY: every row of a partition is a peer of every other
        let mut s = vec![false; n];
        for p in 0..fp.len() {
            if fp.off[p] < n {
                s[fp.off[p]] = true;
            }
        }
        s
    } else {
        Vec::new()
    };
    let off = &fp.off;
    // frame end (position inside the partition) of position `p` of a partition of `m` rows; None = empty frame
    let peer_hi = |lo: usize, m: usize| -> Vec<usize> {
        let mut h = vec![m.saturating_sub(1); m];
        for p in (0..m.saturating_sub(1)).rev() {
            h[p] = if newpeer[lo + p + 1] { p } else { h[p + 1] };
        }
        h
    };
    let hi_of = |p: usize, m: usize, ph: &[usize]| -> Option<usize> {
        match fe {
            FrameEnd::Cur => Some(p),
            FrameEnd::Prec(k) => p.checked_sub(k),
            FrameEnd::Foll(k) => Some(p.saturating_add(k).min(m - 1)),
            FrameEnd::All => Some(m - 1),
            FrameEnd::Peer => Some(ph[p]),
        }
    };
    let rows = &fp.rows;
    const NONE: u32 = u32::MAX;
    let is_null = |r: usize| -> bool {
        match arg {
            Some(ColumnData::Int64(v)) => v[r].is_none(),
            Some(ColumnData::Float64(v)) => v[r].is_none(),
            Some(ColumnData::Str(v)) => v[r].is_none(),
            Some(ColumnData::StrDict { codes, dict }) => codes[r] == u32::MAX || (codes[r] as usize) >= dict.len(),
            _ => true,
        }
    };
    let out: ColumnData = match tf {
        TFn::RowNumber | TFn::Rank | TFn::DenseRank | TFn::Count | TFn::CountStar => {
            let mut res: Vec<Option<i64>> = vec![None; n];
            per_part(&fp, &mut res, &|p, s| {
                let lo = off[p];
                let m = s.len();
                match tf {
                    TFn::RowNumber => {
                        for (i, x) in s.iter_mut().enumerate() {
                            *x = Some(i as i64 + 1);
                        }
                    }
                    TFn::Rank => {
                        let mut r = 0usize;
                        for i in 0..m {
                            if newpeer[lo + i] {
                                r = i;
                            }
                            s[i] = Some(r as i64 + 1);
                        }
                    }
                    TFn::DenseRank => {
                        let mut d = 0i64;
                        for i in 0..m {
                            if newpeer[lo + i] {
                                d += 1;
                            }
                            s[i] = Some(d);
                        }
                    }
                    _ => {
                        let ph = if matches!(fe, FrameEnd::Peer) { peer_hi(lo, m) } else { Vec::new() };
                        let (mut upto, mut cnt) = (0usize, 0i64);
                        for i in 0..m {
                            s[i] = Some(match hi_of(i, m, &ph) {
                                None => 0,
                                Some(h) => {
                                    while upto <= h {
                                        if tf == TFn::CountStar || !is_null(rows[lo + upto]) {
                                            cnt += 1;
                                        }
                                        upto += 1;
                                    }
                                    cnt
                                }
                            });
                        }
                    }
                }
            });
            ColumnData::Int64(scatter_pos(&fp, res, n))
        }
        TFn::Sum | TFn::Avg => {
            // prefix sums in window order, exactly as `evaluate_cols_keep` forms them (a NULL adds 0.0, checked BIGINT sums)
            let overflow = std::sync::atomic::AtomicBool::new(false);
            let mut res: Vec<(Option<i64>, Option<f64>)> = vec![(None, None); n];
            let avg = tf == TFn::Avg;
            per_part(&fp, &mut res, &|p, s| {
                let lo = off[p];
                let m = s.len();
                let ph = if matches!(fe, FrameEnd::Peer) { peer_hi(lo, m) } else { Vec::new() };
                let (mut upto, mut cnt, mut isum, mut fsum, mut nonint) = (0usize, 0usize, 0i128, 0.0f64, 0usize);
                for i in 0..m {
                    let Some(h) = hi_of(i, m, &ph) else {
                        s[i] = (None, None);
                        continue;
                    };
                    while upto <= h {
                        let r = rows[lo + upto];
                        match arg {
                            Some(ColumnData::Int64(v)) => {
                                let x = v[r];
                                isum += x.unwrap_or(0) as i128;
                                fsum += x.map_or(0.0, |i| i as f64);
                                cnt += x.is_some() as usize;
                            }
                            Some(ColumnData::Float64(v)) => {
                                let x = v[r];
                                fsum += x.unwrap_or(0.0);
                                cnt += x.is_some() as usize;
                                nonint += x.is_some() as usize;
                            }
                            _ => {}
                        }
                        upto += 1;
                    }
                    s[i] = if cnt == 0 {
                        (None, None)
                    } else if avg {
                        (None, Some((fsum - 0.0) / cnt as f64))
                    } else if nonint == 0 {
                        (
                            Some(i64::try_from(isum).unwrap_or_else(|_| {
                                overflow.store(true, std::sync::atomic::Ordering::Relaxed);
                                0
                            })),
                            None,
                        )
                    } else {
                        (None, Some(fsum - 0.0))
                    };
                }
            });
            // not covered: the row path recomputes and reports the overflow
            if overflow.load(std::sync::atomic::Ordering::Relaxed) {
                return None;
            }
            let res = scatter_pos(&fp, res, n);
            if avg || matches!(arg, Some(ColumnData::Float64(_))) {
                let o: Vec<Option<f64>> = res.into_iter().map(|x| x.1).collect();
                if o.iter().all(|x| x.is_none()) {
                    ColumnData::Str(vec![None; n])
                } else {
                    ColumnData::Float64(o)
                }
            } else {
                let o: Vec<Option<i64>> = res.into_iter().map(|x| x.0).collect();
                if o.iter().all(|x| x.is_none()) {
                    ColumnData::Str(vec![None; n])
                } else {
                    ColumnData::Int64(o)
                }
            }
        }
        _ => {
            // value functions: the source row of every position (NONE = NULL), then the values gathered by type
            let mut res: Vec<u32> = vec![NONE; n];
            let better = |a: usize, b: usize| -> bool {
                match (arg, tf) {
                    (Some(ColumnData::Int64(v)), TFn::Min) => v[a].unwrap() < v[b].unwrap(),
                    (Some(ColumnData::Int64(v)), _) => v[a].unwrap() > v[b].unwrap(),
                    (Some(ColumnData::Float64(v)), TFn::Min) => {
                        crate::scalar::f64_cmp(v[a].unwrap(), v[b].unwrap()) == Ordering::Less
                    }
                    (Some(ColumnData::Float64(v)), _) => {
                        crate::scalar::f64_cmp(v[a].unwrap(), v[b].unwrap()) == Ordering::Greater
                    }
                    _ => false,
                }
            };
            per_part(&fp, &mut res, &|p, s| {
                let lo = off[p];
                let m = s.len();
                let at = |i: usize| rows[lo + i];
                match tf {
                    TFn::Lag(k) | TFn::Lead(k) => {
                        let lag = matches!(tf, TFn::Lag(_));
                        for i in 0..m {
                            let q = if lag { (i as i64).saturating_sub(k) } else { (i as i64).saturating_add(k) };
                            s[i] = if q >= 0 && q < m as i64 { at(q as usize) as u32 } else { NONE };
                        }
                    }
                    _ => {
                        let ph = if matches!(fe, FrameEnd::Peer) { peer_hi(lo, m) } else { Vec::new() };
                        let first_nn =
                            if matches!(tf, TFn::First(true)) { (0..m).find(|&i| !is_null(at(i))) } else { None };
                        let (mut upto, mut best): (usize, Option<usize>) = (0, None);
                        for i in 0..m {
                            let Some(h) = hi_of(i, m, &ph) else {
                                s[i] = NONE;
                                continue;
                            };
                            s[i] = match tf {
                                TFn::First(false) => at(0) as u32,
                                TFn::First(true) => match first_nn {
                                    Some(j) if j <= h => at(j) as u32,
                                    _ => NONE,
                                },
                                TFn::Last(false) => at(h) as u32,
                                _ => {
                                    // LAST_VALUE IGNORE NULLS: the last non-NULL position so far; MIN / MAX: the first extreme
                                    while upto <= h {
                                        let r = at(upto);
                                        if !is_null(r) {
                                            best = match (tf, best) {
                                                (TFn::Last(true), _) | (_, None) => Some(r),
                                                (_, Some(b)) => {
                                                    if better(r, b) {
                                                        Some(r)
                                                    } else {
                                                        Some(b)
                                                    }
                                                }
                                            };
                                        }
                                        upto += 1;
                                    }
                                    best.map_or(NONE, |r| r as u32)
                                }
                            };
                        }
                    }
                }
            });
            let src = scatter_pos(&fp, res.into_iter().map(SrcRow).collect(), n);
            let pick = |x: &SrcRow| if x.0 == NONE { None } else { Some(x.0 as usize) };
            match arg {
                Some(ColumnData::Int64(v)) => {
                    let o: Vec<Option<i64>> = src.par_iter().map(|x| pick(x).and_then(|r| v[r])).collect();
                    if o.iter().all(|x| x.is_none()) {
                        ColumnData::Str(vec![None; n])
                    } else {
                        ColumnData::Int64(o)
                    }
                }
                Some(ColumnData::Float64(v)) => {
                    let o: Vec<Option<f64>> = src.par_iter().map(|x| pick(x).and_then(|r| v[r])).collect();
                    if o.iter().all(|x| x.is_none()) {
                        ColumnData::Str(vec![None; n])
                    } else {
                        ColumnData::Float64(o)
                    }
                }
                Some(ColumnData::Str(v)) => {
                    ColumnData::Str(src.par_iter().map(|x| pick(x).and_then(|r| v[r].clone())).collect())
                }
                Some(ColumnData::StrDict { codes, dict }) => ColumnData::Str(
                    src.par_iter()
                        .map(|x| {
                            pick(x).and_then(|r| {
                                let k = codes[r];
                                if k == u32::MAX {
                                    None
                                } else {
                                    dict.get(k as usize).cloned()
                                }
                            })
                        })
                        .collect(),
                ),
                _ => return None,
            }
        }
    };
    wprof!("computed");
    if !crate::testing::no_window_order() {
        *parts = Some(fp);
    }
    crate::testing::TYPED_WINDOW_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(out)
}

/// A source row index (u32::MAX = none) with a NULL default for `scatter_pos`.
#[derive(Clone, Copy)]
struct SrcRow(u32);
impl Default for SrcRow {
    fn default() -> Self {
        SrcRow(u32::MAX)
    }
}
