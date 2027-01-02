//! Binding a law to a table's columns and counting its violating rows (every row, no sampling).
//!
//! Violation semantics (SQL three-valued, NULL never violates except `notnull`, like kore-self `Bound::eval`):
//! - `notnull|c`: c IS NULL
//! - `neg|c`: c < 0
//! - `thr|c|X`: c > X' where X' = X on an integer column and X / 100 on a DOUBLE column (hundredths)
//! - `dom|c|S`: c IS NOT NULL AND c NOT IN S
//! - `imp|A|a|B|b`: A = a AND B IS NOT NULL AND B <> b'
//! - `idea|G|body`: G AND body violated; G = `eq` (c = v), `ne` (c IS NULL OR c <> v), `out` (c IS NULL OR c NOT IN S)
//!
//! On a DOUBLE column a NaN counts as a violation of `neg`, `thr` and `imp` (it fails `x <= X'`, `x >= 0` and
//! `x = b'`), so a law never holds over a NaN it would have to reason about.

use kore_core::{Column, ColumnData, DataBlock, DICT_NULL};
use rayon::prelude::*;

use super::{Guard, Law};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Int,
    Float,
    Str,
    Other,
}

pub(crate) fn kind(c: &Column) -> Kind {
    match &c.data {
        ColumnData::Int64(_) => Kind::Int,
        ColumnData::Float64(_) => Kind::Float,
        ColumnData::Str(_) | ColumnData::StrDict { .. } => Kind::Str,
        ColumnData::Bool(_) => Kind::Other,
    }
}

/// A category value in the column's own type.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Cat {
    I(i64),
    S(String),
}

#[derive(Debug, Clone)]
pub(crate) enum BGuard {
    Eq(usize, Cat),
    Ne(usize, Cat),
    Out(usize, Vec<Cat>),
}

/// A law bound to column positions of one table.
#[derive(Debug, Clone)]
pub(crate) enum Bound {
    NotNull(usize),
    Neg(usize),
    /// column, X in stored units
    Thr(usize, i64),
    Dom(usize, Vec<Cat>),
    /// A, a, B, b (stored units)
    Imp(usize, Cat, usize, i64),
    Idea(BGuard, Box<Bound>),
}

/// Column position by exact name, else by a unique case-insensitive match.
pub(crate) fn col_index(b: &DataBlock, name: &str) -> Option<usize> {
    if let Some(i) = b.columns.iter().position(|c| c.name == name) {
        return Some(i);
    }
    let mut it = b.columns.iter().enumerate().filter(|(_, c)| c.name.eq_ignore_ascii_case(name));
    match (it.next(), it.next()) {
        (Some((i, _)), None) => Some(i),
        _ => None,
    }
}

fn find(b: &DataBlock, name: &str) -> Result<usize, String> {
    col_index(b, name).ok_or_else(|| format!("column `{name}` not found (or ambiguous)"))
}

fn cat(b: &DataBlock, ci: usize, v: &str) -> Result<Cat, String> {
    match kind(&b.columns[ci]) {
        Kind::Int => v
            .parse::<i64>()
            .map(Cat::I)
            .map_err(|_| format!("`{v}` is not an integer for column `{}`", b.columns[ci].name)),
        Kind::Str => Ok(Cat::S(v.to_string())),
        _ => Err(format!("column `{}` is not a category column (integer or text)", b.columns[ci].name)),
    }
}

fn numeric(b: &DataBlock, ci: usize) -> Result<usize, String> {
    match kind(&b.columns[ci]) {
        Kind::Int | Kind::Float => Ok(ci),
        _ => Err(format!("column `{}` is not numeric", b.columns[ci].name)),
    }
}

pub(crate) fn bind(l: &Law, b: &DataBlock) -> Result<Bound, String> {
    Ok(match l {
        Law::NotNull(c) => Bound::NotNull(find(b, c)?),
        Law::Neg(c) => Bound::Neg(numeric(b, find(b, c)?)?),
        Law::Thr(c, k) => Bound::Thr(numeric(b, find(b, c)?)?, *k),
        Law::Dom(c, v) => {
            let ci = find(b, c)?;
            Bound::Dom(ci, v.iter().map(|x| cat(b, ci, x)).collect::<Result<_, _>>()?)
        }
        Law::Imp(a, av, d, k) => {
            let ai = find(b, a)?;
            Bound::Imp(ai, cat(b, ai, av)?, numeric(b, find(b, d)?)?, *k)
        }
        Law::Idea(g, body) => {
            let g = match g {
                Guard::Eq(c, v) => {
                    let ci = find(b, c)?;
                    BGuard::Eq(ci, cat(b, ci, v)?)
                }
                Guard::Ne(c, v) => {
                    let ci = find(b, c)?;
                    BGuard::Ne(ci, cat(b, ci, v)?)
                }
                Guard::Out(c, v) => {
                    let ci = find(b, c)?;
                    BGuard::Out(ci, v.iter().map(|x| cat(b, ci, x)).collect::<Result<_, _>>()?)
                }
            };
            let inner = bind(body, b)?;
            if !matches!(inner, Bound::Thr(..) | Bound::Neg(_)) {
                return Err("idea body must be thr or neg".into());
            }
            Bound::Idea(g, Box::new(inner))
        }
    })
}

