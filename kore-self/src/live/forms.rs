//! The bounded, author-written rule grammar of the live checker. Every form is a VIOLATION predicate over one row;
//! NULL never fires except in `notnull`. Forms are proposed by profiling the files seen (below); none is accepted
//! here (acceptance is `learn.rs`). The M3b truth forms R1..R7 and J1..J3 are expressible (docs/live_design.md).
//!
//! A form has a machine code (`kind|arg|...`, column names never contain `|`) stored in the log, a family (one
//! accepted rule per family) and a human text.

use super::table::{Table, Ty};
use std::collections::BTreeMap;

pub const DUR_HOURS: [i64; 6] = [1, 2, 4, 6, 12, 24];
pub const SPEED_MPH: [i64; 4] = [50, 70, 90, 120];
/// Categorical: at most this many distinct values in a file.
pub const MAX_CATEGORIES: usize = 32;
pub const IMP_MIN_ROWS: usize = 20;
pub const IMP_SHARE_PM: u64 = 900;
pub const MONTH_SHARE_PM: u64 = 900;

/// The threshold ladder {1, 2, 5} x 10^e, e = 0..8.
pub fn ladder() -> Vec<i64> {
    let mut v = vec![];
    let mut p = 1i64;
    for _ in 0..=8 {
        v.extend([p, 2 * p, 5 * p]);
        p *= 10;
    }
    v
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Form {
    NotNull(String),
    Neg(String),
    Thr(String, i64),
    Order(String, String),
    Dur(String, String, i64),
    Speed(String, String, String, i64),
    Month(String, i64, i64),
    /// c not in V (V sorted).
    Dom(String, Vec<String>),
    /// |y - sum S| > 1 (S sorted, NULL = 0).
    Sum(String, Vec<String>),
    /// c = v and d != k.
    Imp(String, String, String, i64),
    /// Week 2 (`live_neg_unless`): d < 0 and c not in V (V sorted): "d >= 0 unless c in V". Family of `neg(d)`.
    NegUnless(String, String, Vec<String>),
    /// Week 2 (`live_neg_with`): d < 0 and not e < 0: "d >= 0 unless e < 0 in the same row". Family of `neg(d)`.
    NegWith(String, String),
    /// Week 2 (`live_sum_if`): |y - sum| > 1 where the sum is S without the columns Z (1 or 2) on rows with c in V,
    /// S elsewhere (S, Z, V sorted; Z in S; NULL = 0). Family of `sum(y, ..)`.
    SumIf(String, Vec<String>, Vec<String>, String, Vec<String>),
    /// S1 own ideas (`live_idea_search`): a body (`thr`, `neg` or `sum`) that must hold when the guard holds. The
    /// brain builds these from pieces after looking at the rows where its plain rules break (`mod.rs`).
    Idea(Guard, Box<Form>),
}

/// The condition of an own-idea rule.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Guard {
    /// c = v (categorical)
    Eq(String, String),
    /// c != v or c is NULL: "unless c = v"
    Ne(String, String),
    /// e >= 0 or e is NULL: "unless e < 0"
    NonNeg(String),
    /// e < 0
    Neg(String),
    /// S1b: c not in {v..} (1..=3 sorted values) or c is NULL: "unless c in {v..}"
    Out(String, Vec<String>),
}

