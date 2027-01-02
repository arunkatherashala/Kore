//! AST-to-AST rewrites that turn SQL forms the executor has no direct code for into forms it does:
//! `x op ANY|ALL (subquery)`, `LEFT SEMI|ANTI JOIN`, `JOIN .. USING (..)` and `NATURAL JOIN`.

use std::cell::RefCell;

use kore_core::KoreError;

use crate::ast::*;
use crate::ast_walk::{map_expr, map_stmt_exprs, walk_own_exprs};
use crate::executor::{execute_select, KqlContext};
use crate::sfdialect::LATERAL_NAME;

fn err(msg: impl Into<String>) -> KoreError {
    KoreError::InvalidArgument(msg.into())
}

fn bare(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_string()
}

fn and(a: Option<Expr>, b: Expr) -> Expr {
    match a {
        None => b,
        Some(a) => Expr::BinOp { op: BinOpKind::And, left: Box::new(a), right: Box::new(b) },
    }
}

/// `t.c` / `c` as a column expression.
fn col_expr(name: &str) -> Expr {
    match name.split_once('.') {
        Some((t, c)) => Expr::QualCol(t.to_string(), c.to_string()),
        None => Expr::Col(name.to_string()),
    }
}

fn alias_of(t: &TableExpr) -> String {
    t.alias.clone().unwrap_or_else(|| t.name.clone())
}

/// Column names a FROM item produces.
fn table_columns(t: &TableExpr, ctx: &KqlContext) -> Result<Vec<String>, KoreError> {
    if !t.col_aliases.is_empty() {
        return Ok(t.col_aliases.clone());
    }
    if let Some(rows) = &t.values {
        return Ok((0..rows.first().map_or(0, |r| r.len())).map(|i| format!("col{}", i + 1)).collect());
    }
    if let Some(sub) = &t.subquery {
        // run it with LIMIT 0 to learn the output names (set operations and SELECT * included)
        let mut probe = (**sub).clone();
        probe.limit = Some(0);
        probe.offset = None;
        let b = execute_select(&probe, ctx)?;
        return Ok(b.columns.iter().map(|c| bare(&c.name)).collect());
    }
    if let Some(b) = ctx.get(&t.name) {
        return Ok(b.columns.iter().map(|c| bare(&c.name)).collect());
    }
    let q = ctx
        .query(&format!("SELECT * FROM {} LIMIT 0", t.name))
        .map_err(|_| err(format!("unknown table: {}", t.name)))?;
    Ok(q.columns.iter().map(|c| bare(&c.name)).collect())
}

/// `Some(rewritten)` when the statement uses a form this module desugars.
pub fn rewrite_stmt(
    stmt: &SelectStmt,
    ctx: &KqlContext,
) -> Result<Option<(SelectStmt, Option<KqlContext>)>, KoreError> {
    // cheap test first: most statements need none of these rewrites and must not pay for a clone
    let mut has_quant = false;
    walk_own_exprs(stmt, &mut |e| {
        if matches!(e, Expr::QuantSubquery { .. }) {
            has_quant = true;
        }
    });
    let needs = has_quant
        || stmt.pivot.is_some()
        || stmt.unpivot.is_some()
        || !stmt.lateral_views.is_empty()
        || stmt.projections.iter().any(|p| matches!(p, Projection::Expr { expr: Expr::Explode(_), .. }))
        || stmt
            .joins
            .iter()
            .any(|j| matches!(j.join_type, JoinKind::Semi | JoinKind::Anti) || !j.using.is_empty() || j.natural)
        || stmt.from.name == LATERAL_NAME
        || stmt.joins.iter().any(|j| j.table.name == LATERAL_NAME);
    if !needs {
        return Ok(None);
    }
    // LATERAL (subquery): one at a time, the rewritten statement comes back here for the next one
    if stmt.from.name == LATERAL_NAME {
        return Err(err("LATERAL needs a FROM item before it"));
    }
    if stmt.joins.iter().any(|j| j.table.name == LATERAL_NAME) {
        let (s2, c2) = rewrite_lateral_subquery(stmt.clone(), ctx)?;
        return Ok(Some((s2, Some(c2))));
    }

    let mut cur = stmt.clone();
    let mut changed = false;
    let mut local_ctx: Option<KqlContext> = None;

    // PIVOT / UNPIVOT / LATERAL VIEW / EXPLODE in the select list
    if cur.pivot.is_some() {
        cur = rewrite_pivot(cur, ctx)?;
        changed = true;
    }
    if cur.unpivot.is_some() {
        cur = rewrite_unpivot(cur, ctx)?;
        changed = true;
    }
    if !cur.lateral_views.is_empty()
        || cur.projections.iter().any(|p| matches!(p, Projection::Expr { expr: Expr::Explode(_), .. }))
    {
        let (rewritten, c2) = rewrite_lateral(cur, ctx)?;
        cur = rewritten;
        local_ctx = Some(c2);
        changed = true;
    }

    // quantified comparisons
    if has_quant {
        let failure: RefCell<Option<KoreError>> = RefCell::new(None);
        cur = map_stmt_exprs(&cur, &mut |e| match e {
            Expr::QuantSubquery { expr, op, all, subquery } => match quant_to_plain(expr, op, *all, subquery) {
                Ok(r) => Some(r),
                Err(er) => {
                    *failure.borrow_mut() = Some(er);
                    Some(Expr::Null)
                }
            },
            _ => None,
        });
        if let Some(e) = failure.into_inner() {
            return Err(e);
        }
        changed = true;
    }

    // joins
    if cur
        .joins
        .iter()
        .any(|j| matches!(j.join_type, JoinKind::Semi | JoinKind::Anti) || !j.using.is_empty() || j.natural)
    {
        cur = rewrite_joins(cur, ctx)?;
        changed = true;
    }
    Ok(if changed { Some((cur, local_ctx)) } else { None })
}

