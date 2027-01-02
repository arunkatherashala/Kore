//! Proven data laws (docs/LAWS.md).
//!
//! A *law* is a rule about one table (a domain, a threshold, an implication, not-null, a threshold with an
//! exception set) written in the brain's rule codes (kore-self `live/forms.rs`). `KqlContext::register_laws`
//! verifies every law on every row of the table as it is registered *now* and keeps only the laws with zero
//! violating rows, bound to that exact table value (the `Arc<DataBlock>` address, kept alive by a `Weak`, plus
//! the row count and a content hash for the audit line). Any change to the table (re-register, INSERT, UPDATE,
//! DELETE, replace) builds a new `Arc`, so the old laws stop applying until they are registered again.
//!
//! Uses, all exact (`reason.rs`):
//! 1. contradiction: the WHERE clause (an AND of simple `column op literal` predicates) cannot hold on any row
//!    given the laws: the statement runs unchanged over an empty copy of the table (right aggregates over empty
//!    input: COUNT = 0, SUM = NULL; GROUP BY gives no rows) without scanning.
//! 2. implied predicates: a conjunct that the laws and the other conjuncts prove true on every row is dropped.
//!
//! Each statement records which laws it used (`KqlContext::last_laws_used`, `explain_laws`).
//!
//! Stored units (kore-self `live/table.rs`): an integer column is compared as is; a DOUBLE column is the brain's
//! Dec2 (hundredths), so `thr|fare_amount|20000` means `fare_amount <= 200.00` and `imp|..|mta_tax|50` means
//! `mta_tax = 0.50`. Domain, guard and implication-premise values are category text (integers in decimal).

mod reason;
mod verify;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Weak};

use kore_core::{DataBlock, KoreError};

use crate::ast::*;
use crate::executor::KqlContext;

/// The condition of an exception rule (`idea|<guard>|<body>`).
#[derive(Debug, Clone, PartialEq)]
pub enum Guard {
    /// `eq:c:v`: when c = v.
    Eq(String, String),
    /// `ne:c:v`: unless c = v (c != v or c is NULL).
    Ne(String, String),
    /// `out:c:v1;v2`: unless c in {v..} (c not in the set or c is NULL).
    Out(String, Vec<String>),
}

/// One candidate law in the brain's code language (supported subset).
#[derive(Debug, Clone, PartialEq)]
pub enum Law {
    /// `notnull|c`: no row has c NULL.
    NotNull(String),
    /// `neg|c`: c >= 0 or NULL.
    Neg(String),
    /// `thr|c|X`: c <= X (stored units) or NULL.
    Thr(String, i64),
    /// `dom|c|a;b`: c in {a, b} or NULL.
    Dom(String, Vec<String>),
    /// `imp|A|a|B|b`: A = a implies B = b (stored units) or B NULL.
    Imp(String, String, String, i64),
    /// `idea|guard|thr~c~X` or `idea|guard|neg~c`: the body (a Thr or Neg) holds on every row where the guard holds.
    Idea(Guard, Box<Law>),
}

impl Guard {
    pub fn code(&self) -> String {
        match self {
            Guard::Eq(c, v) => format!("eq:{c}:{v}"),
            Guard::Ne(c, v) => format!("ne:{c}:{v}"),
            Guard::Out(c, v) => format!("out:{c}:{}", v.join(";")),
        }
    }
    fn parse(s: &str) -> Result<Guard, String> {
        let p: Vec<&str> = s.split(':').collect();
        let ok = |x: &str| !x.is_empty();
        match (p.first().copied().unwrap_or(""), p.len()) {
            ("eq", 3) if ok(p[1]) && ok(p[2]) => Ok(Guard::Eq(p[1].into(), p[2].into())),
            ("ne", 3) if ok(p[1]) && ok(p[2]) => Ok(Guard::Ne(p[1].into(), p[2].into())),
            ("out", 3) if ok(p[1]) && ok(p[2]) => {
                let v: Vec<String> = p[2].split(';').map(str::to_string).collect();
                if v.iter().any(|x| x.is_empty()) {
                    return Err(format!("bad guard `{s}`"));
                }
                Ok(Guard::Out(p[1].into(), v))
            }
            ("nn", _) | ("ng", _) => Err(format!("guard `{s}` is not supported (sign guards)")),
            _ => Err(format!("bad guard `{s}`")),
        }
    }
}

