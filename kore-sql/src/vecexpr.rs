//! Column-at-a-time evaluation of filters and numeric expressions.
//!
//! The row interpreter (`executor::eval_expr`) allocates a `String` for every string cell it touches and
//! dispatches on the expression tree for every row. These routines walk the tree once per chunk of rows and
//! loop over the raw column data, with SQL three-valued logic for predicates. Chunks of `CHUNK` rows are
//! evaluated in parallel and keep their temporaries cache-sized. They return `None` for anything they do
//! not cover, and the caller falls back to the row interpreter.

use crate::ast::*;
use kore_core::{ColumnData, DataBlock};
use rayon::prelude::*;

const FALSE: u8 = 0;
const TRUE: u8 = 1;
const NULL: u8 = 2;

/// Result per row of a dictionary column window: `f` runs at most once per distinct code met in the window.
/// (A dictionary can be larger than the window since codes are u32, so a full per-entry table would cost more
/// than the rows themselves; see docs/TEXT_STORAGE.md.)
fn dict_map(codes: &[u32], dict: &[String], f: impl Fn(&str) -> u8) -> Vec<u8> {
    const UNSET: u8 = u8::MAX;
    let mut memo = vec![UNSET; dict.len()];
    codes
        .iter()
        .map(|&c| {
            if c == u32::MAX {
                return NULL;
            }
            match memo.get_mut(c as usize) {
                None => NULL,
                Some(m) => {
                    if *m == UNSET {
                        *m = f(&dict[c as usize]);
                    }
                    *m
                }
            }
        })
        .collect()
}
const CHUNK: usize = 65_536;

fn find_col<'a>(block: &'a DataBlock, name: &str) -> Option<&'a ColumnData> {
    block
        .columns
        .iter()
        .find(|c| {
            c.name == name || {
                let (cn, nm) = (c.name.len(), name.len());
                cn > nm && c.name.as_bytes()[cn - nm - 1] == b'.' && &c.name[cn - nm..] == name
            }
        })
        .or_else(|| crate::executor::ci_find_col(block, name))
        .map(|c| &c.data)
}

fn col_of<'a>(e: &Expr, block: &'a DataBlock) -> Option<&'a ColumnData> {
    match e {
        Expr::Col(c) => find_col(block, c),
        Expr::QualCol(t, c) => find_col(block, &format!("{t}.{c}")),
        _ => None,
    }
}

/// Rows `lo..hi` of the block; operands are slices of that window, indexed from 0.
#[derive(Clone, Copy)]
struct Win {
    lo: usize,
    hi: usize,
}

impl Win {
    fn len(self) -> usize {
        self.hi - self.lo
    }
}

