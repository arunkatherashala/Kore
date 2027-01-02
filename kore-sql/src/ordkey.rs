//! Fixed-width text sort keys read as integers from the registered table (docs/SYNTH_SPEED.md).
//!
//! `SELECT code, x, LAG(x) OVER (PARTITION BY code ORDER BY ts, id) FROM t WHERE ts IS NOT NULL` runs on the general
//! path, which receives an owned copy of every column the statement reads: here 550k timestamp Strings copied, sorted
//! by pointer-chasing string compares, and freed, although the statement only ever compares them.
//!
//! When every value of a text column has the same byte length, the engine's text order (`scalar::cmp_str`, which is
//! byte order for texts of equal length) is the byte order. If, in addition, the positions where the values differ
//! are all ASCII digits (at most 18 of them; timestamps `yyyy-mm-dd hh:mm:ss.fff` have 17) or there are at most 8 such
//! positions, the bytes at those positions packed into an integer give exactly the same order and the same equality.
//! Such a column, when the statement uses it only as a window PARTITION BY / ORDER BY key or under IS [NOT] NULL, is
//! replaced by that integer column (NULL stays NULL) in a stand-in table that holds just the columns the statement
//! reads, and the statement runs unchanged against it. Results are identical: the column never reaches the output,
//! and every place that reads it only compares values or tests for NULL.
//!
//! Only for one registered table (no joins, subqueries, set operations, GROUP BY, aggregates, named windows or `*`),
//! window frames that are absent or ROWS, and at least 4096 rows. Otherwise None and nothing changes.

use std::collections::HashSet;

use kore_core::{Column, ColumnData, DataBlock};
use rayon::prelude::*;

use crate::ast::*;
use crate::ast_walk::{any_node, walk_expr};
use crate::executor::KqlContext;

/// Every expression of the statement that is evaluated against the table.
fn exprs(s: &SelectStmt) -> Vec<&Expr> {
    let mut v: Vec<&Expr> = Vec::new();
    for p in &s.projections {
        if let Projection::Expr { expr, .. } = p {
            v.push(expr);
        }
    }
    v.extend(s.group_exprs.iter());
    v.extend(s.where_clause.iter());
    v.extend(s.having.iter());
    v.extend(s.qualify.iter());
    v.extend(s.order_by.iter().map(|o| &o.expr));
    v
}

/// Bare lower-case name of a column reference.
fn ref_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Col(c) => Some(c.rsplit('.').next().unwrap_or(c).to_ascii_lowercase()),
        Expr::QualCol(_, c) => Some(c.to_ascii_lowercase()),
        _ => None,
    }
}

/// Order-preserving integer codes of a text column whose non-NULL values all have one byte length; None when the
/// column does not have that shape (see the module comment).
pub(crate) fn order_codes(v: &[Option<String>]) -> Option<Vec<Option<i64>>> {
    const MAX_LEN: usize = 64;
    let s0 = v.iter().flatten().next()?.as_bytes();
    let len = s0.len();
    if len == 0 || len > MAX_LEN {
        return None;
    }
    // per chunk: (all lengths equal, positions that differ from s0, positions where every value is a digit)
    let (ok, vary, digit) = v
        .par_chunks(1 << 15)
        .map(|c| {
            let (mut vary, mut digit) = ([false; MAX_LEN], [true; MAX_LEN]);
            for s in c.iter().flatten() {
                let b = s.as_bytes();
                if b.len() != len {
                    return (false, vary, digit);
                }
                for i in 0..len {
                    vary[i] |= b[i] != s0[i];
                    digit[i] &= b[i].is_ascii_digit();
                }
            }
            (true, vary, digit)
        })
        .reduce(
            || (true, [false; MAX_LEN], [true; MAX_LEN]),
            |a, b| {
                let mut vary = a.1;
                let mut digit = a.2;
                for i in 0..MAX_LEN {
                    vary[i] |= b.1[i];
                    digit[i] &= b.2[i];
                }
                (a.0 && b.0, vary, digit)
            },
        );
    if !ok {
        return None;
    }
    let pos: Vec<usize> = (0..len).filter(|&i| vary[i]).collect();
    let decimal = pos.len() <= 18 && pos.iter().all(|&i| digit[i]);
    if !decimal && pos.len() > 8 {
        return None;
    }
    Some(
        v.par_iter()
            .map(|s| {
                s.as_ref().map(|s| {
                    let b = s.as_bytes();
                    if decimal {
                        pos.iter().fold(0i64, |acc, &i| acc * 10 + (b[i] - b'0') as i64)
                    } else {
                        // big-endian bytes, left-aligned in 64 bits; the sign flip keeps the unsigned order as i64 order
                        let u = pos.iter().enumerate().fold(0u64, |acc, (k, &i)| acc | ((b[i] as u64) << (56 - 8 * k)));
                        (u ^ (1u64 << 63)) as i64
                    }
                })
            })
            .collect(),
    )
}

