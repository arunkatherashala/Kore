//! GROUP BY expression keys computed on the registered table, before its columns are copied (docs/AGG_SPEED.md).
//!
//! `SELECT SUBSTR(ts, 1, 4) AS yr, code, SUM(x) FROM t GROUP BY SUBSTR(ts, 1, 4), code` runs on the general path,
//! which receives an owned copy of every column the statement reads: here 550k Strings of `ts` copied, then freed,
//! only to cut four characters out of each. Instead the key expression is computed once, column-at-a-time, straight
//! from the registered table (`executor::fast_project_expr` / `casecol::case_column`, the same evaluators the general
//! path uses for expression keys), and the statement runs against a stand-in table holding that key column plus the
//! columns still read, with the key expression replaced by a reference to the key column. The text column the
//! expression read is then never copied.
//!
//! Only when every replaced expression is a GROUP BY expression, the statement reads one registered table (no joins,
//! subqueries, windows or `*`), and a text column drops out of the columns read. Otherwise None.

use std::collections::HashSet;

use kore_core::{Column, ColumnData, DataBlock};

use crate::ast::*;
use crate::ast_walk::{any_node, map_expr, walk_expr};
use crate::executor::KqlContext;

/// Bare (unqualified) names of every column `e` mentions.
fn names(e: &Expr, out: &mut HashSet<String>) {
    walk_expr(e, true, &mut |x| match x {
        Expr::Col(c) => {
            out.insert(c.rsplit('.').next().unwrap_or(c).to_ascii_lowercase());
        }
        Expr::QualCol(_, c) => {
            out.insert(c.to_ascii_lowercase());
        }
        _ => {}
    });
}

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
    v.extend(s.order_by.iter().map(|o| &o.expr));
    v
}

/// `e` with `alias.col` turned into `col` (the registered table's own names), or None for other qualifiers.
fn unqualify(e: &Expr, alias: &str) -> Option<Expr> {
    let mut bad = false;
    let out = map_expr(e, &mut |x| match x {
        Expr::QualCol(t, c) => {
            if t.eq_ignore_ascii_case(alias) {
                Some(Expr::Col(c.clone()))
            } else {
                bad = true;
                None
            }
        }
        _ => None,
    });
    if bad {
        None
    } else {
        Some(out)
    }
}

