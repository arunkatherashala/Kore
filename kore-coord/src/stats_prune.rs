//! Proving that a WHERE clause cannot be TRUE for any row of a chunk, from the
//! chunk's min/max and null-count statistics (docs/ZONE_MAPS.md).
//!
//! The prover answers "may some row match?". It returns `false` only when the
//! statistics prove that no row can make the predicate TRUE; every unknown
//! (missing statistics, unsupported expression, literal of another type) is
//! "may match". The comparison semantics mirror the SQL engine
//! (`kore_sql::scalar::cmp_vals` / `cmp_str` and the vectorised paths):
//!
//! * integers compare exactly; an integer against a float literal compares as
//!   f64;
//! * floats compare as f64; NaN never shows in min/max statistics and one
//!   engine path sorts NaN above every number, so `>` / `>=` on a float
//!   column are never pruned unless the chunk is known to be NaN-free;
//! * text compares byte-wise, except that two date-like strings of different
//!   lengths compare as instants (`(days, secs, nanos)` tuples). A text chunk
//!   therefore carries both its byte range and, when known, an instant range;
//!   a comparison may match if either path may match;
//! * booleans compare false < true;
//! * a comparison with NULL is never TRUE, so an all-NULL chunk matches no
//!   comparison.

use kore_sql::ast::{BinOpKind, Expr};
use kore_sql::datetime as dt;

/// An instant as `cmp_str` compares it: (days since epoch, seconds, nanos).
pub type Inst = (i64, i64, i64);

/// Value range of one column in one chunk (non-NULL values only).
#[derive(Debug, Clone, PartialEq)]
pub enum Domain {
    Int {
        lo: i64,
        hi: i64,
    },
    /// `lo`/`hi` are never NaN. `nan_free`: the chunk is known to hold no NaN.
    Float {
        lo: f64,
        hi: f64,
        nan_free: bool,
    },
    Bool {
        lo: bool,
        hi: bool,
    },
    /// Byte-wise bounds (inclusive) of the decoded text, plus bounds of the
    /// instants of the values that parse as dates/timestamps (`None` = such
    /// values may hold any instant).
    Text {
        lo: Vec<u8>,
        hi: Vec<u8>,
        inst: Option<(Inst, Inst)>,
    },
}

/// Statistics of one column in one chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct ColStats {
    /// `None` = min/max unknown (or all values NULL).
    pub domain: Option<Domain>,
    /// `None` = unknown.
    pub nulls: Option<u64>,
    pub rows: u64,
}