impl Guard {
    pub fn code(&self) -> String {
        match self {
            Guard::Eq(c, v) => format!("eq:{c}:{v}"),
            Guard::Ne(c, v) => format!("ne:{c}:{v}"),
            Guard::NonNeg(e) => format!("nn:{e}"),
            Guard::Neg(e) => format!("ng:{e}"),
            Guard::Out(c, v) => format!("out:{c}:{}", v.join(";")),
        }
    }
    pub fn from_code(s: &str) -> Option<Guard> {
        let p: Vec<&str> = s.split(':').collect();
        let ok = |x: &str| !x.is_empty();
        Some(match (p.first().copied()?, p.len()) {
            ("eq", 3) if ok(p[1]) && ok(p[2]) => Guard::Eq(p[1].into(), p[2].into()),
            ("ne", 3) if ok(p[1]) && ok(p[2]) => Guard::Ne(p[1].into(), p[2].into()),
            ("nn", 2) if ok(p[1]) => Guard::NonNeg(p[1].into()),
            ("ng", 2) if ok(p[1]) => Guard::Neg(p[1].into()),
            ("out", 3) if ok(p[1]) => {
                let v: Vec<String> = p[2].split(';').map(str::to_string).collect();
                let sorted = v.windows(2).all(|w| w[0] < w[1]);
                if v.is_empty() || v.len() > 3 || !sorted || v.iter().any(|x| x.is_empty()) {
                    return None;
                }
                Guard::Out(p[1].into(), v)
            }
            _ => return None,
        })
    }
    /// An exception ("unless ..."): the rule keeps the family of its body and may refine the plain rule.
    pub fn is_exception(&self) -> bool {
        matches!(self, Guard::Ne(..) | Guard::NonNeg(_) | Guard::Out(..))
    }
    pub fn column(&self) -> &str {
        match self {
            Guard::Eq(c, _) | Guard::Ne(c, _) | Guard::NonNeg(c) | Guard::Neg(c) | Guard::Out(c, _) => c,
        }
    }
    pub fn text(&self) -> String {
        match self {
            Guard::Eq(c, v) => format!("when {c} = {v}"),
            Guard::Ne(c, v) => format!("unless {c} = {v}"),
            Guard::NonNeg(e) => format!("unless {e} < 0"),
            Guard::Neg(e) => format!("when {e} < 0"),
            Guard::Out(c, v) => format!("unless {c} in {{{}}}", v.join(", ")),
        }
    }
}

/// A body an own idea may use.
fn idea_body(f: &Form) -> bool {
    matches!(f, Form::Thr(..) | Form::Neg(_) | Form::Sum(..))
}

impl Form {
    pub fn code(&self) -> String {
        match self {
            Form::NotNull(c) => format!("notnull|{c}"),
            Form::Neg(c) => format!("neg|{c}"),
            Form::Thr(c, k) => format!("thr|{c}|{k}"),
            Form::Order(a, b) => format!("order|{a}|{b}"),
            Form::Dur(a, b, h) => format!("dur|{a}|{b}|{h}"),
            Form::Speed(a, b, d, m) => format!("speed|{a}|{b}|{d}|{m}"),
            Form::Month(c, y, m) => format!("month|{c}|{y}|{m}"),
            Form::Dom(c, v) => format!("dom|{c}|{}", v.join(";")),
            Form::Sum(y, s) => format!("sum|{y}|{}", s.join(";")),
            Form::Imp(c, v, d, k) => format!("imp|{c}|{v}|{d}|{k}"),
            Form::NegUnless(d, c, v) => format!("neg-unless|{d}|{c}|{}", v.join(";")),
            Form::NegWith(d, e) => format!("neg-with|{d}|{e}"),
            Form::SumIf(y, s, z, c, v) => format!("sum-if|{y}|{}|{}|{c}|{}", s.join(";"), z.join(";"), v.join(";")),
            Form::Idea(g, b) => format!("idea|{}|{}", g.code(), b.code().replace('|', "~")),
        }
    }