/// `x op ANY|ALL (sub)` as IN / NOT IN / a comparison with a MIN or MAX scalar subquery.
fn quant_to_plain(lhs: &Expr, op: &BinOpKind, all: bool, sub: &SelectStmt) -> Result<Expr, KoreError> {
    use BinOpKind::*;
    match (op, all) {
        (Eq, false) => {
            return Ok(Expr::InSubquery {
                expr: Box::new(lhs.clone()),
                subquery: Box::new(sub.clone()),
                negated: false,
            })
        }
        (Ne, true) => {
            return Ok(Expr::InSubquery { expr: Box::new(lhs.clone()), subquery: Box::new(sub.clone()), negated: true })
        }
        (Ne, false) => return Err(err("<> ANY (subquery) is not supported")),
        _ => {}
    }
    // name the subquery's single output column so an aggregate can refer to it
    let mut inner = sub.clone();
    match inner.projections.first_mut() {
        Some(Projection::Expr { alias, .. }) => *alias = Some("__q0".into()),
        _ => return Err(err("ANY / ALL needs a subquery with an explicit select list")),
    }
    inner.projections.truncate(1);
    let scalar = |func: &str| {
        let mut s = SelectStmt::star_from(TableExpr {
            name: "__q".into(),
            alias: Some("__q".into()),
            subquery: Some(Box::new(inner.clone())),
            values: None,
            push_filter: None,
            col_aliases: Vec::new(),
        });
        s.projections = vec![Projection::Expr {
            expr: Expr::AggX { name: func.into(), args: vec![Expr::Col("__q0".into())], distinct: false, filter: None },
            alias: None,
        }];
        Expr::ScalarSubquery(Box::new(s))
    };
    // ALL is only TRUE when no compared value is NULL (that comparison would be UNKNOWN); MIN / MAX skip NULLs,
    // so a NULL in the set has to be excluded explicitly
    let no_null_in_set = || {
        let mut s = SelectStmt::star_from(TableExpr {
            name: "__qn".into(),
            alias: Some("__qn".into()),
            subquery: Some(Box::new(inner.clone())),
            values: None,
            push_filter: None,
            col_aliases: Vec::new(),
        });
        s.projections = vec![Projection::Expr { expr: Expr::Int(1), alias: None }];
        s.where_clause = Some(Expr::IsNull(Box::new(Expr::Col("__q0".into()))));
        Expr::Exists { subquery: Box::new(s), negated: true }
    };
    let use_max = match (op, all) {
        (Gt | Ge, true) | (Lt | Le, false) => true,
        (Gt | Ge, false) | (Lt | Le, true) => false,
        (Eq, true) => {
            // x = ALL: every value equals x
            let eq_min = Expr::BinOp { op: Eq, left: Box::new(lhs.clone()), right: Box::new(scalar("MIN")) };
            let eq_max = Expr::BinOp { op: Eq, left: Box::new(lhs.clone()), right: Box::new(scalar("MAX")) };
            let both = Expr::BinOp { op: And, left: Box::new(eq_min), right: Box::new(eq_max) };
            let both = Expr::BinOp { op: And, left: Box::new(both), right: Box::new(no_null_in_set()) };
            return Ok(Expr::BinOp {
                op: Or,
                left: Box::new(Expr::Exists { subquery: Box::new(sub.clone()), negated: true }),
                right: Box::new(both),
            });
        }
        _ => return Err(err("unsupported quantified comparison")),
    };
    let cmp = Expr::BinOp {
        op: op.clone(),
        left: Box::new(lhs.clone()),
        right: Box::new(scalar(if use_max { "MAX" } else { "MIN" })),
    };
    if all {
        // ALL over an empty set is true
        let cmp = Expr::BinOp { op: And, left: Box::new(cmp), right: Box::new(no_null_in_set()) };
        Ok(Expr::BinOp {
            op: Or,
            left: Box::new(Expr::Exists { subquery: Box::new(sub.clone()), negated: true }),
            right: Box::new(cmp),
        })
    } else {
        Ok(cmp)
    }
}

