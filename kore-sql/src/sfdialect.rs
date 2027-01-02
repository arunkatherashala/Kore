//! Warehouse (Snowflake style) SQL support for SF_COVERAGE (docs/SF_COVERAGE.md).
//!
//! Two parts:
//! * syntax that was a parse error before and is always accepted (off: `testing::set_no_sf_syntax`):
//!   `IFF`, `ZEROIFNULL`, `NULLIFZERO`, `TRY_TO_*`, `TO_NUMBER`, `SEQ4()`, CTEs inside parentheses, LATERAL subqueries;
//! * the Snowflake *dialect*, opt-in per session (`KqlContext::set_sf_dialect(true)` / `SET dialect = 'snowflake'`),
//!   for the places where Snowflake and Spark (KORE's default) give different answers to the same text. It is an
//!   AST rewrite applied after parsing (`apply`), so the evaluator itself stays dialect-free.

use std::collections::HashMap;

use kore_core::KoreError;

use crate::ast::*;
use crate::ast_walk::map_expr;

/// `TableExpr::name` of a `LATERAL (subquery)` FROM item (desugar.rs turns it into a join on the outer row id).
pub(crate) const LATERAL_NAME: &str = "__LATERAL__";
/// Column of `TABLE(GENERATOR(..))` that `SEQ1/2/4/8()` read.
pub(crate) const SEQ_COL: &str = "__seq";

fn err(m: impl Into<String>) -> KoreError {
    KoreError::InvalidArgument(m.into())
}

// ─── generic deep rewrite ─────────────────────────────────────────────────────────────────────────────────────────

/// A post-order expression rewrite (children first) applied to every expression of a statement, subqueries included.
pub(crate) trait Visit {
    fn expr(&mut self, _e: &Expr) -> Option<Expr> {
        None
    }
    fn order(&mut self, _o: &mut OrderByItem) {}
    fn table(&mut self, _t: &mut TableExpr) {}
}

pub(crate) fn deep_expr(e: &Expr, v: &mut dyn Visit) -> Expr {
    let root = e as *const Expr;
    let rebuilt = map_expr(e, &mut |x| if std::ptr::eq(x, root) { None } else { Some(deep_expr(x, v)) });
    let rebuilt = match rebuilt {
        Expr::ScalarSubquery(b) => {
            let mut s = *b;
            deep_stmt(&mut s, v);
            Expr::ScalarSubquery(Box::new(s))
        }
        Expr::Exists { subquery, negated } => {
            let mut s = *subquery;
            deep_stmt(&mut s, v);
            Expr::Exists { subquery: Box::new(s), negated }
        }
        Expr::InSubquery { expr, subquery, negated } => {
            let mut s = *subquery;
            deep_stmt(&mut s, v);
            Expr::InSubquery { expr, subquery: Box::new(s), negated }
        }
        Expr::QuantSubquery { expr, op, all, subquery } => {
            let mut s = *subquery;
            deep_stmt(&mut s, v);
            Expr::QuantSubquery { expr, op, all, subquery: Box::new(s) }
        }
        Expr::Window { func, mut spec } => {
            for o in &mut spec.order_by {
                v.order(o);
            }
            Expr::Window { func, spec }
        }
        other => other,
    };
    v.expr(&rebuilt).unwrap_or(rebuilt)
}

fn deep_table(t: &mut TableExpr, v: &mut dyn Visit) {
    v.table(t);
    if let Some(s) = &mut t.subquery {
        deep_stmt(s, v);
    }
    if let Some(f) = &t.push_filter {
        t.push_filter = Some(Box::new(deep_expr(f, v)));
    }
}