    pub fn from_code(s: &str) -> Option<Form> {
        if let Some(r) = s.strip_prefix("idea|") {
            let (g, b) = r.split_once('|')?;
            let body = Form::from_code(&b.replace('~', "|"))?;
            let g = Guard::from_code(g)?;
            return (idea_body(&body) && !body.columns().contains(&g.column()) && !b.contains('|')).then(|| Form::Idea(g, Box::new(body)));
        }
        let p: Vec<&str> = s.split('|').collect();
        let i = |x: &str| x.parse::<i64>().ok();
        let list = |x: &str| if x.is_empty() { vec![] } else { x.split(';').map(str::to_string).collect::<Vec<_>>() };
        Some(match (p.first().copied()?, p.len()) {
            ("notnull", 2) => Form::NotNull(p[1].into()),
            ("neg", 2) => Form::Neg(p[1].into()),
            ("thr", 3) => Form::Thr(p[1].into(), i(p[2])?),
            ("order", 3) => Form::Order(p[1].into(), p[2].into()),
            ("dur", 4) => Form::Dur(p[1].into(), p[2].into(), i(p[3])?),
            ("speed", 5) => Form::Speed(p[1].into(), p[2].into(), p[3].into(), i(p[4])?),
            ("month", 4) => Form::Month(p[1].into(), i(p[2])?, i(p[3])?),
            ("dom", 3) => Form::Dom(p[1].into(), list(p[2])),
            ("sum", 3) => Form::Sum(p[1].into(), list(p[2])),
            ("imp", 5) => Form::Imp(p[1].into(), p[2].into(), p[3].into(), i(p[4])?),
            ("neg-unless", 4) if !p[3].is_empty() => Form::NegUnless(p[1].into(), p[2].into(), list(p[3])),
            ("neg-with", 3) if p[1] != p[2] => Form::NegWith(p[1].into(), p[2].into()),
            ("sum-if", 6) if !p[2].is_empty() && !p[5].is_empty() && (1..=2).contains(&list(p[3]).len()) && list(p[3]).iter().all(|z| list(p[2]).contains(z)) => {
                Form::SumIf(p[1].into(), list(p[2]), list(p[3]), p[4].into(), list(p[5]))
            }
            _ => return None,
        })
    }

    /// One accepted rule per family.
    pub fn family(&self) -> String {
        match self {
            Form::NotNull(c) => format!("notnull:{c}"),
            Form::Neg(c) => format!("neg:{c}"),
            Form::Thr(c, _) => format!("thr:{c}"),
            Form::Order(a, b) => format!("order:{a}:{b}"),
            Form::Dur(a, b, _) => format!("dur:{a}:{b}"),
            Form::Speed(a, b, d, _) => format!("speed:{a}:{b}:{d}"),
            Form::Month(c, _, _) => format!("month:{c}"),
            Form::Dom(c, _) => format!("dom:{c}"),
            Form::Sum(y, _) => format!("sum:{y}"),
            Form::Imp(c, v, d, _) => format!("imp:{c}={v}:{d}"),
            Form::NegUnless(d, _, _) | Form::NegWith(d, _) => format!("neg:{d}"),
            Form::SumIf(y, ..) => format!("sum:{y}"),
            Form::Idea(g, b) if g.is_exception() => b.family(),
            Form::Idea(g, b) => format!("idea:{}:{}", g.code(), b.family()),
        }
    }

    /// The key owner feedback is counted under (a value set changes the dom code, not its feedback).
    pub fn fb_key(&self) -> String {
        match self {
            Form::Dom(c, _) => format!("dom|{c}"),
            _ => self.code(),
        }
    }

    /// Grammar order inside a family: the smaller threshold first, then the code.
    pub fn order_key(&self) -> (i64, String) {
        let k = match self {
            Form::Thr(_, k) | Form::Dur(_, _, k) | Form::Speed(_, _, _, k) => *k,
            Form::Sum(_, s) => -(s.len() as i64),
            // the refinement wins a tie with `neg(d)` (same strictness and support)
            Form::NegUnless(..) | Form::NegWith(..) => -1,
            // the refinement wins a tie with any plain `sum(y, ..)`
            Form::SumIf(..) => -1000,
            // an own idea sorts like its body (the plain rule wins an exact tie)
            Form::Idea(_, b) => b.order_key().0,
            _ => 0,
        };
        (k, self.code())
    }

