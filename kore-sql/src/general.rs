//! The general query tail: everything after FROM / JOIN / WHERE for statements the specialised fast paths
//! in `executor.rs` do not cover (expression GROUP BY, GROUPING SETS, FILTER / DISTINCT / statistical
//! aggregates, window functions anywhere in an expression, QUALIFY, subqueries in the select list,
//! ordinal and aggregate ORDER BY, DISTINCT with LIMIT, ...). It is row-oriented and favours being
//! right over being fast; the TPC-H shaped fast paths never come through here.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use kore_core::{Column, ColumnData, DataBlock, KoreError};

use crate::aggs::{self, row_key, total_cmp};
use crate::ast::*;
use crate::ast_walk::{any_node, map_expr, walk_expr};
use crate::executor::{eval_expr, execute_select, ExprVal, KqlContext};
use crate::scalar::{cmp_vals, num, to_str};
use crate::window::{self, cmp_keys};
use rayon::prelude::*;

type V = ExprVal;

fn err(msg: impl Into<String>) -> KoreError {
    KoreError::InvalidArgument(msg.into())
}

// ─── routing ──────────────────────────────────────────────────────────────────

fn is_subq(e: &Expr) -> bool {
    matches!(e, Expr::ScalarSubquery(_) | Expr::InSubquery { .. } | Expr::Exists { .. } | Expr::QuantSubquery { .. })
}

fn is_agg(e: &Expr) -> bool {
    matches!(e, Expr::Agg { .. } | Expr::AggX { .. })
}

pub fn has_subq(e: &Expr) -> bool {
    any_node(e, &is_subq)
}

fn is_grouping_fn(e: &Expr) -> bool {
    matches!(e, Expr::FuncCall { name, .. } if name == "GROUPING" || name == "GROUPING_ID")
}

/// Statements (syntactically) outside what the fast paths in the executor handle.
pub fn needs_general(s: &SelectStmt) -> bool {
    if crate::testing::force_general() {
        return true;
    }
    if !s.group_exprs.is_empty() || !s.windows.is_empty() || s.qualify.is_some() {
        return true;
    }
    if s.grouping != Grouping::Plain && !s.group_by.is_empty() {
        return true;
    }
    if s.distinct && (s.limit.is_some() || s.offset.is_some()) {
        return true;
    }
    if !s.distinct_on.is_empty() {
        return true;
    }
    if ungrouped_projection(s) {
        return true;
    }
    // SUM/AVG over a decimal-typed argument aggregates exactly in the
    // general path (aggs::aggregate); the fused/typed numeric paths are f64
    let decimal_agg = |e: &Expr| {
        any_node(e, &|x| match x {
            Expr::Agg { func: AggFunc::Sum | AggFunc::Avg, expr } => {
                crate::scalar::decimal_expr_scale(expr).is_some_and(|(_, d)| d)
            }
            Expr::AggX { name, args, .. } if name == "SUM" || name == "AVG" => {
                args.first().and_then(crate::scalar::decimal_expr_scale).is_some_and(|(_, d)| d)
            }
            _ => false,
        })
    };
    for p in &s.projections {
        if let Projection::Expr { expr, .. } = p {
            if decimal_agg(expr) {
                return true;
            }
        }
    }
    if let Some(h) = &s.having {
        if decimal_agg(h) {
            return true;
        }
    }
    for o in &s.order_by {
        if decimal_agg(&o.expr) {
            return true;
        }
    }
    let special = |e: &Expr| {
        any_node(e, &|x| matches!(x, Expr::AggX { .. } | Expr::Window { .. }) || is_grouping_fn(x) || is_subq(x))
    };
    for p in &s.projections {
        if let Projection::Expr { expr, .. } = p {
            if special(expr) || matches!(expr, Expr::QualCol(_, c) if c == "*") {
                return true;
            }
        }
    }
    if let Some(h) = &s.having {
        // a HAVING with aggregates *and* subqueries is handled by lift_aggregates (outer WHERE with a context)
        let only_agg_x = any_node(h, &|x| matches!(x, Expr::AggX { .. } | Expr::Window { .. }) || is_grouping_fn(x));
        let subq_without_agg = any_node(h, &is_subq) && !any_node(h, &is_agg);
        if only_agg_x || subq_without_agg {
            return true;
        }
    }
    for o in &s.order_by {
        if matches!(o.expr, Expr::Int(_)) {
            return true;
        }
        if special(&o.expr) || any_node(&o.expr, &is_agg) {
            return true;
        }
        // an expression over a select alias (ORDER BY -x) can only be evaluated against the output
        if !matches!(o.expr, Expr::Col(_) | Expr::QualCol(..)) {
            let aliases: Vec<&String> = s
                .projections
                .iter()
                .filter_map(|p| match p {
                    Projection::Expr { alias: Some(a), .. } => Some(a),
                    _ => None,
                })
                .collect();
            if any_node(&o.expr, &|x| matches!(x, Expr::Col(c) if aliases.iter().any(|a| a.eq_ignore_ascii_case(c)))) {
                return true;
            }
        }
    }
    false
}

/// Bare names of the columns an expression reads (aggregate arguments and subqueries excluded).
fn plain_columns(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Col(c) | Expr::QualCol(_, c) => out.push(c.clone()),
        Expr::Agg { .. }
        | Expr::AggX { .. }
        | Expr::Window { .. }
        | Expr::ScalarSubquery(_)
        | Expr::InSubquery { .. }
        | Expr::Exists { .. }
        | Expr::QuantSubquery { .. } => {}
        other => {
            // children only
            crate::ast_walk::map_expr(other, &mut |x| {
                if std::ptr::eq(x, other) {
                    return None;
                }
                plain_columns(x, out);
                Some(x.clone())
            });
        }
    }
}

/// A select item that is neither aggregated nor grouped (`SELECT id, COUNT(*) FROM t`, `SELECT g, v ... GROUP BY g`):
/// Spark rejects it; the fast paths would silently drop or invent a value. Items that merely alias a GROUP BY name
/// are the fast path's own convention and stay where they are.
fn ungrouped_projection(s: &SelectStmt) -> bool {
    let has_agg = s.projections.iter().any(|p| matches!(p, Projection::Expr { expr, .. } if any_node(expr, &is_agg)));
    if !has_agg && s.group_by.is_empty() {
        return false;
    }
    let grouped = |c: &str| s.group_by.iter().any(|g| bare_name(g).eq_ignore_ascii_case(c));
    for p in &s.projections {
        let Projection::Expr { expr, alias } = p else { continue };
        if any_node(expr, &is_agg) {
            continue;
        }
        if alias.as_ref().is_some_and(|a| s.group_by.iter().any(|g| g.eq_ignore_ascii_case(a))) {
            continue;
        }
        let mut cols = Vec::new();
        plain_columns(expr, &mut cols);
        if cols.iter().all(|c| grouped(c)) {
            continue;
        }
        return true;
    }
    // HAVING may only use grouped columns, aggregates and select aliases
    if let Some(h) = &s.having {
        let aliases: Vec<&String> = s
            .projections
            .iter()
            .filter_map(|p| match p {
                Projection::Expr { alias: Some(a), .. } => Some(a),
                _ => None,
            })
            .collect();
        let mut cols = Vec::new();
        plain_columns(h, &mut cols);
        if cols.iter().any(|c| !grouped(c) && !aliases.iter().any(|a| a.eq_ignore_ascii_case(c))) {
            return true;
        }
    }
    false
}

/// The classic and fused aggregators add up in f64. True when an integer aggregate of `s` can leave the exact
/// range (2^53) on this block, so it has to run in the general path, which works on the integers themselves.
/// One pass per referenced column; the bound is deliberately loose.
pub fn big_int_agg(s: &SelectStmt, block: &DataBlock) -> bool {
    big_int_exprs(&s.projections, s.having.as_ref(), block)
}

/// `big_int_agg` for a select list and HAVING whose column names are those of `block`.
pub fn big_int_exprs(projections: &[Projection], having: Option<&Expr>, block: &DataBlock) -> bool {
    const EXACT: f64 = 9_007_199_254_740_992.0;
    let risky = |e: &Expr| {
        any_node(e, &|x| {
            let Expr::Agg { func, expr } = x else { return false };
            let plain = matches!(expr.as_ref(), Expr::Col(_) | Expr::QualCol(..));
            let rows = match func {
                // plain-column SUM / MIN / MAX already reduce the integers
                AggFunc::Avg => block.num_rows as f64,
                AggFunc::Sum if !plain => block.num_rows as f64,
                AggFunc::Min | AggFunc::Max if !plain => 1.0,
                _ => return false,
            };
            int_bound(expr, &|c| column_bound(block, c)).is_some_and(|b| b * rows >= EXACT)
        })
    };
    projections.iter().any(|p| matches!(p, Projection::Expr { expr, .. } if risky(expr))) || having.is_some_and(risky)
}

/// True when `+ - *` in an inner-join ON predicate could leave BIGINT. Such a predicate must not move to WHERE:
/// there it would also run on rows that never join.
pub fn on_may_overflow(s: &SelectStmt, ctx: &KqlContext) -> bool {
    let column = |e: &Expr| -> Option<f64> {
        let (tab, name) = match e {
            Expr::Col(c) => match c.split_once('.') {
                Some((t, c)) => (Some(t), c),
                None => (None, c.as_str()),
            },
            Expr::QualCol(t, c) => (Some(t.as_str()), c.as_str()),
            _ => return None,
        };
        std::iter::once(&s.from)
            .chain(s.joins.iter().map(|j| &j.table))
            .filter(|t| tab.is_none_or(|x| t.alias.as_deref().unwrap_or(&t.name).eq_ignore_ascii_case(x)))
            .filter_map(|t| ctx.get(&t.name))
            .filter_map(|b| column_bound(b, &Expr::Col(name.to_string())))
            .reduce(f64::max)
    };
    s.joins.iter().filter_map(|j| j.on.expr.as_ref()).any(|on| {
        any_node(on, &|x| {
            matches!(x, Expr::BinOp { op: BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul, .. })
                && int_bound(x, &column).is_some_and(|b| b >= i64::MAX as f64)
        })
    })
}

fn column_bound(block: &DataBlock, e: &Expr) -> Option<f64> {
    let name = match e {
        Expr::Col(c) => c.clone(),
        Expr::QualCol(t, c) => format!("{t}.{c}"),
        _ => return None,
    };
    match &crate::executor::find_col(block, &name)?.data {
        ColumnData::Int64(v) => {
            use rayon::prelude::*;
            let top = |c: &[Option<i64>]| c.iter().fold(0u64, |m, x| m.max(x.unwrap_or(0).unsigned_abs()));
            Some(v.par_chunks(65_536).map(top).reduce(|| 0, u64::max) as f64)
        }
        _ => None,
    }
}

/// Largest magnitude an integer-valued `e` can take; None when `e` is not integer arithmetic.
fn int_bound(e: &Expr, column: &dyn Fn(&Expr) -> Option<f64>) -> Option<f64> {
    let max = |xs: &mut dyn Iterator<Item = &Expr>| xs.filter_map(|x| int_bound(x, column)).reduce(f64::max);
    match e {
        Expr::Int(i) => Some((*i as f64).abs()),
        Expr::Null => Some(0.0),
        Expr::Col(_) | Expr::QualCol(..) => column(e),
        Expr::BinOp { op: op @ (BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Mod), left, right } => {
            let (a, b) = (int_bound(left, column)?, int_bound(right, column)?);
            Some(match op {
                BinOpKind::Mul => a * b,
                BinOpKind::Mod => b,
                _ => a + b,
            })
        }
        Expr::Case { branches, else_val, .. } => {
            max(&mut branches.iter().map(|(_, v)| &**v).chain(else_val.as_deref()))
        }
        Expr::FuncCall { name, args }
            if name.eq_ignore_ascii_case("COALESCE")
                || name.eq_ignore_ascii_case("NVL")
                || name.eq_ignore_ascii_case("IFNULL") =>
        {
            max(&mut args.iter())
        }
        _ => None,
    }
}

/// Needs the general path because of the column types the classic numeric aggregators cannot handle
/// (MIN / MAX / DISTINCT / SUM over text or boolean columns).
pub fn block_needs_general(s: &SelectStmt, block: &DataBlock) -> bool {
    if big_int_agg(s, block) {
        return true;
    }
    // a select item that refers to an alias defined earlier in the same list (and is not an input column)
    {
        let mut seen: Vec<&String> = Vec::new();
        for p in &s.projections {
            if let Projection::Expr { expr, alias } = p {
                if !seen.is_empty()
                    && any_node(expr, &|x| {
                        matches!(x, Expr::Col(c)
                    if seen.iter().any(|a| a.eq_ignore_ascii_case(c)) && find_col_idx(block, c).is_none())
                    })
                {
                    return true;
                }
                if let Some(a) = alias {
                    seen.push(a);
                }
            }
        }
    }
    // GROUP BY name that is the alias of a computed select item *and* an input column: SQL groups by the
    // input column, the fast path would group by the alias' expression
    if !s.group_by.is_empty() {
        for p in &s.projections {
            if let Projection::Expr { expr, alias: Some(a) } = p {
                if !matches!(expr, Expr::Col(_) | Expr::QualCol(..))
                    && !is_agg(expr)
                    && s.group_by.iter().any(|g| bare_name(g).eq_ignore_ascii_case(a))
                    && block.columns.iter().any(|c| bare_name(&c.name).eq_ignore_ascii_case(a))
                {
                    return true;
                }
            }
        }
    }
    let textual = |e: &Expr| -> bool {
        match e {
            Expr::Col(_) | Expr::QualCol(..) => {
                let name = match e {
                    Expr::QualCol(t, c) => format!("{t}.{c}"),
                    Expr::Col(c) => c.clone(),
                    _ => unreachable!(),
                };
                block.columns.iter().find(|c| c.name == name || c.name.ends_with(&format!(".{name}"))).is_some_and(
                    |c| matches!(c.data, ColumnData::Str(_) | ColumnData::StrDict { .. } | ColumnData::Bool(_)),
                )
            }
            Expr::Int(_) | Expr::Float(_) | Expr::Star => false,
            other => (0..block.num_rows.min(32)).any(|r| matches!(eval_expr(other, block, r), V::Str(_) | V::Bool(_))),
        }
    };
    let mut hit = false;
    let mut check = |e: &Expr| {
        if let Expr::Agg { func, expr } = e {
            if matches!(func, AggFunc::Count) {
                return;
            }
            if textual(expr) || (matches!(func, AggFunc::Sum | AggFunc::Avg) && decimal_text_arith(expr, block)) {
                hit = true;
            }
        }
    };
    for p in &s.projections {
        if let Projection::Expr { expr, .. } = p {
            walk_expr(expr, false, &mut check);
        }
    }
    if let Some(h) = &s.having {
        walk_expr(h, false, &mut check);
    }
    hit
}

