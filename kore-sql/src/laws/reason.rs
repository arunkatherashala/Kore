//! Exact reasoning over WHERE conjuncts and verified laws.
//!
//! Every fact is a per-column constraint `Cons`: nullness (must be NULL / must be non-NULL) plus a set of allowed
//! non-NULL values (an interval, an optional finite set, excluded values). The WHERE atoms give facts about the
//! rows that pass them; a verified law restricts the non-NULL values of a column on every row (domain,
//! threshold, sign), forces non-NULL (`notnull`), or does so conditionally when the facts already prove its
//! premise on every remaining row (implication, exception rules). The closure of these facts is sound: every
//! row that passes the atoms satisfies every derived fact. Hence
//! - some column's facts admit no value at all -> the WHERE matches no row (contradiction);
//! - the derived facts on a conjunct's column already imply that conjunct -> it is true on every row passing
//!   the other conjuncts, and is dropped.
//!
//! A use is reported only when a law is needed for it (a WHERE that contradicts itself is left to the engine),
//! with a greedy minimal set of the laws needed.

use kore_core::DataBlock;

use super::verify::{col_index, kind, BGuard, Bound, Cat, Kind};
use crate::ast::*;

/// A non-NULL value: numbers (integer and DOUBLE columns) as f64, text as is.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum V {
    N(f64),
    S(String),
}

/// Integers are only reasoned about where f64 is exact.
const EXACT: f64 = 9_007_199_254_740_992.0;

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Cons {
    nonnull: bool,
    isnull: bool,
    /// (bound, inclusive)
    lo: Option<(f64, bool)>,
    hi: Option<(f64, bool)>,
    set: Option<Vec<V>>,
    excl: Vec<V>,
}

fn tighter_lo(a: Option<(f64, bool)>, b: Option<(f64, bool)>) -> Option<(f64, bool)> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some((x, xi)), Some((y, yi))) => Some(if x > y {
            (x, xi)
        } else if y > x {
            (y, yi)
        } else {
            (x, xi && yi)
        }),
    }
}

fn tighter_hi(a: Option<(f64, bool)>, b: Option<(f64, bool)>) -> Option<(f64, bool)> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some((x, xi)), Some((y, yi))) => Some(if x < y {
            (x, xi)
        } else if y < x {
            (y, yi)
        } else {
            (x, xi && yi)
        }),
    }
}

impl Cons {
    /// Intersect the allowed non-NULL values (nullness unchanged).
    fn and_values(&mut self, o: &Cons) {
        self.lo = tighter_lo(self.lo, o.lo);
        self.hi = tighter_hi(self.hi, o.hi);
        self.set = match (self.set.take(), &o.set) {
            (None, None) => None,
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b.clone()),
            (Some(a), Some(b)) => Some(a.into_iter().filter(|v| b.contains(v)).collect()),
        };
        for x in &o.excl {
            if !self.excl.contains(x) {
                self.excl.push(x.clone());
            }
        }
    }
    fn and(&mut self, o: &Cons) {
        self.and_values(o);
        self.nonnull |= o.nonnull;
        self.isnull |= o.isnull;
    }
    /// The non-NULL value `v` is allowed.
    fn admits(&self, v: &V, int: bool) -> bool {
        if let V::N(x) = v {
            if x.is_nan() || (int && x.fract() != 0.0) {
                return false;
            }
            if let Some((l, i)) = self.lo {
                if !(*x > l || (i && *x == l)) {
                    return false;
                }
            }
            if let Some((h, i)) = self.hi {
                if !(*x < h || (i && *x == h)) {
                    return false;
                }
            }
        }
        if let Some(s) = &self.set {
            if !s.contains(v) {
                return false;
            }
        }
        !self.excl.contains(v)
    }
    /// Integer column: the bounds as inclusive integers.
    fn int_bounds(&self) -> (Option<f64>, Option<f64>) {
        let lo = self.lo.map(|(x, i)| if i { x.ceil() } else { x.floor() + 1.0 });
        let hi = self.hi.map(|(x, i)| if i { x.floor() } else { x.ceil() - 1.0 });
        (lo, hi)
    }
    /// The allowed integers when the integer column's range is small.
    fn small_int_range(&self) -> Option<Vec<V>> {
        match self.int_bounds() {
            (Some(l), Some(h)) if l.abs() < EXACT && h.abs() < EXACT && h - l < 64.0 => {
                let mut v = Vec::new();
                let mut k = l;
                while k <= h {
                    v.push(V::N(k));
                    k += 1.0;
                }
                Some(v)
            }
            _ => None,
        }
    }
    /// No non-NULL value is allowed.
    fn values_empty(&self, int: bool) -> bool {
        if let Some(s) = &self.set {
            return !s.iter().any(|v| self.admits(v, int));
        }
        if int {
            if let (Some(l), Some(h)) = self.int_bounds() {
                if l > h {
                    return true;
                }
            }
            if let Some(r) = self.small_int_range() {
                return !r.iter().any(|v| self.admits(v, int));
            }
            return false;
        }
        match (self.lo, self.hi) {
            (Some((l, li)), Some((h, hi))) => l > h || (l == h && (!(li && hi) || self.excl.contains(&V::N(l)))),
            _ => false,
        }
    }
    /// No row can satisfy this.
    fn empty(&self, int: bool) -> bool {
        (self.isnull && self.nonnull) || (self.nonnull && self.values_empty(int))
    }
}