    pub fn columns(&self) -> Vec<&str> {
        match self {
            Form::NotNull(c) | Form::Neg(c) | Form::Thr(c, _) | Form::Month(c, _, _) | Form::Dom(c, _) => vec![c],
            Form::Order(a, b) | Form::Dur(a, b, _) => vec![a, b],
            Form::Speed(a, b, d, _) => vec![a, b, d],
            Form::Sum(y, s) => std::iter::once(y.as_str()).chain(s.iter().map(|x| x.as_str())).collect(),
            Form::Imp(c, _, d, _) => vec![c, d],
            Form::NegUnless(d, c, _) => vec![d, c],
            Form::NegWith(d, e) => vec![d, e],
            Form::SumIf(y, s, _, c, _) => std::iter::once(y.as_str()).chain(s.iter().map(|x| x.as_str())).chain(std::iter::once(c.as_str())).collect(),
            Form::Idea(g, b) => b.columns().into_iter().chain(std::iter::once(g.column())).collect(),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Form::NotNull(c) => format!("{c} is not NULL"),
            Form::Neg(c) => format!("{c} >= 0"),
            Form::Thr(c, k) => format!("{c} <= {k} (stored units)"),
            Form::Order(a, b) => format!("{a} <= {b}"),
            Form::Dur(a, b, h) => format!("{b} - {a} <= {h} h"),
            Form::Speed(a, b, d, m) => format!("{d} / ({b} - {a}) <= {m} mph"),
            Form::Month(c, y, m) => format!("{c} in {y:04}-{m:02}"),
            Form::Dom(c, v) => format!("{c} in {{{}}}", v.join(", ")),
            Form::Sum(y, s) => format!("|{y} - ({})| <= 0.01", s.join(" + ")),
            Form::Imp(c, v, d, k) => format!("{c} = {v} implies {d} = {}", super::table::dec2_text(*k)),
            Form::NegUnless(d, c, v) => format!("{d} >= 0 unless {c} in {{{}}}", v.join(", ")),
            Form::NegWith(d, e) => format!("{d} >= 0 unless {e} < 0"),
            Form::SumIf(y, s, z, c, v) => format!("|{y} - ({})| <= 0.01, without {} when {c} in {{{}}}", s.join(" + "), z.join(" and "), v.join(", ")),
            Form::Idea(g, b) => format!("{} {}", b.text(), g.text()),
        }
    }
}

fn month_bounds(y: i64, m: i64) -> (i64, i64) {
    let a = super::table::days_from_civil(y, m, 1) * 86_400;
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    (a, super::table::days_from_civil(ny, nm, 1) * 86_400)
}

/// A form bound to the columns of one table. None: a column is missing or has another type.
pub struct Bound {
    f: Form,
    idx: Vec<usize>,
    set: Vec<String>,
    lim: (i64, i64),
    /// S1 own ideas: the bound body (idx[0] is the guard column).
    inner: Option<Box<Bound>>,
}

pub fn bind(f: &Form, t: &Table) -> Option<Bound> {
    let ix = |c: &str, ok: &dyn Fn(Ty) -> bool| t.col(c).filter(|&i| ok(t.types[i]));
    let num = |ty: Ty| ty == Ty::Int || ty == Ty::Dec2;
    let ts = |ty: Ty| ty == Ty::Ts;
    let dec = |ty: Ty| ty == Ty::Dec2;
    let cat = |ty: Ty| ty == Ty::Int || ty == Ty::Str;
    let any = |_: Ty| true;
    if let Form::Idea(g, b) = f {
        let inner = Box::new(bind(b, t)?);
        let (gi, set) = match g {
            Guard::Eq(c, v) | Guard::Ne(c, v) => (ix(c, &cat)?, vec![v.clone()]),
            Guard::NonNeg(e) | Guard::Neg(e) => (ix(e, &num)?, vec![]),
            Guard::Out(c, v) => (ix(c, &cat)?, v.clone()),
        };
        return Some(Bound { f: f.clone(), idx: vec![gi], set, lim: (0, 0), inner: Some(inner) });
    }
    let (idx, set, lim) = match f {
        Form::NotNull(c) => (vec![ix(c, &any)?], vec![], (0, 0)),
        Form::Neg(c) | Form::Thr(c, _) => (vec![ix(c, &num)?], vec![], (0, 0)),
        Form::Order(a, b) | Form::Dur(a, b, _) => (vec![ix(a, &ts)?, ix(b, &ts)?], vec![], (0, 0)),
        Form::Speed(a, b, d, _) => (vec![ix(a, &ts)?, ix(b, &ts)?, ix(d, &dec)?], vec![], (0, 0)),
        Form::Month(c, y, m) => (vec![ix(c, &ts)?], vec![], month_bounds(*y, *m)),
        Form::Dom(c, v) => (vec![ix(c, &cat)?], v.clone(), (0, 0)),
        Form::Sum(y, s) => {
            let mut v = vec![ix(y, &dec)?];
            for c in s {
                v.push(ix(c, &dec)?);
            }
            (v, vec![], (0, 0))
        }
        Form::Imp(c, v, d, _) => (vec![ix(c, &cat)?, ix(d, &dec)?], vec![v.clone()], (0, 0)),
        Form::NegUnless(d, c, v) => (vec![ix(d, &num)?, ix(c, &cat)?], v.clone(), (0, 0)),
        Form::NegWith(d, e) => (vec![ix(d, &num)?, ix(e, &num)?], vec![], (0, 0)),
        Form::SumIf(y, s, z, c, v) => {
            // idx: y, the columns of S, then c; lim.0 = bit mask of the positions of Z in S
            let mut ids = vec![ix(y, &dec)?];
            for x in s {
                ids.push(ix(x, &dec)?);
            }
            ids.push(ix(c, &cat)?);
            let mut mask = 0i64;
            for zz in z {
                mask |= 1i64 << s.iter().position(|x| x == zz)?.min(62);
            }
            (ids, v.clone(), (mask, 0))
        }
        Form::Idea(..) => return None, // bound above
    };
    Some(Bound { f: f.clone(), idx, set, lim, inner: None })
}