impl Law {
    /// Parse one brain rule code. `Err` names why the code is not a supported law.
    pub fn parse(code: &str) -> Result<Law, String> {
        let p: Vec<&str> = code.trim().split('|').collect();
        let int = |s: &str| s.parse::<i64>().map_err(|_| format!("`{s}` is not an integer"));
        let col = |s: &str| if s.is_empty() { Err("empty column name".to_string()) } else { Ok(s.to_string()) };
        match (p[0], p.len()) {
            ("notnull", 2) => Ok(Law::NotNull(col(p[1])?)),
            ("neg", 2) => Ok(Law::Neg(col(p[1])?)),
            ("thr", 3) => Ok(Law::Thr(col(p[1])?, int(p[2])?)),
            ("dom", 3) => {
                let v: Vec<String> = p[2].split(';').map(str::to_string).collect();
                if v.iter().any(|x| x.is_empty()) {
                    return Err("empty domain value".into());
                }
                Ok(Law::Dom(col(p[1])?, v))
            }
            ("imp", 5) => Ok(Law::Imp(col(p[1])?, p[2].to_string(), col(p[3])?, int(p[4])?)),
            ("idea", 3) => {
                let g = Guard::parse(p[1])?;
                let b: Vec<&str> = p[2].split('~').collect();
                let body = match (b[0], b.len()) {
                    ("thr", 3) => Law::Thr(col(b[1])?, int(b[2])?),
                    ("neg", 2) => Law::Neg(col(b[1])?),
                    (k, _) => return Err(format!("idea body `{k}` is not supported (only thr, neg)")),
                };
                Ok(Law::Idea(g, Box::new(body)))
            }
            (k @ ("dur" | "month" | "order" | "speed" | "sum" | "neg-with" | "neg-unless" | "sum-if"), _) => {
                Err(format!("form `{k}` is not supported in v1 (no exact single-column predicate)"))
            }
            _ => Err(format!("unknown or malformed code `{code}`")),
        }
    }

    /// The brain code of this law.
    pub fn code(&self) -> String {
        match self {
            Law::NotNull(c) => format!("notnull|{c}"),
            Law::Neg(c) => format!("neg|{c}"),
            Law::Thr(c, k) => format!("thr|{c}|{k}"),
            Law::Dom(c, v) => format!("dom|{c}|{}", v.join(";")),
            Law::Imp(a, v, b, k) => format!("imp|{a}|{v}|{b}|{k}"),
            Law::Idea(g, b) => {
                let body = match b.as_ref() {
                    Law::Thr(c, k) => format!("thr~{c}~{k}"),
                    Law::Neg(c) => format!("neg~{c}"),
                    other => other.code(),
                };
                format!("idea|{}|{body}", g.code())
            }
        }
    }
}

impl fmt::Display for Law {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.code())
    }
}

/// What `register_laws` did.
#[derive(Debug, Clone, Default)]
pub struct LawRegistration {
    pub table: String,
    pub rows: usize,
    /// Content hash of the table at verification (audit; validity itself is tied to the exact table value).
    pub content_hash: u64,
    /// Laws that hold on every row: kept and usable.
    pub accepted: Vec<String>,
    /// (code, violating rows, first violating row) for laws that do not hold exactly: never used.
    pub rejected: Vec<(String, u64, Option<usize>)>,
    /// (code, reason): codes that are not supported laws or do not fit the table's columns/types.
    pub unsupported: Vec<(String, String)>,
    pub verify_ms: f64,
}

/// Verified laws of one table value.
#[derive(Clone)]
pub(crate) struct TableLaws {
    /// The exact table value the laws were verified on. A `Weak` keeps the allocation reserved, so the address
    /// cannot be reused by another block while this entry exists (same scheme as `dateaccel`).
    block: Weak<DataBlock>,
    rows: usize,
    hash: u64,
    laws: Vec<reason::RLaw>,
}

/// Laws per table, held by `KqlContext` (in memory only, no on-disk state).
#[derive(Clone, Default)]
pub struct LawStore {
    tables: HashMap<String, TableLaws>,
    disabled: bool,
}

impl LawStore {
    pub(crate) fn is_idle(&self) -> bool {
        self.disabled || self.tables.is_empty()
    }
}