/// The statement's FROM table replaced by a stand-in whose fixed-width text sort keys are integer columns, or None.
pub(crate) fn try_order_key_shadow(stmt: &SelectStmt, ctx: &KqlContext) -> Option<KqlContext> {
    if crate::testing::no_order_key_shadow() || crate::testing::no_typed_sort() {
        return None;
    }
    if !stmt.joins.is_empty()
        || !stmt.set_ops.is_empty()
        || stmt.from.subquery.is_some()
        || stmt.from.values.is_some()
        || stmt.from.name == "__dual__"
        || stmt.pivot.is_some()
        || stmt.unpivot.is_some()
        || !stmt.lateral_views.is_empty()
        || !stmt.windows.is_empty()
        || !stmt.group_by.is_empty()
        || !stmt.group_exprs.is_empty()
        || ctx.memory_limit().is_some()
    {
        return None;
    }
    if stmt.projections.iter().any(|p| !matches!(p, Projection::Expr { expr, .. } if !matches!(expr, Expr::Star) && !matches!(expr, Expr::QualCol(_, c) if c == "*"))) {
        return None;
    }
    let all = exprs(stmt);
    let special = |e: &Expr| {
        any_node(e, &|x| {
            matches!(
                x,
                Expr::ScalarSubquery(_)
                    | Expr::InSubquery { .. }
                    | Expr::Exists { .. }
                    | Expr::QuantSubquery { .. }
                    | Expr::Explode(_)
                    | Expr::Agg { .. }
                    | Expr::AggX { .. }
                    | Expr::Star
            )
        })
    };
    if all.iter().any(|e| special(e)) {
        return None;
    }
    if !all.iter().any(|e| any_node(e, &|x| matches!(x, Expr::Window { .. }))) {
        return None;
    }
    let base = ctx.get(&stmt.from.name)?;
    let n = base.num_rows;
    if n < 4096 {
        return None;
    }

    // references per bare column name: all of them, and those in a sort-only position
    let mut used: HashSet<String> = HashSet::new();
    let mut total: std::collections::HashMap<String, usize> = Default::default();
    let mut sort_only: std::collections::HashMap<String, usize> = Default::default();
    for e in &all {
        walk_expr(e, true, &mut |x| {
            if let Some(nm) = ref_name(x) {
                used.insert(nm.clone());
                *total.entry(nm).or_default() += 1;
            }
            match x {
                Expr::IsNull(c) | Expr::IsNotNull(c) => {
                    if let Some(nm) = ref_name(c) {
                        *sort_only.entry(nm).or_default() += 1;
                    }
                }
                Expr::Window { spec, .. } => {
                    // a RANGE / GROUPS frame may read the key values (offsets): keys of such windows are not sort-only
                    if spec.frame.as_ref().map_or(true, |f| f.mode == FrameMode::Rows) {
                        for p in &spec.partition_by {
                            if let Some(nm) = ref_name(p) {
                                *sort_only.entry(nm).or_default() += 1;
                            }
                        }
                        for o in &spec.order_by {
                            if let Some(nm) = ref_name(&o.expr) {
                                *sort_only.entry(nm).or_default() += 1;
                            }
                        }
                    }
                }
                _ => {}
            }
        });
    }
    let __t = std::time::Instant::now();
    // decide first: the columns are copied only when at least one of them is replaced
    let mut codes: Vec<Option<Vec<Option<i64>>>> = Vec::with_capacity(base.columns.len());
    for c in &base.columns {
        let nm = c.name.to_ascii_lowercase();
        if !used.contains(&nm) {
            codes.push(None);
            continue;
        }
        let only_sorted = total.get(&nm) == sort_only.get(&nm);
        codes.push(match (&c.data, only_sorted) {
            (ColumnData::Str(v), true)
                if base.columns.iter().filter(|x| x.name.eq_ignore_ascii_case(&c.name)).count() == 1 =>
            {
                order_codes(v)
            }
            _ => None,
        });
    }
    let replaced = codes.iter().filter(|c| c.is_some()).count();
    if replaced == 0 {
        return None;
    }
    let mut columns: Vec<Column> = Vec::new();
    for (c, code) in base.columns.iter().zip(codes) {
        if !used.contains(&c.name.to_ascii_lowercase()) {
            continue;
        }
        match code {
            Some(codes) => columns.push(Column { name: c.name.clone(), data: ColumnData::Int64(codes) }),
            None => columns.push(c.clone()),
        }
    }
    let mut local = ctx.clone();
    local.register_raw(stmt.from.name.clone(), DataBlock { columns, num_rows: n });
    if crate::executor::prof_on() {
        eprintln!(
            "[prof] {:>8.1} ms  ordkey stand-in table ({replaced} text sort keys as integers)",
            __t.elapsed().as_secs_f64() * 1000.0
        );
    }
    crate::testing::ORDER_KEY_SHADOW_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(local)
}