/// A numeric or string operand, borrowing column data where possible.
enum Val<'a> {
    I(&'a [Option<i64>]),
    F(&'a [Option<f64>]),
    Num(f64),
    /// integer literal (kept exact: BIGINT keys above 2^53 do not survive a trip through f64)
    NumI(i64),
    Owned(Vec<Option<f64>>),
    S(&'a [Option<String>]),
    D(&'a [u32], &'a [String]),
    Text(&'a str),
    /// SUBSTR(text operand, literal start, literal length) as a borrowed slice (no per-row String)
    Sub(Box<Val<'a>>, usize, Option<usize>),
}

impl Val<'_> {
    #[inline]
    fn num(&self, i: usize) -> Option<f64> {
        match self {
            Val::I(v) => v[i].map(|x| x as f64),
            Val::F(v) => v[i],
            Val::Num(c) => Some(*c),
            Val::NumI(c) => Some(*c as f64),
            Val::Owned(v) => v[i],
            _ => None,
        }
    }
    #[inline]
    fn text(&self, i: usize) -> Option<&str> {
        match self {
            Val::S(v) => v[i].as_deref(),
            Val::D(codes, dict) => {
                if codes[i] == u32::MAX {
                    None
                } else {
                    dict.get(codes[i] as usize).map(|s| s.as_str())
                }
            }
            Val::Text(t) => Some(t),
            Val::Sub(inner, start, len) => inner.text(i).map(|s| sub_slice(s, *start, *len)),
            _ => None,
        }
    }
    fn is_num(&self) -> bool {
        matches!(self, Val::I(_) | Val::F(_) | Val::Num(_) | Val::NumI(_) | Val::Owned(_))
    }
    /// exact integer value of an integer column / literal
    #[inline]
    fn int(&self, i: usize) -> Option<i64> {
        match self {
            Val::I(v) => v[i],
            Val::NumI(c) => Some(*c),
            _ => None,
        }
    }
    fn is_int(&self) -> bool {
        matches!(self, Val::I(_) | Val::NumI(_))
    }
    fn is_text(&self) -> bool {
        matches!(self, Val::S(_) | Val::D(..) | Val::Text(_) | Val::Sub(..))
    }
}

/// Characters `start..start+len` of `s` (0-based start) as a slice.
#[inline]
pub(crate) fn sub_slice(s: &str, start: usize, len: Option<usize>) -> &str {
    let b = s.as_bytes();
    // ASCII prefix: byte offsets are character offsets
    let probe = match len {
        Some(l) => (start + l).min(b.len()),
        None => b.len(),
    };
    if b[..probe].is_ascii() {
        let lo = start.min(b.len());
        let hi = match len {
            Some(l) => (start + l).min(b.len()),
            None => b.len(),
        };
        return &s[lo..hi.max(lo)];
    }
    let mut it = s.char_indices();
    let lo = match it.nth(start) {
        Some((i, _)) => i,
        None => return "",
    };
    match len {
        None => &s[lo..],
        Some(0) => "",
        Some(l) => {
            let mut hi = s.len();
            let mut taken = 1;
            for (i, _) in s[lo..].char_indices().skip(1) {
                if taken == l {
                    hi = lo + i;
                    break;
                }
                taken += 1;
            }
            &s[lo..hi]
        }
    }
}

// ---- ISO-date accelerator (dateaccel.rs): comparisons of well-formed date columns run on i32 ----

/// A date column (or a fixed prefix of it) encoded as integers; `div` 1 = whole date, 100 = `dddd-dd`, 10000 = `dddd`.
struct DCol {
    arr: std::sync::Arc<Vec<i32>>,
    div: i32,
}

fn date_col(e: &Expr, block: &DataBlock) -> Option<DCol> {
    match e {
        Expr::Col(_) | Expr::QualCol(..) => {
            let cd = col_of(e, block)?;
            crate::dateaccel::lookup(block, cd).map(|arr| DCol { arr, div: 1 })
        }
        Expr::FuncCall { name, args }
            if (name.eq_ignore_ascii_case("SUBSTR") || name.eq_ignore_ascii_case("SUBSTRING"))
                && (args.len() == 2 || args.len() == 3) =>
        {
            if !matches!(args[1], Expr::Int(1)) || !matches!(args[0], Expr::Col(_) | Expr::QualCol(..)) {
                return None;
            }
            let div = match args.get(2) {
                None => 1,
                Some(Expr::Int(4)) => 10000,
                Some(Expr::Int(7)) => 100,
                Some(Expr::Int(l)) if *l >= 10 => 1,
                _ => return None,
            };
            let cd = col_of(&args[0], block)?;
            crate::dateaccel::lookup(block, cd).map(|arr| DCol { arr, div })
        }
        _ => None,
    }
}

fn date_lit(e: &Expr, div: i32) -> Option<i32> {
    if let Expr::Str(s) = e {
        crate::dateaccel::literal(s, div)
    } else {
        None
    }
}

#[inline(always)]
fn days_run(a: &[i32], f: impl Fn(i32) -> bool) -> Vec<u8> {
    use crate::dateaccel::NULL_DAY;
    a.iter().map(|&x| if x == NULL_DAY { NULL } else { f(x) as u8 }).collect()
}

fn flip(op: &BinOpKind) -> BinOpKind {
    match op {
        BinOpKind::Lt => BinOpKind::Gt,
        BinOpKind::Le => BinOpKind::Ge,
        BinOpKind::Gt => BinOpKind::Lt,
        BinOpKind::Ge => BinOpKind::Le,
        BinOpKind::Eq => BinOpKind::Eq,
        _ => BinOpKind::Ne,
    }
}

/// `col op literal` on the encoded values. The view `x / div` is compared with literal `c` by turning it into
/// a range test on x: [c*div, (c+1)*div).
fn days_vs_const(op: &BinOpKind, a: &[i32], div: i32, c: i32) -> Option<Vec<u8>> {
    let (l, h) = (c * div, (c + 1) * div);
    Some(match op {
        BinOpKind::Lt => days_run(a, |x| x < l),
        BinOpKind::Le => days_run(a, |x| x < h),
        BinOpKind::Gt => days_run(a, |x| x >= h),
        BinOpKind::Ge => days_run(a, |x| x >= l),
        BinOpKind::Eq => days_run(a, |x| (x.wrapping_sub(l) as u32) < div as u32),
        BinOpKind::Ne => days_run(a, |x| (x.wrapping_sub(l) as u32) >= div as u32),
        _ => return None,
    })
}

/// Comparison of two date-like operands via the accelerator; None = not applicable (use the string path).
fn date_cmp(op: &BinOpKind, left: &Expr, right: &Expr, block: &DataBlock, w: Win) -> Option<Vec<u8>> {
    use crate::dateaccel::NULL_DAY;
    if !matches!(op, BinOpKind::Eq | BinOpKind::Ne | BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge) {
        return None;
    }
    match (left, right) {
        (_, Expr::Str(_)) => {
            let l = date_col(left, block)?;
            let c = date_lit(right, l.div)?;
            days_vs_const(op, &l.arr[w.lo..w.hi], l.div, c)
        }
        (Expr::Str(_), _) => {
            let r = date_col(right, block)?;
            let c = date_lit(left, r.div)?;
            days_vs_const(&flip(op), &r.arr[w.lo..w.hi], r.div, c)
        }
        _ => {
            let (l, r) = (date_col(left, block)?, date_col(right, block)?);
            if l.div != r.div {
                return None;
            }
            let (a, b) = (&l.arr[w.lo..w.hi], &r.arr[w.lo..w.hi]);
            let d = l.div;
            Some(
                a.iter()
                    .zip(b)
                    .map(|(&x, &y)| {
                        if x == NULL_DAY || y == NULL_DAY {
                            return NULL;
                        }
                        let (x, y) = (x / d, y / d);
                        (match op {
                            BinOpKind::Eq => x == y,
                            BinOpKind::Ne => x != y,
                            BinOpKind::Lt => x < y,
                            BinOpKind::Le => x <= y,
                            BinOpKind::Gt => x > y,
                            _ => x >= y,
                        }) as u8
                    })
                    .collect(),
            )
        }
    }
}

/// `col IN ('date', ...)` on the encoded values (every list element must be a well-formed literal).
fn date_in(expr: &Expr, values: &[Expr], block: &DataBlock, w: Win) -> Option<Vec<u8>> {
    let l = date_col(expr, block)?;
    let set: Vec<i32> = values.iter().map(|v| date_lit(v, l.div)).collect::<Option<_>>()?;
    let a = &l.arr[w.lo..w.hi];
    let d = l.div;
    Some(if set.len() <= 8 {
        days_run(a, |x| {
            let q = x / d;
            set.iter().any(|&s| s == q)
        })
    } else {
        let hs: std::collections::HashSet<i32> = set.into_iter().collect();
        days_run(a, |x| hs.contains(&(x / d)))
    })
}

fn operand<'a>(e: &'a Expr, block: &'a DataBlock, w: Win, c: &Cache) -> Option<Val<'a>> {
    match e {
        Expr::Int(i) => Some(Val::NumI(*i)),
        Expr::Float(f) => Some(Val::Num(*f)),
        Expr::Str(s) => Some(Val::Text(s.as_str())),
        Expr::Col(_) | Expr::QualCol(..) => match col_of(e, block)? {
            ColumnData::Int64(v) => Some(Val::I(&v[w.lo..w.hi])),
            ColumnData::Float64(v) => Some(Val::F(&v[w.lo..w.hi])),
            ColumnData::Str(v) => Some(Val::S(&v[w.lo..w.hi])),
            ColumnData::StrDict { codes, dict } => Some(Val::D(&codes[w.lo..w.hi], dict)),
            ColumnData::Bool(_) => None,
        },
        Expr::FuncCall { name, args }
            if (name.eq_ignore_ascii_case("SUBSTR") || name.eq_ignore_ascii_case("SUBSTRING"))
                && (args.len() == 2 || args.len() == 3) =>
        {
            let inner = operand(&args[0], block, w, c)?;
            if !matches!(inner, Val::S(_) | Val::D(..)) {
                return None;
            }
            let Expr::Int(start) = &args[1] else { return None };
            if *start < 1 {
                return None;
            }
            let len = match args.get(2) {
                None => None,
                Some(Expr::Int(l)) => Some((*l).max(0) as usize),
                _ => return None,
            };
            Some(Val::Sub(Box::new(inner), (*start - 1) as usize, len))
        }
        Expr::BinOp {
            op: BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div | BinOpKind::Mod, ..
        }
        | Expr::Case { .. } => num_win(e, block, w, c).map(Val::Owned),
        _ => None,
    }
}

fn cmp_ok(op: &BinOpKind, a: f64, b: f64) -> bool {
    use crate::scalar::{f64_eq, f64_le, f64_lt};
    match op {
        BinOpKind::Eq => f64_eq(a, b),
        BinOpKind::Ne => !f64_eq(a, b),
        BinOpKind::Lt => f64_lt(a, b),
        BinOpKind::Le => f64_le(a, b),
        BinOpKind::Gt => f64_lt(b, a),
        BinOpKind::Ge => f64_le(b, a),
        _ => false,
    }
}

fn cmp_text(op: &BinOpKind, a: &str, b: &str) -> bool {
    use std::cmp::Ordering::*;
    // decimal-shaped text compares as numbers, as in the row evaluator (`scalar::cmp_vals`)
    if let Some(o) = crate::scalar::cmp_decimal_text(a, b) {
        return match op {
            BinOpKind::Eq => o == Equal,
            BinOpKind::Ne => o != Equal,
            BinOpKind::Lt => o == Less,
            BinOpKind::Le => o != Greater,
            BinOpKind::Gt => o == Greater,
            BinOpKind::Ge => o != Less,
            _ => false,
        };
    }
    if a.len() != b.len() {
        // DATE vs TIMESTAMP text: compared as instants (see scalar::cmp_str)
        let o = crate::scalar::cmp_str(a, b);
        return match op {
            BinOpKind::Eq => o == Equal,
            BinOpKind::Ne => o != Equal,
            BinOpKind::Lt => o == Less,
            BinOpKind::Le => o != Greater,
            BinOpKind::Gt => o == Greater,
            BinOpKind::Ge => o != Less,
            _ => false,
        };
    }
    match op {
        BinOpKind::Eq => a == b,
        BinOpKind::Ne => a != b,
        BinOpKind::Lt => a < b,
        BinOpKind::Le => a <= b,
        BinOpKind::Gt => a > b,
        BinOpKind::Ge => a >= b,
        _ => false,
    }
}

/// `cmp_text(op, a, t)` for every row of `v`, with the date / timestamp literal `t` parsed once instead of once per
/// row (`scalar::cmp_str` compares texts of different lengths that both parse as instants; otherwise bytes).
fn cmp_text_lit(op: &BinOpKind, v: &[Option<String>], t: &str) -> Vec<u8> {
    use std::cmp::Ordering::*;
    let tb = t.as_bytes();
    let lit = if tb.len() >= 8 && tb[4] == b'-' { crate::datetime::parse(t) } else { None };
    let ord = |a: &str| -> std::cmp::Ordering {
        if let Some(o) = crate::scalar::cmp_decimal_text(a, t) {
            return o;
        }
        let ab = a.as_bytes();
        if ab.len() != tb.len() && ab.len() >= 8 && ab[4] == b'-' {
            if let (Some(y), Some(x)) = (lit.as_ref(), crate::datetime::parse(a)) {
                return (x.days, x.secs, x.nanos).cmp(&(y.days, y.secs, y.nanos));
            }
        }
        ab.cmp(tb)
    };
    #[inline(always)]
    fn run(
        v: &[Option<String>],
        f: impl Fn(std::cmp::Ordering) -> bool,
        ord: &dyn Fn(&str) -> std::cmp::Ordering,
    ) -> Vec<u8> {
        v.iter()
            .map(|x| match x {
                Some(a) => f(ord(a.as_str())) as u8,
                None => NULL,
            })
            .collect()
    }
    match op {
        BinOpKind::Eq => run(v, |o| o == Equal, &ord),
        BinOpKind::Ne => run(v, |o| o != Equal, &ord),
        BinOpKind::Lt => run(v, |o| o == Less, &ord),
        BinOpKind::Le => run(v, |o| o != Greater, &ord),
        BinOpKind::Gt => run(v, |o| o == Greater, &ord),
        _ => run(v, |o| o != Less, &ord),
    }
}

fn cmp_int(op: &BinOpKind, a: i64, b: i64) -> bool {
    match op {
        BinOpKind::Eq => a == b,
        BinOpKind::Ne => a != b,
        BinOpKind::Lt => a < b,
        BinOpKind::Le => a <= b,
        BinOpKind::Gt => a > b,
        BinOpKind::Ge => a >= b,
        _ => false,
    }
}

/// One tight loop per comparison operator (the operator is matched once, outside the loop).
fn cmp_loop<T: Copy>(
    op: &BinOpKind,
    v: &[Option<T>],
    lt: impl Fn(T) -> bool + Copy,
    le: impl Fn(T) -> bool + Copy,
    gt: impl Fn(T) -> bool + Copy,
    ge: impl Fn(T) -> bool + Copy,
    eq: impl Fn(T) -> bool + Copy,
    ne: impl Fn(T) -> bool + Copy,
) -> Option<Vec<u8>> {
    #[inline(always)]
    fn run<T: Copy>(v: &[Option<T>], f: impl Fn(T) -> bool) -> Vec<u8> {
        v.iter()
            .map(|x| match x {
                Some(a) => f(*a) as u8,
                None => NULL,
            })
            .collect()
    }
    Some(match op {
        BinOpKind::Lt => run(v, lt),
        BinOpKind::Le => run(v, le),
        BinOpKind::Gt => run(v, gt),
        BinOpKind::Ge => run(v, ge),
        BinOpKind::Eq => run(v, eq),
        BinOpKind::Ne => run(v, ne),
        _ => return None,
    })
}

/// Column-versus-constant comparisons without per-element operand dispatch; None = use the general loop.
fn compare_const(op: &BinOpKind, l: &Val, r: &Val) -> Option<Vec<u8>> {
    match (l, r) {
        (Val::F(_) | Val::Owned(_), Val::Num(_) | Val::NumI(_)) => {
            let v: &[Option<f64>] = match l {
                Val::F(v) => v,
                Val::Owned(v) => v,
                _ => unreachable!(),
            };
            let c = match r {
                Val::Num(c) => *c,
                Val::NumI(c) => *c as f64,
                _ => unreachable!(),
            };
            // NaN is above every number; whether the constant is NaN is decided once, outside the loops
            if c.is_nan() {
                cmp_loop(
                    op,
                    v,
                    |a: f64| !a.is_nan(),
                    |_| true,
                    |_| false,
                    |a: f64| a.is_nan(),
                    |a: f64| a.is_nan(),
                    |a: f64| !a.is_nan(),
                )
            } else {
                // `!(a <= c)` is `a > c` or `a` is NaN
                #[allow(clippy::neg_cmp_op_on_partial_ord)]
                cmp_loop(op, v, |a| a < c, |a| a <= c, |a| !(a <= c), |a| !(a < c), |a| a == c, |a| a != c)
            }
        }
        (Val::I(v), Val::NumI(c)) => {
            let c = *c;
            cmp_loop(op, v, |a| a < c, |a| a <= c, |a| a > c, |a| a >= c, |a| a == c, |a| a != c)
        }
        (Val::I(v), Val::Num(c)) => {
            let c = *c;
            Some(match op {
                BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge | BinOpKind::Eq | BinOpKind::Ne => v
                    .iter()
                    .map(|x| match x {
                        Some(a) => cmp_ok(op, *a as f64, c) as u8,
                        None => NULL,
                    })
                    .collect(),
                _ => return None,
            })
        }
        (Val::S(v), Val::Text(t)) => {
            let t: &str = t;
            if !crate::testing::no_fast_ts()
                && matches!(
                    op,
                    BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge | BinOpKind::Eq | BinOpKind::Ne
                )
            {
                return Some(cmp_text_lit(op, v, t));
            }
            let run = |f: &dyn Fn(&str) -> bool| -> Vec<u8> {
                v.iter()
                    .map(|x| match x {
                        Some(a) => f(a.as_str()) as u8,
                        None => NULL,
                    })
                    .collect()
            };
            Some(match op {
                BinOpKind::Lt => v
                    .iter()
                    .map(|x| match x {
                        Some(a) => cmp_text(op, a.as_str(), t) as u8,
                        None => NULL,
                    })
                    .collect(),
                BinOpKind::Le => v
                    .iter()
                    .map(|x| match x {
                        Some(a) => cmp_text(op, a.as_str(), t) as u8,
                        None => NULL,
                    })
                    .collect(),
                BinOpKind::Gt => v
                    .iter()
                    .map(|x| match x {
                        Some(a) => cmp_text(op, a.as_str(), t) as u8,
                        None => NULL,
                    })
                    .collect(),
                BinOpKind::Ge => v
                    .iter()
                    .map(|x| match x {
                        Some(a) => cmp_text(op, a.as_str(), t) as u8,
                        None => NULL,
                    })
                    .collect(),
                BinOpKind::Eq => v
                    .iter()
                    .map(|x| match x {
                        Some(a) => cmp_text(op, a.as_str(), t) as u8,
                        None => NULL,
                    })
                    .collect(),
                BinOpKind::Ne => run(&|a| cmp_text(op, a, t)),
                _ => return None,
            })
        }
        (Val::D(codes, dict), Val::Text(t)) => {
            // decide once per distinct code of the window
            if !matches!(
                op,
                BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge | BinOpKind::Eq | BinOpKind::Ne
            ) {
                return None;
            }
            Some(dict_map(codes, dict, |s| cmp_text(op, s, t) as u8))
        }
        _ => None,
    }
}

fn compare(op: &BinOpKind, l: &Val, r: &Val, n: usize) -> Option<Vec<u8>> {
    if let Some(v) = compare_const(op, l, r) {
        return Some(v);
    }
    if l.is_int() && r.is_int() {
        return Some(
            (0..n)
                .map(|i| match (l.int(i), r.int(i)) {
                    (Some(a), Some(b)) => {
                        if cmp_int(op, a, b) {
                            TRUE
                        } else {
                            FALSE
                        }
                    }
                    _ => NULL,
                })
                .collect(),
        );
    }
    if l.is_num() && r.is_num() {
        Some(
            (0..n)
                .map(|i| match (l.num(i), r.num(i)) {
                    (Some(a), Some(b)) => {
                        if cmp_ok(op, a, b) {
                            TRUE
                        } else {
                            FALSE
                        }
                    }
                    _ => NULL,
                })
                .collect(),
        )
    } else if l.is_text() && r.is_text() {
        Some(
            (0..n)
                .map(|i| match (l.text(i), r.text(i)) {
                    (Some(a), Some(b)) => {
                        if cmp_text(op, a, b) {
                            TRUE
                        } else {
                            FALSE
                        }
                    }
                    _ => NULL,
                })
                .collect(),
        )
    } else {
        None
    }
}

type FxSet<T> = std::collections::HashSet<T, std::hash::BuildHasherDefault<crate::executor::FxHasher>>;

/// Per-call cache of IN-list hash sets, keyed by the address of the list inside the predicate being evaluated
/// (valid for the duration of one top-level call), so each set is built once instead of once per chunk.
#[derive(Default)]
struct Cache {
    ints: std::sync::Mutex<std::collections::HashMap<usize, std::sync::Arc<FxSet<i64>>>>,
    nums: std::sync::Mutex<std::collections::HashMap<usize, std::sync::Arc<FxSet<u64>>>>,
    /// dictionary column vs text literal: the truth value of every dictionary entry, decided once per call
    /// (key: dictionary address and length, operator, literal)
    dict_cmp: std::sync::Mutex<std::collections::HashMap<(usize, usize, u8, String), std::sync::Arc<Vec<u8>>>>,
}

/// LIKE pattern made only of literal text and `%` (no `_`, no escapes): matched with substring search
/// instead of the byte-at-a-time wildcard matcher.
struct LikePlan {
    segs: Vec<String>,
    anchored_start: bool,
    anchored_end: bool,
}

impl LikePlan {
    fn new(p: &str) -> Option<LikePlan> {
        if p.is_empty() || p.contains('_') || p.contains('\\') {
            return None;
        }
        Some(LikePlan {
            segs: p.split('%').filter(|s| !s.is_empty()).map(str::to_string).collect(),
            anchored_start: !p.starts_with('%'),
            anchored_end: !p.ends_with('%'),
        })
    }
    fn matches(&self, s: &str) -> bool {
        let n = self.segs.len();
        if n == 0 {
            return true;
        } // only '%'
        let mut rest = s;
        let mut first = 0;
        let mut last = n;
        if self.anchored_start {
            let Some(r) = rest.strip_prefix(self.segs[0].as_str()) else { return false };
            rest = r;
            first = 1;
        }
        if self.anchored_end {
            if n == 1 && self.anchored_start {
                return rest.is_empty();
            }
            let Some(r) = rest.strip_suffix(self.segs[n - 1].as_str()) else { return false };
            rest = r;
            last = n - 1;
        }
        for seg in &self.segs[first..last] {
            match rest.find(seg.as_str()) {
                Some(pos) => rest = &rest[pos + seg.len()..],
                None => return false,
            }
        }
        true
    }
}

/// A literal as the row evaluator sees it (None for anything that is not a plain literal).
fn lit_val(e: &Expr) -> Option<crate::executor::ExprVal> {
    use crate::executor::ExprVal as V;
    Some(match e {
        Expr::Int(i) => V::Int(*i),
        Expr::Float(f) => V::Float(*f),
        Expr::Str(s) => V::Str(s.clone()),
        Expr::Bool(b) => V::Bool(*b),
        Expr::Null => V::Null,
        _ => return None,
    })
}

fn not(v: Vec<u8>) -> Vec<u8> {
    v.into_iter()
        .map(|x| match x {
            TRUE => FALSE,
            FALSE => TRUE,
            o => o,
        })
        .collect()
}

fn and3(l: &[u8], r: &[u8]) -> Vec<u8> {
    l.iter()
        .zip(r)
        .map(|(&a, &b)| {
            if a == FALSE || b == FALSE {
                FALSE
            } else if a == TRUE && b == TRUE {
                TRUE
            } else {
                NULL
            }
        })
        .collect()
}

/// Three-valued truth value of `e` for the rows in `w`, or None if the expression is not covered.
fn tri<'a>(e: &'a Expr, block: &'a DataBlock, w: Win, c: &Cache) -> Option<Vec<u8>> {
    let n = w.len();
    match e {
        Expr::Bool(b) => Some(vec![if *b { TRUE } else { FALSE }; n]),
        // a boolean column used as a condition (`WHERE flag`, `CASE WHEN flag ..`)
        Expr::Col(_) | Expr::QualCol(..) => match col_of(e, block)? {
            ColumnData::Bool(v) => Some(
                v[w.lo..w.hi]
                    .iter()
                    .map(|x| match x {
                        Some(true) => TRUE,
                        Some(false) => FALSE,
                        None => NULL,
                    })
                    .collect(),
            ),
            _ => None,
        },
        Expr::Not(x) => Some(not(tri(x, block, w, c)?)),
        Expr::BinOp { op: BinOpKind::And, left, right } => {
            Some(and3(&tri(left, block, w, c)?, &tri(right, block, w, c)?))
        }
        Expr::BinOp { op: BinOpKind::Or, left, right } => {
            let (l, r) = (tri(left, block, w, c)?, tri(right, block, w, c)?);
            Some(
                l.iter()
                    .zip(&r)
                    .map(|(&a, &b)| {
                        if a == TRUE || b == TRUE {
                            TRUE
                        } else if a == FALSE && b == FALSE {
                            FALSE
                        } else {
                            NULL
                        }
                    })
                    .collect(),
            )
        }
        Expr::BinOp {
            op: op @ (BinOpKind::Eq | BinOpKind::Ne | BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge),
            left,
            right,
        } => {
            if let Some(v) = date_cmp(op, left, right, block, w) {
                return Some(v);
            }
            let (l, r) = (operand(left, block, w, c)?, operand(right, block, w, c)?);
            if let (Val::D(codes, dict), Val::Text(t)) = (&l, &r) {
                if !crate::testing::no_fused_case() {
                    let opk = match op {
                        BinOpKind::Eq => 0u8,
                        BinOpKind::Ne => 1,
                        BinOpKind::Lt => 2,
                        BinOpKind::Le => 3,
                        BinOpKind::Gt => 4,
                        _ => 5,
                    };
                    let key = (dict.as_ptr() as usize, dict.len(), opk, t.to_string());
                    let table = {
                        let mut g = c.dict_cmp.lock().unwrap();
                        g.entry(key)
                            .or_insert_with(|| {
                                std::sync::Arc::new(dict.iter().map(|s| cmp_text(op, s, t) as u8).collect())
                            })
                            .clone()
                    };
                    return Some(
                        codes
                            .iter()
                            .map(|&k| if k == u32::MAX { NULL } else { table.get(k as usize).copied().unwrap_or(NULL) })
                            .collect(),
                    );
                }
            }
            compare(op, &l, &r, n)
        }
        Expr::Between { expr, low, high, negated } => {
            if let (Some(ge), Some(le)) =
                (date_cmp(&BinOpKind::Ge, expr, low, block, w), date_cmp(&BinOpKind::Le, expr, high, block, w))
            {
                let both = and3(&ge, &le);
                return Some(if *negated { not(both) } else { both });
            }
            let (v, lo, hi) = (operand(expr, block, w, c)?, operand(low, block, w, c)?, operand(high, block, w, c)?);
            let ge = compare(&BinOpKind::Ge, &v, &lo, n)?;
            let le = compare(&BinOpKind::Le, &v, &hi, n)?;
            let both = and3(&ge, &le);
            Some(if *negated { not(both) } else { both })
        }
        Expr::In { expr, values, negated } => {
            if let Some(out) = date_in(expr, values, block, w) {
                return Some(if *negated { not(out) } else { out });
            }
            let v = operand(expr, block, w, c)?;
            // x IN () is FALSE even for a NULL x, so x NOT IN () is TRUE
            if values.is_empty() {
                return Some(vec![if *negated { TRUE } else { FALSE }; n]);
            }
            let key_id = values.as_ptr() as usize;
            let int_set: Option<std::sync::Arc<FxSet<i64>>> = if v.is_int() {
                let cached = c.ints.lock().unwrap().get(&key_id).cloned();
                match cached {
                    Some(h) => Some(h),
                    None => values
                        .iter()
                        .map(|x| if let Expr::Int(i) = x { Some(*i) } else { None })
                        .collect::<Option<FxSet<i64>>>()
                        .map(|h| {
                            let h = std::sync::Arc::new(h);
                            c.ints.lock().unwrap().insert(key_id, h.clone());
                            h
                        }),
                }
            } else {
                None
            };
            let out: Vec<u8> = if let Some(hs) = int_set {
                (0..n)
                    .map(|i| match v.int(i) {
                        None => NULL,
                        Some(a) => {
                            if hs.contains(&a) {
                                TRUE
                            } else {
                                FALSE
                            }
                        }
                    })
                    .collect()
            } else if v.is_num() {
                let key = |f: f64| {
                    if f == 0.0 {
                        0
                    } else if f.is_nan() {
                        f64::NAN.to_bits()
                    } else {
                        f.to_bits()
                    }
                };
                let cached = c.nums.lock().unwrap().get(&key_id).cloned();
                let big: Option<std::sync::Arc<FxSet<u64>>> = match cached {
                    Some(h) => Some(h),
                    None if values.len() > 8 => {
                        let mut hs = FxSet::<u64>::with_capacity_and_hasher(values.len(), Default::default());
                        for x in values {
                            match x {
                                Expr::Int(i) => {
                                    hs.insert(key(*i as f64));
                                }
                                Expr::Float(f) => {
                                    hs.insert(key(*f));
                                }
                                _ => return None,
                            }
                        }
                        let h = std::sync::Arc::new(hs);
                        c.nums.lock().unwrap().insert(key_id, h.clone());
                        Some(h)
                    }
                    None => None,
                };
                let mut set = Vec::new();
                if big.is_none() {
                    for x in values {
                        match x {
                            Expr::Int(i) => set.push(*i as f64),
                            Expr::Float(f) => set.push(*f),
                            _ => return None,
                        }
                    }
                }
                if let Some(hs) = big {
                    // long lists (decorrelated IN subqueries): exact-value hash set instead of a linear scan
                    (0..n)
                        .map(|i| match v.num(i) {
                            None => NULL,
                            Some(a) => {
                                if hs.contains(&key(a)) {
                                    TRUE
                                } else {
                                    FALSE
                                }
                            }
                        })
                        .collect()
                } else {
                    (0..n)
                        .map(|i| match v.num(i) {
                            None => NULL,
                            Some(a) => {
                                if set.iter().any(|b| crate::scalar::f64_eq(a, *b)) {
                                    TRUE
                                } else {
                                    FALSE
                                }
                            }
                        })
                        .collect()
                }
            } else if v.is_text() && !values.iter().all(|x| matches!(x, Expr::Str(_))) {
                // text against a list with numbers / NULL / booleans (`code IN (10, 20)`): the row evaluator's
                // answer depends only on the text, so it is computed once per distinct value with the same
                // comparison (`scalar::eq_vals`, three-valued like `eval_expr`'s IN)
                let lits: Vec<crate::executor::ExprVal> = values.iter().map(lit_val).collect::<Option<_>>()?;
                let decide = |s: &str| -> u8 {
                    let lv = crate::executor::ExprVal::Str(s.to_string());
                    let mut saw_null = false;
                    for rv in &lits {
                        match crate::scalar::eq_vals(&lv, rv) {
                            Some(true) => return TRUE,
                            Some(false) => {}
                            None => saw_null = true,
                        }
                    }
                    if saw_null {
                        NULL
                    } else {
                        FALSE
                    }
                };
                if let Val::D(codes, dict) = &v {
                    dict_map(codes, dict, |s| decide(s))
                } else {
                    let mut memo: std::collections::HashMap<
                        &str,
                        u8,
                        std::hash::BuildHasherDefault<crate::executor::FxHasher>,
                    > = Default::default();
                    (0..n)
                        .map(|i| match v.text(i) {
                            None => NULL,
                            Some(a) => *memo.entry(a).or_insert_with(|| decide(a)),
                        })
                        .collect()
                }
            } else if v.is_text() {
                let mut set: Vec<&str> = Vec::with_capacity(values.len());
                for x in values {
                    match x {
                        Expr::Str(s) => set.push(s.as_str()),
                        _ => return None,
                    }
                }
                if set.len() <= 16 {
                    (0..n)
                        .map(|i| match v.text(i) {
                            None => NULL,
                            Some(a) => {
                                if set.iter().any(|b| *b == a) {
                                    TRUE
                                } else {
                                    FALSE
                                }
                            }
                        })
                        .collect()
                } else {
                    let hs: std::collections::HashSet<&str> = set.into_iter().collect();
                    (0..n)
                        .map(|i| match v.text(i) {
                            None => NULL,
                            Some(a) => {
                                if hs.contains(a) {
                                    TRUE
                                } else {
                                    FALSE
                                }
                            }
                        })
                        .collect()
                }
            } else {
                return None;
            };
            Some(if *negated { not(out) } else { out })
        }
        Expr::Like { expr, pattern, negated } => {
            let (Expr::Str(p), v) = (pattern.as_ref(), operand(expr, block, w, c)?) else { return None };
            if !v.is_text() {
                return None;
            }
            let plan = LikePlan::new(p);
            let matches = |s: &str| match &plan {
                Some(pl) => pl.matches(s),
                None => crate::executor::like_match(s, p),
            };
            let out: Vec<u8> = if let Val::D(codes, dict) = &v {
                // dictionary column: decide once per distinct value of the window
                dict_map(codes, dict, |s| if matches(s) { TRUE } else { FALSE })
            } else {
                (0..n)
                    .map(|i| match v.text(i) {
                        None => NULL,
                        Some(s) => {
                            if matches(s) {
                                TRUE
                            } else {
                                FALSE
                            }
                        }
                    })
                    .collect()
            };
            Some(if *negated { not(out) } else { out })
        }
        Expr::IsNull(x) | Expr::IsNotNull(x) => {
            let want_null = matches!(e, Expr::IsNull(_));
            let pick = |is_null: bool| if is_null == want_null { TRUE } else { FALSE };
            Some(match col_of(x, block)? {
                ColumnData::Int64(v) => v[w.lo..w.hi].iter().map(|c| pick(c.is_none())).collect(),
                ColumnData::Float64(v) => v[w.lo..w.hi].iter().map(|c| pick(c.is_none())).collect(),
                ColumnData::Bool(v) => v[w.lo..w.hi].iter().map(|c| pick(c.is_none())).collect(),
                ColumnData::Str(v) => v[w.lo..w.hi].iter().map(|c| pick(c.is_none())).collect(),
                ColumnData::StrDict { codes, .. } => codes[w.lo..w.hi].iter().map(|&c| pick(c == u32::MAX)).collect(),
            })
        }
        _ => None,
    }
}

fn is_date_lit(x: &Expr) -> bool {
    matches!(x, Expr::FuncCall { name, args } if name == "TO_DATE" && args.len() == 1 && matches!(args[0], Expr::Str(_)))
}

/// `DATE '2026-06-30'` parses to `TO_DATE('2026-06-30')`, whose value is that same ISO text: the evaluators here take
/// it as the text literal (which they cover) instead of giving up on a function call. Only when the call returns
/// exactly its argument, so every value is unchanged. Off: `kore_sql::testing::set_no_date_lit_fold`.
fn date_lits(e: &Expr) -> std::borrow::Cow<'_, Expr> {
    if crate::testing::no_date_lit_fold() || !crate::ast_walk::any_node(e, &is_date_lit) {
        return std::borrow::Cow::Borrowed(e);
    }
    std::borrow::Cow::Owned(crate::ast_walk::map_expr(e, &mut |x| {
        let Expr::FuncCall { args, .. } = x else { return None };
        if !is_date_lit(x) {
            return None;
        }
        let Expr::Str(lit) = &args[0] else { return None };
        match crate::executor::eval_expr(x, &DataBlock::empty(), 0) {
            crate::executor::ExprVal::Str(v) if v == *lit => Some(Expr::Str(v)),
            _ => None,
        }
    }))
}

/// `windows`, except that a column of fewer than `2 * threads` chunks is cut into about `2 * threads` windows (at
/// least 4096 rows each), so a few-hundred-thousand-row column is computed by all threads, not by two or three.
fn windows_spread(n: usize) -> Vec<Win> {
    let parts = 2 * rayon::current_num_threads().max(1);
    let size = if n >= parts * CHUNK { CHUNK } else { n.div_ceil(parts).max(4096) };
    (0..n).step_by(size).map(|lo| Win { lo, hi: (lo + size).min(n) }).collect()
}

fn windows(n: usize) -> Vec<Win> {
    (0..n).step_by(CHUNK).map(|lo| Win { lo, hi: (lo + CHUNK).min(n) }).collect()
}

/// Rows for which the predicate is TRUE (NULL counts as not matching), or None when not covered.
pub fn filter_mask(pred: &Expr, block: &DataBlock) -> Option<Vec<bool>> {
    if crate::testing::no_vecexpr() {
        return None;
    }
    let pred = &*date_lits(pred);
    let n = block.num_rows;
    let wins = windows(n);
    // decide coverage on the first chunk (cheap) before fanning out
    let c = &Cache::default();
    let first = tri(pred, block, *wins.first()?, c)?;
    let mut parts: Vec<Vec<bool>> = vec![first.into_iter().map(|v| v == TRUE).collect()];
    let rest: Vec<Option<Vec<bool>>> = wins[1..]
        .par_iter()
        .map(|&w| tri(pred, block, w, c).map(|v| v.into_iter().map(|x| x == TRUE).collect()))
        .collect();
    for r in rest {
        parts.push(r?);
    }
    let mut out = Vec::with_capacity(n);
    for p in parts {
        out.extend(p);
    }
    Some(out)
}

/// Indices of the rows for which the predicate is TRUE, ascending; None when not covered.
pub fn filter_idx(pred: &Expr, block: &DataBlock) -> Option<Vec<usize>> {
    filter_idx_with(pred, block, None)
}

/// `filter_idx` that also requires, for every `(keys, set)`, `keys[row]` to be a non-NULL member of `set` (sideways
/// information passing key sets), tested in the same pass so no long intermediate row list is built.
pub fn filter_idx_sets(
    pred: &Expr,
    block: &DataBlock,
    sets: &[(&[Option<i64>], &crate::sipset::IntSet)],
) -> Option<Vec<usize>> {
    filter_idx_with(pred, block, Some(sets))
}

fn filter_idx_with(
    pred: &Expr,
    block: &DataBlock,
    sets: Option<&[(&[Option<i64>], &crate::sipset::IntSet)]>,
) -> Option<Vec<usize>> {
    let pred = &*date_lits(pred);
    let wins = windows(block.num_rows);
    let pick = |w: Win, v: Vec<u8>| -> Vec<usize> {
        if let Some(sets) = sets {
            let mut out = Vec::new();
            for (i, &x) in v.iter().enumerate() {
                if x == TRUE {
                    let r = w.lo + i;
                    if sets.iter().all(|(col, set)| matches!(col[r], Some(k) if set.contains(k))) {
                        out.push(r);
                    }
                }
            }
            return out;
        }
        // exact capacity: no doubling reallocations (large allocations are expensive page-fault wise)
        let cnt = v.iter().filter(|&&x| x == TRUE).count();
        let mut out = Vec::with_capacity(cnt);
        if cnt == v.len() {
            out.extend(w.lo..w.hi);
            return out;
        }
        if cnt > 0 {
            for (i, &x) in v.iter().enumerate() {
                if x == TRUE {
                    out.push(w.lo + i);
                }
            }
        }
        out
    };
    let c = &Cache::default();
    let first = pick(*wins.first()?, tri(pred, block, *wins.first()?, c)?);
    let rest: Vec<Option<Vec<usize>>> =
        wins[1..].par_iter().map(|&w| tri(pred, block, w, c).map(|v| pick(w, v))).collect();
    let mut parts = vec![first];
    for r in rest {
        parts.push(r?);
    }
    let total = parts.iter().map(|p| p.len()).sum();
    let mut out = Vec::with_capacity(total);
    for p in parts {
        out.extend(p);
    }
    Some(out)
}

/// May `e` be BIGINT-valued? Integer `+ - * %` is exact (and reports overflow) in the row interpreter; the f64
/// kernels here and in `fusedagg` may stand in for it only while every operand and result stays below 2^53.
pub(crate) fn int_like(e: &Expr, block: &DataBlock) -> bool {
    match e {
        Expr::Int(_) | Expr::Null => true,
        Expr::Col(_) | Expr::QualCol(..) => matches!(col_of(e, block), Some(ColumnData::Int64(_))),
        Expr::BinOp { op: BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Mod, left, right } => {
            int_like(left, block) && int_like(right, block)
        }
        Expr::Case { branches, else_val, .. } => {
            branches.iter().any(|(_, v)| int_like(v, block)) || else_val.as_deref().is_some_and(|v| int_like(v, block))
        }
        Expr::FuncCall { name, args }
            if name.eq_ignore_ascii_case("COALESCE")
                || name.eq_ignore_ascii_case("NVL")
                || name.eq_ignore_ascii_case("IFNULL") =>
        {
            args.iter().any(|a| int_like(a, block))
        }
        _ => false,
    }
}

/// True when some value is too large for f64 integer arithmetic to be trusted (accumulated, no early exit).
#[inline]
pub(crate) fn inexact(
    n: usize,
    a: impl Fn(usize) -> Option<f64>,
    b: impl Fn(usize) -> Option<f64>,
    out: &[Option<f64>],
) -> bool {
    (0..n).fold(false, |bad, i| bad | too_big(a(i)) | too_big(b(i)) | too_big(out[i]))
}

#[inline]
pub(crate) fn too_big(x: Option<f64>) -> bool {
    x.unwrap_or(0.0).abs() >= 9_007_199_254_740_992.0
}

fn num_win(e: &Expr, block: &DataBlock, w: Win, c: &Cache) -> Option<Vec<Option<f64>>> {
    let n = w.len();
    match e {
        Expr::Int(i) => Some(vec![Some(*i as f64); n]),
        Expr::Float(f) => Some(vec![Some(*f); n]),
        Expr::Null => Some(vec![None; n]),
        Expr::Col(_) | Expr::QualCol(..) => match col_of(e, block)? {
            ColumnData::Int64(v) => Some(v[w.lo..w.hi].iter().map(|x| x.map(|i| i as f64)).collect()),
            ColumnData::Float64(v) => Some(v[w.lo..w.hi].to_vec()),
            _ => None,
        },
        Expr::BinOp {
            op: op @ (BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div | BinOpKind::Mod),
            left,
            right,
        } => {
            let (l, r) = (num_win(left, block, w, c)?, num_win(right, block, w, c)?);
            let out: Vec<Option<f64>> = l
                .iter()
                .zip(&r)
                .map(|(a, b)| match (a, b) {
                    // x / 0 and x % 0 are NULL (Spark semantics), not inf / NaN
                    (Some(_), Some(b)) if *b == 0.0 && matches!(op, BinOpKind::Div | BinOpKind::Mod) => None,
                    (Some(a), Some(b)) => Some(match op {
                        BinOpKind::Add => a + b,
                        BinOpKind::Sub => a - b,
                        BinOpKind::Mul => a * b,
                        BinOpKind::Div => a / b,
                        _ => a % b,
                    }),
                    _ => None,
                })
                .collect();
            // decline: the row interpreter computes exactly, and raises overflow only for rows it really evaluates
            if !matches!(op, BinOpKind::Div) && int_like(e, block) && inexact(n, |i| l[i], |i| r[i], &out) {
                return None;
            }
            Some(out)
        }
        Expr::Case { operand: None, branches, else_val } => {
            let mut out: Vec<Option<f64>> = vec![None; n];
            let mut decided = vec![false; n];
            for (cond, val) in branches {
                let cv = tri(cond, block, w, c)?;
                let v = num_win(val, block, w, c)?;
                for i in 0..n {
                    if !decided[i] && cv[i] == TRUE {
                        decided[i] = true;
                        out[i] = v[i];
                    }
                }
            }
            if let Some(ev) = else_val {
                let v = num_win(ev, block, w, c)?;
                for i in 0..n {
                    if !decided[i] {
                        out[i] = v[i];
                    }
                }
            }
            Some(out)
        }
        // LN / EXP exactly as the row interpreter (scalar.rs): LN of x <= 0 is NULL
        Expr::FuncCall { name, args }
            if args.len() == 1
                && !crate::testing::no_vec_math()
                && (name.eq_ignore_ascii_case("LN") || name.eq_ignore_ascii_case("EXP")) =>
        {
            let v = num_win(&args[0], block, w, c)?;
            Some(if name.eq_ignore_ascii_case("LN") {
                v.into_iter().map(|x| x.and_then(|x| if x <= 0.0 { None } else { Some(x.ln()) })).collect()
            } else {
                v.into_iter().map(|x| x.map(f64::exp)).collect()
            })
        }
        _ => None,
    }
}

/// Numeric value of `e` for every row (NULL = None), or None when the expression is not covered.
/// Mirrors the row interpreter: arithmetic yields floats and propagates NULL.
pub fn num_vec(e: &Expr, block: &DataBlock) -> Option<Vec<Option<f64>>> {
    if crate::testing::no_vecexpr() {
        return None;
    }
    let e = &*date_lits(e);
    let n = block.num_rows;
    let wins = if crate::testing::no_small_windows() { windows(n) } else { windows_spread(n) };
    let c = &Cache::default();
    let first = num_win(e, block, *wins.first()?, c)?;
    let rest: Vec<Option<Vec<Option<f64>>>> = wins[1..].par_iter().map(|&w| num_win(e, block, w, c)).collect();
    let mut out = Vec::with_capacity(n);
    out.extend(first);
    for r in rest {
        out.extend(r?);
    }
    Some(out)
}

/// Numeric value of `e` for rows `lo..hi` only (NULL = None); None when the expression is not covered.
pub fn num_range(e: &Expr, block: &DataBlock, lo: usize, hi: usize) -> Option<Vec<Option<f64>>> {
    num_win(&date_lits(e), block, Win { lo, hi }, &Cache::default())
}

#[cfg(test)]
mod like_plan_tests {
    use super::LikePlan;

    /// The substring-search plan must agree with the general wildcard matcher on every pattern it accepts.
    #[test]
    fn like_plan_agrees_with_like_match() {
        let pats = [
            "%",
            "a",
            "a%",
            "%a",
            "%a%",
            "a%b",
            "a%a",
            "%a%b%",
            "ab%ab",
            "%special%requests%",
            "x%y%z",
            "%%a%%",
            "aa%aa",
            "é%",
        ];
        let vals = [
            "",
            "a",
            "b",
            "aa",
            "ab",
            "aba",
            "abab",
            "ba",
            "xyz",
            "xxyyzz",
            "zyx",
            "special requests",
            "a special request",
            "requests special",
            "special  requests!",
            "aaa",
            "aaaa",
            "éa",
            "a%b",
        ];
        for p in pats {
            let plan = LikePlan::new(p).expect("plain pattern");
            for v in vals {
                assert_eq!(plan.matches(v), crate::executor::like_match(v, p), "pattern {p:?} value {v:?}");
            }
        }
        assert!(LikePlan::new("a_b").is_none() && LikePlan::new("").is_none());
    }
}

/// Evaluation context shared by the windowed entry points below.
pub(crate) struct WinCtx(Cache);

impl WinCtx {
    pub(crate) fn new() -> Self {
        WinCtx(Cache::default())
    }
}

/// Three-valued truth of `pred` on rows `lo..hi` (1 = TRUE, 0 = FALSE, 2 = NULL); None when not covered.
pub(crate) fn tri_window(pred: &Expr, block: &DataBlock, lo: usize, hi: usize, c: &WinCtx) -> Option<Vec<u8>> {
    if crate::testing::no_vecexpr() {
        return None;
    }
    tri(&date_lits(pred), block, Win { lo, hi }, &c.0)
}

/// Numeric value of `e` on rows `lo..hi` (NULL = None); None when not covered.
pub(crate) fn num_window(e: &Expr, block: &DataBlock, lo: usize, hi: usize, c: &WinCtx) -> Option<Vec<Option<f64>>> {
    num_win(&date_lits(e), block, Win { lo, hi }, &c.0)
}