thread_local! {
    static LAST_USED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn set_last(v: Vec<String>) {
    LAST_USED.with(|c| *c.borrow_mut() = v);
}

impl KqlContext {
    /// Verify each law on every row of `table` as registered now and keep those that hold exactly (replacing any
    /// laws registered for it before). Laws that do not hold, do not parse, or do not fit the columns are
    /// reported and never used.
    pub fn register_laws(&mut self, table: &str, laws: Vec<Law>) -> Result<LawRegistration, KoreError> {
        let t0 = std::time::Instant::now();
        let (_, key, arc) = self
            .laws_table_entry(table)
            .ok_or_else(|| KoreError::InvalidArgument(format!("register_laws: table '{table}' not found")))?;
        let (key, arc) = (key.to_string(), arc.clone());
        let mut reg = LawRegistration { table: key.clone(), rows: arc.num_rows, ..Default::default() };
        let mut kept = Vec::new();
        for law in laws {
            let code = law.code();
            match verify::bind(&law, &arc) {
                Err(why) => reg.unsupported.push((code, why)),
                Ok(bound) => {
                    let (bad, first) = verify::violations(&bound, &arc);
                    if bad == 0 {
                        if let Some(r) = reason::RLaw::from_bound(&bound, code.clone(), &arc) {
                            kept.push(r);
                        }
                        reg.accepted.push(code);
                    } else {
                        reg.rejected.push((code, bad, first));
                    }
                }
            }
        }
        reg.content_hash = verify::content_hash(&arc);
        reg.verify_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let entry = TableLaws { block: Arc::downgrade(&arc), rows: arc.num_rows, hash: reg.content_hash, laws: kept };
        self.laws.tables.insert(key.to_ascii_lowercase(), entry);
        Ok(reg)
    }

    /// `register_laws` from brain rule codes; codes that do not parse go to `unsupported`.
    pub fn register_law_codes(&mut self, table: &str, codes: &[&str]) -> Result<LawRegistration, KoreError> {
        let mut laws = Vec::new();
        let mut bad = Vec::new();
        for c in codes {
            match Law::parse(c) {
                Ok(l) => laws.push(l),
                Err(why) => bad.push((c.trim().to_string(), why)),
            }
        }
        let mut reg = self.register_laws(table, laws)?;
        bad.extend(reg.unsupported.drain(..));
        reg.unsupported = bad;
        Ok(reg)
    }

    /// Codes of the laws usable now on `table` (empty when none were registered or the table changed since).
    pub fn laws_of(&self, table: &str) -> Vec<String> {
        match valid_laws(self, table) {
            Some(t) => t.laws.iter().map(|l| l.code.clone()).collect(),
            None => Vec::new(),
        }
    }

    /// Forget the laws of `table`.
    pub fn clear_laws(&mut self, table: &str) {
        self.laws.tables.remove(&table.to_ascii_lowercase());
    }

    /// Turn the use of laws on or off (registration is unaffected). On by default.
    pub fn set_laws_enabled(&mut self, on: bool) {
        self.laws.disabled = !on;
    }

    /// The laws the last statement on this thread used, one audit line each (empty: none used).
    pub fn last_laws_used(&self) -> Vec<String> {
        LAST_USED.with(|c| c.borrow().clone())
    }

    /// What the laws would do to `sql`, without running it (empty: nothing).
    pub fn explain_laws(&self, sql: &str) -> Result<Vec<String>, KoreError> {
        let q = crate::parser::parse_query_opts(sql.trim(), self.dquote_strings())?;
        Ok(analyse(&q, self).map(|p| p.report).unwrap_or_default())
    }
}

/// The table's laws when they were verified on exactly the value registered now.
fn valid_laws<'a>(ctx: &'a KqlContext, table: &str) -> Option<&'a TableLaws> {
    let t = ctx.laws.tables.get(&table.to_ascii_lowercase())?;
    let (_, _, arc) = ctx.laws_table_entry(table)?;
    (std::ptr::eq(t.block.as_ptr(), Arc::as_ptr(arc)) && t.block.strong_count() > 0 && t.rows == arc.num_rows)
        .then_some(t)
}

struct Plan {
    /// None: the WHERE contradicts the laws (run over an empty copy). Some: the new WHERE.
    new_where: Option<Option<Expr>>,
    report: Vec<String>,
}

/// The `[engine-laws]` hook (executor `query_statement`): the statement to run and, for a contradiction, the
/// context holding an empty copy of the table. Returns the input unchanged when no law applies.
pub(crate) fn plan(query: Arc<Query>, ctx: &KqlContext) -> (Arc<Query>, Option<KqlContext>) {
    if ctx.laws.is_idle() {
        LAST_USED.with(|c| {
            if !c.borrow().is_empty() {
                c.borrow_mut().clear()
            }
        });
        return (query, None);
    }
    let Some(p) = analyse(&query, ctx) else {
        set_last(Vec::new());
        return (query, None);
    };
    set_last(p.report);
    let body = query.body.as_ref().expect("checked by analyse");
    match p.new_where {
        Some(w) => {
            let mut q = (*query).clone();
            q.body.as_mut().expect("checked").where_clause = w;
            (Arc::new(q), None)
        }
        None => {
            let (in_tables, key, arc) = ctx.laws_table_entry(&body.from.name).expect("checked by analyse");
            let empty = verify::empty_like(arc);
            let key = key.to_string();
            let mut c2 = ctx.clone();
            c2.laws_swap_table(in_tables, &key, Arc::new(empty));
            (query, Some(c2))
        }
    }
}