pub(crate) fn deep_stmt(s: &mut SelectStmt, v: &mut dyn Visit) {
    deep_table(&mut s.from, v);
    for j in &mut s.joins {
        deep_table(&mut j.table, v);
        if let Some(e) = &j.on.expr {
            j.on.expr = Some(deep_expr(e, v));
        }
    }
    for (_, arm) in &mut s.set_ops {
        deep_stmt(arm, v);
    }
    for p in &mut s.projections {
        if let Projection::Expr { expr, .. } = p {
            *expr = deep_expr(expr, v);
        }
    }
    for e in [&mut s.where_clause, &mut s.having, &mut s.qualify].into_iter() {
        if let Some(x) = e.as_ref() {
            *e = Some(deep_expr(x, v));
        }
    }
    for g in &mut s.group_exprs {
        *g = deep_expr(g, v);
    }
    for o in &mut s.order_by {
        o.expr = deep_expr(&o.expr, v);
        v.order(o);
    }
    for (_, w) in &mut s.windows {
        for p in &mut w.partition_by {
            *p = deep_expr(p, v);
        }
        for o in &mut w.order_by {
            o.expr = deep_expr(&o.expr, v);
            v.order(o);
        }
    }
}

pub(crate) fn deep_query(q: &mut Query, v: &mut dyn Visit) {
    for c in &mut q.ctes {
        deep_stmt(&mut c.body, v);
    }
    if let Some(b) = &mut q.body {
        deep_stmt(b, v);
    }
    for (_, arm) in &mut q.set_ops {
        deep_stmt(arm, v);
    }
    for o in &mut q.order_by {
        o.expr = deep_expr(&o.expr, v);
        v.order(o);
    }
}

// ─── CTE renaming (parenthesised WITH) ────────────────────────────────────────────────────────────────────────────

struct Rename<'a>(&'a HashMap<String, String>);

impl Visit for Rename<'_> {
    fn table(&mut self, t: &mut TableExpr) {
        if t.subquery.is_some() || t.values.is_some() {
            return;
        }
        if let Some(new) = self.0.get(&t.name.to_ascii_lowercase()) {
            if t.alias.is_none() {
                t.alias = Some(t.name.clone());
            }
            t.name = new.clone();
        }
    }
}

/// Point every FROM / JOIN reference to a table named in `map` (lower-case keys) at its new name, in `s` and all of
/// its subqueries; the old name stays the alias, so `a.col` keeps working.
pub(crate) fn rename_tables(s: &mut SelectStmt, map: &HashMap<String, String>) {
    if map.is_empty() {
        return;
    }
    deep_stmt(s, &mut Rename(map));
}

// ─── function desugaring (always on) ──────────────────────────────────────────────────────────────────────────────

fn int_arg(e: &Expr, what: &str) -> Result<i64, KoreError> {
    match e {
        Expr::Int(n) => Ok(*n),
        _ => Err(err(format!("{what} must be an integer literal"))),
    }
}

/// `Some(expr)` for the warehouse functions that are spelled with other functions of the engine.
pub(crate) fn desugar_call(up: &str, args: &mut Vec<Expr>) -> Result<Option<Expr>, KoreError> {
    let n = args.len();
    Ok(Some(match (up, n) {
        ("IFF", 3) => {
            let (c, a, b) = (args.remove(0), args.remove(0), args.remove(0));
            Expr::Case { operand: None, branches: vec![(Box::new(c), Box::new(a))], else_val: Some(Box::new(b)) }
        }
        ("ZEROIFNULL", 1) => Expr::FuncCall { name: "COALESCE".into(), args: vec![args.remove(0), Expr::Int(0)] },
        ("NULLIFZERO", 1) => Expr::FuncCall { name: "NULLIF".into(), args: vec![args.remove(0), Expr::Int(0)] },
        ("SEQ1" | "SEQ2" | "SEQ4" | "SEQ8", 0 | 1) => Expr::Col(SEQ_COL.into()),
        ("TRY_TO_TIMESTAMP" | "TRY_TO_TIMESTAMP_NTZ", 1) => {
            Expr::FuncCall { name: "TRY_CAST".into(), args: vec![args.remove(0), Expr::Col("TIMESTAMP".into())] }
        }
        ("TRY_TO_DATE", 1) => {
            Expr::FuncCall { name: "TRY_CAST".into(), args: vec![args.remove(0), Expr::Col("DATE".into())] }
        }
        ("TRY_TO_NUMBER" | "TRY_TO_DECIMAL" | "TRY_TO_NUMERIC" | "TO_NUMBER" | "TO_DECIMAL" | "TO_NUMERIC", 1..=3) => {
            if matches!(args.get(1), Some(Expr::Str(_))) {
                return Err(err(format!("{up}: a format argument is not supported")));
            }
            let p = match args.get(1) {
                Some(e) => int_arg(e, "precision")?,
                None => 38,
            };
            let s = match args.get(2) {
                Some(e) => int_arg(e, "scale")?,
                None => 0,
            };
            let name = if up.starts_with("TRY_") { "__SF_TRY_TO_NUMBER" } else { "__SF_TO_NUMBER" };
            Expr::FuncCall { name: name.into(), args: vec![args.remove(0), Expr::Int(p), Expr::Int(s)] }
        }
        _ => return Ok(None),
    }))
}