fn rewrite_joins(mut s: SelectStmt, ctx: &KqlContext) -> Result<SelectStmt, KoreError> {
    // visible tables so far: (alias, columns)
    let mut scopes: Vec<(String, Vec<String>)> = vec![(alias_of(&s.from), table_columns(&s.from, ctx)?)];
    // columns of `SELECT *` in output order (qualifier, expression, name)
    let mut star: Vec<(Expr, String)> =
        scopes[0].1.iter().map(|c| (Expr::QualCol(scopes[0].0.clone(), c.clone()), c.clone())).collect();
    // unqualified references to a USING / NATURAL column
    let mut merged: Vec<(String, Expr)> = Vec::new();
    let mut used_star = false;
    let mut new_joins: Vec<JoinClause> = Vec::new();
    let mut extra_where: Option<Expr> = None;

    for j in std::mem::take(&mut s.joins) {
        let right_alias = alias_of(&j.table);
        match j.join_type {
            JoinKind::Semi | JoinKind::Anti => {
                let cond = match (&j.on.expr, j.on.left_col.is_empty()) {
                    (Some(e), _) => e.clone(),
                    (None, false) => Expr::BinOp {
                        op: BinOpKind::Eq,
                        left: Box::new(col_expr(&j.on.left_col)),
                        right: Box::new(col_expr(&j.on.right_col)),
                    },
                    _ => return Err(err("SEMI / ANTI JOIN needs an ON condition")),
                };
                let mut sub = SelectStmt::star_from(j.table.clone());
                sub.projections = vec![Projection::Expr { expr: Expr::Int(1), alias: None }];
                sub.where_clause = Some(cond);
                let ex = Expr::Exists { subquery: Box::new(sub), negated: j.join_type == JoinKind::Anti };
                extra_where = Some(and(extra_where, ex));
            }
            _ if !j.using.is_empty() || j.natural => {
                let right_cols = table_columns(&j.table, ctx)?;
                let using: Vec<String> = if j.natural {
                    let mut common = Vec::new();
                    for (_, cols) in &scopes {
                        for c in cols {
                            if right_cols.iter().any(|r| r.eq_ignore_ascii_case(c))
                                && !common.iter().any(|x: &String| x.eq_ignore_ascii_case(c))
                            {
                                common.push(c.clone());
                            }
                        }
                    }
                    common
                } else {
                    j.using.clone()
                };
                let mut on: Option<Expr> = None;
                for c in &using {
                    let owner = scopes
                        .iter()
                        .find(|(_, cols)| cols.iter().any(|x| x.eq_ignore_ascii_case(c)))
                        .ok_or_else(|| err(format!("USING column '{c}' not found on the left side of the join")))?;
                    if !right_cols.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                        return Err(err(format!("USING column '{c}' not found on the right side of the join")));
                    }
                    let l = Expr::QualCol(owner.0.clone(), c.clone());
                    let r = Expr::QualCol(right_alias.clone(), c.clone());
                    on = Some(and(
                        on,
                        Expr::BinOp { op: BinOpKind::Eq, left: Box::new(l.clone()), right: Box::new(r.clone()) },
                    ));
                    let prev = merged.iter().position(|(m, _)| m.eq_ignore_ascii_case(c));
                    let prev_expr = prev.map(|i| merged[i].1.clone()).unwrap_or(l);
                    let value = match j.join_type {
                        JoinKind::Right => r,
                        JoinKind::Full => Expr::FuncCall { name: "COALESCE".into(), args: vec![prev_expr, r] },
                        _ => prev_expr,
                    };
                    match prev {
                        Some(i) => merged[i].1 = value,
                        None => merged.push((c.clone(), value)),
                    }
                }
                // SELECT *: the joined columns once and first, then what is left of both sides
                let is_used = |n: &str| using.iter().any(|u| u.eq_ignore_ascii_case(n));
                let mut new_star: Vec<(Expr, String)> = using
                    .iter()
                    .map(|c| (merged.iter().find(|(m, _)| m.eq_ignore_ascii_case(c)).unwrap().1.clone(), c.clone()))
                    .collect();
                new_star.extend(star.iter().filter(|(_, n)| !is_used(n)).cloned());
                new_star.extend(
                    right_cols
                        .iter()
                        .filter(|c| !is_used(c))
                        .map(|c| (Expr::QualCol(right_alias.clone(), c.clone()), c.clone())),
                );
                star = new_star;
                used_star = true;
                let mut nj = j.clone();
                nj.using = Vec::new();
                nj.natural = false;
                match on {
                    Some(e) => {
                        nj.on = JoinOn { left_col: String::new(), right_col: String::new(), expr: Some(e) };
                    }
                    None => {
                        nj.join_type = JoinKind::Cross;
                    }
                }
                scopes.push((right_alias, right_cols));
                new_joins.push(nj);
            }
            _ => {
                let right_cols = table_columns(&j.table, ctx)?;
                star.extend(right_cols.iter().map(|c| (Expr::QualCol(right_alias.clone(), c.clone()), c.clone())));
                scopes.push((right_alias, right_cols));
                new_joins.push(j);
            }
        }
    }
    s.joins = new_joins;
    if let Some(w) = extra_where {
        s.where_clause = Some(and(s.where_clause.take(), w));
    }

    // unqualified references to merged columns
    if !merged.is_empty() {
        let mut f = |e: &Expr| -> Option<Expr> {
            if let Expr::Col(c) = e {
                return merged.iter().find(|(m, _)| m.eq_ignore_ascii_case(c)).map(|(_, v)| v.clone());
            }
            None
        };
        // SELECT-list items keep their visible name
        let projections: Vec<Projection> = s
            .projections
            .iter()
            .map(|p| match p {
                Projection::Expr { expr, alias } => {
                    let alias = alias.clone().or_else(|| if let Expr::Col(c) = expr { Some(c.clone()) } else { None });
                    Projection::Expr { expr: map_expr(expr, &mut f), alias }
                }
                other => other.clone(),
            })
            .collect();
        let mut mapped = map_stmt_exprs(&s, &mut f);
        mapped.projections = projections;
        s = mapped;
    }
    if used_star {
        let mut out = Vec::new();
        for p in std::mem::take(&mut s.projections) {
            match p {
                Projection::Star => {
                    out.extend(star.iter().map(|(e, n)| Projection::Expr { expr: e.clone(), alias: Some(n.clone()) }))
                }
                other => out.push(other),
            }
        }
        s.projections = out;
    }
    Ok(s)
}