/// Every row allowed by `e` is allowed by `a`.
fn implies(e: &Cons, a: &Cons, int: bool) -> bool {
    if e.empty(int) {
        return true;
    }
    if a.isnull {
        return e.isnull;
    }
    if a.nonnull && !e.nonnull {
        return false;
    }
    if e.isnull {
        return !a.nonnull;
    }
    let finite = match &e.set {
        Some(s) => Some(s.clone()),
        None if int => e.small_int_range(),
        None => None,
    };
    if let Some(s) = finite {
        return s.iter().filter(|v| e.admits(v, int)).all(|v| a.admits(v, int));
    }
    if a.set.is_some() {
        return false;
    }
    let (elo, ehi) = if int {
        let (l, h) = e.int_bounds();
        (l.map(|x| (x, true)), h.map(|x| (x, true)))
    } else {
        (e.lo, e.hi)
    };
    if let Some((al, ai)) = a.lo {
        match elo {
            Some((el, ei)) if el > al || (el == al && (ai || !ei)) => {}
            _ => return false,
        }
    }
    if let Some((ah, ai)) = a.hi {
        match ehi {
            Some((eh, ei)) if eh < ah || (eh == ah && (ai || !ei)) => {}
            _ => return false,
        }
    }
    a.excl.iter().all(|x| !e.admits(x, int))
}