impl Bound {
    /// (applies, violates) on row r.
    pub fn eval(&self, t: &Table, r: usize) -> (bool, bool) {
        let n = |k: usize| t.num(self.idx[k], r);
        match &self.f {
            Form::NotNull(_) => (true, t.is_null(self.idx[0], r)),
            Form::Neg(_) => match n(0) {
                Some(x) => (true, x < 0),
                None => (false, false),
            },
            Form::Thr(_, k) => match n(0) {
                Some(x) => (true, x > *k),
                None => (false, false),
            },
            Form::Order(..) => match (n(0), n(1)) {
                (Some(a), Some(b)) => (true, b < a),
                _ => (false, false),
            },
            Form::Dur(_, _, h) => match (n(0), n(1)) {
                (Some(a), Some(b)) => (true, b.saturating_sub(a) > h * 3600),
                _ => (false, false),
            },
            Form::Speed(_, _, _, m) => match (n(0), n(1), n(2)) {
                (Some(a), Some(b), Some(d)) if b > a => (true, (d as i128) * 36 > (*m as i128) * ((b - a) as i128)),
                _ => (false, false),
            },
            Form::Month(..) => match n(0) {
                Some(x) => (true, x < self.lim.0 || x >= self.lim.1),
                None => (false, false),
            },
            Form::Dom(..) => match t.cat(self.idx[0], r) {
                Some(v) => (true, self.set.binary_search(&v).is_err()),
                None => (false, false),
            },
            Form::Sum(..) => match n(0) {
                Some(y) => {
                    let s: i128 = self.idx[1..].iter().map(|&c| t.num(c, r).unwrap_or(0) as i128).sum();
                    (true, (y as i128 - s).abs() > 1)
                }
                None => (false, false),
            },
            Form::Imp(_, _, _, k) => match (t.cat(self.idx[0], r), t.num(self.idx[1], r)) {
                (Some(c), Some(d)) if c == self.set[0] => (true, d != *k),
                _ => (false, false),
            },
            Form::NegUnless(..) => match n(0) {
                Some(x) => (true, x < 0 && t.cat(self.idx[1], r).map_or(true, |c| self.set.binary_search(&c).is_err())),
                None => (false, false),
            },
            Form::NegWith(..) => match n(0) {
                Some(x) => (true, x < 0 && !n(1).map_or(false, |y| y < 0)),
                None => (false, false),
            },
            Form::Idea(g, _) => {
                let on = match g {
                    Guard::Eq(..) => t.cat(self.idx[0], r).map_or(false, |c| c == self.set[0]),
                    Guard::Ne(..) => t.cat(self.idx[0], r).map_or(true, |c| c != self.set[0]),
                    Guard::NonNeg(_) => !n(0).map_or(false, |y| y < 0),
                    Guard::Neg(_) => n(0).map_or(false, |y| y < 0),
                    Guard::Out(..) => t.cat(self.idx[0], r).map_or(true, |c| self.set.binary_search(&c).is_err()),
                };
                match (&self.inner, on) {
                    (Some(b), true) => b.eval(t, r),
                    _ => (false, false),
                }
            }
            Form::SumIf(..) => match n(0) {
                Some(y) => {
                    let k = self.idx.len() - 1;
                    let skip = t.cat(self.idx[k], r).map_or(false, |c| self.set.binary_search(&c).is_ok());
                    let s: i128 = self.idx[1..k].iter().enumerate().filter(|(j, _)| !(skip && (self.lim.0 >> (*j).min(62)) & 1 == 1)).map(|(_, &c)| t.num(c, r).unwrap_or(0) as i128).sum();
                    (true, (y as i128 - s).abs() > 1)
                }
                None => (false, false),
            },
        }
    }
}

