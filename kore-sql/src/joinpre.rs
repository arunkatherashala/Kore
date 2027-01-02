//! Filter the first table of an explicit INNER / LEFT join chain before the joins (docs/WORKLOAD_BENCH.md).
//!
//! `FROM fact f LEFT JOIN d1 ON .. LEFT JOIN d2 ON .. WHERE f.day = '2026-06-30'`: the first table is the preserved
//! side of every LEFT JOIN and a side of every INNER JOIN, so a WHERE AND-part that reads only its columns removes
//! exactly the joined rows built from the base rows it rejects. Applying it to the base table first (vectorised, on
//! the borrowed catalog table) and joining only the surviving rows gives the same result; the AND-part stays in WHERE
//! and is applied again to the joined rows (it is true for all of them). Used when the AND-parts keep at most 90 % of
//! the rows; anything the vectorised evaluator does not cover leaves the statement as it was.

use crate::ast::*;
use crate::executor::{needs_col, KqlContext};
use kore_core::{Column, DataBlock};
use std::collections::HashSet;

/// The base table restricted to the rows that pass the WHERE AND-parts reading only its columns, with only the
/// `needed` columns. None = not applicable or not selective enough.
pub(crate) fn prefilter_base(
    stmt: &SelectStmt,
    ctx: &KqlContext,
    base: &DataBlock,
    base_alias: &str,
    needed: &HashSet<String>,
) -> Option<DataBlock> {
    if crate::testing::no_join_prefilter() || stmt.joins.is_empty() || base.num_rows < 4096 {
        return None;
    }
    if !stmt.joins.iter().all(|j| matches!(j.join_type, JoinKind::Inner | JoinKind::Left)) {
        return None;
    }
    if !stmt.lateral_views.is_empty() || stmt.pivot.is_some() || stmt.unpivot.is_some() {
        return None;
    }
    let w = stmt.where_clause.as_ref()?;
    // the column names of every joined table: a bare name the base shares with one of them is ambiguous here
    let mut other: Vec<(String, Option<HashSet<String>>)> = Vec::new();
    for j in &stmt.joins {
        let alias = j.table.alias.clone().unwrap_or_else(|| j.table.name.clone()).to_ascii_lowercase();
        let cols = if j.table.subquery.is_none() && j.table.values.is_none() {
            ctx.get(&j.table.name).map(|b| {
                b.columns.iter().map(|c| c.name.rsplit('.').next().unwrap_or(&c.name).to_ascii_lowercase()).collect()
            })
        } else {
            None
        };
        other.push((alias, cols));
    }
    let base_cols: HashSet<String> =
        base.columns.iter().map(|c| c.name.rsplit('.').next().unwrap_or(&c.name).to_ascii_lowercase()).collect();
    let ba = base_alias.to_ascii_lowercase();
    if other.iter().any(|(a, _)| *a == ba) {
        return None;
    }
    let base_only = |e: &Expr| -> Option<Expr> {
        let mut refs = Vec::new();
        if !crate::rewrite::referenced_cols(e, &mut refs) || refs.is_empty() {
            return None;
        }
        for r in &refs {
            let (q, c) = match r.rsplit_once('.') {
                Some((q, c)) => (Some(q.to_ascii_lowercase()), c.to_ascii_lowercase()),
                None => (None, r.to_ascii_lowercase()),
            };
            if !base_cols.contains(&c) {
                return None;
            }
            match q {
                Some(q) if q == ba => {}
                Some(_) => return None,
                // a bare name must not be a column of any joined table (unknown columns: a subquery = ambiguous)
                None => {
                    if other.iter().any(|(_, cs)| cs.as_ref().map_or(true, |cs| cs.contains(&c))) {
                        return None;
                    }
                }
            }
        }
        let mut ok = true;
        let out = crate::ast_walk::map_expr(e, &mut |x| match x {
            Expr::QualCol(_, c) => Some(Expr::Col(c.clone())),
            Expr::ScalarSubquery(_)
            | Expr::InSubquery { .. }
            | Expr::Exists { .. }
            | Expr::QuantSubquery { .. }
            | Expr::Window { .. }
            | Expr::Agg { .. }
            | Expr::AggX { .. } => {
                ok = false;
                None
            }
            _ => None,
        });
        ok.then(|| crate::executor::fold_date_casts(&out))
    };
    let mut conj = Vec::new();
    crate::rewrite::split_conjuncts(w, &mut conj);
    let mine: Vec<Expr> = conj.iter().filter_map(base_only).collect();
    let pred = crate::rewrite::and_all(mine)?;
    let ix = crate::vecexpr::filter_idx(&pred, base)?;
    if ix.len() * 10 > base.num_rows * 9 {
        return None;
    }
    crate::testing::JOIN_PREFILTER_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let columns: Vec<Column> = base
        .columns
        .iter()
        .filter(|c| {
            let b = c.name.rsplit('.').next().unwrap_or(&c.name);
            needs_col(needed, b) || needs_col(needed, &c.name)
        })
        .map(|c| Column { name: c.name.clone(), data: c.data.take_rows(&ix) })
        .collect();
    Some(DataBlock { columns, num_rows: ix.len() })
}