impl ColStats {
    fn all_null(&self) -> bool {
        self.rows == 0 || self.nulls == Some(self.rows)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cmp {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    fn of(op: &BinOpKind) -> Option<Cmp> {
        Some(match op {
            BinOpKind::Eq => Cmp::Eq,
            BinOpKind::Lt => Cmp::Lt,
            BinOpKind::Le => Cmp::Le,
            BinOpKind::Gt => Cmp::Gt,
            BinOpKind::Ge => Cmp::Ge,
            _ => return None,
        })
    }
    /// `lit op col` == `col flip(op) lit`
    fn flip(self) -> Cmp {
        match self {
            Cmp::Eq => Cmp::Eq,
            Cmp::Lt => Cmp::Gt,
            Cmp::Le => Cmp::Ge,
            Cmp::Gt => Cmp::Lt,
            Cmp::Ge => Cmp::Le,
        }
    }
}

/// A literal operand, already in the form the engine compares.
#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
}

/// The literal value of `e`, when it is one the prover understands.
/// `DATE '..'` / `TIMESTAMP '..'` parse to `TO_DATE('..')` / `TO_TIMESTAMP('..')`;
/// they evaluate to the formatted text the engine produces.
pub fn literal(e: &Expr) -> Option<Lit> {
    match e {
        Expr::Int(i) => Some(Lit::Int(*i)),
        Expr::Float(f) if !f.is_nan() => Some(Lit::Float(*f)),
        Expr::Str(s) => Some(Lit::Str(s.clone())),
        Expr::Bool(b) => Some(Lit::Bool(*b)),
        Expr::FuncCall { name, args } if args.len() == 1 => {
            let Expr::Str(s) = &args[0] else { return None };
            let d = dt::parse(s)?;
            if name.eq_ignore_ascii_case("TO_DATE") {
                Some(Lit::Str(dt::fmt_date(d.days)))
            } else if name.eq_ignore_ascii_case("TO_TIMESTAMP") {
                Some(Lit::Str(dt::fmt_ts(d.days, d.secs, d.nanos)))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn col_name(e: &Expr) -> Option<&str> {
    match e {
        Expr::Col(c) | Expr::QualCol(_, c) => Some(c.as_str()),
        _ => None,
    }
}

/// May some value in [lo, hi] satisfy `v op x`?
fn range_may<T: PartialOrd + ?Sized>(lo: &T, hi: &T, op: Cmp, x: &T) -> bool {
    match op {
        Cmp::Eq => lo <= x && x <= hi,
        Cmp::Lt => lo < x,
        Cmp::Le => lo <= x,
        Cmp::Gt => hi > x,
        Cmp::Ge => hi >= x,
    }
}

/// True when `cmp_str` may compare `s` as an instant against some value.
fn date_like(s: &str) -> Option<Inst> {
    if s.len() >= 8 && s.as_bytes()[4] == b'-' {
        dt::parse(s).map(|d| (d.days, d.secs, d.nanos))
    } else {
        None
    }
}

/// May some non-NULL value of `d` satisfy `value op lit`?
pub fn cmp_may(d: &Domain, op: Cmp, lit: &Lit) -> bool {
    match (d, lit) {
        (Domain::Int { lo, hi }, Lit::Int(x)) => range_may(lo, hi, op, x),
        (Domain::Int { lo, hi }, Lit::Float(x)) => range_may(&(*lo as f64), &(*hi as f64), op, x),
        (Domain::Float { lo, hi, nan_free }, Lit::Int(_) | Lit::Float(_)) => {
            if matches!(op, Cmp::Gt | Cmp::Ge) && !nan_free {
                return true;
            }
            let x = match lit {
                Lit::Int(i) => *i as f64,
                Lit::Float(f) => *f,
                _ => unreachable!(),
            };
            range_may(lo, hi, op, &x)
        }
        (Domain::Bool { lo, hi }, Lit::Bool(x)) => range_may(lo, hi, op, x),
        (Domain::Text { lo, hi, inst }, Lit::Str(s)) => {
            if range_may(lo.as_slice(), hi.as_slice(), op, s.as_bytes()) {
                return true;
            }
            match date_like(s) {
                None => false,
                Some(x) => match inst {
                    None => true,
                    Some((a, b)) => range_may(a, b, op, &x),
                },
            }
        }
        _ => true,
    }
}

/// May some row make `e` TRUE? `stats(col)` gives a column's statistics
/// (`None` = unknown).
pub fn may_match(e: &Expr, stats: &dyn Fn(&str) -> Option<ColStats>) -> bool {
    let cmp_col = |c: &str, op: Cmp, lit: &Lit| -> bool {
        let Some(s) = stats(c) else { return true };
        if s.all_null() {
            return false;
        }
        match &s.domain {
            Some(d) => cmp_may(d, op, lit),
            None => true,
        }
    };
    match e {
        Expr::BinOp { op: BinOpKind::And, left, right } => may_match(left, stats) && may_match(right, stats),
        Expr::BinOp { op: BinOpKind::Or, left, right } => may_match(left, stats) || may_match(right, stats),
        Expr::BinOp { op, left, right } => {
            let Some(op) = Cmp::of(op) else { return true };
            if let (Some(c), Some(l)) = (col_name(left), literal(right)) {
                return cmp_col(c, op, &l);
            }
            if let (Some(l), Some(c)) = (literal(left), col_name(right)) {
                return cmp_col(c, op.flip(), &l);
            }
            true
        }
        Expr::Between { expr, low, high, negated: false } => {
            let (Some(c), Some(lo), Some(hi)) = (col_name(expr), literal(low), literal(high)) else { return true };
            cmp_col(c, Cmp::Ge, &lo) && cmp_col(c, Cmp::Le, &hi)
        }
        Expr::In { expr, values, negated: false } if !values.is_empty() => {
            let Some(c) = col_name(expr) else { return true };
            let lits: Option<Vec<Lit>> = values.iter().map(literal).collect();
            match lits {
                Some(l) => l.iter().any(|x| cmp_col(c, Cmp::Eq, x)),
                None => true,
            }
        }
        Expr::IsNull(x) => match col_name(x).and_then(|c| stats(c)) {
            Some(s) => s.rows > 0 && s.nulls != Some(0),
            None => true,
        },
        Expr::IsNotNull(x) => match col_name(x).and_then(|c| stats(c)) {
            Some(s) => !s.all_null(),
            None => true,
        },
        // a bare boolean column / NOT of one
        Expr::Col(_) | Expr::QualCol(..) => {
            let c = col_name(e).unwrap();
            match stats(c) {
                Some(s) if matches!(s.domain, Some(Domain::Bool { .. })) || s.all_null() => {
                    cmp_col(c, Cmp::Eq, &Lit::Bool(true))
                }
                _ => true,
            }
        }
        Expr::Not(x) if col_name(x).is_some() => {
            let c = col_name(x).unwrap();
            match stats(c) {
                Some(s) if matches!(s.domain, Some(Domain::Bool { .. })) || s.all_null() => {
                    cmp_col(c, Cmp::Eq, &Lit::Bool(false))
                }
                _ => true,
            }
        }
        _ => true,
    }
}

/// Instant bounds of the date-like values among the byte strings in [lo, hi].
///
/// Every string in [lo, hi] starts with their common prefix P. A string that
/// `cmp_str` compares as an instant has `-` at byte 4 and parses with
/// `datetime::parse`. When P starts with 4 digits and `-`, its year is P[0..4];
/// with `dddd-dd-` its month is fixed too; with `dddd-dd-dd` followed by a
/// non-digit, its day is fixed. Seconds and nanos are left open (`parse`
/// accepts odd fractions), so the bounds are whole days.
pub fn prefix_instants(lo: &[u8], hi: &[u8]) -> Option<(Inst, Inst)> {
    let n = lo.iter().zip(hi).take_while(|(a, b)| a == b).count();
    let p = &lo[..n];
    let digits = |r: std::ops::Range<usize>| -> Option<i64> {
        let mut v = 0i64;
        for &c in &p[r] {
            if !c.is_ascii_digit() {
                return None;
            }
            v = v * 10 + (c - b'0') as i64;
        }
        Some(v)
    };
    if p.len() < 5 || p[4] != b'-' {
        return None;
    }
    let y = digits(0..4)?;
    let span = |d0: i64, d1: i64| Some(((d0, i64::MIN, i64::MIN), (d1, i64::MAX, i64::MAX)));
    let year = span(dt::days_from_civil(y, 1, 1), dt::days_from_civil(y, 12, 31));
    if p.len() < 8 || p[7] != b'-' {
        return year;
    }
    let Some(m) = digits(5..7).filter(|m| (1..=12).contains(m)) else { return year };
    let month = span(dt::days_from_civil(y, m, 1), dt::days_from_civil(y, m, dt::days_in_month(y, m)));
    if p.len() < 11 || p[10].is_ascii_digit() {
        return month;
    }
    match digits(8..10) {
        Some(d) if dt::valid_ymd(y, m, d) => {
            let x = dt::days_from_civil(y, m, d);
            span(x, x)
        }
        _ => month,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(d: Domain) -> ColStats {
        ColStats { domain: Some(d), nulls: Some(0), rows: 10 }
    }
    fn may(sql_where: &str, s: ColStats) -> bool {
        let q = kore_sql::parse_query(&format!("SELECT * FROM t WHERE {sql_where}")).unwrap();
        let w = q.body.unwrap().where_clause.unwrap();
        may_match(&w, &|c: &str| if c.eq_ignore_ascii_case("x") { Some(s.clone()) } else { None })
    }
    fn text(lo: &str, hi: &str) -> ColStats {
        st(Domain::Text { lo: lo.into(), hi: hi.into(), inst: prefix_instants(lo.as_bytes(), hi.as_bytes()) })
    }

    #[test]
    fn ints_floats_bools() {
        let i = st(Domain::Int { lo: 10, hi: 20 });
        for (w, m) in [
            ("x = 5", false),
            ("x = 10", true),
            ("x > 20", false),
            ("x >= 20", true),
            ("x < 10", false),
            ("x <= 10", true),
            ("25 < x", false),
            ("x BETWEEN 21 AND 30", false),
            ("x BETWEEN 0 AND 10", true),
            ("x IN (1, 2, 30)", false),
            ("x IN (1, 15)", true),
            ("x = 9.5", false),
            ("x > 19.5", true),
            ("x < 3 OR x > 30", false),
            ("x < 3 OR x > 15", true),
            ("x > 3 AND x > 30", false),
            ("x NOT IN (1)", true),
            ("x <> 15", true),
            ("x IS NULL", false),
            ("x IS NOT NULL", true),
            ("x = '5'", true),
            ("x = -3", false),
        ] {
            assert_eq!(may(w, i.clone()), m, "{w}");
        }
        let f = st(Domain::Float { lo: 1.5, hi: 2.5, nan_free: false });
        for (w, m) in [
            ("x = 3", false),
            ("x < 1.5", false),
            ("x <= 1.5", true),
            ("x > 9", true),
            ("x >= 9.0", true),
            ("x IN (0.5, 3.0)", false),
            ("x BETWEEN 3 AND 4", true),
            ("x BETWEEN 0 AND 1", false),
        ] {
            assert_eq!(may(w, f.clone()), m, "{w}");
        }
        let f2 = st(Domain::Float { lo: 1.5, hi: 2.5, nan_free: true });
        assert!(!may("x > 9", f2.clone()));
        assert!(!may("x BETWEEN 3 AND 4", f2));
        let b = st(Domain::Bool { lo: false, hi: false });
        for (w, m) in [("x = TRUE", false), ("x = FALSE", true), ("x", false), ("NOT x", true), ("x = 1", true)] {
            assert_eq!(may(w, b.clone()), m, "{w}");
        }
        let nulls = ColStats { domain: None, nulls: Some(10), rows: 10 };
        for (w, m) in [("x = 1", false), ("x IS NULL", true), ("x IS NOT NULL", false), ("x > 'a'", false)] {
            assert_eq!(may(w, nulls.clone()), m, "{w}");
        }
        let unknown = ColStats { domain: None, nulls: None, rows: 10 };
        for w in ["x = 1", "x IS NULL", "x IS NOT NULL"] {
            assert!(may(w, unknown.clone()), "{w}");
        }
        assert!(may("y = 1", i), "unknown column");
    }

    #[test]
    fn text_bytes_and_instants() {
        let t = text("C000100", "C000199");
        for (w, m) in [
            ("x = 'C000150'", true),
            ("x = 'C000200'", false),
            ("x IN ('C000001', 'C000300')", false),
            ("x IN ('C000001', 'C000150')", true),
            ("x < 'C000100'", false),
            ("x <= 'C000100'", true),
            ("x > 'C000199'", false),
            ("x >= 'C0001995'", false),
            ("x BETWEEN 'C0002' AND 'C0003'", false),
            ("x = 'c000150'", false),
            ("x = 150", true),
        ] {
            assert_eq!(may(w, t.clone()), m, "{w}");
        }
        // plain text dates: one month in the group
        let d = text("2024-01-03", "2024-01-29");
        // "2024-01-1 00:00:00.-5" lies in the byte range and parses to just before Jan 1, so `< '2024-01-01'` keeps it
        for (w, m) in [
            ("x = '2024-02-01'", false),
            ("x >= '2024-02-01'", false),
            ("x < '2024-01-01'", true),
            ("x < '2023-12-31'", false),
            ("x >= '2024-01-15'", true),
            ("x = '2024-01-15 10:00:00'", true),
            ("x > '2024-02-01 00:00:00'", false),
            ("x >= DATE '2024-02-01'", false),
            ("x < TIMESTAMP '2023-12-31 23:59:59'", false),
            ("x BETWEEN '2023-01-01' AND '2023-12-31'", false),
        ] {
            assert_eq!(may(w, d.clone()), m, "{w}");
        }
        // a year-wide group: instants bounded by the year only
        let y = text("2024-01-03", "2024-11-29");
        assert!(!may("x >= '2025-01-01 00:00:00'", y.clone()));
        assert!(may("x >= '2024-12-01 00:00:00'", y), "instants are bounded by the year only");
        // no common date prefix: the instant path is open, so a date-like literal keeps the group
        let o = text("1999-12-31", "2000-01-02");
        assert!(may("x > '2000-05-01 00:00:00'", o.clone()));
        assert!(may("x > '2000-05-01'", o.clone()));
        assert!(!may("x > 'Z'", o), "a literal that is not date-like compares byte-wise only");
    }

    #[test]
    fn prefix_rules() {
        let day = |y, m, d| dt::days_from_civil(y, m, d);
        assert_eq!(
            prefix_instants(b"2024-01-05 00:00", b"2024-01-05 23:59"),
            Some(((day(2024, 1, 5), i64::MIN, i64::MIN), (day(2024, 1, 5), i64::MAX, i64::MAX)))
        );
        // "2024-01-05" vs "2024-01-059" style: a digit after the day leaves the day open (leading zeros parse)
        assert_eq!(prefix_instants(b"2024-01-05", b"2024-01-05x").unwrap().1 .0, day(2024, 1, 31));
        assert_eq!(
            prefix_instants(b"2024-03-01", b"2024-03-31").unwrap(),
            ((day(2024, 3, 1), i64::MIN, i64::MIN), (day(2024, 3, 31), i64::MAX, i64::MAX))
        );
        assert_eq!(prefix_instants(b"2024-03-01", b"2024-04-01").unwrap().1 .0, day(2024, 12, 31));
        assert_eq!(prefix_instants(b"2024-13-01", b"2024-13-09").unwrap().1 .0, day(2024, 12, 31));
        assert_eq!(prefix_instants(b"123 -0:00:00", b"1299"), None);
        assert_eq!(prefix_instants(b"abcd-01", b"abcd-02"), None);
        // the odd strings that parse: every one lands inside its prefix's bounds
        for s in [
            "2024-01-1 00:00:00.-5",
            "2024-01-005",
            "2024-01-05T10:00",
            "2024-01-05 23:59:59.-5",
            "2024-1-5",
            "2024-01-5 1:2",
        ] {
            let d = dt::parse(s).unwrap_or_else(|| panic!("{s}"));
            let (lo, hi) = prefix_instants(s.as_bytes(), s.as_bytes()).unwrap_or_else(|| panic!("{s}"));
            let x = (d.days, d.secs, d.nanos);
            assert!(lo <= x && x <= hi, "{s}");
        }
    }
}