// ─── PIVOT / UNPIVOT ──────────────────────────────────────────────────────────

fn pivot_label(e: &Expr) -> String {
    match e {
        Expr::Str(s) => s.clone(),
        Expr::Int(i) => i.to_string(),
        Expr::Float(f) => crate::scalar::fmt_f64(*f),
        Expr::Bool(b) => b.to_string(),
        Expr::Null => "null".to_string(),
        other => format!("{:?}", other),
    }
}

/// `FROM src PIVOT (agg(c) FOR p IN (v1, v2))` = group by every other column, one FILTERed aggregate per value.
fn rewrite_pivot(mut s: SelectStmt, ctx: &KqlContext) -> Result<SelectStmt, KoreError> {
    let p = s.pivot.take().unwrap();
    if !s.joins.is_empty() {
        return Err(err("PIVOT after a join is not supported; pivot a subquery instead"));
    }
    let cols = table_columns(&s.from, ctx)?;
    for needed in [&p.for_col, &p.agg_col] {
        if !cols.iter().any(|c| c.eq_ignore_ascii_case(needed)) {
            return Err(err(format!("PIVOT column '{needed}' not found")));
        }
    }
    let group_cols: Vec<String> = cols
        .iter()
        .filter(|c| !c.eq_ignore_ascii_case(&p.for_col) && !c.eq_ignore_ascii_case(&p.agg_col))
        .cloned()
        .collect();
    let agg_name = match p.agg_func {
        AggFunc::Sum => "SUM",
        AggFunc::Avg => "AVG",
        AggFunc::Count | AggFunc::CountDistinct => "COUNT",
        AggFunc::Min => "MIN",
        AggFunc::Max => "MAX",
        _ => return Err(err("unsupported PIVOT aggregate")),
    };
    let mut inner = SelectStmt::star_from(s.from.clone());
    inner.projections =
        group_cols.iter().map(|c| Projection::Expr { expr: Expr::Col(c.clone()), alias: None }).collect();
    for v in &p.in_values {
        let cond = if matches!(v, Expr::Null) {
            Expr::IsNull(Box::new(Expr::Col(p.for_col.clone())))
        } else {
            Expr::BinOp { op: BinOpKind::Eq, left: Box::new(Expr::Col(p.for_col.clone())), right: Box::new(v.clone()) }
        };
        inner.projections.push(Projection::Expr {
            expr: Expr::AggX {
                name: agg_name.into(),
                args: vec![Expr::Col(p.agg_col.clone())],
                distinct: false,
                filter: Some(Box::new(cond)),
            },
            alias: Some(pivot_label(v)),
        });
    }
    inner.group_by = group_cols;
    let alias = s.from.alias.clone().unwrap_or_else(|| "__pivot".to_string());
    s.from = TableExpr {
        name: alias.clone(),
        alias: Some(alias),
        subquery: Some(Box::new(inner)),
        values: None,
        push_filter: None,
        col_aliases: Vec::new(),
    };
    Ok(s)
}