/// A cell-level view of one column.
enum View<'a> {
    I(&'a [Option<i64>]),
    F(&'a [Option<f64>]),
    S(&'a [Option<String>]),
    D(&'a [u32], &'a [String]),
    B(&'a [Option<bool>]),
}

fn view(c: &Column) -> View<'_> {
    match &c.data {
        ColumnData::Int64(v) => View::I(v),
        ColumnData::Float64(v) => View::F(v),
        ColumnData::Str(v) => View::S(v),
        ColumnData::StrDict { codes, dict } => View::D(codes, dict),
        ColumnData::Bool(v) => View::B(v),
    }
}

/// A row test compiled for one column.
type Test<'a> = Box<dyn Fn(usize) -> bool + Sync + 'a>;

fn is_null<'a>(v: View<'a>) -> Test<'a> {
    match v {
        View::I(x) => Box::new(move |r| x[r].is_none()),
        View::F(x) => Box::new(move |r| x[r].is_none()),
        View::S(x) => Box::new(move |r| x[r].is_none()),
        View::D(c, _) => Box::new(move |r| c[r] == DICT_NULL),
        View::B(x) => Box::new(move |r| x[r].is_none()),
    }
}

/// Non-NULL and in the set.
fn in_set<'a>(v: View<'a>, set: &[Cat]) -> Test<'a> {
    match v {
        View::I(x) => {
            let s: Vec<i64> = set
                .iter()
                .filter_map(|c| match c {
                    Cat::I(i) => Some(*i),
                    _ => None,
                })
                .collect();
            Box::new(move |r| x[r].is_some_and(|a| s.contains(&a)))
        }
        View::S(x) => {
            let s: Vec<String> = set
                .iter()
                .filter_map(|c| match c {
                    Cat::S(t) => Some(t.clone()),
                    _ => None,
                })
                .collect();
            Box::new(move |r| x[r].as_ref().is_some_and(|a| s.iter().any(|t| t == a)))
        }
        View::D(c, d) => {
            let hit: Vec<bool> = d.iter().map(|w| set.iter().any(|t| matches!(t, Cat::S(s) if s == w))).collect();
            Box::new(move |r| c[r] != DICT_NULL && hit.get(c[r] as usize).copied().unwrap_or(false))
        }
        _ => Box::new(|_| false),
    }
}

/// Non-NULL and outside the law's bound: `x > X'` (`gt`) or `x < 0` / `x <> b'`; a NaN always counts.
// `!(a <= k)` and `!(a >= 0.0)` are deliberate: a NaN counts as a violation, so a law is never claimed over one.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn num_viol<'a>(v: View<'a>, op: NumViol) -> Test<'a> {
    match v {
        View::I(x) => match op {
            NumViol::Gt(k) => Box::new(move |r| x[r].is_some_and(|a| a > k)),
            NumViol::Lt0 => Box::new(move |r| x[r].is_some_and(|a| a < 0)),
            NumViol::Ne(k) => Box::new(move |r| x[r].is_some_and(|a| a != k)),
        },
        View::F(x) => match op {
            NumViol::Gt(k) => {
                let k = k as f64 / 100.0;
                Box::new(move |r| x[r].is_some_and(|a| !(a <= k)))
            }
            NumViol::Lt0 => Box::new(move |r| x[r].is_some_and(|a| !(a >= 0.0))),
            NumViol::Ne(k) => {
                let k = k as f64 / 100.0;
                Box::new(move |r| x[r].is_some_and(|a| !(a == k)))
            }
        },
        _ => Box::new(|_| true),
    }
}

#[derive(Clone, Copy)]
enum NumViol {
    Gt(i64),
    Lt0,
    Ne(i64),
}

fn guard_test<'a>(b: &'a DataBlock, g: &BGuard) -> Test<'a> {
    let col = |i: usize| view(&b.columns[i]);
    match g {
        BGuard::Eq(c, v) => in_set(col(*c), std::slice::from_ref(v)),
        BGuard::Ne(c, v) => {
            let t = in_set(col(*c), std::slice::from_ref(v));
            Box::new(move |r| !t(r))
        }
        BGuard::Out(c, v) => {
            let t = in_set(col(*c), v);
            Box::new(move |r| !t(r))
        }
    }
}