// ─── the Snowflake dialect ────────────────────────────────────────────────────────────────────────────────────────

/// `M/D/YYYY` (also zero padded) as `YYYY-MM-DD`, when it is a valid date.
fn mdy_to_iso(s: &str) -> Option<String> {
    let mut it = s.split('/');
    let (m, d, y) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() || m.is_empty() || m.len() > 2 || d.is_empty() || d.len() > 2 || y.len() != 4 {
        return None;
    }
    if !(m.bytes().chain(d.bytes()).chain(y.bytes()).all(|b| b.is_ascii_digit())) {
        return None;
    }
    let (m, d, y): (i64, i64, i64) = (m.parse().ok()?, d.parse().ok()?, y.parse().ok()?);
    if !crate::datetime::valid_ymd(y, m, d) {
        return None;
    }
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

fn mdy(e: &Expr) -> Expr {
    match e {
        Expr::Str(s) => mdy_to_iso(s).map(Expr::Str).unwrap_or_else(|| e.clone()),
        _ => e.clone(),
    }
}

fn bmdy(e: &Expr) -> Box<Expr> {
    Box::new(mdy(e))
}

fn is_int_type(t: &str) -> bool {
    matches!(
        t.to_ascii_uppercase().as_str(),
        "INT" | "INTEGER" | "SMALLINT" | "SHORT" | "TINYINT" | "BYTE" | "BIGINT" | "LONG"
    )
}

struct Sf;

impl Visit for Sf {
    // Snowflake sorts NULL as the largest value: last for ASC, first for DESC (Spark: first for ASC)
    fn order(&mut self, o: &mut OrderByItem) {
        if o.nulls_first.is_none() {
            o.nulls_first = Some(o.desc);
        }
    }

    fn expr(&mut self, e: &Expr) -> Option<Expr> {
        use BinOpKind::*;
        Some(match e {
            // '1/1/1900' compared with / standing in for a date is that date (dates are ISO text in KORE)
            Expr::BinOp { op: op @ (Eq | Ne | Lt | Le | Gt | Ge), left, right } => {
                Expr::BinOp { op: op.clone(), left: bmdy(left), right: bmdy(right) }
            }
            Expr::Between { expr, low, high, negated } => {
                Expr::Between { expr: bmdy(expr), low: bmdy(low), high: bmdy(high), negated: *negated }
            }
            Expr::In { expr, values, negated } => {
                Expr::In { expr: bmdy(expr), values: values.iter().map(mdy).collect(), negated: *negated }
            }
            Expr::Case { operand, branches, else_val } => Expr::Case {
                operand: operand.clone(),
                branches: branches.iter().map(|(c, v)| (c.clone(), bmdy(v))).collect(),
                else_val: else_val.as_ref().map(|x| bmdy(x)),
            },
            Expr::FuncCall { name, args } => {
                let n = args.len();
                match (name.as_str(), n) {
                    ("COALESCE" | "NVL" | "IFNULL" | "NVL2" | "GREATEST" | "LEAST", _) => {
                        Expr::FuncCall { name: name.clone(), args: args.iter().map(mdy).collect() }
                    }
                    // 0 = Sunday .. 6 = Saturday (Spark: 1 .. 7)
                    ("DAYOFWEEK", 1) => Expr::FuncCall { name: "__SF_DAYOFWEEK".into(), args: args.clone() },
                    // a DATE stays a DATE
                    ("DATE_TRUNC", 2) => Expr::FuncCall { name: "__SF_DATE_TRUNC".into(), args: args.clone() },
                    // the pattern must match the whole string; optional parameters 'i', 'c', 's', 'm'
                    ("REGEXP_LIKE" | "RLIKE" | "REGEXP", 2 | 3) => {
                        Expr::FuncCall { name: "__SF_REGEXP_LIKE".into(), args: args.clone() }
                    }
                    // Snowflake format elements (YYYY, MM, DD, HH24, MI, SS, MON, DY, ...)
                    ("TO_CHAR" | "TO_VARCHAR", 2) => Expr::FuncCall { name: "__SF_TO_CHAR".into(), args: args.clone() },
                    // LTRIM(s, chars) (Spark: LTRIM(chars, s))
                    ("LTRIM", 2) => Expr::FuncCall { name: "__TRIM_LEADING".into(), args: args.clone() },
                    ("RTRIM", 2) => Expr::FuncCall { name: "__TRIM_TRAILING".into(), args: args.clone() },
                    // conversion to an integer rounds half away from zero (Spark truncates)
                    ("CAST" | "TRY_CAST", _) if matches!(args.get(1), Some(Expr::Col(t)) if is_int_type(t)) => {
                        let mut a = args.clone();
                        a[0] = Expr::FuncCall { name: "__SF_ROUND_INT".into(), args: vec![a[0].clone()] };
                        Expr::FuncCall { name: name.clone(), args: a }
                    }
                    _ => return None,
                }
            }
            _ => return None,
        })
    }
}

/// Rewrite a parsed statement to Snowflake semantics (see the module comment and docs/SF_COVERAGE.md).
pub(crate) fn apply(q: &mut Query) {
    deep_query(q, &mut Sf);
}

// ─── scalar functions used by the rewrites ────────────────────────────────────────────────────────────────────────

use crate::executor::ExprVal as V;

/// Snowflake TO_CHAR(date, fmt) format elements.
fn sf_format(d: &crate::datetime::Dt, fmt: &str) -> String {
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const MONTH: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DY: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let (y, m, day) = d.ymd();
    let (h, mi, s) = (d.secs / 3600, (d.secs / 60) % 60, d.secs % 60);
    let u = fmt.to_ascii_uppercase();
    let (ub, fb) = (u.as_bytes(), fmt.as_bytes());
    let mut out = String::new();
    let mut i = 0;
    let at = |i: usize, t: &str| ub[i..].starts_with(t.as_bytes());
    while i < ub.len() {
        if fb[i] == b'"' {
            let end = fmt[i + 1..].find('"').map(|p| i + 1 + p).unwrap_or(fmt.len());
            out.push_str(&fmt[i + 1..end]);
            i = end + 1;
            continue;
        }
        let (tok, len) = if at(i, "YYYY") {
            (format!("{y:04}"), 4)
        } else if at(i, "YY") {
            (format!("{:02}", y.rem_euclid(100)), 2)
        } else if at(i, "MMMM") {
            (MONTH[(m - 1) as usize].to_string(), 4)
        } else if at(i, "MON") {
            (MON[(m - 1) as usize].to_string(), 3)
        } else if at(i, "MM") {
            (format!("{m:02}"), 2)
        } else if at(i, "MI") {
            (format!("{mi:02}"), 2)
        } else if at(i, "DD") {
            (format!("{day:02}"), 2)
        } else if at(i, "DY") {
            (DY[(d.weekday() + 1).rem_euclid(7) as usize].to_string(), 2)
        } else if at(i, "HH24") {
            (format!("{h:02}"), 4)
        } else if at(i, "HH12") {
            (format!("{:02}", if h % 12 == 0 { 12 } else { h % 12 }), 4)
        } else if at(i, "HH") {
            (format!("{:02}", if h % 12 == 0 { 12 } else { h % 12 }), 2)
        } else if at(i, "SS") {
            (format!("{s:02}"), 2)
        } else if at(i, "FF") {
            let digits = ub.get(i + 2).filter(|c| c.is_ascii_digit()).map(|c| (c - b'0') as usize);
            let f = format!("{:09}", d.nanos);
            (f[..digits.unwrap_or(9).min(9)].to_string(), if digits.is_some() { 3 } else { 2 })
        } else if at(i, "AM") || at(i, "PM") {
            ((if h < 12 { "AM" } else { "PM" }).to_string(), 2)
        } else {
            let c = fmt[i..].chars().next().unwrap();
            (c.to_string(), c.len_utf8())
        };
        out.push_str(&tok);
        i += len;
    }
    out
}

fn round_away(x: f64) -> f64 {
    if x < 0.0 {
        -((-x).round())
    } else {
        x.round()
    }
}

/// Number text in Snowflake's accepted form: optional sign, digits, optional fraction, optional exponent.
fn parse_number(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || !t.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    if !t.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E')) {
        return None;
    }
    t.parse::<f64>().ok()
}

