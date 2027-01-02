//! Searched CASE with constant results, as one column (docs/AGG_SPEED.md).
//!
//! `CASE WHEN c1 THEN 'a' WHEN c2 THEN 'b' ELSE 'c' END` used as a GROUP BY key was evaluated row by row, one
//! `Value` (and one String) per row. Here every condition is evaluated column-at-a-time (`vecexpr::filter_mask`,
//! TRUE vs not TRUE, which is exactly what WHEN tests), and each row takes the result of its first TRUE branch.
//! Text results become a dictionary column (one code per row), integer / double results a typed column.
//! Anything else (an operand CASE, non-constant results, mixed result types) returns None.

use kore_core::{ColumnData, DataBlock, DICT_NULL};

use crate::ast::Expr;

/// The CASE as a column, or None when not covered.
pub(crate) fn case_column(e: &Expr, block: &DataBlock) -> Option<ColumnData> {
    if crate::testing::no_case_col() {
        return None;
    }
    let Expr::Case { operand: None, branches, else_val } = e else { return None };
    if branches.is_empty() {
        return None;
    }
    #[derive(PartialEq, Clone, Copy)]
    enum T {
        S,
        I,
        F,
    }
    let kind = |x: &Expr| -> Option<Option<T>> {
        match x {
            Expr::Str(_) => Some(Some(T::S)),
            Expr::Int(_) => Some(Some(T::I)),
            Expr::Float(_) => Some(Some(T::F)),
            Expr::Null => Some(None),
            _ => None,
        }
    };
    let mut ty: Option<T> = None;
    let results: Vec<&Expr> = branches.iter().map(|(_, v)| v.as_ref()).chain(else_val.as_deref()).collect();
    for r in &results {
        if let Some(t) = kind(r)? {
            if ty.map_or(false, |u| u != t) {
                return None;
            }
            ty = Some(t);
        }
    }
    let ty = ty?;
    if !branches.iter().all(|(c, _)| plain_cond(c, block)) {
        return None;
    }
    let n = block.num_rows;
    // branch of every row: the first TRUE condition, else the ELSE branch (index = branches.len())
    let nb = branches.len();
    let mut pick: Vec<u32> = vec![nb as u32; n];
    for (b, (cond, _)) in branches.iter().enumerate().rev() {
        let m = crate::vecexpr::filter_mask(cond, block)?;
        if m.len() != n {
            return None;
        }
        for (p, t) in pick.iter_mut().zip(m) {
            if t {
                *p = b as u32;
            }
        }
    }
    crate::testing::CASE_COL_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let result_of = |b: usize| -> &Expr {
        if b < nb {
            &branches[b].1
        } else {
            else_val.as_deref().unwrap_or(&Expr::Null)
        }
    };
    Some(match ty {
        T::S => {
            // dictionary of the distinct literals (first-branch order); code per branch
            let mut dict: Vec<String> = Vec::new();
            let code: Vec<u32> = (0..=nb)
                .map(|b| match result_of(b) {
                    Expr::Str(s) => match dict.iter().position(|d| d == s) {
                        Some(p) => p as u32,
                        None => {
                            dict.push(s.clone());
                            (dict.len() - 1) as u32
                        }
                    },
                    _ => DICT_NULL,
                })
                .collect();
            ColumnData::StrDict { codes: pick.iter().map(|&b| code[b as usize]).collect(), dict }
        }
        T::I => {
            let val: Vec<Option<i64>> = (0..=nb)
                .map(|b| match result_of(b) {
                    Expr::Int(i) => Some(*i),
                    _ => None,
                })
                .collect();
            ColumnData::Int64(pick.iter().map(|&b| val[b as usize]).collect())
        }
        T::F => {
            let val: Vec<Option<f64>> = (0..=nb)
                .map(|b| match result_of(b) {
                    Expr::Float(f) => Some(*f),
                    _ => None,
                })
                .collect();
            ColumnData::Float64(pick.iter().map(|&b| val[b as usize]).collect())
        }
    })
}

/// Conditions whose column-at-a-time value is known to match the row evaluator's WHEN test: AND / OR / NOT, IS [NOT]
/// NULL, comparisons, IN, BETWEEN and LIKE of a column with text / integer / boolean literals, over columns that are
/// not DOUBLE. DOUBLE columns are left to the row evaluator.
fn plain_cond(e: &Expr, block: &DataBlock) -> bool {
    use crate::ast::BinOpKind as B;
    let col_ok = |x: &Expr| -> bool {
        let name = match x {
            Expr::Col(c) => c.clone(),
            Expr::QualCol(t, c) => format!("{t}.{c}"),
            _ => return false,
        };
        match crate::executor::find_col(block, &name) {
            Some(c) => {
                !matches!(c.data, ColumnData::Float64(_))
                    && block.columns.iter().filter(|k| k.name == name).count() == 1
            }
            None => false,
        }
    };
    let lit = |x: &Expr| matches!(x, Expr::Str(_) | Expr::Int(_) | Expr::Bool(_) | Expr::Null);
    match e {
        Expr::BinOp { op: B::And | B::Or, left, right } => plain_cond(left, block) && plain_cond(right, block),
        Expr::Not(x) => plain_cond(x, block),
        Expr::IsNull(x) | Expr::IsNotNull(x) => col_ok(x),
        Expr::BinOp { op: B::Eq | B::Ne | B::Lt | B::Le | B::Gt | B::Ge, left, right } => {
            (col_ok(left) && lit(right)) || (lit(left) && col_ok(right))
        }
        Expr::In { expr, values, .. } => col_ok(expr) && values.iter().all(lit),
        Expr::Between { expr, low, high, .. } => col_ok(expr) && lit(low) && lit(high),
        Expr::Like { expr, pattern, .. } => col_ok(expr) && matches!(pattern.as_ref(), Expr::Str(_)),
        Expr::Col(_) | Expr::QualCol(..) => {
            col_ok(e)
                && matches!(
                    crate::executor::find_col(
                        block,
                        &match e {
                            Expr::Col(c) => c.clone(),
                            Expr::QualCol(t, c) => format!("{t}.{c}"),
                            _ => unreachable!(),
                        }
                    )
                    .map(|c| &c.data),
                    Some(ColumnData::Bool(_))
                )
        }
        _ => false,
    }
}