/// A verified law in reasoning form.
#[derive(Debug, Clone)]
enum Form {
    NotNull(usize),
    /// Unconditional restriction of a column's non-NULL values.
    Restrict(usize, Cons),
    /// When the facts on `gcol` imply `guard`, restrict the non-NULL values of `target`.
    Cond {
        gcol: usize,
        guard: Cons,
        target: usize,
        then: Cons,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct RLaw {
    pub code: String,
    f: Form,
}

fn cat_v(c: &Cat) -> Option<V> {
    match c {
        Cat::I(i) if (*i as f64).abs() < EXACT => Some(V::N(*i as f64)),
        Cat::I(_) => None,
        Cat::S(s) => Some(V::S(s.clone())),
    }
}

impl RLaw {
    /// None: verified, but not usable for reasoning (an integer constant f64 cannot hold exactly).
    pub(crate) fn from_bound(b: &Bound, code: String, block: &DataBlock) -> Option<RLaw> {
        let floats: Vec<bool> = block.columns.iter().map(|c| kind(c) == Kind::Float).collect();
        Some(RLaw { code, f: form(b, &floats)? })
    }
}

/// Stored units -> the value compared in the column (`verify::num_viol` computes the same constant).
fn stored(k: i64, float: bool) -> Option<f64> {
    if (k as f64).abs() >= EXACT {
        return None;
    }
    Some(if float { k as f64 / 100.0 } else { k as f64 })
}

fn body_cons(b: &Bound, floats: &[bool]) -> Option<(usize, Cons)> {
    let float = |c: usize| floats.get(c).copied().unwrap_or(false);
    match b {
        Bound::Neg(c) => Some((*c, Cons { lo: Some((0.0, true)), ..Default::default() })),
        Bound::Thr(c, k) => Some((*c, Cons { hi: Some((stored(*k, float(*c))?, true)), ..Default::default() })),
        _ => None,
    }
}

fn form(b: &Bound, floats: &[bool]) -> Option<Form> {
    let float = |c: usize| floats.get(c).copied().unwrap_or(false);
    Some(match b {
        Bound::NotNull(c) => Form::NotNull(*c),
        Bound::Neg(_) | Bound::Thr(..) => {
            let (c, r) = body_cons(b, floats)?;
            Form::Restrict(c, r)
        }
        Bound::Dom(c, s) => {
            let set = s.iter().map(cat_v).collect::<Option<Vec<V>>>()?;
            Form::Restrict(*c, Cons { set: Some(set), ..Default::default() })
        }
        Bound::Imp(a, av, d, k) => Form::Cond {
            gcol: *a,
            guard: Cons { nonnull: true, set: Some(vec![cat_v(av)?]), ..Default::default() },
            target: *d,
            then: Cons { set: Some(vec![V::N(stored(*k, float(*d))?)]), ..Default::default() },
        },
        Bound::Idea(g, body) => {
            let (target, then) = body_cons(body, floats)?;
            let (gcol, guard) = match g {
                BGuard::Eq(c, v) => (*c, Cons { nonnull: true, set: Some(vec![cat_v(v)?]), ..Default::default() }),
                BGuard::Ne(c, v) => (*c, Cons { excl: vec![cat_v(v)?], ..Default::default() }),
                BGuard::Out(c, v) => {
                    (*c, Cons { excl: v.iter().map(cat_v).collect::<Option<Vec<V>>>()?, ..Default::default() })
                }
            };
            Form::Cond { gcol, guard, target, then }
        }
    })
}

/// A WHERE conjunct of the form `column op literal`.
#[derive(Debug, Clone)]
pub(crate) struct Atom {
    pub col: usize,
    cons: Cons,
}

/// Parse a conjunct into an atom; None if it is anything else.
pub(crate) fn atom(e: &Expr, b: &DataBlock, qual: &str, table: &str) -> Option<Atom> {
    let colref = |e: &Expr| -> Option<usize> {
        match e {
            Expr::Col(n) => col_index(b, n),
            Expr::QualCol(q, n) if q.eq_ignore_ascii_case(qual) || q.eq_ignore_ascii_case(table) => col_index(b, n),
            _ => None,
        }
    };
    let lit = |e: &Expr, k: Kind| -> Option<V> {
        match (e, k) {
            (Expr::Int(i), Kind::Int | Kind::Float) if (*i as f64).abs() < EXACT => Some(V::N(*i as f64)),
            (Expr::Float(f), Kind::Int | Kind::Float) if f.is_finite() => Some(V::N(*f)),
            (Expr::Str(s), Kind::Str) => Some(V::S(s.clone())),
            _ => None,
        }
    };
    let k_of = |c: usize| kind(&b.columns[c]);
    let nn = |c: usize, cons: Cons| Some(Atom { col: c, cons: Cons { nonnull: true, ..cons } });
    match e {
        Expr::BinOp { op, left, right } => {
            let (c, v, op) = match (colref(left), colref(right)) {
                (Some(c), None) => (c, lit(right, k_of(c))?, op.clone()),
                (None, Some(c)) => (
                    c,
                    lit(left, k_of(c))?,
                    match op {
                        BinOpKind::Lt => BinOpKind::Gt,
                        BinOpKind::Le => BinOpKind::Ge,
                        BinOpKind::Gt => BinOpKind::Lt,
                        BinOpKind::Ge => BinOpKind::Le,
                        o => o.clone(),
                    },
                ),
                _ => return None,
            };
            let num = |v: &V| match v {
                V::N(x) => Some(*x),
                _ => None,
            };
            let d = Cons::default();
            match op {
                BinOpKind::Eq => nn(c, Cons { set: Some(vec![v]), ..d }),
                BinOpKind::Ne => nn(c, Cons { excl: vec![v], ..d }),
                BinOpKind::Lt => nn(c, Cons { hi: Some((num(&v)?, false)), ..d }),
                BinOpKind::Le => nn(c, Cons { hi: Some((num(&v)?, true)), ..d }),
                BinOpKind::Gt => nn(c, Cons { lo: Some((num(&v)?, false)), ..d }),
                BinOpKind::Ge => nn(c, Cons { lo: Some((num(&v)?, true)), ..d }),
                _ => None,
            }
        }
        Expr::In { expr, values, negated } => {
            let c = colref(expr)?;
            let vs = values.iter().map(|x| lit(x, k_of(c))).collect::<Option<Vec<V>>>()?;
            if vs.is_empty() {
                return None;
            }
            if *negated {
                nn(c, Cons { excl: vs, ..Default::default() })
            } else {
                nn(c, Cons { set: Some(vs), ..Default::default() })
            }
        }
        Expr::Between { expr, low, high, negated: false } => {
            let c = colref(expr)?;
            match (lit(low, k_of(c))?, lit(high, k_of(c))?) {
                (V::N(l), V::N(h)) => nn(c, Cons { lo: Some((l, true)), hi: Some((h, true)), ..Default::default() }),
                _ => None,
            }
        }
        Expr::IsNull(x) => {
            let c = colref(x)?;
            (k_of(c) != Kind::Other).then(|| Atom { col: c, cons: Cons { isnull: true, ..Default::default() } })
        }
        Expr::IsNotNull(x) => {
            let c = colref(x)?;
            (k_of(c) != Kind::Other).then(|| Atom { col: c, cons: Cons { nonnull: true, ..Default::default() } })
        }
        _ => None,
    }
}

/// The facts implied by `atoms` (except `skip`) and the laws in `use_law`.
fn closure(laws: &[RLaw], use_law: &[bool], atoms: &[&Atom], ints: &[bool]) -> Vec<Cons> {
    let mut eff = vec![Cons::default(); ints.len()];
    for a in atoms {
        eff[a.col].and(&a.cons);
    }
    for _round in 0..32 {
        let mut changed = false;
        for (l, _) in laws.iter().zip(use_law).filter(|(_, u)| **u) {
            match &l.f {
                Form::NotNull(c) => {
                    if !eff[*c].nonnull {
                        eff[*c].nonnull = true;
                        changed = true;
                    }
                }
                Form::Restrict(c, r) => {
                    let before = eff[*c].clone();
                    eff[*c].and_values(r);
                    changed |= eff[*c] != before;
                }
                Form::Cond { gcol, guard, target, then } => {
                    if implies(&eff[*gcol], guard, ints[*gcol]) {
                        let before = eff[*target].clone();
                        eff[*target].and_values(then);
                        changed |= eff[*target] != before;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    eff
}

fn int_cols(b: &DataBlock) -> Vec<bool> {
    b.columns.iter().map(|c| kind(c) == Kind::Int).collect()
}

/// Greedy minimal law set (indices) for which `holds` stays true, starting from all laws.
fn minimal(n: usize, holds: &dyn Fn(&[bool]) -> bool) -> Option<Vec<usize>> {
    let mut on = vec![true; n];
    if !holds(&on) || holds(&vec![false; n]) {
        return None;
    }
    for i in 0..n {
        on[i] = false;
        if !holds(&on) {
            on[i] = true;
        }
    }
    Some((0..n).filter(|&i| on[i]).collect())
}

/// Laws (indices) proving that no row passes all atoms; None if the laws are not needed or do not prove it.
pub(crate) fn contradiction(laws: &[RLaw], atoms: &[Atom], b: &DataBlock) -> Option<Vec<usize>> {
    let ints = int_cols(b);
    let refs: Vec<&Atom> = atoms.iter().collect();
    minimal(laws.len(), &|on| closure(laws, on, &refs, &ints).iter().zip(&ints).any(|(c, i)| c.empty(*i)))
}

/// Atoms (index, laws used) that the laws and the remaining atoms prove true on every row, in order.
pub(crate) fn implied(laws: &[RLaw], atoms: &[Atom], b: &DataBlock) -> Vec<(usize, Vec<usize>)> {
    let ints = int_cols(b);
    let mut dropped: Vec<(usize, Vec<usize>)> = Vec::new();
    for k in 0..atoms.len() {
        let rest: Vec<&Atom> = atoms
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != k && !dropped.iter().any(|(d, _)| d == i))
            .map(|(_, a)| a)
            .collect();
        let a = &atoms[k];
        let holds = |on: &[bool]| implies(&closure(laws, on, &rest, &ints)[a.col], &a.cons, ints[a.col]);
        if let Some(used) = minimal(laws.len(), &holds) {
            dropped.push((k, used));
        }
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iv(lo: Option<(f64, bool)>, hi: Option<(f64, bool)>) -> Cons {
        Cons { nonnull: true, lo, hi, ..Default::default() }
    }

    #[test]
    fn interval_logic() {
        assert!(iv(Some((5.0, false)), Some((5.0, true))).empty(false));
        assert!(!iv(Some((5.0, true)), Some((5.0, true))).empty(false));
        // integer column: 5 < x < 6 is empty, 5 < x < 7 is {6}
        assert!(iv(Some((5.0, false)), Some((6.0, false))).empty(true));
        assert!(!iv(Some((5.0, false)), Some((7.0, false))).empty(true));
        let mut c = iv(Some((5.0, false)), Some((7.0, false)));
        c.excl.push(V::N(6.0));
        assert!(c.empty(true));
        assert!(!c.empty(false));
        // x <= 1 implies x <= 2 and x < 2, not x < 1
        let e = iv(None, Some((1.0, true)));
        assert!(implies(&e, &iv(None, Some((2.0, false))), false));
        assert!(implies(&e, &iv(None, Some((1.0, true))), false));
        assert!(!implies(&e, &iv(None, Some((1.0, false))), false));
        // not-null needed
        assert!(!implies(&Cons { hi: Some((1.0, true)), ..Default::default() }, &iv(None, Some((2.0, true))), false));
        // null allowed by a guard without nonnull
        let ne = Cons { excl: vec![V::N(1.0)], ..Default::default() };
        assert!(implies(&Cons { isnull: true, ..Default::default() }, &ne, true));
        assert!(implies(&Cons { nonnull: true, set: Some(vec![V::N(2.0)]), ..Default::default() }, &ne, true));
        assert!(!implies(&Cons::default(), &ne, true));
    }
}
