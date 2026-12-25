//! Tie checks by execution (docs/TIES_R7.md): an answer that depends on an arbitrary choice between equally good rows
//! is not given. Each reading carries the queries that decide it on the data; nothing here looks at the question.

use kore_core::{ColumnData, DataBlock};
use kore_sql::KqlContext;

/// Start of a refusal because of a tie; not `ask::REFUSAL`, so it is not queued for another source.
pub const TIE: &str = "cannot answer: the data does not decide it";

#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// `sql` = the ordered answer with one row more than `n`, ordering key in the last column.
    Cut { sql: String, n: usize },
    /// `sql` = every row of rank 1 in its group: group columns, then the ordering key.
    OnePerGroup { sql: String },
    /// `sql` lists rows that can be exchanged for each other; it must be empty.
    NoRows { sql: String },
    /// The answer must be the same on the tables in reversed row order.
    AnyOrder,
}

#[derive(Debug, Clone, PartialEq)]
enum Key {
    Null,
    Int(i64),
    Num(f64),
    Text(String),
}

fn key(b: &DataBlock, col: usize, row: usize) -> Key {
    let text = |s: Option<&String>| s.filter(|s| !s.is_empty()).map_or(Key::Null, |s| Key::Text(s.clone()));
    match &b.columns[col].data {
        ColumnData::Int64(v) => v[row].map_or(Key::Null, Key::Int),
        ColumnData::Float64(v) => v[row].filter(|f| !f.is_nan()).map_or(Key::Null, Key::Num),
        ColumnData::Bool(v) => v[row].map_or(Key::Null, |x| Key::Int(i64::from(x))),
        ColumnData::Str(v) => text(v[row].as_ref()),
        ColumnData::StrDict { codes, dict } => text(dict.get(codes[row] as usize)),
    }
}

/// Equal keys; two sums that are equal in exact arithmetic may differ in the last bits. Whole numbers are exact.
fn same_key(a: &Key, b: &Key) -> bool {
    match (a, b) {
        (Key::Num(x), Key::Num(y)) => {
            let whole = |f: f64| f.fract() == 0.0 && f.abs() < 9e15;
            if whole(*x) && whole(*y) { x == y } else { (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0) }
        }
        _ => a == b,
    }
}

fn reversed(tables: &[(String, DataBlock)]) -> KqlContext {
    let mut ctx = KqlContext::new();
    ctx.set_dquote_strings(false);
    for (n, b) in tables {
        let back: Vec<usize> = (0..b.num_rows).rev().collect();
        ctx.register(n, b.select_rows(&back));
    }
    ctx
}

/// `Ok` = `answer` (the result of `sql`) does not depend on an arbitrary choice; `Err` = why it does, or that the check could not run.
pub fn settle(ctx: &KqlContext, tables: &dyn Fn() -> Vec<(String, DataBlock)>, sql: &str, answer: &DataBlock, checks: &[Check]) -> Result<(), String> {
    let run = |s: &str| kore_sql::execute(s, ctx).map_err(|e| format!("{TIE} (the tie check failed: {e})"));
    for c in checks {
        match c {
            Check::Cut { sql, n } => {
                let b = run(sql)?;
                let last = b.columns.len().checked_sub(1).ok_or_else(|| format!("{TIE} (the tie check returned nothing)"))?;
                if (0..b.num_rows.min(*n)).any(|r| key(&b, last, r) == Key::Null) { return Err(format!("{TIE} (a row without a value to rank by)")); }
                if b.num_rows > *n && same_key(&key(&b, last, n - 1), &key(&b, last, *n)) { return Err(format!("{TIE} (tie: place {n} and the next have the same value)")); }
            }
            Check::OnePerGroup { sql } => {
                let b = run(sql)?;
                let last = b.columns.len().checked_sub(1).ok_or_else(|| format!("{TIE} (the tie check returned nothing)"))?;
                let mut seen = std::collections::BTreeSet::new();
                for r in 0..b.num_rows {
                    if key(&b, last, r) == Key::Null { return Err(format!("{TIE} (a group without a date)")); }
                    if !seen.insert(format!("{:?}", (0..last).map(|k| key(&b, k, r)).collect::<Vec<_>>())) { return Err(format!("{TIE} (tie: a group has several rows on the same date)")); }
                }
            }
            Check::NoRows { sql } => {
                if run(sql)?.num_rows > 0 { return Err(format!("{TIE} (tie: several rows match equally well)")); }
            }
            Check::AnyOrder => {
                let b = kore_sql::execute(sql, &reversed(&tables())).map_err(|e| format!("{TIE} (the tie check failed: {e})"))?;
                let rows = crate::kore_query::block_to_rows;
                if !crate::reasoner::rows_equal(&rows(&b), &rows(answer)) { return Err(format!("{TIE} (the result depends on the order of the rows)")); }
            }
        }
    }
    Ok(())
}

/// Run a reading of the reasoner the way `self_ask_data` does: the answer, or why there is none.
pub fn run(ctx: &KqlContext, tables: &dyn Fn() -> Vec<(String, DataBlock)>, o: &crate::reasoner::Out) -> Result<DataBlock, String> {
    let b = kore_sql::execute(&o.sql, ctx).map_err(|e| format!("query failed: {e}"))?;
    settle(ctx, tables, &o.sql, &b, &o.checks)?;
    Ok(b)
}