/// `FROM src UNPIVOT (value FOR key IN (c1, c2))` = UNION ALL of one SELECT per column, NULL values excluded.
fn rewrite_unpivot(mut s: SelectStmt, ctx: &KqlContext) -> Result<SelectStmt, KoreError> {
    let u = s.unpivot.take().unwrap();
    if !s.joins.is_empty() {
        return Err(err("UNPIVOT after a join is not supported; unpivot a subquery instead"));
    }
    let cols = table_columns(&s.from, ctx)?;
    let keep: Vec<String> =
        cols.iter().filter(|c| !u.in_cols.iter().any(|x| x.eq_ignore_ascii_case(c))).cloned().collect();
    let arm = |c: &str| {
        let mut a = SelectStmt::star_from(s.from.clone());
        a.projections = keep.iter().map(|k| Projection::Expr { expr: Expr::Col(k.clone()), alias: None }).collect();
        a.projections.push(Projection::Expr { expr: Expr::Str(c.to_string()), alias: Some(u.key_col.clone()) });
        a.projections.push(Projection::Expr { expr: Expr::Col(c.to_string()), alias: Some(u.value_col.clone()) });
        a.where_clause = Some(Expr::IsNotNull(Box::new(Expr::Col(c.to_string()))));
        a
    };
    let mut head = arm(&u.in_cols[0]);
    head.set_ops = u.in_cols[1..].iter().map(|c| (SetOpKind::UnionAll, arm(c))).collect();
    let alias = s.from.alias.clone().unwrap_or_else(|| "__unpivot".to_string());
    s.from = TableExpr {
        name: alias.clone(),
        alias: Some(alias),
        subquery: Some(Box::new(head)),
        values: None,
        push_filter: None,
        col_aliases: Vec::new(),
    };
    Ok(s)
}

// ─── LATERAL VIEW EXPLODE / EXPLODE in the select list ────────────────────────

/// (positional, outer, inner) of a generator: `__POSEXPLODE(x)` -> (true, false, x)
fn generator_kind(e: &Expr) -> (bool, bool, &Expr) {
    match e {
        Expr::FuncCall { name, args }
            if args.len() == 1
                && matches!(name.as_str(), "__POSEXPLODE" | "__EXPLODE_OUTER" | "__POSEXPLODE_OUTER") =>
        {
            (name.contains("POS"), name.ends_with("OUTER"), &args[0])
        }
        other => (false, false, other),
    }
}