/// The rewritten statement and a context in which its FROM table is the stand-in table, or None.
pub(crate) fn try_shadow(stmt: &SelectStmt, ctx: &KqlContext) -> Option<(SelectStmt, KqlContext)> {
    if crate::testing::no_agg_shadow() || crate::testing::no_expr_keys() || crate::testing::no_gs_shared() {
        return None;
    }
    if stmt.group_exprs.is_empty()
        || !stmt.joins.is_empty()
        || !stmt.set_ops.is_empty()
        || stmt.from.subquery.is_some()
        || stmt.from.values.is_some()
        || stmt.from.name == "__dual__"
        || stmt.pivot.is_some()
        || stmt.unpivot.is_some()
        || !stmt.lateral_views.is_empty()
        || !stmt.windows.is_empty()
        || stmt.qualify.is_some()
        || ctx.memory_limit().is_some()
    {
        return None;
    }
    if stmt.projections.iter().any(|p| {
        matches!(p, Projection::Star) || matches!(p, Projection::Expr { expr: Expr::QualCol(_, c), .. } if c == "*")
    }) {
        return None;
    }
    let special = |e: &Expr| {
        any_node(e, &|x| {
            matches!(
                x,
                Expr::Window { .. }
                    | Expr::ScalarSubquery(_)
                    | Expr::InSubquery { .. }
                    | Expr::Exists { .. }
                    | Expr::QuantSubquery { .. }
                    | Expr::Explode(_)
            )
        })
    };
    if exprs(stmt).into_iter().any(special) {
        return None;
    }
    let base = ctx.get(&stmt.from.name)?;
    let __t = std::time::Instant::now();
    let pr = |what: &str| {
        if crate::executor::prof_on() {
            eprintln!("[prof] {:>8.1} ms  aggshadow {what}", __t.elapsed().as_secs_f64() * 1000.0);
        }
    };
    let n = base.num_rows;
    if n < 4096 {
        return None;
    }
    let alias = stmt.from.alias.as_deref().unwrap_or(stmt.from.name.as_str());

    // GROUP BY expressions computable as a column from the registered table
    let mut repl: Vec<(Expr, String)> = Vec::new();
    let mut new_cols: Vec<Column> = Vec::new();
    for (k, g) in stmt.group_exprs.iter().enumerate() {
        if matches!(g, Expr::Col(_) | Expr::QualCol(..) | Expr::Int(_)) || repl.iter().any(|(e, _)| e == g) {
            continue;
        }
        let Some(u) = unqualify(g, alias) else { continue };
        // every column it reads names exactly one column of the table
        let mut cols = Vec::new();
        if !crate::rewrite::referenced_cols(&u, &mut cols)
            || cols.is_empty()
            || !cols.iter().all(|c| base.columns.iter().filter(|x| x.name == *c).count() == 1)
        {
            continue;
        }
        let name = format!("__agx{k}");
        if base.columns.iter().any(|c| c.name.eq_ignore_ascii_case(&name)) {
            return None;
        }
        let data: ColumnData = match crate::executor::fast_project_expr(&u, base, name.clone()) {
            Some(c) => c.data,
            None => match crate::casecol::case_column(&u, base) {
                Some(d) => d,
                None => continue,
            },
        };
        if data.len() != n {
            return None;
        }
        new_cols.push(Column { name: name.clone(), data });
        repl.push((g.clone(), name));
    }
    if repl.is_empty() {
        return None;
    }
    pr("key columns computed");
    // an unaliased select item that is a replaced expression would change its output name
    for p in &stmt.projections {
        if let Projection::Expr { expr, alias: None } = p {
            if repl.iter().any(|(e, _)| e == expr) {
                return None;
            }
        }
    }
    let sub = |e: &Expr| -> Expr {
        map_expr(e, &mut |x| repl.iter().find(|(r, _)| r == x).map(|(_, nm)| Expr::Col(nm.clone())))
    };
    let mut s2 = stmt.clone();
    for p in s2.projections.iter_mut() {
        if let Projection::Expr { expr, .. } = p {
            *expr = sub(expr);
        }
    }
    for g in s2.group_exprs.iter_mut() {
        *g = sub(g);
    }
    if let Some(h) = s2.having.as_mut() {
        *h = sub(h);
    }
    for o in s2.order_by.iter_mut() {
        o.expr = sub(&o.expr);
    }

    // columns the rewritten statement still reads (by bare name; anything mentioned is kept)
    let mut used: HashSet<String> = HashSet::new();
    for e in exprs(&s2) {
        names(e, &mut used);
    }
    for g in &s2.group_by {
        used.insert(g.rsplit('.').next().unwrap_or(g).to_ascii_lowercase());
    }
    let keep = |c: &Column| used.contains(&c.name.to_ascii_lowercase());
    // worth it only when a text column is no longer read
    let mut before: HashSet<String> = HashSet::new();
    for e in exprs(stmt) {
        names(e, &mut before);
    }
    let dropped_text = base
        .columns
        .iter()
        .any(|c| matches!(c.data, ColumnData::Str(_)) && before.contains(&c.name.to_ascii_lowercase()) && !keep(c));
    if !dropped_text {
        return None;
    }
    let mut columns: Vec<Column> = base.columns.iter().filter(|c| keep(c)).cloned().collect();
    columns.extend(new_cols);
    let mut local = ctx.clone();
    local.register_raw(stmt.from.name.clone(), DataBlock { columns, num_rows: n });
    pr("stand-in table registered");
    crate::testing::AGG_SHADOW_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some((s2, local))
}