/// TO_NUMBER / TRY_TO_NUMBER(x, precision, scale): rounded half away from zero to `scale`; NULL (TRY_) or an error
/// when the text is not a number or the value needs more than `precision` digits.
fn to_number(v: &V, p: i64, s: i64, try_: bool) -> V {
    let x = match v {
        V::Null => return V::Null,
        V::Int(i) => Some(*i as f64),
        V::Float(f) => Some(*f),
        V::Bool(_) => None,
        V::Str(t) => parse_number(t),
    };
    let fail = |what: String| {
        if !try_ {
            crate::scalar::set_error(what);
        }
        V::Null
    };
    let Some(x) = x.filter(|x| x.is_finite()) else {
        return fail(format!("Numeric value '{}' is not recognized", crate::scalar::to_str(v).unwrap_or_default()));
    };
    let f = 10f64.powi(s.clamp(0, 37) as i32);
    let r = round_away(x * f) / f;
    if r.abs() >= 10f64.powi((p - s).clamp(0, 38) as i32) {
        return fail(format!("Value {x} does not fit NUMBER({p},{s})"));
    }
    if s == 0 {
        V::Int(r as i64)
    } else {
        V::Float(r)
    }
}

/// Functions of this module; None = not one of them.
pub(crate) fn call(name: &str, a: &[V]) -> Option<V> {
    let arg = |i: usize| a.get(i).cloned().unwrap_or(V::Null);
    let int = |i: usize, d: i64| match a.get(i) {
        Some(V::Int(n)) => *n,
        _ => d,
    };
    Some(match name {
        "__SF_DAYOFWEEK" => match crate::scalar::to_dt(&arg(0)) {
            Some(d) => V::Int((d.weekday() + 1).rem_euclid(7)),
            None => V::Null,
        },
        "__SF_DATE_TRUNC" => {
            let (Some(u), Some(d)) = (crate::scalar::to_str(&arg(0)), crate::scalar::to_dt(&arg(1))) else {
                return Some(V::Null);
            };
            let Some(u) = crate::datetime::norm_unit(&u) else { return Some(V::Null) };
            match crate::datetime::trunc(&d, u) {
                Some(t) if !d.has_time => V::Str(crate::datetime::fmt_date(t.days)),
                Some(t) => V::Str(crate::datetime::fmt_ts(t.days, t.secs, t.nanos)),
                None => V::Null,
            }
        }
        "__SF_REGEXP_LIKE" => {
            let (Some(s), Some(p)) = (crate::scalar::to_str(&arg(0)), crate::scalar::to_str(&arg(1))) else {
                return Some(V::Null);
            };
            let mut flags = String::new();
            if let Some(V::Str(ps)) = a.get(2) {
                for c in ps.chars() {
                    match c {
                        'i' => {
                            if !flags.contains('i') {
                                flags.push('i')
                            }
                        }
                        'c' => flags = flags.replace('i', ""),
                        's' => flags.push('s'),
                        'm' => flags.push('m'),
                        'e' => {}
                        _ => {
                            crate::scalar::set_error(format!("REGEXP_LIKE: unknown parameter '{c}'"));
                            return Some(V::Null);
                        }
                    }
                }
            }
            let full = if flags.is_empty() { format!("^(?:{p})$") } else { format!("(?{flags})^(?:{p})$") };
            match regex::Regex::new(&full) {
                Ok(re) => V::Bool(re.is_match(&s)),
                Err(e) => {
                    crate::scalar::set_error(format!("unsupported regular expression '{p}': {e}"));
                    V::Null
                }
            }
        }
        "__SF_TO_CHAR" => {
            let v = arg(0);
            if matches!(v, V::Null) {
                return Some(V::Null);
            }
            match (&v, crate::scalar::to_str(&arg(1))) {
                (V::Str(_), Some(f)) => match crate::scalar::to_dt(&v) {
                    Some(d) => V::Str(sf_format(&d, &f)),
                    None => v.clone(),
                },
                _ => return crate::scalar::call("TO_CHAR", a),
            }
        }
        "__SF_ROUND_INT" => match arg(0) {
            V::Float(f) if f.is_finite() => V::Float(round_away(f)),
            V::Str(s) => match parse_number(&s) {
                Some(x) if x.is_finite() && x.abs() < 9.2e18 => V::Int(round_away(x) as i64),
                _ => V::Str(s),
            },
            other => other,
        },
        "__SF_TRY_TO_NUMBER" => to_number(&arg(0), int(1, 38), int(2, 0), true),
        "__SF_TO_NUMBER" => to_number(&arg(0), int(1, 38), int(2, 0), false),
        _ => return None,
    })
}

