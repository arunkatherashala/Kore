//! ORDER BY over DECIMAL columns (docs/reviews/DECIMAL_TYPE_PLAN.md). They travel as fixed-scale text, so the
//! session records which columns were DECIMAL in their source (`KqlContext::mark_decimal_columns`) and, while a
//! statement runs, the names that can only mean such a column are ordered by value instead of as text.
//! A name that is also given to anything else (a VARCHAR column, a CASE, a column list) keeps text order.

use crate::ast::{AggFunc, Expr, OrderByItem, Projection, Query, SelectStmt, TableExpr};
use crate::scalar::ExactDec;
use kore_core::{ColumnData, DataBlock};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

thread_local! {
    static NAMES: RefCell<Option<HashSet<String>>> = const { RefCell::new(None) };
}

fn bare(n: &str) -> String {
    n.rsplit('.').next().unwrap_or(n).to_ascii_lowercase()
}

/// Restores the previous names when the outermost statement ends.
pub(crate) struct Guard(bool);

impl Drop for Guard {
    fn drop(&mut self) {
        if self.0 {
            NAMES.with(|n| *n.borrow_mut() = None);
        }
    }
}

#[derive(Default)]
struct Uses {
    tables: HashSet<String>,
    /// (output name, the column it is taken from; None = anything else)
    defs: Vec<(String, Option<String>)>,
    unknown: bool,
}

fn source(e: &Expr) -> Option<String> {
    match e {
        Expr::Col(c) | Expr::QualCol(_, c) => Some(bare(c)),
        Expr::Agg { func: AggFunc::Min | AggFunc::Max, expr } => source(expr),
        _ => None,
    }
}

/// SUM / AVG / COUNT results are numbers (or wide exact text, ordered by value anyway): no say on the name.
fn neutral(e: &Expr) -> bool {
    matches!(e, Expr::Agg { func: AggFunc::Sum | AggFunc::Avg | AggFunc::Count, .. })
}

fn table(t: &TableExpr, u: &mut Uses) {
    u.defs.extend(t.col_aliases.iter().map(|a| (bare(a), None)));
    match &t.subquery {
        Some(s) => stmt(s, u),
        None => {
            u.tables.insert(t.name.to_ascii_lowercase());
        }
    }
}

fn stmt(s: &SelectStmt, u: &mut Uses) {
    for p in &s.projections {
        if let Projection::Expr { expr, alias: Some(a) } = p {
            if !neutral(expr) {
                u.defs.push((bare(a), source(expr)));
            }
        }
    }
    table(&s.from, u);
    for j in &s.joins {
        table(&j.table, u);
    }
}

fn collect(q: &Query) -> Uses {
    let mut u = Uses::default();
    for c in &q.ctes {
        stmt(&c.body, &mut u);
        u.unknown |= c.recursive;
    }
    if let Some(b) = &q.body {
        stmt(b, &mut u);
        for (_, s) in &q.set_ops {
            stmt(s, &mut u);
            // the result takes the first branch's names: every branch is a definition of them
            for (p, head) in s.projections.iter().zip(&b.projections) {
                let (Projection::Expr { expr, .. }, Projection::Expr { expr: h, alias }) = (p, head) else {
                    u.unknown = true;
                    continue;
                };
                if let Some(name) = alias.as_deref().map(bare).or_else(|| source(h)) {
                    u.defs.push((name, source(expr)));
                }
            }
        }
    }
    u
}

fn names(
    q: &Query,
    tables: &HashMap<String, Arc<DataBlock>>,
    marked: &HashMap<String, Vec<String>>,
) -> HashSet<String> {
    let u = collect(q);
    if u.unknown {
        return HashSet::new();
    }
    let mut yes: HashSet<String> = HashSet::new();
    let mut no: HashSet<String> = HashSet::new();
    for (name, block) in tables {
        if !u.tables.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        let dec: HashSet<String> = marked.get(name).into_iter().flatten().map(|c| bare(c)).collect();
        for c in &block.columns {
            let n = bare(&c.name);
            if dec.contains(&n) {
                yes.insert(n);
            } else if matches!(c.data, ColumnData::Str(_) | ColumnData::StrDict { .. }) {
                no.insert(n);
            }
        }
    }
    loop {
        let mut changed = false;
        for (name, src) in &u.defs {
            match src {
                Some(s) if yes.contains(s) && !no.contains(s) => changed |= yes.insert(name.clone()),
                Some(s) if s == name => {}
                _ => changed |= no.insert(name.clone()),
            }
        }
        if !changed {
            break;
        }
    }
    yes.retain(|n| !no.contains(n));
    yes
}

/// Make the decimal names of `q` current for this thread (nested statements keep the outer set).
pub(crate) fn enter(
    q: &Query,
    tables: &HashMap<String, Arc<DataBlock>>,
    marked: &HashMap<String, Vec<String>>,
) -> Guard {
    if marked.is_empty() || NAMES.with(|n| n.borrow().is_some()) {
        return Guard(false);
    }
    let set = names(q, tables, marked);
    NAMES.with(|n| *n.borrow_mut() = Some(set));
    Guard(true)
}

fn is_decimal(name: &str) -> bool {
    NAMES.with(|n| n.borrow().as_ref().map_or(false, |s| s.contains(&bare(name))))
}

/// Order-preserving ranks for sorting column `c` named `name`: a DECIMAL column, or decimals too wide for a
/// double (`scalar::wide_decimal_ranks`). None = sort it as it is.
pub(crate) fn sort_ranks(c: &ColumnData, name: &str) -> Option<ColumnData> {
    if let Some(r) = crate::scalar::wide_decimal_ranks(c) {
        return Some(r);
    }
    if !matches!(c, ColumnData::Str(_) | ColumnData::StrDict { .. }) || !is_decimal(name) {
        return None;
    }
    let n = match c {
        ColumnData::StrDict { codes, .. } => codes.len(),
        ColumnData::Str(v) => v.len(),
        _ => 0,
    };
    let mut vals: Vec<(ExactDec, usize)> = Vec::with_capacity(n);
    for i in 0..n {
        if let Some(s) = c.get_str(i) {
            vals.push((ExactDec::parse(s)?, i));
        }
    }
    vals.sort_by(|a, b| a.0.cmp_exact(&b.0));
    let mut out = vec![None; n];
    let mut rank = 0i64;
    for k in 0..vals.len() {
        if k > 0 && vals[k - 1].0.cmp_exact(&vals[k].0) != std::cmp::Ordering::Equal {
            rank += 1;
        }
        out[vals[k].1] = Some(rank);
    }
    Some(ColumnData::Int64(out))
}

/// The column name an ORDER BY item sorts on ("" for an expression).
pub(crate) fn item_name(item: &OrderByItem) -> &str {
    match &item.expr {
        Expr::Col(c) | Expr::QualCol(_, c) => c,
        _ => &item.col,
    }
}