/// Distinct values of categorical columns (Int or Str with at most MAX_CATEGORIES distinct non-null values,
/// each value 1..=32 characters of [A-Za-z0-9_.-]); None for other columns.
pub fn categories(t: &Table) -> Vec<Option<BTreeMap<String, u64>>> {
    (0..t.names.len())
        .map(|c| {
            if !(t.types[c] == Ty::Int || t.types[c] == Ty::Str) {
                return None;
            }
            let mut m: BTreeMap<String, u64> = BTreeMap::new();
            for r in 0..t.rows {
                if let Some(v) = t.cat(c, r) {
                    if v.is_empty() || v.len() > 32 || !v.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-') {
                        return None;
                    }
                    *m.entry(v).or_insert(0) += 1;
                    if m.len() > MAX_CATEGORIES {
                        return None;
                    }
                }
            }
            (!m.is_empty()).then_some(m)
        })
        .collect()
}

/// Forms proposed by profiling one table (bounded grammar; dom forms are built from pooled counts in `learn`).
pub fn propose(t: &Table, cats: &[Option<BTreeMap<String, u64>>]) -> Vec<Form> {
    let mut out = vec![];
    let names = &t.names;
    let lad = ladder();
    let tss: Vec<usize> = (0..names.len()).filter(|&c| t.types[c] == Ty::Ts).collect();
    let decs: Vec<usize> = (0..names.len()).filter(|&c| t.types[c] == Ty::Dec2).collect();
    for c in 0..names.len() {
        out.push(Form::NotNull(names[c].clone()));
        if t.types[c] == Ty::Int || t.types[c] == Ty::Dec2 {
            out.push(Form::Neg(names[c].clone()));
            for k in &lad {
                out.push(Form::Thr(names[c].clone(), *k));
            }
        }
    }
    for (i, &a) in tss.iter().enumerate() {
        for &b in &tss[i + 1..] {
            out.push(Form::Order(names[a].clone(), names[b].clone()));
            for h in DUR_HOURS {
                out.push(Form::Dur(names[a].clone(), names[b].clone(), h));
            }
            for &d in &decs {
                if names[d].to_ascii_lowercase().contains("distance") {
                    for m in SPEED_MPH {
                        out.push(Form::Speed(names[a].clone(), names[b].clone(), names[d].clone(), m));
                    }
                }
            }
        }
    }
    for &c in &tss {
        let mut by: BTreeMap<(i64, i64), u64> = BTreeMap::new();
        let mut n = 0u64;
        for r in 0..t.rows {
            if let Some(x) = t.num(c, r) {
                let (y, m, _) = crate::being::world_m3::source::civil(x.div_euclid(86_400));
                *by.entry((y, m)).or_insert(0) += 1;
                n += 1;
            }
        }
        if let Some(((y, m), k)) = by.iter().max_by_key(|(ym, k)| (**k, std::cmp::Reverse(**ym))) {
            if n > 0 && k * 1000 >= n * MONTH_SHARE_PM {
                out.push(Form::Month(names[c].clone(), *y, *m));
            }
        }
    }
    if decs.len() >= 3 {
        for &y in &decs {
            let mut s: Vec<String> = decs.iter().filter(|&&c| c != y).map(|&c| names[c].clone()).collect();
            s.sort();
            out.push(Form::Sum(names[y].clone(), s.clone()));
            for z in 0..s.len() {
                if s.len() > 2 {
                    let mut s2 = s.clone();
                    s2.remove(z);
                    out.push(Form::Sum(names[y].clone(), s2));
                }
            }
        }
    }
    for (c, cat) in cats.iter().enumerate() {
        let Some(cat) = cat else { continue };
        for (v, &cnt) in cat {
            if (cnt as usize) < IMP_MIN_ROWS {
                continue;
            }
            for &d in &decs {
                let mut m: BTreeMap<i64, u64> = BTreeMap::new();
                let mut n = 0u64;
                for r in 0..t.rows {
                    if t.cat(c, r).as_deref() == Some(v.as_str()) {
                        if let Some(x) = t.num(d, r) {
                            *m.entry(x).or_insert(0) += 1;
                            n += 1;
                        }
                    }
                }
                if let Some((k, kc)) = m.iter().max_by_key(|(k, c)| (**c, std::cmp::Reverse(**k))) {
                    if n as usize >= IMP_MIN_ROWS && kc * 1000 >= n * IMP_SHARE_PM {
                        out.push(Form::Imp(names[c].clone(), v.clone(), names[d].clone(), *k));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::table::parse_csv;

    #[test]
    fn codes_round_trip_and_the_m3b_forms_are_expressible() {
        let forms = [
            Form::Sum("total_amount".into(), vec!["Airport_fee".into(), "congestion_surcharge".into(), "extra".into(), "fare_amount".into()]),
            Form::Neg("fare_amount".into()),
            Form::Order("tpep_pickup_datetime".into(), "tpep_dropoff_datetime".into()),
            Form::Month("tpep_pickup_datetime".into(), 2024, 1),
            Form::NotNull("RatecodeID".into()),
            Form::Dom("RatecodeID".into(), (1..=6).map(|i| i.to_string()).collect()),
            Form::Imp("RatecodeID".into(), "2".into(), "fare_amount".into(), 7000),
            Form::Dur("tpep_pickup_datetime".into(), "tpep_dropoff_datetime".into(), 6),
            Form::Speed("tpep_pickup_datetime".into(), "tpep_dropoff_datetime".into(), "trip_distance".into(), 90),
            Form::Thr("trip_distance".into(), 10000),
        ];
        for f in &forms {
            assert_eq!(Form::from_code(&f.code()).as_ref(), Some(f), "{}", f.code());
        }
        assert!(ladder().contains(&10000));
        assert!(Form::from_code("bogus|x").is_none() && Form::from_code("thr|x|y").is_none());
        let t = parse_csv(b"p,d,dist,a,b,tot,cat\n2024-01-01 10:00:00,2024-01-01 10:30:00,1.00,1.00,2.00,3.00,2\n2024-01-01 10:00:00,2024-01-01 09:00:00,200.00,1.00,2.00,9.00,2\n", 10).unwrap();
        let ev = |f: &Form, r: usize| bind(f, &t).unwrap().eval(&t, r);
        assert_eq!(ev(&Form::Order("p".into(), "d".into()), 1), (true, true));
        assert_eq!(ev(&Form::Order("p".into(), "d".into()), 0), (true, false));
        assert_eq!(ev(&Form::Sum("tot".into(), vec!["a".into(), "b".into()]), 0), (true, false));
        assert_eq!(ev(&Form::Sum("tot".into(), vec!["a".into(), "b".into()]), 1), (true, true));
        assert_eq!(ev(&Form::Speed("p".into(), "d".into(), "dist".into(), 50), 0), (true, false));
        assert_eq!(ev(&Form::Speed("p".into(), "d".into(), "dist".into(), 50), 1), (false, false));
        assert_eq!(ev(&Form::Month("p".into(), 2024, 1), 0), (true, false));
        assert_eq!(ev(&Form::Month("p".into(), 2023, 12), 0), (true, true));
        assert!(bind(&Form::Neg("p".into()), &t).is_none());
        let cats = categories(&t);
        let p = propose(&t, &cats);
        assert!(p.contains(&Form::Order("p".into(), "d".into())));
        assert!(p.contains(&Form::Sum("tot".into(), vec!["a".into(), "b".into(), "dist".into()])));
        assert!(p.contains(&Form::Month("p".into(), 2024, 1)));
    }
}