/// Shape checks, then the law reasoning on the WHERE conjuncts.
fn analyse(query: &Query, ctx: &KqlContext) -> Option<Plan> {
    if ctx.laws.disabled || !query.ctes.is_empty() || !query.set_ops.is_empty() {
        return None;
    }
    let s = query.body.as_ref()?;
    let w = s.where_clause.as_ref()?;
    if s.from.subquery.is_some()
        || s.from.values.is_some()
        || s.from.push_filter.is_some()
        || !s.joins.is_empty()
        || !s.lateral_views.is_empty()
        || s.pivot.is_some()
        || s.unpivot.is_some()
        || !s.set_ops.is_empty()
    {
        return None;
    }
    if ctx.view_sql(&s.from.name).is_some() {
        return None;
    }
    let mut subq = false;
    crate::ast_walk::walk_query(query, false, &mut |e| {
        if matches!(
            e,
            Expr::ScalarSubquery(_) | Expr::InSubquery { .. } | Expr::Exists { .. } | Expr::QuantSubquery { .. }
        ) {
            subq = true;
        }
    });
    if subq {
        return None;
    }
    let tl = valid_laws(ctx, &s.from.name)?;
    if tl.laws.is_empty() {
        return None;
    }
    let (_, key, arc) = ctx.laws_table_entry(&s.from.name)?;
    let aliases: Vec<String> = s
        .projections
        .iter()
        .filter_map(|p| match p {
            Projection::Expr { expr, alias: Some(a) } if !matches!(expr, Expr::Col(c) if c.eq_ignore_ascii_case(a)) => {
                Some(a.to_ascii_lowercase())
            }
            _ => None,
        })
        .collect();
    let mut conj = Vec::new();
    flatten_and(w, &mut conj);
    let qual = s.from.alias.as_deref().unwrap_or(&s.from.name);
    let mut atoms = Vec::with_capacity(conj.len());
    for c in &conj {
        // every conjunct must be a simple `column op literal` predicate (no expression that could fail at run time)
        let a = reason::atom(c, arc, qual, &s.from.name)?;
        if aliases.iter().any(|x| x.eq_ignore_ascii_case(&arc.columns[a.col].name)) {
            return None;
        }
        atoms.push(a);
    }
    let audit = |code: &str| format!("law {code} (table {key}, {} rows, content {:016x})", tl.rows, tl.hash);
    if let Some(used) = reason::contradiction(&tl.laws, &atoms, arc) {
        let mut report: Vec<String> = used.iter().map(|&i| audit(&tl.laws[i].code)).collect();
        report.push("laws: WHERE contradicts the verified laws: no row can match; the statement ran over an empty copy of the table (no scan)".into());
        return Some(Plan { new_where: None, report });
    }
    let drops = reason::implied(&tl.laws, &atoms, arc);
    if drops.is_empty() {
        return None;
    }
    let mut report = Vec::new();
    let mut keep: Vec<Expr> = Vec::new();
    for (i, c) in conj.iter().enumerate() {
        match drops.iter().find(|(k, _)| *k == i) {
            Some((_, used)) => {
                for &u in used {
                    report.push(audit(&tl.laws[u].code));
                }
                report.push(format!(
                    "laws: dropped `{}`: always true given the laws above and the other conjuncts",
                    crate::ast_walk::expr_sql(c)
                ));
            }
            None => keep.push((*c).clone()),
        }
    }
    let new_where =
        keep.into_iter().reduce(|a, b| Expr::BinOp { op: BinOpKind::And, left: Box::new(a), right: Box::new(b) });
    Some(Plan { new_where: Some(new_where), report })
}

fn flatten_and<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    match e {
        Expr::BinOp { op: BinOpKind::And, left, right } => {
            flatten_and(left, out);
            flatten_and(right, out);
        }
        other => out.push(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brain_codes_round_trip() {
        for c in [
            "notnull|a",
            "neg|a",
            "thr|a|200",
            "dom|a|1;2;99",
            "imp|a|2|b|0",
            "idea|eq:a:1|thr~b~2000",
            "idea|ne:a:1|thr~b~10",
            "idea|out:a:264;265|thr~b~20000",
            "idea|out:a:193|neg~b",
        ] {
            assert_eq!(Law::parse(c).unwrap().code(), c);
        }
        for c in [
            "dur|a|b|4",
            "month|a|2024|1",
            "order|a|b",
            "speed|a|b|c|50",
            "neg-with|a|b",
            "idea|eq:a:1|sum~t~x;y",
            "idea|nn:a|thr~b~1",
            "thr|a|x",
            "bogus",
        ] {
            assert!(Law::parse(c).is_err(), "{c}");
        }
    }
}