pub(crate) fn is_known(name: &str) -> bool {
    matches!(
        name,
        "__SF_DAYOFWEEK"
            | "__SF_DATE_TRUNC"
            | "__SF_REGEXP_LIKE"
            | "__SF_TO_CHAR"
            | "__SF_ROUND_INT"
            | "__SF_TRY_TO_NUMBER"
            | "__SF_TO_NUMBER"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mdy_literals() {
        assert_eq!(mdy_to_iso("1/1/1900").as_deref(), Some("1900-01-01"));
        assert_eq!(mdy_to_iso("12/31/2099").as_deref(), Some("2099-12-31"));
        assert_eq!(mdy_to_iso("02/30/2024"), None);
        assert_eq!(mdy_to_iso("1/1/19"), None);
        assert_eq!(mdy_to_iso("a/b/cdef"), None);
    }
    #[test]
    fn numbers() {
        assert!(matches!(to_number(&V::Str("12.5".into()), 38, 0, true), V::Int(13)));
        assert!(matches!(to_number(&V::Str("-4.25".into()), 38, 0, true), V::Int(-4)));
        assert!(matches!(to_number(&V::Str("abc".into()), 38, 0, true), V::Null));
        assert!(matches!(to_number(&V::Str("123456".into()), 5, 2, true), V::Null));
    }
}