/// `FROM a .. JOIN LATERAL (sub) x ON c` / `FROM a .., LATERAL (sub) x`: the FROM items before the lateral one are
/// evaluated once and given a row id (`__lat_base`); every arm of `sub` reads those rows (its own FROM items become
/// further implicit joins) and passes the row id on, so `sub` can refer to the outer columns; `x` is then joined on
/// the row id (plus `c`). `LIMIT n` inside `sub` keeps n rows per outer row. Not supported: aggregates or `*` in an
/// arm, ORDER BY / LIMIT on a set operation inside the lateral subquery.
fn rewrite_lateral_subquery(mut s: SelectStmt, ctx: &KqlContext) -> Result<(SelectStmt, KqlContext), KoreError> {
    const BASE: &str = "__lat_base";
    const RID: &str = "__lat_rid";
    let k = s.joins.iter().position(|j| j.table.name == LATERAL_NAME).unwrap_or(0);
    let mut base = SelectStmt::star_from(s.from.clone());
    base.joins = s.joins[..k].to_vec();
    let mut block = execute_select(&base, ctx)?;
    if k == 0 {
        // a single FROM item: its columns are read as `alias.col`
        let a = alias_of(&s.from);
        for c in &mut block.columns {
            if !c.name.contains('.') {
                c.name = format!("{a}.{}", c.name);
            }
        }
    }
    block
        .columns
        .push(kore_core::Column::int64(&format!("{BASE}.{RID}"), (0..block.num_rows as i64).map(Some).collect()));
    let mut c2 = ctx.clone();
    c2.register_raw(BASE, block);
    let base_te = TableExpr {
        name: BASE.into(),
        alias: Some(BASE.into()),
        subquery: None,
        values: None,
        push_filter: None,
        col_aliases: Vec::new(),
    };

    let mut rest = s.joins.split_off(k);
    let lj = rest.remove(0);
    let alias = alias_of(&lj.table);
    let mut sub = *lj.table.subquery.clone().ok_or_else(|| err("LATERAL needs a subquery"))?;
    fn arm(a: &mut SelectStmt, base_te: &TableExpr) -> Result<(), KoreError> {
        if !a.group_by.is_empty()
            || !a.group_exprs.is_empty()
            || a.projections.iter().any(|p| match p {
                Projection::Star => true,
                Projection::Expr { expr, .. } => matches!(expr, Expr::Star) || crate::rewrite::contains_agg(expr),
            })
        {
            return Err(err("LATERAL subquery: aggregates, GROUP BY and * are not supported in its SELECT list"));
        }
        let own = std::mem::replace(&mut a.from, base_te.clone());
        if own.name != "__dual__" {
            a.joins.insert(
                0,
                JoinClause {
                    join_type: JoinKind::Implicit,
                    table: own,
                    on: JoinOn { left_col: String::new(), right_col: String::new(), expr: None },
                    push_filter: None,
                    using: Vec::new(),
                    natural: false,
                },
            );
        }
        a.projections
            .insert(0, Projection::Expr { expr: Expr::QualCol(BASE.into(), RID.into()), alias: Some(RID.into()) });
        Ok(())
    }
    if !sub.set_ops.is_empty() && (sub.limit.is_some() || !sub.order_by.is_empty() || sub.offset.is_some()) {
        return Err(err("LATERAL subquery: ORDER BY / LIMIT on a set operation is not supported"));
    }
    arm(&mut sub, &base_te)?;
    for (_, a) in sub.set_ops.iter_mut() {
        arm(a, &base_te)?;
    }
    if sub.set_ops.is_empty() && (sub.limit.is_some() || sub.offset.is_some()) {
        // top-n per outer row
        let (lim, off) = (sub.limit.take(), sub.offset.take().unwrap_or(0));
        let rn = Expr::Window {
            func: WindowFn::RowNumber,
            spec: WindowSpec {
                base: None,
                partition_by: vec![Expr::QualCol(BASE.into(), RID.into())],
                order_by: std::mem::take(&mut sub.order_by),
                frame: None,
            },
        };
        let mut q =
            Expr::BinOp { op: BinOpKind::Gt, left: Box::new(rn.clone()), right: Box::new(Expr::Int(off as i64)) };
        if let Some(l) = lim {
            q = Expr::BinOp {
                op: BinOpKind::And,
                left: Box::new(q),
                right: Box::new(Expr::BinOp {
                    op: BinOpKind::Le,
                    left: Box::new(rn),
                    right: Box::new(Expr::Int((off + l) as i64)),
                }),
            };
        }
        sub.qualify = Some(and(sub.qualify.take(), q));
    }
    let mut col_aliases = lj.table.col_aliases.clone();
    if !col_aliases.is_empty() {
        col_aliases.insert(0, RID.into());
    }
    let table = TableExpr {
        name: alias.clone(),
        alias: Some(alias.clone()),
        subquery: Some(Box::new(sub)),
        values: None,
        push_filter: None,
        col_aliases,
    };
    let join_type = match lj.join_type {
        JoinKind::Inner | JoinKind::Cross | JoinKind::Implicit => JoinKind::Inner,
        JoinKind::Left => JoinKind::Left,
        _ => return Err(err("LATERAL: only [INNER | LEFT | CROSS] JOIN LATERAL and `, LATERAL` are supported")),
    };
    let user_on = match (&lj.on.expr, lj.on.left_col.is_empty()) {
        (Some(e), _) => Some(e.clone()),
        (None, false) => Some(Expr::BinOp {
            op: BinOpKind::Eq,
            left: Box::new(col_expr(&lj.on.left_col)),
            right: Box::new(col_expr(&lj.on.right_col)),
        }),
        (None, true) => None,
    };
    let on = match user_on {
        None | Some(Expr::Bool(true)) => {
            JoinOn { left_col: format!("{BASE}.{RID}"), right_col: format!("{alias}.{RID}"), expr: None }
        }
        Some(e) => JoinOn {
            left_col: String::new(),
            right_col: String::new(),
            expr: Some(and(
                Some(Expr::BinOp {
                    op: BinOpKind::Eq,
                    left: Box::new(Expr::QualCol(BASE.into(), RID.into())),
                    right: Box::new(Expr::QualCol(alias.clone(), RID.into())),
                }),
                e,
            )),
        },
    };
    s.from = base_te;
    s.joins =
        std::iter::once(JoinClause { join_type, table, on, push_filter: None, using: Vec::new(), natural: false })
            .chain(rest)
            .collect();
    Ok((s, c2))
}