fn violation<'a>(l: &Bound, b: &'a DataBlock) -> Test<'a> {
    let col = |i: usize| view(&b.columns[i]);
    match l {
        Bound::NotNull(c) => is_null(col(*c)),
        Bound::Neg(c) => num_viol(col(*c), NumViol::Lt0),
        Bound::Thr(c, k) => num_viol(col(*c), NumViol::Gt(*k)),
        Bound::Dom(c, s) => {
            let n = is_null(col(*c));
            let i = in_set(col(*c), s);
            Box::new(move |r| !n(r) && !i(r))
        }
        Bound::Imp(a, av, d, k) => {
            let p = in_set(col(*a), std::slice::from_ref(av));
            let v = num_viol(col(*d), NumViol::Ne(*k));
            Box::new(move |r| p(r) && v(r))
        }
        Bound::Idea(g, body) => {
            let g = guard_test(b, g);
            let v = violation(body, b);
            Box::new(move |r| g(r) && v(r))
        }
    }
}

/// (violating rows, first violating row).
pub(crate) fn violations(l: &Bound, b: &DataBlock) -> (u64, Option<usize>) {
    let t = violation(l, b);
    let n = (0..b.num_rows).into_par_iter().with_min_len(1 << 15).filter(|&r| t(r)).count() as u64;
    let first = if n > 0 { (0..b.num_rows).into_par_iter().with_min_len(1 << 15).find_first(|&r| t(r)) } else { None };
    (n, first)
}

/// 64-bit content hash of a table (names, types, every cell); audit only.
pub(crate) fn content_hash(b: &DataBlock) -> u64 {
    const P: u64 = 0x100_0000_01b3;
    fn mix(h: u64, x: u64) -> u64 {
        (h ^ x).wrapping_mul(P).rotate_left(29)
    }
    fn bytes(mut h: u64, s: &[u8]) -> u64 {
        for c in s.chunks(8) {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            h = mix(h, u64::from_le_bytes(w));
        }
        mix(h, s.len() as u64)
    }
    let per: Vec<u64> = b
        .columns
        .par_iter()
        .map(|c| {
            let mut h = bytes(0xcbf2_9ce4_8422_2325, c.name.as_bytes());
            match &c.data {
                ColumnData::Int64(v) => {
                    h = mix(h, 1);
                    for x in v {
                        h = match x {
                            Some(a) => mix(h, *a as u64),
                            None => mix(h, 0x9e37_79b9_7f4a_7c15),
                        };
                    }
                }
                ColumnData::Float64(v) => {
                    h = mix(h, 2);
                    for x in v {
                        h = match x {
                            Some(a) => mix(h, a.to_bits()),
                            None => mix(h, 0x9e37_79b9_7f4a_7c15),
                        };
                    }
                }
                ColumnData::Bool(v) => {
                    h = mix(h, 3);
                    for x in v {
                        h = mix(
                            h,
                            match x {
                                Some(true) => 1,
                                Some(false) => 2,
                                None => 3,
                            },
                        );
                    }
                }
                ColumnData::Str(v) => {
                    h = mix(h, 4);
                    for x in v {
                        h = match x {
                            Some(s) => bytes(h, s.as_bytes()),
                            None => mix(h, 0x9e37_79b9_7f4a_7c15),
                        };
                    }
                }
                ColumnData::StrDict { codes, dict } => {
                    // same value sequence as the plain text column hashes to the same value
                    h = mix(h, 4);
                    for &k in codes {
                        h = if k == DICT_NULL {
                            mix(h, 0x9e37_79b9_7f4a_7c15)
                        } else {
                            bytes(h, dict[k as usize].as_bytes())
                        };
                    }
                }
            }
            h
        })
        .collect();
    per.into_iter().fold(mix(0x84222325, b.num_rows as u64), mix)
}

/// The same columns (names and storage types) with no rows.
pub(crate) fn empty_like(b: &DataBlock) -> DataBlock {
    let cols = b
        .columns
        .iter()
        .map(|c| Column {
            name: c.name.clone(),
            data: match &c.data {
                ColumnData::Int64(_) => ColumnData::Int64(Vec::new()),
                ColumnData::Float64(_) => ColumnData::Float64(Vec::new()),
                ColumnData::Bool(_) => ColumnData::Bool(Vec::new()),
                ColumnData::Str(_) => ColumnData::Str(Vec::new()),
                ColumnData::StrDict { .. } => ColumnData::StrDict { codes: Vec::new(), dict: Vec::new() },
            },
        })
        .collect();
    DataBlock { columns: cols, num_rows: 0 }
}