/// `+ - *` over a DECIMAL (decimal text) column somewhere in `e`. A SUM / AVG around it is exact only in
/// `aggs::aggregate`; the numeric fast paths would read the text as doubles (`1193053.2252999984`).
pub(crate) fn decimal_text_arith(e: &Expr, block: &DataBlock) -> bool {
    let decimal_col = |x: &Expr| {
        let i = match x {
            Expr::Col(c) => find_col_idx(block, c),
            Expr::QualCol(t, c) => find_col_idx(block, &format!("{t}.{c}")).or_else(|| find_col_idx(block, c)),
            _ => None,
        };
        let Some(i) = i else { return false };
        let d = &block.columns[i].data;
        matches!(d, ColumnData::Str(_) | ColumnData::StrDict { .. })
            && (0..block.num_rows)
                .find_map(|r| d.get_str(r))
                .map_or(false, |s| s.contains('.') && crate::scalar::ExactDec::looks_decimal(s))
    };
    any_node(e, &|x| {
        matches!(x, Expr::BinOp { op: BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul, left, right }
            if any_node(left, &decimal_col) || any_node(right, &decimal_col))
    })
}

// ─── values <-> columns ───────────────────────────────────────────────────────

pub fn column_values(c: &Column) -> Vec<V> {
    match &c.data {
        ColumnData::Int64(v) => v.iter().map(|x| x.map(V::Int).unwrap_or(V::Null)).collect(),
        ColumnData::Float64(v) => v.iter().map(|x| x.map(V::Float).unwrap_or(V::Null)).collect(),
        ColumnData::Bool(v) => v.iter().map(|x| x.map(V::Bool).unwrap_or(V::Null)).collect(),
        ColumnData::Str(v) => v.iter().map(|x| x.as_ref().map(|s| V::Str(s.clone())).unwrap_or(V::Null)).collect(),
        ColumnData::StrDict { codes, dict } => codes
            .iter()
            .map(|&c| {
                if c == u32::MAX {
                    V::Null
                } else {
                    dict.get(c as usize).map(|s| V::Str(s.clone())).unwrap_or(V::Null)
                }
            })
            .collect(),
    }
}

/// A typed column from values: all-int -> Int64, any float -> Float64, any text -> Str, all-bool -> Bool.
/// An all-NULL column keeps the type of `hint` when there is one.
pub fn vals_to_column(name: String, vals: Vec<V>, hint: Option<&ColumnData>) -> Column {
    let (mut int, mut flt, mut s, mut b) = (false, false, false, false);
    for v in &vals {
        match v {
            V::Int(_) => int = true,
            V::Float(_) => flt = true,
            V::Str(_) => s = true,
            V::Bool(_) => b = true,
            V::Null => {}
        }
    }
    let data = if s {
        ColumnData::Str(vals.iter().map(to_str).collect())
    } else if flt {
        ColumnData::Float64(vals.iter().map(|v| num(v).filter(|_| !matches!(v, V::Null))).collect())
    } else if int {
        ColumnData::Int64(
            vals.iter()
                .map(|v| match v {
                    V::Int(i) => Some(*i),
                    V::Bool(x) => Some(*x as i64),
                    _ => None,
                })
                .collect(),
        )
    } else if b {
        ColumnData::Bool(
            vals.iter()
                .map(|v| match v {
                    V::Bool(x) => Some(*x),
                    _ => None,
                })
                .collect(),
        )
    } else {
        // only NULLs
        match hint {
            Some(ColumnData::Int64(_)) => ColumnData::Int64(vec![None; vals.len()]),
            Some(ColumnData::Float64(_)) => ColumnData::Float64(vec![None; vals.len()]),
            Some(ColumnData::Bool(_)) => ColumnData::Bool(vec![None; vals.len()]),
            _ => ColumnData::Str(vec![None; vals.len()]),
        }
    };
    Column { name, data }
}

fn lit(v: &V) -> Expr {
    match v {
        V::Int(i) => Expr::Int(*i),
        V::Float(f) => Expr::Float(*f),
        V::Str(s) => Expr::Str(s.clone()),
        V::Bool(b) => Expr::Bool(*b),
        V::Null => Expr::Null,
    }
}

fn find_col_idx(block: &DataBlock, name: &str) -> Option<usize> {
    block
        .columns
        .iter()
        .position(|c| c.name == name)
        .or_else(|| {
            let suffix = format!(".{name}");
            block.columns.iter().position(|c| c.name.ends_with(&suffix))
        })
        .or_else(|| {
            // identifiers are case-insensitive
            let lower = name.to_ascii_lowercase();
            block.columns.iter().position(|c| {
                let cl = c.name.to_ascii_lowercase();
                cl == lower || cl.ends_with(&format!(".{lower}"))
            })
        })
}

/// Result column name without a table qualifier (`t.id` -> `id`); computed names such as `Sum(t.v)` are kept.
pub fn bare_name(name: &str) -> String {
    if name.contains('(') || name.contains(' ') {
        return name.to_string();
    }
    name.rsplit('.').next().unwrap_or(name).to_string()
}

/// Drop table qualifiers from column names: a derived table / CTE exposes bare column names.
pub fn strip_qualifiers(mut b: DataBlock) -> DataBlock {
    for c in &mut b.columns {
        c.name = bare_name(&c.name);
    }
    b
}

fn is_qualified(n: &str) -> bool {
    n.contains('.') && !n.contains('(') && !n.contains(' ')
}

/// A block registered as a table (`KqlContext::register`, CREATE TABLE AS): a column named with a table
/// qualifier by the query that produced it (`d.region`) is stored under its bare name (`region`), so the
/// alias the new table gets binds it (`... JOIN d2 c ON a.region = c.region`). docs/PREFIX_FIX.md.
/// A bare name shared by two columns (`a.x`, `b.x` from a join) keeps both qualified names: those stay
/// addressable as `a.x` / `b.x`, and `x` is reported as ambiguous (`shared_bare_names`). Blocks without
/// qualified names are returned untouched.
pub fn unqualify_registered(mut b: DataBlock) -> DataBlock {
    if !b.columns.iter().any(|c| is_qualified(&c.name)) {
        return b;
    }
    let bares: Vec<String> = b.columns.iter().map(|c| bare_name(&c.name).to_ascii_lowercase()).collect();
    for (i, c) in b.columns.iter_mut().enumerate() {
        if is_qualified(&c.name) && bares.iter().filter(|x| **x == bares[i]).count() == 1 {
            c.name = bare_name(&c.name);
        }
    }
    b
}

/// Lower-case bare names that two or more columns of a stored table share, at least one of them through
/// a qualifier (`a.x`, `b.x`). Empty for every table without qualified names.
pub fn shared_bare_names(b: &DataBlock) -> Vec<String> {
    if !b.columns.iter().any(|c| is_qualified(&c.name)) {
        return Vec::new();
    }
    let bares: Vec<String> = b.columns.iter().map(|c| bare_name(&c.name).to_ascii_lowercase()).collect();
    let mut out: Vec<String> = bares.iter().filter(|x| bares.iter().filter(|y| y == x).count() > 1).cloned().collect();
    out.sort();
    out.dedup();
    out
}

// ─── subqueries inside expressions ────────────────────────────────────────────

#[derive(Clone)]
enum SubResult {
    Set(Vec<V>),
}

struct Evaluator<'a> {
    ctx: &'a KqlContext,
    cache: RefCell<HashMap<String, SubResult>>,
    error: RefCell<Option<KoreError>>,
    /// after grouping: input column name -> the grouped block's column that carries it (grouping keys only)
    outer_map: RefCell<Vec<(String, String)>>,
    /// table qualifiers of the query's own input (a reference to one of them from a subquery is correlated)
    outer_aliases: RefCell<HashSet<String>>,
    /// false when no expression of the statement contains a subquery: evaluation then skips the per-row scan for one
    any_subquery: std::cell::Cell<bool>,
}

impl<'a> Evaluator<'a> {
    fn new(ctx: &'a KqlContext) -> Self {
        Evaluator {
            ctx,
            cache: RefCell::new(HashMap::new()),
            error: RefCell::new(None),
            outer_map: RefCell::new(Vec::new()),
            outer_aliases: RefCell::new(HashSet::new()),
            any_subquery: std::cell::Cell::new(true),
        }
    }

    fn fail(&self, e: KoreError) {
        let mut slot = self.error.borrow_mut();
        if slot.is_none() {
            *slot = Some(e);
        }
    }