fn rewrite_lateral(mut s: SelectStmt, ctx: &KqlContext) -> Result<(SelectStmt, KqlContext), KoreError> {
    use crate::executor::ExprVal as V;
    let mut views = std::mem::take(&mut s.lateral_views);
    // SELECT explode(x) ...  ==  LATERAL VIEW explode(x) __gen AS col
    let mut projections = Vec::new();
    for p in std::mem::take(&mut s.projections) {
        match p {
            Projection::Expr { expr: Expr::Explode(inner), alias } => {
                let n = views.len();
                let talias = format!("__gen{n}");
                // the generator's output columns are only known once the item type is (maps give key and value)
                let calias = alias.clone().unwrap_or_default();
                views.push(LateralView { expr: Expr::Explode(inner), table_alias: talias.clone(), col_alias: calias });
                projections.push(Projection::Expr { expr: Expr::Star, alias: Some(format!("__gen:{talias}")) });
            }
            other => projections.push(other),
        }
    }

    // evaluate FROM + JOINs, then fan every row out over the generated items
    let mut base = SelectStmt::star_from(s.from.clone());
    base.joins = std::mem::take(&mut s.joins);
    let mut block = execute_select(&base, ctx)?;
    let mut generated: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for v in &views {
        let Expr::Explode(gen) = &v.expr else { return Err(err("LATERAL VIEW needs EXPLODE(..)")) };
        // INLINE(array<struct>) / STACK(n, e1, ..) / JSON_TUPLE(json, k1, ..): generators with several output columns
        if let Expr::FuncCall { name: gname, args: gargs } = gen.as_ref() {
            if matches!(gname.as_str(), "__INLINE" | "__INLINE_OUTER" | "__STACK" | "__JSON_TUPLE") {
                let outer = gname == "__INLINE_OUTER";
                let mut rows: Vec<usize> = Vec::new();
                let mut cols: Vec<Vec<V>> = Vec::new();
                let mut def_names: Vec<String> = Vec::new();
                let push_row = |cols: &mut Vec<Vec<V>>, vals: Vec<V>| {
                    while cols.len() < vals.len() {
                        cols.push(Vec::new());
                    }
                    let n = cols.len();
                    for (i, c) in cols.iter_mut().enumerate() {
                        c.push(vals.get(i).cloned().unwrap_or(V::Null));
                    }
                    let _ = n;
                };
                match gname.as_str() {
                    "__STACK" => {
                        let n = match gargs.first() {
                            Some(Expr::Int(n)) if *n >= 1 => *n as usize,
                            _ => return Err(err("stack() needs a constant positive row count as its first argument")),
                        };
                        let k = gargs.len() - 1;
                        let ncols = (k + n - 1) / n;
                        def_names = (0..ncols).map(|i| format!("col{i}")).collect();
                        cols = vec![Vec::new(); ncols];
                        for r in 0..block.num_rows {
                            let vals: Vec<V> =
                                gargs[1..].iter().map(|a| crate::executor::eval_expr(a, &block, r)).collect();
                            for i in 0..n {
                                rows.push(r);
                                for c in 0..ncols {
                                    cols[c].push(vals.get(i * ncols + c).cloned().unwrap_or(V::Null));
                                }
                            }
                        }
                    }
                    "__JSON_TUPLE" => {
                        if gargs.len() < 2 {
                            return Err(err("json_tuple() needs a JSON string and at least one key"));
                        }
                        let nk = gargs.len() - 1;
                        def_names = (0..nk).map(|i| format!("c{i}")).collect();
                        cols = vec![Vec::new(); nk];
                        for r in 0..block.num_rows {
                            let vals: Vec<V> = gargs.iter().map(|a| crate::executor::eval_expr(a, &block, r)).collect();
                            let parsed = match &vals[0] {
                                V::Str(s) => serde_json::from_str::<serde_json::Value>(s).ok(),
                                _ => None,
                            };
                            rows.push(r);
                            for (i, kv) in vals[1..].iter().enumerate() {
                                let out = match (&parsed, kv) {
                                    (Some(serde_json::Value::Object(o)), V::Str(k)) => match o.get(k) {
                                        None | Some(serde_json::Value::Null) => V::Null,
                                        Some(serde_json::Value::String(s)) => V::Str(s.clone()),
                                        Some(other) => V::Str(other.to_string()),
                                    },
                                    _ => V::Null,
                                };
                                cols[i].push(out);
                            }
                        }
                    }
                    _ => {
                        if gargs.len() != 1 {
                            return Err(err("inline() takes one argument"));
                        }
                        for r in 0..block.num_rows {
                            let v0 = crate::executor::eval_expr(&gargs[0], &block, r);
                            let items = if matches!(v0, V::Null) {
                                Vec::new()
                            } else {
                                crate::arrays::decode(&v0).ok_or_else(|| err("inline() needs an array of structs"))?
                            };
                            if items.is_empty() && outer {
                                rows.push(r);
                                for c in cols.iter_mut() {
                                    c.push(V::Null);
                                }
                                if cols.is_empty() {
                                    cols.push(vec![V::Null]);
                                }
                                continue;
                            }
                            for it in items {
                                let fields = crate::structs::decode(&it)
                                    .ok_or_else(|| err("inline() needs an array of structs"))?;
                                if def_names.is_empty() {
                                    def_names = fields.iter().map(|(n, _)| n.clone()).collect();
                                }
                                rows.push(r);
                                push_row(&mut cols, fields.into_iter().map(|(_, x)| x).collect());
                            }
                        }
                        if def_names.is_empty() {
                            def_names = (0..cols.len().max(1)).map(|i| format!("col{}", i + 1)).collect();
                        }
                        // earlier NULL rows of an OUTER inline may have been pushed before the width was known
                        let n = rows.len();
                        for c in cols.iter_mut() {
                            while c.len() < n {
                                c.push(V::Null);
                            }
                        }
                        while cols.len() < def_names.len() {
                            cols.push(vec![V::Null; n]);
                        }
                    }
                }
                let given: Vec<String> =
                    v.col_alias.split(',').filter(|x| !x.is_empty()).map(|x| x.to_string()).collect();
                let names: Vec<String> = (0..cols.len())
                    .map(|i| {
                        given
                            .get(i)
                            .cloned()
                            .unwrap_or_else(|| def_names.get(i).cloned().unwrap_or_else(|| format!("col{i}")))
                    })
                    .collect();
                let mut next = block.select_rows(&rows);
                for (name, vals) in names.iter().zip(cols) {
                    next.columns.push(crate::general::vals_to_column(
                        format!("{}.{}", v.table_alias, name),
                        vals,
                        None,
                    ));
                }
                generated.insert(v.table_alias.clone(), names);
                block = next;
                continue;
            }
        }
        let (pos, outer, arr) = generator_kind(gen);
        let mut is_map = false;
        // row -> items -> columns of the item
        let mut per_row: Vec<Vec<Vec<V>>> = Vec::new();
        for r in 0..block.num_rows {
            let v0 = crate::executor::eval_expr(arr, &block, r);
            let items: Vec<Vec<V>> = if crate::maps::is_map(&v0) {
                is_map = true;
                crate::maps::decode(&v0).unwrap_or_default().into_iter().map(|(k, x)| vec![k, x]).collect()
            } else if matches!(v0, V::Null) {
                Vec::new()
            } else {
                crate::arrays::decode(&v0)
                    .ok_or_else(|| err("EXPLODE needs an array or map argument"))?
                    .into_iter()
                    .map(|x| vec![x])
                    .collect()
            };
            per_row.push(items);
        }
        let ncols = if is_map { 2 } else { 1 } + pos as usize;
        let mut cols: Vec<Vec<V>> = vec![Vec::new(); ncols];
        let mut rows: Vec<usize> = Vec::new();
        for (r, items) in per_row.into_iter().enumerate() {
            if items.is_empty() {
                if outer {
                    rows.push(r);
                    for c in cols.iter_mut() {
                        c.push(V::Null);
                    }
                }
                continue;
            }
            for (i, it) in items.into_iter().enumerate() {
                rows.push(r);
                let mut k = 0;
                if pos {
                    cols[0].push(V::Int(i as i64));
                    k = 1;
                }
                for x in it {
                    cols[k].push(x);
                    k += 1;
                }
            }
        }
        let defaults: Vec<&str> = match (pos, is_map) {
            (false, false) => vec!["col"],
            (true, false) => vec!["pos", "col"],
            (false, true) => vec!["key", "value"],
            (true, true) => vec!["pos", "key", "value"],
        };
        let given: Vec<String> = v.col_alias.split(',').filter(|x| !x.is_empty()).map(|x| x.to_string()).collect();
        let names: Vec<String> =
            (0..ncols).map(|i| given.get(i).cloned().unwrap_or_else(|| defaults[i].to_string())).collect();
        let mut next = block.select_rows(&rows);
        for (name, vals) in names.iter().zip(cols) {
            next.columns.push(crate::general::vals_to_column(format!("{}.{}", v.table_alias, name), vals, None));
        }
        generated.insert(v.table_alias.clone(), names);
        block = next;
    }
    // expand the placeholders of select-list generators
    let mut expanded = Vec::new();
    for p in projections {
        match &p {
            Projection::Expr { expr: Expr::Star, alias: Some(a) } if a.starts_with("__gen:") => {
                let talias = &a["__gen:".len()..];
                for n in generated.get(talias).cloned().unwrap_or_default() {
                    expanded
                        .push(Projection::Expr { expr: Expr::QualCol(talias.to_string(), n.clone()), alias: Some(n) });
                }
            }
            _ => expanded.push(p),
        }
    }
    s.projections = expanded;
    let mut c2 = ctx.clone();
    c2.register_raw("__lateral", block);
    s.from = TableExpr {
        name: "__lateral".into(),
        alias: Some("__lateral".into()),
        subquery: None,
        values: None,
        push_filter: None,
        col_aliases: Vec::new(),
    };
    Ok((s, c2))
}