    fn check(&self) -> Result<(), KoreError> {
        if let Some(m) = crate::scalar::take_error() {
            return Err(err(m));
        }
        match self.error.borrow_mut().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Evaluate `e` for `row`, running any subqueries it contains.
    fn eval(&self, e: &Expr, block: &DataBlock, row: usize) -> V {
        if self.any_subquery.get() && has_subq(e) {
            let bound = self.materialize(e, block, row);
            eval_expr(&bound, block, row)
        } else {
            eval_expr(e, block, row)
        }
    }

    /// `eval(e, block, r)` for every row `0..n`. A bare column name is resolved once (the column `eval_expr`
    /// would read for it) instead of once per row; anything else is evaluated row by row.
    fn eval_all(&self, e: &Expr, block: &DataBlock, n: usize) -> Vec<V> {
        if let (Expr::Col(name), false) = (e, crate::testing::no_typed_sort()) {
            return match crate::executor::cell_col(block, name) {
                Some(c) => (0..n).map(|r| crate::executor::cell_of(c, r)).collect(),
                None => vec![V::Null; n],
            };
        }
        (0..n).map(|r| self.eval(e, block, r)).collect()
    }

    fn run_sub(&self, sub: &SelectStmt, block: &DataBlock, row: usize) -> Option<SubResult> {
        let bound = match bind_outer(sub, block, row, self.ctx, &self.outer_map.borrow(), &self.outer_aliases.borrow())
        {
            Ok(b) => b,
            Err(m) => {
                self.fail(err(m));
                return None;
            }
        };
        let key = format!("{:?}", bound);
        let want = key.clone();
        if let Some(hit) = self.cache.borrow().get(&want) {
            return Some(hit.clone());
        }
        let res = match execute_select(&bound, self.ctx) {
            Ok(r) => r,
            Err(e) => {
                self.fail(e);
                return None;
            }
        };
        let vals: Vec<V> = res.columns.first().map(column_values).unwrap_or_default();
        let out = SubResult::Set(vals);
        self.cache.borrow_mut().insert(key, out.clone());
        Some(out)
    }

    /// Replace subquery nodes of `e` by their values for this row.
    fn materialize(&self, e: &Expr, block: &DataBlock, row: usize) -> Expr {
        map_expr(e, &mut |x| match x {
            Expr::ScalarSubquery(sub) => {
                let Some(SubResult::Set(vals)) = self.run_sub(sub, block, row) else { return Some(Expr::Null) };
                if vals.len() > 1 {
                    self.fail(err("scalar subquery returned more than one row"));
                    return Some(Expr::Null);
                }
                Some(vals.first().map(lit).unwrap_or(Expr::Null))
            }
            Expr::Exists { subquery, negated } => {
                let rows = match self.run_sub_rows(subquery, block, row) {
                    Some(n) => n,
                    None => return Some(Expr::Null),
                };
                Some(Expr::Bool((rows > 0) != *negated))
            }
            Expr::InSubquery { expr, subquery, negated } => {
                let lhs = self.eval(expr, block, row);
                let Some(SubResult::Set(vals)) = self.run_sub(subquery, block, row) else { return Some(Expr::Null) };
                Some(match quantified(&lhs, &vals, &BinOpKind::Eq, false) {
                    Some(b) => Expr::Bool(b != *negated),
                    None => Expr::Null,
                })
            }
            Expr::QuantSubquery { expr, op, all, subquery } => {
                let lhs = self.eval(expr, block, row);
                let Some(SubResult::Set(vals)) = self.run_sub(subquery, block, row) else { return Some(Expr::Null) };
                Some(match quantified(&lhs, &vals, op, *all) {
                    Some(b) => Expr::Bool(b),
                    None => Expr::Null,
                })
            }
            _ => None,
        })
    }

    /// Number of rows a subquery returns (EXISTS only needs that).
    fn run_sub_rows(&self, sub: &SelectStmt, block: &DataBlock, row: usize) -> Option<usize> {
        match self.run_sub(sub, block, row)? {
            SubResult::Set(v) => {
                // a subquery with no columns would still have rows, but the cache holds the first column only
                Some(v.len())
            }
        }
    }
}

/// `x <op> ANY|ALL (set)` and `x IN (set)` with SQL three-valued logic.
fn quantified(lhs: &V, set: &[V], op: &BinOpKind, all: bool) -> Option<bool> {
    if set.is_empty() {
        return Some(all);
    }
    if matches!(lhs, V::Null) {
        return None;
    }
    let mut unknown = false;
    for v in set {
        let r = cmp_vals(lhs, v).map(|o| match op {
            BinOpKind::Eq => o.is_eq(),
            BinOpKind::Ne => o.is_ne(),
            BinOpKind::Lt => o.is_lt(),
            BinOpKind::Le => o.is_le(),
            BinOpKind::Gt => o.is_gt(),
            _ => o.is_ge(),
        });
        match (r, all) {
            (Some(true), false) => return Some(true),
            (Some(false), true) => return Some(false),
            (None, _) => unknown = true,
            _ => {}
        }
    }
    if unknown {
        None
    } else {
        Some(all)
    }
}

/// Substitute references to the outer row inside a correlated subquery by literals.
fn bind_outer(
    sub: &SelectStmt,
    block: &DataBlock,
    row: usize,
    ctx: &KqlContext,
    outer_map: &[(String, String)],
    outer_aliases: &HashSet<String>,
) -> Result<SelectStmt, String> {
    bind_outer_in(sub, block, row, ctx, outer_map, outer_aliases, &HashSet::new(), &HashSet::new())
}

/// `skip_*`: names of enclosing subquery scopes, which belong to the middle of the nesting and are not outer rows.
fn bind_outer_in(
    sub: &SelectStmt,
    block: &DataBlock,
    row: usize,
    ctx: &KqlContext,
    outer_map: &[(String, String)],
    outer_aliases: &HashSet<String>,
    skip_aliases: &HashSet<String>,
    skip_cols: &HashSet<String>,
) -> Result<SelectStmt, String> {
    let mut inner_aliases: HashSet<String> = skip_aliases.clone();
    let mut inner_cols: HashSet<String> = skip_cols.clone();
    let mut unknown_inner = false;
    let mut scope = |t: &TableExpr| {
        // once a table has an alias, only the alias names it
        inner_aliases.insert(t.alias.clone().unwrap_or_else(|| t.name.clone()));
        if let Some(b) = ctx.get(&t.name) {
            for c in &b.columns {
                inner_cols.insert(bare_name(&c.name));
            }
        } else if let Some(sq) = &t.subquery {
            if sq.projections.iter().any(|p| matches!(p, Projection::Star)) {
                unknown_inner = true;
            }
            for p in &sq.projections {
                if let Projection::Expr { expr, alias } = p {
                    match (alias, expr) {
                        (Some(a), _) => {
                            inner_cols.insert(a.clone());
                        }
                        (None, Expr::Col(c)) | (None, Expr::QualCol(_, c)) => {
                            inner_cols.insert(c.clone());
                        }
                        _ => {}
                    }
                }
            }
        } else if t.values.is_none() {
            unknown_inner = true; // a view or file: schema not known here
        }
        for c in &t.col_aliases {
            inner_cols.insert(c.clone());
        }
    };
    scope(&sub.from);
    for j in &sub.joins {
        scope(&j.table);
    }

    let lookup = |name: &str| -> Option<V> {
        if let Some(i) = find_col_idx(block, name) {
            return column_values_at(&block.columns[i], row);
        }
        // grouped stage: only the grouping keys are still available
        let suffix = format!(".{name}");
        for (input, g) in outer_map {
            if input.eq_ignore_ascii_case(name) || input.to_ascii_lowercase().ends_with(&suffix.to_ascii_lowercase()) {
                if let Some(i) = find_col_idx(block, g) {
                    return column_values_at(&block.columns[i], row);
                }
            }
        }
        None
    };
    let mut unresolved: Option<String> = None;
    let nested_error: std::cell::RefCell<Option<String>> = std::cell::RefCell::new(None);
    let (ia, ic) = (inner_aliases.clone(), inner_cols.clone());
    let nested = |inner: &SelectStmt| -> SelectStmt {
        match bind_outer_in(inner, block, row, ctx, outer_map, outer_aliases, &ia, &ic) {
            Ok(b) => b,
            Err(m) => {
                *nested_error.borrow_mut() = Some(m);
                inner.clone()
            }
        }
    };
    let mut f = |x: &Expr| -> Option<Expr> {
        match x {
            // a subquery inside the subquery may refer to the outermost row as well
            Expr::ScalarSubquery(inner) => Some(Expr::ScalarSubquery(Box::new(nested(inner)))),
            Expr::Exists { subquery, negated } => {
                Some(Expr::Exists { subquery: Box::new(nested(subquery)), negated: *negated })
            }
            Expr::InSubquery { expr, subquery, negated } => Some(Expr::InSubquery {
                expr: Box::new(crate::ast_walk::map_expr(expr, &mut |y| {
                    let _ = y;
                    None
                })),
                subquery: Box::new(nested(subquery)),
                negated: *negated,
            }),
            Expr::QualCol(q, c) if !inner_aliases.contains(q) => {
                let v = lookup(&format!("{q}.{c}"));
                if v.is_none() && outer_aliases.iter().any(|a| a.eq_ignore_ascii_case(q)) && unresolved.is_none() {
                    unresolved = Some(format!("{q}.{c}"));
                }
                v.map(|v| lit(&v))
            }
            Expr::Col(c) if !unknown_inner && !inner_cols.contains(c) => lookup(c).map(|v| lit(&v)),
            _ => None,
        }
    };
    let mut bound = crate::ast_walk::map_stmt_exprs(sub, &mut f);
    // ON expressions and the FROM subquery bodies of the subquery are left as written
    bound.joins = sub
        .joins
        .iter()
        .zip(bound.joins.iter())
        .map(|(orig, b)| {
            let mut j = b.clone();
            j.on.left_col = orig.on.left_col.clone();
            j.on.right_col = orig.on.right_col.clone();
            j
        })
        .collect();
    if let Some(m) = nested_error.into_inner() {
        return Err(m);
    }
    if let Some(r) = unresolved {
        return Err(format!(
            "correlated reference to '{r}', which is neither grouped nor aggregated in the outer query"
        ));
    }
    Ok(bound)
}

/// Rows of `block` for which `pred` is TRUE, evaluated row by row with subqueries bound to the current row
/// (correlated subqueries the fast decorrelation paths could not rewrite).
pub fn filter_rows_with_subqueries(block: &DataBlock, pred: &Expr, ctx: &KqlContext) -> Result<Vec<bool>, KoreError> {
    let evaluator = Evaluator::new(ctx);
    *evaluator.outer_aliases.borrow_mut() =
        block.columns.iter().filter_map(|c| c.name.split_once('.').map(|(q, _)| q.to_string())).collect();
    let keep: Vec<bool> =
        (0..block.num_rows).map(|r| matches!(evaluator.eval(pred, block, r), V::Bool(true))).collect();
    evaluator.check()?;
    Ok(keep)
}

fn column_values_at(c: &Column, row: usize) -> Option<V> {
    Some(match &c.data {
        ColumnData::Int64(v) => v.get(row)?.map(V::Int).unwrap_or(V::Null),
        ColumnData::Float64(v) => v.get(row)?.map(V::Float).unwrap_or(V::Null),
        ColumnData::Bool(v) => v.get(row)?.map(V::Bool).unwrap_or(V::Null),
        ColumnData::Str(v) => v.get(row)?.as_ref().map(|s| V::Str(s.clone())).unwrap_or(V::Null),
        ColumnData::StrDict { codes, dict } => {
            let c = *codes.get(row)?;
            if c == u32::MAX {
                V::Null
            } else {
                V::Str(dict.get(c as usize)?.clone())
            }
        }
    })
}

// ─── name resolution ──────────────────────────────────────────────────────────

/// Rewrite column references to the exact column names of `block` so structural equality means semantic equality.
fn resolve_cols(e: &Expr, block: &DataBlock) -> Expr {
    map_expr(e, &mut |x| match x {
        Expr::Col(c) => find_col_idx(block, c).map(|i| Expr::Col(block.columns[i].name.clone())),
        Expr::QualCol(t, c) => {
            find_col_idx(block, &format!("{t}.{c}")).map(|i| Expr::Col(block.columns[i].name.clone()))
        }
        // subquery bodies resolve against their own scope
        _ => None,
    })
}

struct Item {
    expr: Expr,
    name: String,
    /// plain column of the input (type preserved when gathered)
    src_col: Option<usize>,
}

fn default_name(expr: &Expr, block: &DataBlock) -> String {
    match expr {
        Expr::Col(c) | Expr::QualCol(_, c) => {
            let full = match expr {
                Expr::QualCol(t, c) => format!("{t}.{c}"),
                _ => c.clone(),
            };
            // like the fast path, a plain column keeps the name it has in the input (`t.id`)
            find_col_idx(block, &full).map(|i| block.columns[i].name.clone()).unwrap_or_else(|| c.clone())
        }
        Expr::Agg { func, expr: inner } => match inner.as_ref() {
            Expr::Col(c) => format!("{:?}({})", func, c),
            Expr::QualCol(_, c) => format!("{:?}({})", func, c),
            _ => crate::ast_walk::expr_sql(expr),
        },
        Expr::AggX { .. } => crate::ast_walk::expr_sql(expr),
        // a computed column is named after its expression, as Spark does
        other => crate::ast_walk::expr_sql(other),
    }
}

// ─── the pipeline ─────────────────────────────────────────────────────────────

struct GroupSpec {
    exprs: Vec<Expr>,
    sets: Vec<Vec<usize>>,
}

fn subsets(n: usize) -> Vec<Vec<usize>> {
    (0..(1usize << n)).rev().map(|mask| (0..n).filter(|i| mask & (1 << (n - 1 - i)) != 0).collect()).collect()
}

/// Run projections / grouping / windows / ordering over `input` (the rows left after FROM, JOIN and WHERE).
/// Rows of each group when grouping by plain key columns: groups in order of first appearance, rows in input
/// order. Same equality as `aggs::key_of` (NULLs together, integral floats by value, NaN together) without a
/// `V` and a key string per cell.
fn typed_group_ids(cols: &[&ColumnData], n: usize) -> (Vec<u32>, usize) {
    use crate::executor::FxHasher;
    use std::hash::BuildHasherDefault;
    #[derive(Hash, PartialEq, Eq)]
    enum K<'a> {
        Null,
        I(i64),
        F(u64),
        Nan,
        S(&'a str),
        B(bool),
    }
    type M<'a, T> = HashMap<T, u32, BuildHasherDefault<FxHasher>>;
    fn codes(d: &ColumnData, n: usize) -> (Vec<u32>, usize) {
        let mut map: M<K<'_>> = M::default();
        let mut out = Vec::with_capacity(n);
        macro_rules! code {
            ($k:expr) => {{
                let next = map.len() as u32;
                *map.entry($k).or_insert(next)
            }};
        }
        match d {
            ColumnData::Int64(v) => {
                for x in v {
                    out.push(code!(x.map_or(K::Null, K::I)));
                }
            }
            ColumnData::Float64(v) => {
                for x in v {
                    out.push(code!(match x {
                        None => K::Null,
                        Some(f) if f.is_nan() => K::Nan,
                        Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => K::I(*f as i64),
                        Some(f) => K::F(f.to_bits()),
                    }));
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
            ColumnData::StrDict { codes: cs, dict } => {
                for &c in cs {
                    out.push(code!(if c == u32::MAX {
                        K::Null
                    } else {
                        dict.get(c as usize).map_or(K::Null, |s| K::S(s.as_str()))
                    }));
                }
            }
        }
        let cnt = map.len();
        (out, cnt)
    }
    let (mut ids, mut cnt) = codes(cols[0], n);
    for c in &cols[1..] {
        let (cd, _) = codes(c, n);
        let mut pm: M<'_, (u32, u32)> = M::default();
        for (i, id) in ids.iter_mut().enumerate() {
            let next = pm.len() as u32;
            *id = *pm.entry((*id, cd[i])).or_insert(next);
        }
        cnt = pm.len();
    }
    (ids, cnt)
}

fn typed_groups(cols: &[&ColumnData], n: usize) -> Vec<Vec<usize>> {
    let (ids, cnt) = typed_group_ids(cols, n);
    let mut counts = vec![0usize; cnt];
    for &g in &ids {
        counts[g as usize] += 1;
    }
    let mut groups: Vec<Vec<usize>> = counts.iter().map(|&c| Vec::with_capacity(c)).collect();
    for (r, &g) in ids.iter().enumerate() {
        groups[g as usize].push(r);
    }
    groups
}

fn cell_value(d: &ColumnData, r: usize) -> V {
    match d {
        ColumnData::Int64(v) => v[r].map_or(V::Null, V::Int),
        ColumnData::Float64(v) => v[r].map_or(V::Null, V::Float),
        ColumnData::Bool(v) => v[r].map_or(V::Null, V::Bool),
        ColumnData::Str(v) => v[r].as_ref().map_or(V::Null, |s| V::Str(s.clone())),
        ColumnData::StrDict { codes, dict } => {
            let c = codes[r];
            if c == u32::MAX {
                V::Null
            } else {
                dict.get(c as usize).map_or(V::Null, |s| V::Str(s.clone()))
            }
        }
    }
}

/// Argument of a typed aggregate: none (`COUNT(*)`, `COUNT(<literal>)`), an input column, or a computed column.
enum TArg {
    Star,
    Input(usize),
    Own(usize),
}

/// The typed grouping plan (typedagg.rs) for one grouping set over column keys, or None (the old code runs).
/// Returns the computed argument columns and, per aggregate, its kind and argument.
#[allow(clippy::too_many_arguments)]
fn typed_agg_plan(
    spec: &GroupSpec,
    key_srcs: &[crate::rollup::KeySrc],
    aggs_list: &[Expr],
    input: &DataBlock,
    n_in: usize,
    shared: bool,
    direct: &dyn Fn(&Expr) -> Option<usize>,
    exact_cols: &dyn Fn(&Expr) -> bool,
) -> Option<(Vec<Column>, Vec<(crate::typedagg::Kind, TArg)>)> {
    use crate::typedagg::{covers, kind_of, Kind};
    if !shared || crate::testing::no_typed_agg() || n_in == 0 || n_in >= u32::MAX as usize || spec.sets.len() != 1 {
        return None;
    }
    if spec.sets[0].len() != spec.exprs.len() || spec.sets[0].iter().enumerate().any(|(i, &k)| i != k) {
        return None;
    }
    if !key_srcs.iter().all(|k| matches!(k, crate::rollup::KeySrc::Col(_))) {
        return None;
    }
    let mut own: Vec<Column> = Vec::new();
    let mut plan = Vec::with_capacity(aggs_list.len());
    for a in aggs_list {
        let (kind, arg) = kind_of(a)?;
        // decimals too wide for a double: MIN/MAX compare values in aggs::aggregate, not text here
        if matches!(kind, Kind::Min | Kind::Max)
            && arg
                .as_ref()
                .and_then(direct)
                .is_some_and(|ci| crate::scalar::wide_decimal_ranks(&input.columns[ci].data).is_some())
        {
            return None;
        }
        // decimal SUM/AVG is exact in aggs::aggregate, not f64 here
        if matches!(kind, Kind::Sum | Kind::Avg)
            && arg.as_ref().and_then(crate::scalar::decimal_expr_scale).is_some_and(|(_, d)| d)
        {
            return None;
        }
        let targ = match arg {
            None => TArg::Star,
            // COUNT of a non-NULL constant counts every row
            Some(Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_)) if kind == Kind::Count => TArg::Star,
            Some(e) => match direct(&e) {
                Some(ci) => TArg::Input(ci),
                None if exact_cols(&e) => {
                    let name = format!("__tagg{}", own.len());
                    // a searched CASE with constant results as one column, as for expression keys
                    let Some(c) = crate::executor::fast_project_expr(&e, input, name.clone())
                        .or_else(|| crate::casecol::case_column(&e, input).map(|data| Column { name, data }))
                    else {
                        if crate::executor::prof_on() {
                            eprintln!("[prof] typed plan refused: no column for {}", crate::ast_walk::expr_sql(&e));
                        }
                        return None;
                    };
                    own.push(c);
                    TArg::Own(own.len() - 1)
                }
                None => {
                    if crate::executor::prof_on() {
                        eprintln!("[prof] typed plan refused: argument {}", crate::ast_walk::expr_sql(&e));
                    }
                    return None;
                }
            },
        };
        let col = match &targ {
            TArg::Star => None,
            TArg::Input(ci) => Some(&input.columns[*ci].data),
            TArg::Own(j) => Some(&own[*j].data),
        };
        if col.is_some_and(|c| c.len() != n_in) || !covers(kind, col) {
            if crate::executor::prof_on() {
                eprintln!("[prof] typed plan refused: {kind:?} over {:?}", col.map(|c| c.dtype()));
            }
            return None;
        }
        plan.push((kind, targ));
    }
    Some((own, plan))
}

pub fn run(stmt: &SelectStmt, input: DataBlock, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    let __tg = std::time::Instant::now();
    macro_rules! gprof { ($($a:tt)*) => { if crate::executor::prof_on() { eprintln!("[prof] {:>8.1} ms  general: {}", __tg.elapsed().as_secs_f64()*1000.0, format!($($a)*)); } } }
    let n_in = input.num_rows;
    let evaluator = Evaluator::new(ctx);
    {
        let mut any = false;
        crate::ast_walk::walk_own_exprs(stmt, &mut |x| {
            if is_subq(x) {
                any = true;
            }
        });
        evaluator.any_subquery.set(any);
    }
    *evaluator.outer_aliases.borrow_mut() =
        input.columns.iter().filter_map(|c| c.name.split_once('.').map(|(q, _)| q.to_string())).collect();

    // ── select items ──
    let mut items: Vec<Item> = Vec::new();
    let mut proj_alias: Vec<(String, usize)> = Vec::new(); // alias -> item index
    for p in &stmt.projections {
        match p {
            Projection::Star => {
                for (i, c) in input.columns.iter().enumerate() {
                    items.push(Item { expr: Expr::Col(c.name.clone()), name: c.name.clone(), src_col: Some(i) });
                }
            }
            Projection::Expr { expr: Expr::QualCol(t, c), .. } if c == "*" => {
                let prefix = format!("{t}.");
                let mut any = false;
                for (i, col) in input.columns.iter().enumerate() {
                    if col.name.starts_with(&prefix) {
                        any = true;
                        items.push(Item {
                            expr: Expr::Col(col.name.clone()),
                            name: col.name.clone(),
                            src_col: Some(i),
                        });
                    }
                }
                if !any {
                    return Err(err(format!("cannot expand '{t}.*': no such table or alias")));
                }
            }
            Projection::Expr { expr, alias } => {
                let mut e = resolve_cols(expr, &input);
                // lateral column alias (Spark 3.4+): `SELECT a + 1 AS x, x * 2 AS y` - a name that is not an input
                // column but an alias defined earlier in the same select list stands for that expression
                if !proj_alias.is_empty() {
                    e = map_expr(&e, &mut |x| match x {
                        Expr::Col(c) if find_col_idx(&input, c).is_none() => proj_alias
                            .iter()
                            .rev()
                            .find(|(a, _)| a.eq_ignore_ascii_case(c))
                            .map(|(_, i)| items[*i].expr.clone()),
                        _ => None,
                    });
                }
                let name = alias.clone().unwrap_or_else(|| default_name(&e, &input));
                // (a bare name of a qualified input column too: the evaluator resolves it the same way)
                let src_col = match &e {
                    Expr::Col(c) => input.columns.iter().position(|x| &x.name == c).or_else(|| {
                        if crate::testing::no_gen_vec_project() {
                            None
                        } else {
                            find_col_idx(&input, c)
                        }
                    }),
                    _ => None,
                };
                if let Some(a) = alias {
                    proj_alias.push((a.clone(), items.len()));
                }
                items.push(Item { expr: e, name, src_col });
            }
        }
    }

    // alias substitution for HAVING / ORDER BY / GROUP BY: names that are not input columns but select aliases
    let alias_expr = |e: &Expr| -> Expr {
        map_expr(e, &mut |x| match x {
            Expr::Col(c) if find_col_idx(&input, c).is_none() => {
                proj_alias.iter().find(|(a, _)| a.eq_ignore_ascii_case(c)).map(|(_, i)| items[*i].expr.clone())
            }
            _ => None,
        })
    };

    let has_agg_in = |e: &Expr| any_node(e, &is_agg);
    let having = stmt.having.as_ref().map(|h| alias_expr(&resolve_cols(h, &input)));
    let order_exprs: Vec<Expr> = stmt.order_by.iter().map(|o| resolve_cols(&o.expr, &input)).collect();
    let qualify = stmt.qualify.as_ref().map(|q| alias_expr(&resolve_cols(q, &input)));

    let grouped = !stmt.group_by.is_empty()
        || !stmt.group_exprs.is_empty()
        || items.iter().any(|i| has_agg_in(&i.expr))
        || having.as_ref().is_some_and(has_agg_in)
        || order_exprs.iter().any(&has_agg_in)
        || qualify.as_ref().is_some_and(has_agg_in);

    // ── window definitions resolved ──
    let resolve_windows = |e: &Expr| -> Result<Expr, KoreError> {
        let mut failure: Option<KoreError> = None;
        let out = map_expr(e, &mut |x| match x {
            Expr::Window { func, spec } => match window::resolve_spec(spec, &stmt.windows) {
                Ok(s) => Some(Expr::Window { func: func.clone(), spec: s }),
                Err(er) => {
                    failure = Some(er);
                    Some(x.clone())
                }
            },
            _ => None,
        });
        match failure {
            Some(er) => Err(er),
            None => Ok(out),
        }
    };

    let mut items_exprs: Vec<Expr> = Vec::new();
    for it in &items {
        items_exprs.push(resolve_windows(&it.expr)?);
    }
    let having = having.map(|h| resolve_windows(&h)).transpose()?;
    let qualify = qualify.map(|q| resolve_windows(&q)).transpose()?;
    let order_exprs: Vec<Expr> = order_exprs.iter().map(&resolve_windows).collect::<Result<_, _>>()?;

    // ORDER BY expressions with select aliases substituted (computed here, before the input may be moved below)
    let order_pre: Vec<Option<Expr>> = {
        // ordinals and output-column references are resolved against the output later
        let mut v = Vec::new();
        for (i, e) in order_exprs.iter().enumerate() {
            let direct = matches!(stmt.order_by[i].expr, Expr::Int(_))
                // a qualified name (c.g) names ONE column: only an output column of that exact name (not a bare-name
                // twin from another table, a.g) can stand in for it
                || matches!(&stmt.order_by[i].expr, Expr::QualCol(..)) && matches!(e, Expr::Col(full) if items.iter().any(|it| it.name.eq_ignore_ascii_case(full)))
                || matches!(&stmt.order_by[i].expr, Expr::Col(c) if items.iter().any(|it| bare_name(&it.name).eq_ignore_ascii_case(c)))
                || matches!(&stmt.order_by[i].expr, Expr::Col(c) if proj_alias.iter().any(|(a, _)| a.eq_ignore_ascii_case(c)));
            v.push(if direct { None } else { Some(alias_expr(e)) });
        }
        v
    };
    // ── grouping ──
    let mut g_block: DataBlock;
    let rewrite: Box<dyn Fn(&Expr) -> Result<Expr, KoreError>>;
    if grouped {
        // grouping expressions and sets
        let spec: GroupSpec = if !stmt.group_exprs.is_empty() {
            GroupSpec {
                exprs: stmt.group_exprs.iter().map(|e| alias_expr(&resolve_cols(e, &input))).collect(),
                sets: if stmt.group_sets.is_empty() {
                    vec![(0..stmt.group_exprs.len()).collect()]
                } else {
                    stmt.group_sets.clone()
                },
            }
        } else if !stmt.group_by.is_empty() {
            let exprs: Vec<Expr> = stmt
                .group_by
                .iter()
                .map(|g| {
                    let e = match g.split_once('.') {
                        Some((t, c)) => Expr::QualCol(t.into(), c.into()),
                        None => Expr::Col(g.clone()),
                    };
                    alias_expr(&resolve_cols(&e, &input))
                })
                .collect();
            let k = exprs.len();
            let sets = match stmt.grouping {
                Grouping::Plain => vec![(0..k).collect()],
                Grouping::Rollup => (0..=k).rev().map(|m| (0..m).collect()).collect(),
                Grouping::Cube => subsets(k),
            };
            GroupSpec { exprs, sets }
        } else {
            GroupSpec { exprs: Vec::new(), sets: vec![Vec::new()] }
        };
        for e in &spec.exprs {
            if has_agg_in(e) {
                return Err(err("aggregate functions are not allowed in GROUP BY"));
            }
        }

        // aggregate calls, deduplicated
        let mut aggs_list: Vec<Expr> = Vec::new();
        {
            let mut collect = |e: &Expr| {
                walk_expr(e, false, &mut |x| {
                    if is_agg(x) && !aggs_list.contains(x) {
                        aggs_list.push(x.clone());
                    }
                });
            };
            for e in &items_exprs {
                collect(e);
            }
            if let Some(h) = &having {
                collect(h);
            }
            if let Some(q) = &qualify {
                collect(q);
            }
            for e in &order_exprs {
                collect(e);
            }
        }
        // nested aggregates are an error
        for a in &aggs_list {
            let nested = match a {
                Expr::Agg { expr, .. } => has_agg_in(expr),
                Expr::AggX { args, filter, .. } => {
                    args.iter().any(&has_agg_in) || filter.as_ref().is_some_and(|f| has_agg_in(f))
                }
                _ => false,
            };
            if nested {
                return Err(err("aggregate function calls cannot be nested"));
            }
        }

        // key columns and aggregate inputs, evaluated once over the input
        let __tg = std::time::Instant::now();
        // a plain input column is read in place (same lookup as `eval_expr`: the first column that matches the name)
        let direct = |e: &Expr| -> Option<usize> {
            let Expr::Col(name) = e else { return None };
            let i = input.columns.iter().position(|c| {
                c.name == *name
                    || (c.name.len() > name.len()
                        && c.name.as_bytes()[c.name.len() - name.len() - 1] == b'.'
                        && c.name.ends_with(name.as_str()))
            })?;
            if input.columns[i].name == *name {
                Some(i)
            } else {
                None
            }
        };
        let shared = !crate::testing::no_gs_shared();
        // expression keys the column evaluator produces with the row evaluator's values (SUBSTR of a text column,
        // DOUBLE arithmetic; the projection fast path), computed once as a column instead of a value per row.
        // Every column the expression reads must be named exactly, so it resolves to the same input column.
        let exact_cols = |e: &Expr| -> bool {
            let mut cols = Vec::new();
            crate::rewrite::referenced_cols(e, &mut cols)
                && !cols.is_empty()
                && cols.iter().all(|c| input.columns.iter().filter(|x| x.name == *c).count() == 1)
                && !matches!(e, Expr::Col(_) | Expr::QualCol(..))
        };
        let mat_keys: Vec<Option<Column>> = spec
            .exprs
            .iter()
            .enumerate()
            .map(|(k, e)| {
                if !shared || crate::testing::no_expr_keys() || direct(e).is_some() || n_in < 4096 || !exact_cols(e) {
                    return None;
                }
                crate::executor::fast_project_expr(e, &input, format!("__gkm{k}")).or_else(|| {
                    // a searched CASE with constant results (docs/AGG_SPEED.md)
                    let c = crate::casecol::case_column(e, &input)?;
                    Some(Column { name: format!("__gkm{k}"), data: c })
                })
            })
            .collect();
        let key_vals: Vec<Vec<V>> = spec
            .exprs
            .iter()
            .enumerate()
            .map(|(k, e)| {
                if shared && (direct(e).is_some() || mat_keys[k].is_some()) {
                    Vec::new()
                } else {
                    evaluator.eval_all(e, &input, n_in)
                }
            })
            .collect();
        let key_srcs: Vec<crate::rollup::KeySrc> = spec
            .exprs
            .iter()
            .enumerate()
            .map(|(k, e)| match (direct(e), &mat_keys[k]) {
                (Some(ci), _) if shared => crate::rollup::KeySrc::Col(&input.columns[ci]),
                (_, Some(c)) => crate::rollup::KeySrc::Col(c),
                _ => crate::rollup::KeySrc::Vals(&key_vals[k]),
            })
            .collect();
        // single grouping set over plain key columns: typed group codes (rollup's shared grouping serves multi-set statements)
        let typed_keys: Option<Vec<usize>> = if crate::testing::no_typed_groups()
            || spec.sets.len() != 1
            || spec.sets[0].is_empty()
            || spec.exprs.is_empty()
        {
            None
        } else {
            spec.exprs.iter().map(&direct).collect()
        };
        // typed grouping (typedagg.rs): every key a column, every aggregate a covered one over a typed column
        let typed_plan = typed_agg_plan(&spec, &key_srcs, &aggs_list, &input, n_in, shared, &direct, &exact_cols);
        let mut agg_inputs = Vec::with_capacity(aggs_list.len());
        for a in aggs_list.iter().filter(|_| typed_plan.is_none()) {
            let mut ev = |e: &Expr, r: usize| evaluator.eval(e, &input, r);
            let col_of = |x: &Expr| -> Option<Vec<V>> {
                if shared {
                    direct(x).map(|ci| column_values(&input.columns[ci]))
                } else {
                    None
                }
            };
            agg_inputs.push(aggs::prepare_cols(a, n_in, &mut ev, &col_of).ok_or_else(|| err("bad aggregate"))?);
        }
        evaluator.check()?;
        gprof!("aggregate inputs done");
        if crate::executor::prof_on() {
            eprintln!(
                "[prof] {:>8.1} ms  general group inputs (keys+agg args) rows={}",
                __tg.elapsed().as_secs_f64() * 1000.0,
                n_in
            );
        }

        let nk = spec.exprs.len();
        let mut out_keys: Vec<Vec<V>> = vec![Vec::new(); nk];
        let mut out_flags: Vec<Vec<V>> = vec![Vec::new(); nk];
        let mut out_aggs: Vec<Vec<V>> = vec![Vec::new(); aggs_list.len()];
        // the column type of each aggregate before the HAVING threshold dropped groups (all NULL left otherwise reads as text)
        let mut agg_hints: Vec<Option<ColumnData>> = Vec::new();
        if let Some((arg_cols, plan)) = &typed_plan {
            let keys: Vec<&ColumnData> = key_srcs
                .iter()
                .map(|k| match k {
                    crate::rollup::KeySrc::Col(c) => &c.data,
                    _ => unreachable!(),
                })
                .collect();
            let (gid, mut ng) = crate::typedagg::group_ids(&keys, n_in);
            gprof!("typed group ids: {}", ng);
            let aggs: Vec<crate::typedagg::TAgg> = plan
                .iter()
                .map(|(kind, a)| crate::typedagg::TAgg {
                    kind: *kind,
                    col: match a {
                        TArg::Star => None,
                        TArg::Input(ci) => Some(&input.columns[*ci].data),
                        TArg::Own(j) => Some(&arg_cols[*j].data),
                    },
                })
                .collect();
            // the old code this replaces: typed_groups (no merge step) when every key is a plain column, else rollup
            let mut vals = crate::typedagg::aggregate(&aggs, &gid, ng, typed_keys.is_none())?;
            let mut rep = crate::typedagg::first_rows(&gid, ng);
            // a lifted `HAVING agg <op> k` (outer WHERE of this statement, executor::having_hint_of): drop the groups that
            // certainly fail it before their keys and output rows are built. The outer WHERE still runs. Only when the
            // statement's own output is a plain per-group row (no window, QUALIFY, DISTINCT, LIMIT / OFFSET).
            if let Some((alias, op, k)) = crate::fusedagg::having_hint_for(stmt) {
                let windows_absent = !items_exprs
                    .iter()
                    .chain(order_exprs.iter())
                    .chain(qualify.iter())
                    .any(|e| any_node(e, &|x| matches!(x, Expr::Window { .. })));
                let plain = windows_absent
                    && qualify.is_none()
                    && !stmt.distinct
                    && stmt.limit.is_none()
                    && stmt.offset.is_none();
                let j = items
                    .iter()
                    .position(|it| it.name == alias)
                    .and_then(|i| aggs_list.iter().position(|a| *a == items_exprs[i]));
                if let (true, Some(j)) = (plain, j) {
                    // drop only on a definite failure: NULL and NaN stay for the outer WHERE to decide
                    let fails = |v: &V| -> bool {
                        let x = match v {
                            V::Int(i) if !k.is_nan() => *i as f64,
                            V::Float(f) if !f.is_nan() && !k.is_nan() => *f,
                            _ => return false,
                        };
                        !match op {
                            BinOpKind::Gt => x > k,
                            BinOpKind::Ge => x >= k,
                            BinOpKind::Lt => x < k,
                            BinOpKind::Le => x <= k,
                            _ => true,
                        }
                    };
                    let keep: Vec<usize> = (0..ng).into_par_iter().filter(|&g| !fails(&vals[j][g])).collect();
                    if keep.len() < ng {
                        gprof!("having threshold kept {} of {} groups", keep.len(), ng);
                        agg_hints = vals
                            .iter()
                            .map(|col| {
                                col.iter().find(|v| !matches!(v, V::Null)).map(|v| match v {
                                    V::Int(_) => ColumnData::Int64(Vec::new()),
                                    V::Float(_) => ColumnData::Float64(Vec::new()),
                                    V::Bool(_) => ColumnData::Bool(Vec::new()),
                                    _ => ColumnData::Str(Vec::new()),
                                })
                            })
                            .collect();
                        rep = keep.par_iter().map(|&g| rep[g]).collect();
                        vals = vals.into_par_iter().map(|col| keep.iter().map(|&g| col[g].clone()).collect()).collect();
                        ng = keep.len();
                        crate::testing::HAVING_PUSH_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            for k in 0..nk {
                out_keys[k] = rep.iter().map(|&r| key_srcs[k].value_at(r)).collect();
                out_flags[k] = vec![V::Int(0); ng];
            }
            out_aggs = vals;
            crate::testing::TYPED_AGG_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            gprof!("typed aggregates done");
        } else if let Some(t) = &typed_keys {
            let cols: Vec<&ColumnData> = spec.sets[0].iter().map(|&k| &input.columns[t[k]].data).collect();
            let groups = typed_groups(&cols, n_in);
            gprof!("groups built: {}", groups.len());
            for rows in &groups {
                for k in 0..nk {
                    out_keys[k].push(cell_value(&input.columns[t[k]].data, rows[0]));
                    out_flags[k].push(V::Int(0));
                }
                for (j, inp) in agg_inputs.iter().enumerate() {
                    out_aggs[j].push(aggs::aggregate(inp, rows)?);
                }
            }
        } else if !crate::testing::no_gs_shared() {
            // one pass over the input: the finest grouping once, the coarser sets derived from it
            let res = crate::rollup::grouping_sets(&key_srcs, &agg_inputs, &spec.sets, n_in)?;
            if crate::executor::prof_on() {
                eprintln!(
                    "[prof] {:>8.1} ms  general grouping_sets sets={}",
                    __tg.elapsed().as_secs_f64() * 1000.0,
                    spec.sets.len()
                );
            }
            for (set, sr) in spec.sets.iter().zip(res) {
                for gi in 0..sr.rep_rows.len() {
                    for k in 0..nk {
                        if set.contains(&k) {
                            out_keys[k].push(key_srcs[k].value_at(sr.rep_rows[gi]));
                            out_flags[k].push(V::Int(0));
                        } else {
                            out_keys[k].push(V::Null);
                            out_flags[k].push(V::Int(1));
                        }
                    }
                }
                for (j, col) in sr.aggs.into_iter().enumerate() {
                    out_aggs[j].extend(col);
                }
            }
        } else {
            for set in &spec.sets {
                // rows grouped by the key values of this set, in order of first appearance
                let mut groups: Vec<Vec<usize>> = Vec::new();
                if set.is_empty() {
                    groups.push((0..n_in).collect());
                } else {
                    let mut index: HashMap<String, usize> = HashMap::new();
                    for r in 0..n_in {
                        let mut key = String::new();
                        for &k in set {
                            aggs::key_of(&key_vals[k][r], &mut key);
                        }
                        let gi = *index.entry(key).or_insert_with(|| {
                            groups.push(Vec::new());
                            groups.len() - 1
                        });
                        groups[gi].push(r);
                    }
                }
                for rows in &groups {
                    for k in 0..nk {
                        if set.contains(&k) {
                            out_keys[k].push(key_vals[k][rows[0]].clone());
                            out_flags[k].push(V::Int(0));
                        } else {
                            out_keys[k].push(V::Null);
                            out_flags[k].push(V::Int(1));
                        }
                    }
                    for (j, inp) in agg_inputs.iter().enumerate() {
                        out_aggs[j].push(aggs::aggregate(inp, rows)?);
                    }
                }
            }
            gprof!("aggregated");
        }
        let mut cols: Vec<Column> = Vec::new();
        for k in 0..nk {
            let hint = column_hint(&spec.exprs[k], &input);
            cols.push(vals_to_column(format!("__k{k}"), std::mem::take(&mut out_keys[k]), hint));
            cols.push(vals_to_column(format!("__gf{k}"), std::mem::take(&mut out_flags[k]), None));
        }
        // COUNT is an integer also when there is no group to take the type from
        let int_hint = ColumnData::Int64(Vec::new());
        for (j, v) in out_aggs.into_iter().enumerate() {
            let is_count = aggs::agg_parts(&aggs_list[j]).is_some_and(|(name, ..)| name.eq_ignore_ascii_case("COUNT"));
            let hint = if is_count { Some(&int_hint) } else { agg_hints.get(j).and_then(|h| h.as_ref()) };
            cols.push(vals_to_column(format!("__a{j}"), v, hint));
        }
        let num_rows = cols.first().map(|c| c.data.len()).unwrap_or_else(|| if spec.sets.is_empty() { 0 } else { 1 });
        g_block = DataBlock { columns: cols, num_rows };
        if crate::executor::prof_on() {
            eprintln!(
                "[prof] {:>8.1} ms  general grouped block rows={}",
                __tg.elapsed().as_secs_f64() * 1000.0,
                num_rows
            );
        }
        // a correlated subquery in the select list can still see the grouping keys of the outer row
        *evaluator.outer_map.borrow_mut() = spec
            .exprs
            .iter()
            .enumerate()
            .filter_map(|(k, e)| if let Expr::Col(name) = e { Some((name.clone(), format!("__k{k}"))) } else { None })
            .collect();

        // expression rewriter: group expressions and aggregates become references to G's columns
        let gexprs = spec.exprs.clone();
        let alist = aggs_list.clone();
        rewrite = Box::new(move |e: &Expr| -> Result<Expr, KoreError> {
            let mut failure: Option<String> = None;
            let out = map_expr(e, &mut |x| {
                if let Some(i) = gexprs.iter().position(|g| g == x) {
                    return Some(Expr::Col(format!("__k{i}")));
                }
                if is_agg(x) {
                    return alist.iter().position(|a| a == x).map(|j| Expr::Col(format!("__a{j}")));
                }
                if let Expr::FuncCall { name, args } = x {
                    if name == "GROUPING" && args.len() == 1 {
                        return match gexprs.iter().position(|g| g == &args[0]) {
                            Some(i) => Some(Expr::Col(format!("__gf{i}"))),
                            None => {
                                failure = Some("GROUPING() argument is not a grouping expression".into());
                                Some(Expr::Null)
                            }
                        };
                    }
                    if name == "GROUPING_ID" {
                        let mut acc: Option<Expr> = None;
                        // grouping_id() without arguments covers every grouping expression
                        let all_args: Vec<Expr> = if args.is_empty() { gexprs.clone() } else { args.clone() };
                        let k = all_args.len();
                        for (pos, a) in all_args.iter().enumerate() {
                            match gexprs.iter().position(|g| g == a) {
                                Some(i) => {
                                    let term = Expr::BinOp {
                                        op: BinOpKind::Mul,
                                        left: Box::new(Expr::Col(format!("__gf{i}"))),
                                        right: Box::new(Expr::Int(1i64 << (k - 1 - pos))),
                                    };
                                    acc = Some(match acc {
                                        None => term,
                                        Some(p) => {
                                            Expr::BinOp { op: BinOpKind::Add, left: Box::new(p), right: Box::new(term) }
                                        }
                                    });
                                }
                                None => failure = Some("GROUPING_ID() argument is not a grouping expression".into()),
                            }
                        }
                        return Some(acc.unwrap_or(Expr::Int(0)));
                    }
                }
                // window specs are rewritten by map_expr's descent; a bare input column left over is an error
                None
            });
            if let Some(m) = failure {
                return Err(err(m));
            }
            // any input column that survived the rewrite is neither grouped nor aggregated
            let mut bad: Option<String> = None;
            // the type of a CAST / TRY_CAST travels as `Col("DATE")` (parser `parse_cast_type`): not an input column
            let mut type_args: Vec<*const Expr> = Vec::new();
            walk_expr(&out, false, &mut |x| {
                if let Expr::FuncCall { name, args } = x {
                    if (name == "CAST" || name == "TRY_CAST") && args.len() >= 2 {
                        type_args.push(&args[1] as *const Expr);
                    }
                }
            });
            walk_expr(&out, false, &mut |x| {
                if let Expr::Col(c) = x {
                    if !c.starts_with("__") && c != "*" && !type_args.contains(&(x as *const Expr)) {
                        bad = Some(c.clone());
                    }
                }
                if let Expr::QualCol(t, c) = x {
                    bad = Some(format!("{t}.{c}"));
                }
            });
            if let Some(c) = bad {
                return Err(err(format!(
                    "expression '{c}' is neither present in the GROUP BY nor an aggregate function"
                )));
            }
            Ok(out)
        });
    } else {
        // not grouped: the input is not read again, so it is moved instead of copied
        g_block = input;
        rewrite = Box::new(|e: &Expr| Ok(e.clone()));
    }
    let n = g_block.num_rows;
    gprof!("grouping done rows={}", n);

    // ── rewritten expressions ──
    let mut items_g: Vec<Expr> = items_exprs.iter().map(&rewrite).collect::<Result<_, _>>()?;
    let having_g = having.as_ref().map(&rewrite).transpose()?;
    let mut qualify_g = qualify.as_ref().map(&rewrite).transpose()?;
    let mut order_g: Vec<Option<Expr>> = Vec::new();
    for o in &order_pre {
        order_g.push(match o {
            Some(e) => Some(rewrite(&resolve_windows(e)?)?),
            None => None,
        });
    }

    // ── HAVING ──
    if let Some(h) = &having_g {
        let keep: Vec<usize> = (0..n).filter(|&r| matches!(evaluator.eval(h, &g_block, r), V::Bool(true))).collect();
        evaluator.check()?;
        g_block = g_block.select_rows(&keep);
    }

    // ── windows ──
    let mut windows: Vec<Expr> = Vec::new();
    let mut last_window_spec: Option<crate::ast::WindowSpec> = None;
    // partitions of the last window, rows in window order (window::order_from_parts)
    let mut last_window_parts: Option<window::FlatParts> = None;
    {
        let mut collect = |e: &Expr| {
            walk_expr(e, false, &mut |x| {
                if matches!(x, Expr::Window { .. }) && !windows.contains(x) {
                    windows.push(x.clone());
                }
            });
        };
        for e in &items_g {
            collect(e);
        }
        if let Some(q) = &qualify_g {
            collect(q);
        }
        for e in order_g.iter().flatten() {
            collect(e);
        }
    }
    if !windows.is_empty() {
        let nrows = g_block.num_rows;
        let mut new_cols: Vec<Column> = Vec::new();
        for (k, w) in windows.iter().enumerate() {
            let Expr::Window { func, spec } = w else { unreachable!() };
            // bare column names are resolved once per expression (the window evaluator asks for every row in turn)
            let fast = !crate::testing::no_typed_sort();
            let mut last: Option<(String, Option<&Column>)> = None;
            let gb = &g_block;
            let mut ev = |e: &Expr, r: usize| -> V {
                if let (Expr::Col(name), true) = (e, fast) {
                    let col = match &last {
                        Some((k, c)) if k == name => *c,
                        _ => {
                            let c = crate::executor::cell_col(gb, name);
                            last = Some((name.clone(), c));
                            c
                        }
                    };
                    return match col {
                        Some(c) => crate::executor::cell_of(c, r),
                        None => V::Null,
                    };
                }
                evaluator.eval(e, gb, r)
            };
            // PARTITION BY / ORDER BY keys that are bare columns are read from the column in place
            let res_col = |e: &Expr| -> Option<&ColumnData> {
                if !fast {
                    return None;
                }
                match e {
                    Expr::Col(name) => crate::executor::cell_col(gb, name).map(|c| &c.data),
                    _ => None,
                }
            };
            let pcols: Vec<Option<&ColumnData>> = spec.partition_by.iter().map(&res_col).collect();
            let ocols: Vec<Option<&ColumnData>> = spec.order_by.iter().map(|o| res_col(&o.expr)).collect();
            // LAG / LEAD(col, k) of a numeric column read in place: typed values, no V per row (docs/SYNTH_SPEED.md)
            let typed_arg: Option<(&ColumnData, i64, bool)> = match func {
                WindowFn::Lag { expr, offset, default: None } | WindowFn::Lead { expr, offset, default: None }
                    if fast && !crate::testing::no_window_cols() =>
                {
                    match (expr.as_ref(), offset.as_ref()) {
                        (Expr::Col(name), Expr::Int(off)) => crate::executor::cell_col(gb, name)
                            .map(|c| &c.data)
                            .filter(|d| matches!(d, ColumnData::Int64(_) | ColumnData::Float64(_)))
                            .map(|d| (d, *off, matches!(func, WindowFn::Lag { .. }))),
                        _ => None,
                    }
                }
                _ => None,
            };
            // typed one-pass windows; the partitions of the previous window are reused when its PARTITION BY / ORDER BY
            // are the same (window::window_typed)
            let wt_arg: Option<&ColumnData> = match func {
                WindowFn::Lag { expr, .. }
                | WindowFn::Lead { expr, .. }
                | WindowFn::FirstValue(expr)
                | WindowFn::LastValue(expr)
                | WindowFn::FirstValueIgnoreNulls(expr)
                | WindowFn::LastValueIgnoreNulls(expr)
                | WindowFn::Agg { expr, .. } => match expr.as_ref() {
                    Expr::Col(name) if fast && name != "*" => crate::executor::cell_col(gb, name).map(|c| &c.data),
                    _ => None,
                },
                _ => None,
            };
            let same_parts = last_window_spec
                .as_ref()
                .is_some_and(|s| s.partition_by == spec.partition_by && s.order_by == spec.order_by);
            let typed = if fast {
                window::window_typed(
                    func,
                    spec,
                    nrows,
                    &mut ev,
                    &pcols,
                    &ocols,
                    wt_arg,
                    &mut last_window_parts,
                    same_parts,
                )
            } else {
                None
            };
            let typed = match typed {
                Some(t) => Some(t),
                None => typed_arg.and_then(|(arg, off, lag)| {
                    window::lag_lead_typed(spec, nrows, &mut ev, &pcols, &ocols, arg, off, lag, &mut last_window_parts)
                }),
            };
            // ROW_NUMBER over a flat array of rows (no value per row, no list per partition)
            let typed = match (typed, func) {
                (None, WindowFn::RowNumber) if fast => {
                    window::row_number_typed(spec, nrows, &mut ev, &pcols, &ocols, &mut last_window_parts)
                }
                (t, _) => t,
            };
            let col = match typed {
                Some(data) => {
                    crate::testing::WINDOW_COLS_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Column { name: format!("__w{k}"), data }
                }
                None => {
                    let vals =
                        window::evaluate_cols_keep(func, spec, nrows, &mut ev, &pcols, &ocols, &mut last_window_parts)?;
                    vals_to_column(format!("__w{k}"), vals, None)
                }
            };
            gprof!("window {} done", k);
            last_window_spec = Some(spec.clone());
            new_cols.push(col);
        }
        evaluator.check()?;
        g_block.columns.extend(new_cols);
        let wlist = windows.clone();
        let replace = |e: &Expr| -> Expr {
            map_expr(e, &mut |x| {
                if matches!(x, Expr::Window { .. }) {
                    wlist.iter().position(|w| w == x).map(|k| Expr::Col(format!("__w{k}")))
                } else {
                    None
                }
            })
        };
        items_g = items_g.iter().map(&replace).collect();
        qualify_g = qualify_g.map(|q| replace(&q));
        order_g = order_g.into_iter().map(|o| o.map(|e| replace(&e))).collect();
    }

    gprof!("windows done");
    // ── QUALIFY ──
    // the order the last window's partitions give (see the sort below), taken before QUALIFY drops rows
    let parts_order = |g_block: &DataBlock, parts: &window::FlatParts| -> Option<Vec<usize>> {
        let spec = last_window_spec.as_ref()?;
        let items: Vec<OrderByItem> = spec
            .partition_by
            .iter()
            .map(|e| OrderByItem { expr: e.clone(), col: String::new(), desc: false, nulls_first: None })
            .collect();
        let pkeys: Vec<window::KeyIn> = items
            .iter()
            .map(|it| match &it.expr {
                Expr::Col(name) => crate::executor::cell_col(g_block, name).map(|c| window::KeyIn::Col(&c.data)),
                _ => None,
            })
            .collect::<Option<_>>()?;
        window::order_from_parts(parts, &pkeys, &items, items.len(), g_block.num_rows)
    };
    let mut qualified_order: Option<Vec<usize>> = None;
    if let Some(q) = &qualify_g {
        let fast = !crate::testing::no_qualify_fast();
        let pre = if fast && stmt.order_by.is_empty() && !crate::testing::no_typed_sort() {
            last_window_parts.as_ref().and_then(|p| parts_order(&g_block, p))
        } else {
            None
        };
        let keep: Vec<usize> = match if fast { crate::vecexpr::filter_idx(q, &g_block) } else { None } {
            Some(k) => k,
            None => {
                let k = (0..g_block.num_rows)
                    .filter(|&r| matches!(evaluator.eval(q, &g_block, r), V::Bool(true)))
                    .collect();
                evaluator.check()?;
                k
            }
        };
        if let Some(pre) = pre {
            // a stable sort restricted to a subset kept in input order is the stable sort of that subset
            let mut new_idx = vec![u32::MAX; g_block.num_rows];
            for (i, &r) in keep.iter().enumerate() {
                new_idx[r] = i as u32;
            }
            qualified_order = Some(
                pre.into_iter()
                    .filter_map(|r| {
                        let v = new_idx[r];
                        (v != u32::MAX).then_some(v as usize)
                    })
                    .collect(),
            );
        }
        g_block = g_block.select_rows(&keep);
    }
    let n = g_block.num_rows;

    // ── projection ──
    let mut out_cols: Vec<Column> = Vec::with_capacity(items.len());
    for (it, e) in items.iter().zip(items_g.iter()) {
        // a plain input column is copied as is so its type survives (also when every value is NULL)
        if let (Some(ci), false) = (it.src_col, grouped) {
            if let Expr::Col(c) = e {
                if let Some(gi) = g_block.columns.iter().position(|x| &x.name == c).or_else(|| {
                    if crate::testing::no_gen_vec_project() {
                        None
                    } else {
                        find_col_idx(&g_block, c)
                    }
                }) {
                    let mut col = par_clone(&g_block.columns[gi]);
                    let _ = ci;
                    col.name = it.name.clone();
                    out_cols.push(col);
                    continue;
                }
            }
        }
        // a window result column is moved as it is: re-evaluating it gives the same values, and
        // `vals_to_column` with the column itself as hint gives back the same column (it is never StrDict)
        if let (Expr::Col(c), false) = (e, crate::testing::no_window_cols()) {
            if c.starts_with("__w") && windows.iter().enumerate().any(|(k, _)| *c == format!("__w{k}")) {
                if let Some(ci2) = g_block.columns.iter().position(|x| &x.name == c) {
                    if !matches!(g_block.columns[ci2].data, ColumnData::StrDict { .. }) {
                        // move the column when this is its only projection use (no 1M-row clone);
                        // a second use of the same window column clones as before
                        let uses =
                            items_g.iter().filter(|x| any_node(x, &|y| matches!(y, Expr::Col(n2) if n2 == c))).count()
                                + usize::from(order_g.iter().any(|o| o.is_some()) || qualify_g.is_some());
                        let data = if uses == 1 && g_block.columns[ci2].data.len() == n {
                            std::mem::replace(&mut g_block.columns[ci2].data, ColumnData::Int64(Vec::new()))
                        } else {
                            par_clone(&g_block.columns[ci2]).data
                        };
                        out_cols.push(Column { name: it.name.clone(), data });
                        continue;
                    }
                }
            }
        }
        if let Some(v) = vec_float(e, &g_block) {
            out_cols.push(Column { name: it.name.clone(), data: ColumnData::Float64(v) });
            continue;
        }
        let vals: Vec<V> = evaluator.eval_all(e, &g_block, n);
        let hint = column_hint_g(e, &g_block);
        out_cols.push(vals_to_column(it.name.clone(), vals, hint));
    }
    evaluator.check()?;
    gprof!("projection done");

    // ── ORDER BY keys ──
    let mut keys: Vec<Vec<V>> = Vec::new();
    for (i, o) in stmt.order_by.iter().enumerate() {
        let col_vals = |idx: usize| column_values(&out_cols[idx]);
        let k: Vec<V> = match (&o.expr, &order_g[i]) {
            (Expr::Int(p), _) => {
                if *p < 1 || *p as usize > out_cols.len() {
                    return Err(err(format!("ORDER BY position {p} is not in the select list")));
                }
                col_vals(*p as usize - 1)
            }
            (Expr::QualCol(..), None) => {
                let full = match &order_exprs[i] {
                    Expr::Col(f) => f.clone(),
                    _ => String::new(),
                };
                col_vals(items.iter().position(|it| it.name.eq_ignore_ascii_case(&full)).unwrap_or(0))
            }
            (Expr::Col(c), None) => {
                // output alias or output column name
                let by_alias = proj_alias.iter().find(|(a, _)| a.eq_ignore_ascii_case(c)).map(|(_, idx)| *idx);
                let by_name = items.iter().position(|it| bare_name(&it.name).eq_ignore_ascii_case(c));
                col_vals(by_alias.or(by_name).unwrap_or(0))
            }
            (_, Some(e)) => evaluator.eval_all(e, &g_block, n),
            _ => vec![V::Null; n],
        };
        keys.push(k);
    }
    evaluator.check()?;

    gprof!("order keys done");
    // ── sort, DISTINCT, OFFSET / LIMIT ──
    let mut order: Vec<usize> = (0..n).collect();
    if !stmt.order_by.is_empty() {
        window::sort_rows(&mut order, &keys, &stmt.order_by);
    } else if let Some(o) = qualified_order.take().filter(|o| o.len() == n) {
        crate::testing::WINDOW_ORDER_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        order = o;
    } else if let Some(o) = (qualify_g.is_none() && !crate::testing::no_typed_sort()).then_some(()).and_then(|_| {
        // key-sorted partitions are already in output order: take their rows instead of
        // cloning 1M indices through order_from_parts (same conditions it checks there)
        let spec = last_window_spec.as_ref()?;
        let key_sorted = last_window_parts.as_ref().is_some_and(|p| p.key_sorted && p.rows.len() == n);
        let keys_ok = spec.partition_by.iter().all(|e| match e {
            Expr::Col(name) => crate::executor::cell_col(&g_block, name).is_some_and(|c| {
                matches!(c.data, ColumnData::Int64(_) | ColumnData::Str(_) | ColumnData::StrDict { .. })
            }),
            _ => false,
        });
        if key_sorted && keys_ok && !crate::testing::no_fast_window() {
            return last_window_parts.take().map(|p| p.rows);
        }
        // the window already sorted every partition: sort the partitions by their key and concatenate them (the same
        // order as sorting all rows by partition keys then ORDER BY keys, see order_from_parts)
        last_window_parts.as_ref().and_then(|p| parts_order(&g_block, p))
    }) {
        crate::testing::WINDOW_ORDER_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        order = o;
    } else if let Some(spec) = &last_window_spec {
        // no outer ORDER BY: rows come out in the order of the last window (partition keys, then its ORDER BY),
        // as they leave a window operator in Spark, instead of in input order
        let items: Vec<OrderByItem> = spec
            .partition_by
            .iter()
            .map(|e| OrderByItem { expr: e.clone(), col: String::new(), desc: false, nulls_first: None })
            .chain(spec.order_by.iter().cloned())
            .collect();
        // bare column keys are read from the column in place (no value per row)
        let wkeys: Vec<window::KeyIn> = items
            .iter()
            .map(|it| match (&it.expr, crate::testing::no_typed_sort()) {
                (Expr::Col(name), false) => match crate::executor::cell_col(&g_block, name) {
                    Some(c) => window::KeyIn::Col(&c.data),
                    None => window::KeyIn::Vals(vec![V::Null; n]),
                },
                _ => window::KeyIn::Vals(evaluator.eval_all(&it.expr, &g_block, n)),
            })
            .collect();
        window::sort_rows_in(&mut order, &wkeys, &items);
    }
    gprof!("sorted");
    if !stmt.distinct_on.is_empty() {
        // DISTINCT ON: rows are already in ORDER BY order; keep the first row of each key tuple.
        // Keys evaluate against the pre-projection block (same row indexing as `order`).
        let n_rows = g_block.num_rows;
        let key_cols: Vec<Vec<ExprVal>> =
            stmt.distinct_on.iter().map(|e| evaluator.eval_all(e, &g_block, n_rows)).collect();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        order.retain(|&r| {
            let vals: Vec<ExprVal> = key_cols.iter().map(|c| c[r].clone()).collect();
            seen.insert(row_key(&vals))
        });
    }
    if stmt.distinct {
        // Typed codes per output column (same equality as the old text row key), combined into one id per row;
        // keep the first row of each id. No per-row String key or value clones.
        let n_out = out_cols.first().map_or(0, |c| c.data.len());
        let keys: Vec<&ColumnData> = out_cols.iter().map(|c| &c.data).collect();
        let (ids, cnt) = crate::typedagg::group_ids(&keys, n_out);
        let mut seen = vec![false; cnt];
        order.retain(|&r| {
            let id = ids[r] as usize;
            if seen[id] {
                false
            } else {
                seen[id] = true;
                true
            }
        });
    }
    let start = stmt.offset.unwrap_or(0) as usize;
    let order: Vec<usize> = match stmt.limit {
        Some(l) => order.into_iter().skip(start).take(l as usize).collect(),
        None => order.into_iter().skip(start).collect(),
    };
    let result = if order.len() >= 100_000 && !windows.is_empty() && !crate::testing::no_window_cols() {
        // one task per column and parallel row chunks: the same values as `select_rows`
        let columns: Vec<Column> =
            out_cols.into_par_iter().map(|c| Column { name: c.name, data: par_take(&c.data, &order) }).collect();
        DataBlock { columns, num_rows: order.len() }
    } else {
        DataBlock { columns: out_cols, num_rows: n }.select_rows(&order)
    };
    gprof!("output gathered");
    drop(g_block);
    gprof!("intermediate freed");
    Ok(result)
}

/// DOUBLE arithmetic of a projection item column-wise: `+ - *` over BIGINT / DOUBLE columns, integer literals and
/// COALESCE of those, where every operation involves a DOUBLE (integer arithmetic stays exact in the row
/// interpreter). The same f64 operations as the row interpreter, so the same values. None = not covered.
fn vec_float(e: &Expr, block: &DataBlock) -> Option<Vec<Option<f64>>> {
    enum N<'a> {
        F(&'a [Option<f64>]),
        I(&'a [Option<i64>]),
        K(i64),
        Op(BinOpKind, Box<N<'a>>, Box<N<'a>>),
        Co(Vec<N<'a>>),
    }
    // (node, is DOUBLE)
    fn plan<'a>(e: &Expr, block: &'a DataBlock) -> Option<(N<'a>, bool)> {
        match e {
            Expr::Col(_) | Expr::QualCol(..) => {
                let name = match e {
                    Expr::Col(c) => c.clone(),
                    Expr::QualCol(t, c) => format!("{t}.{c}"),
                    _ => unreachable!(),
                };
                let i = find_col_idx(block, &name)?;
                match &block.columns[i].data {
                    ColumnData::Float64(v) => Some((N::F(v), true)),
                    ColumnData::Int64(v) => Some((N::I(v), false)),
                    _ => None,
                }
            }
            Expr::Int(k) => Some((N::K(*k), false)),
            Expr::BinOp { op: op @ (BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul), left, right } => {
                let ((a, fa), (b, fb)) = (plan(left, block)?, plan(right, block)?);
                if !(fa || fb) {
                    return None;
                }
                Some((N::Op(op.clone(), Box::new(a), Box::new(b)), true))
            }
            Expr::FuncCall { name, args } if args.len() >= 2 && name.eq_ignore_ascii_case("COALESCE") => {
                let ps: Vec<(N<'a>, bool)> = args.iter().map(|a| plan(a, block)).collect::<Option<_>>()?;
                let f = ps.iter().any(|p| p.1);
                if !f {
                    return None;
                }
                Some((N::Co(ps.into_iter().map(|p| p.0).collect()), true))
            }
            _ => None,
        }
    }
    fn at(n: &N<'_>, r: usize) -> Option<f64> {
        match n {
            N::F(v) => v[r],
            N::I(v) => v[r].map(|x| x as f64),
            N::K(k) => Some(*k as f64),
            N::Op(op, a, b) => match (at(a, r), at(b, r)) {
                (Some(x), Some(y)) => Some(match op {
                    BinOpKind::Add => x + y,
                    BinOpKind::Sub => x - y,
                    _ => x * y,
                }),
                _ => None,
            },
            N::Co(ks) => ks.iter().find_map(|k| at(k, r)),
        }
    }
    if crate::testing::no_gen_vec_project() || !matches!(e, Expr::BinOp { .. }) {
        return None;
    }
    let (node, float) = plan(e, block)?;
    if !float {
        return None;
    }
    Some((0..block.num_rows).into_par_iter().with_min_len(1 << 14).map(|r| at(&node, r)).collect())
}

/// A copy of a column; long columns are copied by all threads (the copy is bound by first-touch page faults).
fn par_clone(c: &Column) -> Column {
    if c.data.len() < 1 << 20 || crate::testing::no_gen_vec_project() {
        return c.clone();
    }
    let data = match &c.data {
        ColumnData::Int64(v) => ColumnData::Int64(v.par_iter().with_min_len(1 << 16).copied().collect()),
        ColumnData::Float64(v) => ColumnData::Float64(v.par_iter().with_min_len(1 << 16).copied().collect()),
        ColumnData::Bool(v) => ColumnData::Bool(v.par_iter().with_min_len(1 << 16).copied().collect()),
        ColumnData::Str(v) => ColumnData::Str(v.par_iter().with_min_len(1 << 14).cloned().collect()),
        ColumnData::StrDict { codes, dict } => {
            ColumnData::StrDict { codes: codes.par_iter().with_min_len(1 << 16).copied().collect(), dict: dict.clone() }
        }
    };
    Column { name: c.name.clone(), data }
}

/// `data.take_rows(idx)` with the rows gathered in parallel.
fn par_take(data: &ColumnData, idx: &[usize]) -> ColumnData {
    match data {
        ColumnData::Int64(v) => ColumnData::Int64(idx.par_iter().map(|&i| v.get(i).copied().flatten()).collect()),
        ColumnData::Float64(v) => ColumnData::Float64(idx.par_iter().map(|&i| v.get(i).copied().flatten()).collect()),
        ColumnData::Bool(v) => ColumnData::Bool(idx.par_iter().map(|&i| v.get(i).copied().flatten()).collect()),
        ColumnData::Str(v) => ColumnData::Str(idx.par_iter().map(|&i| v.get(i).and_then(|x| x.clone())).collect()),
        ColumnData::StrDict { codes, dict } => ColumnData::StrDict {
            codes: idx.par_iter().map(|&i| codes.get(i).copied().unwrap_or(kore_core::DICT_NULL)).collect(),
            dict: dict.clone(),
        },
    }
}

fn column_hint<'a>(e: &Expr, block: &'a DataBlock) -> Option<&'a ColumnData> {
    match e {
        Expr::Col(c) => block.columns.iter().find(|x| &x.name == c).map(|x| &x.data),
        _ => None,
    }
}

fn column_hint_g<'a>(e: &Expr, block: &'a DataBlock) -> Option<&'a ColumnData> {
    column_hint(e, block)
}

// ─── set operations, ORDER BY / LIMIT on a finished result ────────────────────

fn rows_of(b: &DataBlock) -> Vec<Vec<V>> {
    let cols: Vec<Vec<V>> = b.columns.iter().map(column_values).collect();
    (0..b.num_rows).map(|r| cols.iter().map(|c| c[r].clone()).collect()).collect()
}

fn block_of(names: &[String], rows: Vec<Vec<V>>, hints: &[ColumnData]) -> DataBlock {
    let n = rows.len();
    let cols: Vec<Column> = names
        .iter()
        .enumerate()
        .map(|(k, name)| vals_to_column(name.clone(), rows.iter().map(|r| r[k].clone()).collect(), hints.get(k)))
        .collect();
    DataBlock { columns: cols, num_rows: n }
}

/// UNION ALL of numeric (Int64 / Float64) columns of different types, column at a time. Same typing as the row path
/// (`vals_to_column`): the result is Float64 when any non-NULL float value is present, else Int64, else (all NULL) the left type.
fn union_all_numeric(left: &DataBlock, right: &DataBlock) -> Option<DataBlock> {
    let num = |c: &ColumnData| matches!(c, ColumnData::Int64(_) | ColumnData::Float64(_));
    if !left.columns.iter().chain(&right.columns).all(|c| num(&c.data)) {
        return None;
    }
    let has_float = |c: &ColumnData| match c {
        ColumnData::Float64(v) => v.iter().any(|x| x.is_some()),
        _ => false,
    };
    let has_int = |c: &ColumnData| match c {
        ColumnData::Int64(v) => v.iter().any(|x| x.is_some()),
        _ => false,
    };
    let mut cols = Vec::with_capacity(left.columns.len());
    for (l, r) in left.columns.iter().zip(&right.columns) {
        let (ld, rd) = (&l.data, &r.data);
        let flt = has_float(ld) || has_float(rd);
        let int = has_int(ld) || has_int(rd);
        let n = left.num_rows + right.num_rows;
        let data = if flt {
            let f = |c: &ColumnData, out: &mut Vec<Option<f64>>| match c {
                ColumnData::Float64(v) => out.extend_from_slice(v),
                ColumnData::Int64(v) => out.extend(v.iter().map(|x| x.map(|i| i as f64))),
                _ => {}
            };
            let mut out = Vec::with_capacity(n);
            f(ld, &mut out);
            f(rd, &mut out);
            ColumnData::Float64(out)
        } else if int {
            let f = |c: &ColumnData, out: &mut Vec<Option<i64>>| match c {
                ColumnData::Int64(v) => out.extend_from_slice(v),
                ColumnData::Float64(v) => out.extend(v.iter().map(|_| None)),
                _ => {}
            };
            let mut out = Vec::with_capacity(n);
            f(ld, &mut out);
            f(rd, &mut out);
            ColumnData::Int64(out)
        } else {
            match ld {
                ColumnData::Int64(_) => ColumnData::Int64(vec![None; n]),
                _ => ColumnData::Float64(vec![None; n]),
            }
        };
        cols.push(Column { name: l.name.clone(), data });
    }
    Some(DataBlock { columns: cols, num_rows: left.num_rows + right.num_rows })
}

/// UNION / INTERSECT / EXCEPT (with ALL variants); column names come from the left side.
pub fn apply_set_op(left: DataBlock, right: DataBlock, kind: &SetOpKind) -> Result<DataBlock, KoreError> {
    if left.columns.len() != right.columns.len() {
        return Err(err(format!(
            "set operation arms have different column counts ({} vs {})",
            left.columns.len(),
            right.columns.len()
        )));
    }
    // an all-NULL column (`CAST(NULL AS DOUBLE)` in one arm) takes the other arm's type: through rows of values it
    // would only contribute NULLs to that column too
    let (mut left, mut right) = (left, right);
    if matches!(kind, SetOpKind::UnionAll)
        && !crate::testing::no_union_text()
        && left.num_rows > 0
        && right.num_rows > 0
    {
        let all_null = |c: &Column| (0..c.data.len()).all(|r| crate::executor::is_null_at(c, r));
        let typed_null = |like: &ColumnData, n: usize| match like {
            ColumnData::Int64(_) => ColumnData::Int64(vec![None; n]),
            ColumnData::Float64(_) => ColumnData::Float64(vec![None; n]),
            ColumnData::Bool(_) => ColumnData::Bool(vec![None; n]),
            _ => ColumnData::Str(vec![None; n]),
        };
        for i in 0..left.columns.len() {
            let (l, r) = (&left.columns[i], &right.columns[i]);
            if std::mem::discriminant(&l.data) == std::mem::discriminant(&r.data) {
                continue;
            }
            if all_null(l) && !all_null(r) {
                let d = typed_null(&r.data, left.num_rows);
                left.columns[i].data = d;
            } else if all_null(r) && !all_null(l) {
                let d = typed_null(&l.data, right.num_rows);
                right.columns[i].data = d;
            }
        }
    }
    // identical column types: plain concatenation keeps the representation (UNION ALL is common and can be large)
    let same_types = left.columns.iter().zip(&right.columns).all(|(a, b)| {
        std::mem::discriminant(&a.data) == std::mem::discriminant(&b.data)
            && !matches!(a.data, ColumnData::StrDict { .. })
    });
    // text columns: plain text and dictionary text in either arm concatenate too (DataBlock::concat merges
    // dictionaries or falls back to plain text); the values read back are the same as through rows of values
    let is_text = |c: &ColumnData| matches!(c, ColumnData::Str(_) | ColumnData::StrDict { .. });
    let same_or_text = !crate::testing::no_union_text()
        && left.columns.iter().zip(&right.columns).all(|(a, b)| {
            (is_text(&a.data) && is_text(&b.data))
                || (std::mem::discriminant(&a.data) == std::mem::discriminant(&b.data))
        });
    if matches!(kind, SetOpKind::UnionAll) && (same_types || same_or_text) && left.num_rows > 0 && right.num_rows > 0 {
        let mut r = right;
        for (c, l) in r.columns.iter_mut().zip(&left.columns) {
            c.name = l.name.clone();
        }
        let __tu = std::time::Instant::now();
        let out =
            if crate::testing::no_union_text() { DataBlock::concat(vec![left, r]) } else { Ok(concat_owned(left, r)) };
        if crate::executor::prof_on() {
            eprintln!("[prof] {:>8.1} ms  union all: columns concatenated", __tu.elapsed().as_secs_f64() * 1000.0);
        }
        return out;
    }
    // UNION (distinct) of identically typed arms: concatenate, keep the first row of every distinct row (typed codes)
    if matches!(kind, SetOpKind::Union)
        && same_types
        && left.num_rows + right.num_rows > 0
        && !crate::testing::no_typed_groups()
        && !crate::testing::no_union_cols()
        && !left.columns.is_empty()
    {
        let names: Vec<String> = left.columns.iter().map(|c| c.name.clone()).collect();
        let mut r = right;
        for (c, nm) in r.columns.iter_mut().zip(&names) {
            c.name = nm.clone();
        }
        let all = if left.num_rows == 0 {
            r
        } else if r.num_rows == 0 {
            left
        } else {
            DataBlock::concat(vec![left, r])?
        };
        let cols: Vec<&ColumnData> = all.columns.iter().map(|c| &c.data).collect();
        let (ids, cnt) = typed_group_ids(&cols, all.num_rows);
        let mut first = vec![usize::MAX; cnt];
        for (row, &g) in ids.iter().enumerate() {
            if first[g as usize] == usize::MAX {
                first[g as usize] = row;
            }
        }
        // group ids follow first appearance, so `first` is ascending
        return Ok(all.select_rows(&first));
    }
    if matches!(kind, SetOpKind::UnionAll) && !crate::testing::no_union_cols() {
        if let Some(b) = union_all_numeric(&left, &right) {
            return Ok(b);
        }
    }
    let names: Vec<String> = left.columns.iter().map(|c| c.name.clone()).collect();
    let hints: Vec<ColumnData> = left.columns.iter().map(|c| c.data.clone()).collect();
    let (lrows, rrows) = (rows_of(&left), rows_of(&right));
    let key = |r: &Vec<V>| row_key(r);
    let rows: Vec<Vec<V>> = match kind {
        SetOpKind::UnionAll => lrows.into_iter().chain(rrows).collect(),
        SetOpKind::Union => {
            let mut seen = HashSet::new();
            lrows.into_iter().chain(rrows).filter(|r| seen.insert(key(r))).collect()
        }
        SetOpKind::Intersect => {
            let rset: HashSet<String> = rrows.iter().map(key).collect();
            let mut seen = HashSet::new();
            lrows.into_iter().filter(|r| rset.contains(&key(r)) && seen.insert(key(r))).collect()
        }
        SetOpKind::Except => {
            let rset: HashSet<String> = rrows.iter().map(key).collect();
            let mut seen = HashSet::new();
            lrows.into_iter().filter(|r| !rset.contains(&key(r)) && seen.insert(key(r))).collect()
        }
        SetOpKind::IntersectAll | SetOpKind::ExceptAll => {
            let mut counts: HashMap<String, i64> = HashMap::new();
            for r in &rrows {
                *counts.entry(key(r)).or_insert(0) += 1;
            }
            let intersect = matches!(kind, SetOpKind::IntersectAll);
            lrows
                .into_iter()
                .filter(|r| {
                    let c = counts.entry(key(r)).or_insert(0);
                    if *c > 0 {
                        *c -= 1;
                        intersect
                    } else {
                        !intersect
                    }
                })
                .collect()
        }
    };
    Ok(block_of(&names, rows, &hints))
}

/// `first op1 b op2 c ...` with SQL precedence: INTERSECT binds tighter than UNION and EXCEPT, which then
/// combine left to right.
pub fn combine_set_ops(first: DataBlock, arms: Vec<(SetOpKind, DataBlock)>) -> Result<DataBlock, KoreError> {
    let is_intersect = |k: &SetOpKind| matches!(k, SetOpKind::Intersect | SetOpKind::IntersectAll);
    let mut operands: Vec<DataBlock> = vec![first];
    let mut ops: Vec<SetOpKind> = Vec::new();
    for (kind, block) in arms {
        if is_intersect(&kind) {
            let last = operands.pop().unwrap();
            operands.push(apply_set_op(last, block, &kind)?);
        } else {
            ops.push(kind);
            operands.push(block);
        }
    }
    let mut it = operands.into_iter();
    let mut acc = it.next().unwrap();
    for (kind, block) in ops.iter().zip(it) {
        acc = apply_set_op(acc, block, kind)?;
    }
    Ok(acc)
}

/// ORDER BY / OFFSET / LIMIT on an already computed result (set operations): columns are found by name,
/// ordinals are positions, anything else is evaluated against the result's columns.
pub fn order_limit(
    block: DataBlock,
    order_by: &[OrderByItem],
    limit: Option<u64>,
    offset: Option<u64>,
) -> Result<DataBlock, KoreError> {
    // nothing to do: the block as it is (select_rows of every row in order would copy the same values)
    if order_by.is_empty() && limit.is_none() && offset.unwrap_or(0) == 0 && !crate::testing::no_union_text() {
        return Ok(block);
    }
    let n = block.num_rows;
    let mut order: Vec<usize> = (0..n).collect();
    if !order_by.is_empty() {
        let mut keys: Vec<Vec<V>> = Vec::new();
        for o in order_by {
            let k = match &o.expr {
                Expr::Int(p) => {
                    if *p < 1 || *p as usize > block.columns.len() {
                        return Err(err(format!("ORDER BY position {p} is not in the select list")));
                    }
                    column_values(&block.columns[*p as usize - 1])
                }
                Expr::Col(c) | Expr::QualCol(_, c) => {
                    let full = match &o.expr {
                        Expr::QualCol(t, c) => format!("{t}.{c}"),
                        _ => c.clone(),
                    };
                    match find_col_idx(&block, &full).or_else(|| find_col_idx(&block, c)) {
                        Some(i) => column_values(&block.columns[i]),
                        None => return Err(err(format!("ORDER BY column not found: {full}"))),
                    }
                }
                other => (0..n).map(|r| eval_expr(other, &block, r)).collect(),
            };
            keys.push(window::numeric_keys(k, o));
        }
        order.sort_by(|&a, &b| {
            for (k, item) in order_by.iter().enumerate() {
                let o = cmp_keys(&keys[k][a], &keys[k][b], item);
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
            std::cmp::Ordering::Equal
        });
    }
    let start = offset.unwrap_or(0) as usize;
    let order: Vec<usize> = match limit {
        Some(l) => order.into_iter().skip(start).take(l as usize).collect(),
        None => order.into_iter().skip(start).collect(),
    };
    Ok(block.select_rows(&order))
}

/// A statement chained to further arms with UNION / INTERSECT / EXCEPT: run the arms, combine them left to
/// right, then apply the statement's own ORDER BY / LIMIT / OFFSET to the combined result.
pub fn execute_compound(stmt: &SelectStmt, ctx: &KqlContext) -> Result<DataBlock, KoreError> {
    let mut head = stmt.clone();
    head.set_ops = Vec::new();
    head.order_by = Vec::new();
    head.limit = None;
    head.offset = None;
    let first = execute_select(&head, ctx)?;
    let mut arms = Vec::with_capacity(stmt.set_ops.len());
    for (kind, arm) in &stmt.set_ops {
        arms.push((kind.clone(), execute_select(arm, ctx)?));
    }
    let __tc = std::time::Instant::now();
    let acc = combine_set_ops(first, arms)?;
    if crate::executor::prof_on() {
        eprintln!("[prof] {:>8.1} ms  set operations combined", __tc.elapsed().as_secs_f64() * 1000.0);
    }
    order_limit(acc, &stmt.order_by, stmt.limit, stmt.offset)
}

#[allow(dead_code)]
fn unused(_: &V, _: &V) -> std::cmp::Ordering {
    total_cmp(&V::Null, &V::Null)
}

/// Unaliased aggregates over computed arguments (`SUM(a * b)`, `COUNT(NULL)`) get a name derived from the
/// expression: the fast paths name their output by the argument *column*, so two of them used to collide
/// and the second silently returned the first one's values.
pub fn name_unaliased_aggregates(s: &SelectStmt) -> Option<SelectStmt> {
    let needs = |p: &Projection| {
        matches!(p, Projection::Expr { expr: Expr::Agg { expr: inner, .. }, alias: None }
        if !matches!(inner.as_ref(), Expr::Col(_) | Expr::QualCol(..) | Expr::Star))
    };
    if !s.projections.iter().any(needs) {
        return None;
    }
    let mut out = s.clone();
    for p in &mut out.projections {
        if needs(p) {
            if let Projection::Expr { expr, alias } = p {
                *alias = Some(crate::ast_walk::expr_sql(expr));
            }
        }
    }
    Some(out)
}

/// `DataBlock::concat(vec![left, right])` for two blocks with the same column count whose columns pair up as equal
/// types or text with text (the same values): the owned vectors are appended column by column, columns in parallel.
fn concat_owned(left: DataBlock, right: DataBlock) -> DataBlock {
    let n = left.num_rows + right.num_rows;
    let pairs: Vec<(Column, Column)> = left.columns.into_iter().zip(right.columns).collect();
    let columns: Vec<Column> = pairs
        .into_par_iter()
        .map(|(l, r)| {
            let data = match (l.data, r.data) {
                (ColumnData::Int64(mut a), ColumnData::Int64(mut b)) => {
                    a.append(&mut b);
                    ColumnData::Int64(a)
                }
                (ColumnData::Float64(mut a), ColumnData::Float64(mut b)) => {
                    a.append(&mut b);
                    ColumnData::Float64(a)
                }
                (ColumnData::Bool(mut a), ColumnData::Bool(mut b)) => {
                    a.append(&mut b);
                    ColumnData::Bool(a)
                }
                (ColumnData::Str(mut a), ColumnData::Str(mut b)) => {
                    a.append(&mut b);
                    ColumnData::Str(a)
                }
                (ColumnData::StrDict { codes: mut ca, dict: mut da }, ColumnData::StrDict { codes: cb, dict: db }) => {
                    if da == db {
                        ca.extend_from_slice(&cb);
                    } else {
                        // the right dictionary's entries mapped into the left one (new entries appended)
                        let mut index: HashMap<String, u32> = HashMap::with_capacity(da.len() + db.len());
                        for (k, s) in da.iter().enumerate() {
                            index.entry(s.clone()).or_insert(k as u32);
                        }
                        let remap: Vec<u32> = db
                            .iter()
                            .map(|s| match index.get(s) {
                                Some(&k) => k,
                                None => {
                                    let k = da.len() as u32;
                                    da.push(s.clone());
                                    index.insert(s.clone(), k);
                                    k
                                }
                            })
                            .collect();
                        ca.extend(cb.iter().map(|&c| {
                            if c == kore_core::DICT_NULL {
                                kore_core::DICT_NULL
                            } else {
                                remap.get(c as usize).copied().unwrap_or(kore_core::DICT_NULL)
                            }
                        }));
                    }
                    ColumnData::StrDict { codes: ca, dict: da }
                }
                (a, b) => {
                    // text meeting dictionary text: plain text
                    let txt = |c: ColumnData| -> Vec<Option<String>> {
                        match c {
                            ColumnData::Str(v) => v,
                            ColumnData::StrDict { codes, dict } => codes
                                .iter()
                                .map(|&k| if k == kore_core::DICT_NULL { None } else { dict.get(k as usize).cloned() })
                                .collect(),
                            other => (0..other.len())
                                .map(|r| match crate::executor::cell_of_data(&other, r) {
                                    V::Null => None,
                                    v => to_str(&v),
                                })
                                .collect(),
                        }
                    };
                    let mut a = txt(a);
                    a.extend(txt(b));
                    ColumnData::Str(a)
                }
            };
            Column { name: l.name, data }
        })
        .collect();
    DataBlock { columns, num_rows: n }
}
