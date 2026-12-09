//! Live folder checker (week 1, docs/live_design.md): polls one opted-in folder, checks each new CSV / Parquet
//! file with the rules it has accepted from evidence, logs every finding with its citations, asks the owner a
//! few questions a day and learns from the answers. Rule-based only: no language model, no network.
//!
//! * `table.rs`: untrusted file parsing under caps; `forms.rs`: the bounded rule grammar;
//! * `learn.rs`: the state folded from the log and the rule decisions (pure);
//! * `check_table` below: findings, evidence and questions of one file (pure: the same function serves the
//!   loop and the replay);
//! * `run.rs`: the gate and the polling loop; `report.rs`: report, why, feedback and replay.

pub(crate) mod batch;
pub mod forms;
pub mod learn;
pub mod report;
pub mod run;
pub mod table;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod demo;
#[cfg(test)]
mod s3_bench;

use forms::{bind, categories, propose, Bound, Form, Guard};
use learn::{State, MAX_FORMS, NEAR_FACTOR, VIOL_PM};
use std::collections::{BTreeMap, BTreeSet};
use table::Table;

pub fn short_hash(parts: &[&str], n: usize) -> String {
    let j = parts.join("|");
    crate::versioned::sha256_hex(&[j.as_bytes()])[..n].to_string()
}

pub fn finding_id(sha: &str, row: u64, family: &str) -> String {
    format!("F{}", short_hash(&[sha, &row.to_string(), family], 12))
}

pub fn question_id(sha: &str, row: u64, kind: &str, day: &str) -> String {
    format!("Q{}", short_hash(&[sha, &row.to_string(), kind, day], 12))
}

#[derive(Debug, Clone, PartialEq)]
pub struct QPlan {
    pub id: String,
    /// finding | row
    pub kind: String,
    pub random: bool,
    pub target: String,
    pub row: u64,
    pub firing: Vec<String>,
    /// Finding questions: every accepted rule that fired on the row, as (finding id, code), rule 1 = the target
    /// (Week 2 answers per rule; only logged findings, so each listed rule can be answered by its finding id).
    pub rules: Vec<(String, String)>,
    pub seed: String,
    pub draw: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Check {
    /// (code, applicable rows, violating rows), sorted by code (dom forms are not here: see `values`).
    pub evidence: Vec<(String, u64, u64)>,
    /// (column, value, count) of categorical columns.
    pub values: Vec<(String, String, u64)>,
    /// Logged findings: (row, family, code, rev id), sorted by (row, family).
    pub findings: Vec<(u64, String, String, String)>,
    pub findings_total: u64,
    /// family -> rows flagged in this file.
    pub per_family: BTreeMap<String, u64>,
    pub questions: Vec<QPlan>,
    pub forms_evaluated: u64,
    pub new_forms: u64,
    pub unflagged: u64,
    /// Week 2 `live_neg_unless`: true when the counts below were taken (file header `negu=on`).
    pub negu: bool,
    /// (d, c, value of c or "" for NULL, rows with d < 0): the categorical values on the negative rows of d.
    pub negs: Vec<(String, String, String, u64)>,
    /// Week 2 `live_neg_with`: true when the counts below were taken (file header `negw=on`).
    pub negw: bool,
    /// (d, e, rows with d < 0 and e < 0), e another number column; pairs with 0 rows are left out.
    pub negw_counts: Vec<(String, String, u64)>,
    /// Week 2 `live_sum_if`: true when the counts below were taken (file header `sumif=on`).
    pub sumif: bool,
    /// (sum code, z, c, value of c, rows, violations of the sum, violations of the sum without z).
    pub sum_counts: Vec<(String, String, String, String, u64, u64, u64)>,
    /// S1 own ideas (`live_idea_search`): true when the brain searched this file for own ideas (header `idea=on`).
    pub idea: bool,
    /// Own-idea rules first written in this file (also counted in `new_forms`).
    pub ideas_new: u64,
    /// S1b (`live_idea_sets`): value-set conditions searched too (header `sets=on`).
    pub sets: bool,
    /// The codes of the new own ideas of this file (S1c back-check), sorted.
    pub idea_codes: Vec<String>,
}

impl Check {
    pub fn energy(&self, rows: u64) -> u64 {
        1 + rows.saturating_mul(self.forms_evaluated) / 1000
    }
}

pub const MAX_FIRING: usize = 200;
/// At most this many `U|` count lines per file (`live_neg_unless`).
pub const MAX_NEG_LINES: usize = 4000;

/// `sum-if` counts of one file: for every `sum` form whose violation share here is between 1% and 50%, for every set
/// Z of 1 or 2 columns of its S and every categorical column c: per value of c the rows and the violations with and
/// without Z (Z written as its sorted columns joined by `;`).
fn sum_counts(t: &Table, cats: &[Option<BTreeMap<String, u64>>], evidence: &[(String, u64, u64)], out: &mut Vec<(String, String, String, String, u64, u64, u64)>) {
    for (code, n, v) in evidence {
        let Some(Form::Sum(y, s)) = Form::from_code(code) else { continue };
        if *n == 0 || *v * 100 < *n || *v * 2 > *n {
            continue;
        }
        let (Some(yi), Some(si)) = (t.col(&y), s.iter().map(|c| t.col(c)).collect::<Option<Vec<usize>>>()) else { continue };
        let mut zsets: Vec<Vec<usize>> = (0..s.len()).map(|a| vec![a]).collect();
        for a in 0..s.len() {
            for b in a + 1..s.len() {
                zsets.push(vec![a, b]);
            }
        }
        for zs in &zsets {
            let z = zs.iter().map(|&k| s[k].as_str()).collect::<Vec<_>>().join(";");
            for (c, m) in cats.iter().enumerate() {
                if m.is_none() || c == yi || si.contains(&c) {
                    continue;
                }
                let mut by: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
                for r in 0..t.rows {
                    let (Some(yv), Some(cv)) = (t.num(yi, r), t.cat(c, r)) else { continue };
                    let full: i128 = si.iter().map(|&k| t.num(k, r).unwrap_or(0) as i128).sum();
                    let minus = full - zs.iter().map(|&k| t.num(si[k], r).unwrap_or(0) as i128).sum::<i128>();
                    let e = by.entry(cv).or_insert((0, 0, 0));
                    e.0 += 1;
                    e.1 += ((yv as i128 - full).abs() > 1) as u64;
                    e.2 += ((yv as i128 - minus).abs() > 1) as u64;
                }
                for (val, (rn, vf, vm)) in by {
                    if out.len() >= MAX_NEG_LINES {
                        return;
                    }
                    out.push((code.clone(), z.clone(), t.names[c].clone(), val, rn, vf, vm));
                }
            }
        }
    }
}

/// S1 own ideas: at most this many new own-idea rules per file.
pub const MAX_IDEAS_PER_FILE: usize = 200;
/// A plain rule is looked at when it breaks on at least this many rows and on at most 50% of its rows.
pub const IDEA_MIN_BREAKS: u64 = 3;
/// At most this many breaking rows are kept per rule (rules with more are not looked at).
pub const IDEA_MAX_BREAKS: usize = 2000;
/// A condition explains the breaks when it holds on at least 90% of them.
pub const IDEA_EXPLAIN_PCT: u64 = 90;
/// Outside the condition the rule must break on at most 2 per mille of its rows to be proposed.
pub const IDEA_OUTSIDE_PM: u64 = 2;
/// A sum body on the rows of a condition may drop at most this many columns.
pub const IDEA_MAX_DROP: usize = 3;
/// S1b value sets: at most this many values, each on at least IDEA_SET_MIN_ROWS breaking rows, explaining at least
/// IDEA_SET_EXPLAIN_PCT of the breaks; the set's share of breaks is at least IDEA_SET_LIFT times its share of rows.
pub const IDEA_SET_MAX: usize = 3;
pub const IDEA_SET_MIN_ROWS: u64 = 2;
pub const IDEA_SET_EXPLAIN_PCT: u64 = 70;
pub const IDEA_SET_LIFT: u64 = 10;

/// A value a set condition may name (the same characters as a categorical value).
fn set_value_ok(v: &str) -> bool {
    !v.is_empty() && v.len() <= 32 && v.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-')
}

/// S1b: the value-set exception for one breaking rule and one column: `c not in {v..}`, or None.
fn set_idea(t: &Table, c: usize, is_cat: bool, body: &Form, n: u64, rows: &[usize]) -> Option<Form> {
    let v = rows.len() as u64;
    let mut by: BTreeMap<String, u64> = BTreeMap::new();
    for &r in rows {
        if let Some(val) = t.cat(c, r) {
            *by.entry(val).or_insert(0) += 1;
        }
    }
    let mut vals: Vec<(String, u64)> = by.into_iter().filter(|(val, k)| *k >= IDEA_SET_MIN_ROWS && set_value_ok(val)).collect();
    // more breaking rows first; between equal counts the value on fewer rows of the file (it explains more)
    let rows_of = |val: &str| (0..t.rows).filter(|&r| t.cat(c, r).as_deref() == Some(val)).count();
    let mut vals: Vec<(String, u64, usize)> = vals.into_iter().map(|(val, k)| { let m = rows_of(&val); (val, k, m) }).collect();
    vals.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)).then(a.0.cmp(&b.0)));
    let mut set: Vec<String> = Vec::new();
    let mut inside = 0u64;
    for (val, k, _) in vals.into_iter().take(IDEA_SET_MAX) {
        set.push(val);
        inside += k;
        if inside * 100 >= v * IDEA_SET_EXPLAIN_PCT {
            break;
        }
    }
    if inside * 100 < v * IDEA_SET_EXPLAIN_PCT || (is_cat && set.len() == 1) {
        return None;
    }
    set.sort();
    let n_set = (0..t.rows).filter(|&r| t.cat(c, r).map_or(false, |x| set.binary_search(&x).is_ok())).count() as u64;
    // the set must be rare among the rule's rows and much more common among its breaks
    if n_set * 2 > n || inside * n < IDEA_SET_LIFT * n_set * v {
        return None;
    }
    let outside_n = n.saturating_sub(n_set);
    if outside_n == 0 || (v - inside) * 1000 > outside_n * IDEA_OUTSIDE_PM {
        return None;
    }
    Some(Form::Idea(Guard::Out(t.names[c].clone(), set), Box::new(body.clone())))
}

/// The smallest threshold of the ladder that at most 1 per mille of `xs` exceeds.
fn ladder_cover(xs: &[i64]) -> Option<i64> {
    if xs.is_empty() {
        return None;
    }
    forms::ladder().into_iter().find(|k| (xs.iter().filter(|&&x| x > *k).count() as u64) * 1000 <= xs.len() as u64 * learn::SEL_PM)
}

/// The best set Z (1..=IDEA_MAX_DROP columns of S) for `y = sum (S without Z)` on the rows `rows`: (Z, breaks).
fn best_drop(t: &Table, y: usize, s: &[(String, usize)], rows: &[usize]) -> Option<(Vec<String>, u64)> {
    let mut best: Option<(u64, usize, Vec<String>)> = None;
    let k = s.len().min(20);
    for mask in 1u32..(1u32 << k) {
        let z = mask.count_ones() as usize;
        if z > IDEA_MAX_DROP || z >= k {
            continue;
        }
        let mut v = 0u64;
        for &r in rows {
            let Some(yv) = t.num(y, r) else { continue };
            let sum: i128 = s.iter().enumerate().filter(|(j, _)| (mask >> j) & 1 == 0).map(|(_, (_, c))| t.num(*c, r).unwrap_or(0) as i128).sum();
            v += ((yv as i128 - sum).abs() > 1) as u64;
        }
        if best.as_ref().map_or(true, |b| (v, z) < (b.0, b.1)) {
            let names: Vec<String> = s.iter().enumerate().filter(|(j, _)| (mask >> j) & 1 == 1).map(|(_, (n, _))| n.clone()).collect();
            best = Some((v, z, names));
        }
    }
    best.map(|(v, _, z)| (z, v))
}

/// S1 own ideas: for each plain rule (`thr`, `neg`, `sum`) that breaks on a few rows of this file, search the
/// condition that holds on at least 90% of its breaking rows (a categorical value, or a negative number column),
/// then build new rules from the pieces: the rule unless the condition, and on the rows of the condition a body
/// fitted there (a threshold from the ladder, or the sum without the columns that make it hold). Pure, sorted.
pub fn own_ideas(t: &Table, cats: &[Option<BTreeMap<String, u64>>], broken: &BTreeMap<String, (u64, Vec<usize>)>) -> Vec<Form> {
    own_ideas_with(t, cats, broken, false)
}

/// `sets`: S1b (`live_idea_sets`), also the value-set exceptions `c not in {v..}` (docs/live_design.md).
pub fn own_ideas_with(t: &Table, cats: &[Option<BTreeMap<String, u64>>], broken: &BTreeMap<String, (u64, Vec<usize>)>, sets: bool) -> Vec<Form> {
    own_ideas_min(t, cats, broken, sets, IDEA_MIN_BREAKS)
}

/// `min_breaks`: the fewest rows to explain (S1: IDEA_MIN_BREAKS; S3, rows the owner answered "wrong": 2).
pub fn own_ideas_min(t: &Table, cats: &[Option<BTreeMap<String, u64>>], broken: &BTreeMap<String, (u64, Vec<usize>)>, sets: bool, min_breaks: u64) -> Vec<Form> {
    let mut out: BTreeSet<Form> = BTreeSet::new();
    let nums: Vec<usize> = (0..t.names.len()).filter(|&c| t.types[c] == table::Ty::Int || t.types[c] == table::Ty::Dec2).collect();
    for (code, (n, rows)) in broken {
        let Some(body) = Form::from_code(code) else { continue };
        if !matches!(body, Form::Thr(..) | Form::Neg(_) | Form::Sum(..)) {
            continue;
        }
        let v = rows.len() as u64;
        // a threshold is looked at only while it breaks on at most 5% of its rows (the ladder repeats the same rows)
        if v < min_breaks || v * 2 > *n || (matches!(body, Form::Thr(..)) && v * 20 > *n) {
            continue;
        }
        let used: Vec<String> = body.columns().iter().map(|c| c.to_string()).collect();
        // a categorical condition: the value that holds on the most breaking rows
        for (c, m) in cats.iter().enumerate() {
            let Some(m) = m else { continue };
            if used.contains(&t.names[c]) {
                continue;
            }
            let mut by: BTreeMap<String, u64> = BTreeMap::new();
            for &r in rows {
                if let Some(val) = t.cat(c, r) {
                    *by.entry(val).or_insert(0) += 1;
                }
            }
            let Some((val, inside)) = by.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0))) else { continue };
            if inside * 100 < v * IDEA_EXPLAIN_PCT {
                continue;
            }
            let n_val = m.get(&val).copied().unwrap_or(0);
            // a condition that holds on most rows explains nothing (it is just common)
            if n_val * 2 > *n {
                continue;
            }
            let outside_n = n.saturating_sub(n_val);
            if outside_n == 0 || (v - inside) * 1000 > outside_n * IDEA_OUTSIDE_PM {
                continue;
            }
            out.insert(Form::Idea(Guard::Ne(t.names[c].clone(), val.clone()), Box::new(body.clone())));
            let sub: Vec<usize> = (0..t.rows).filter(|&r| t.cat(c, r).as_deref() == Some(val.as_str())).collect();
            match &body {
                Form::Thr(x, _) => {
                    let Some(xi) = t.col(x) else { continue };
                    let xs: Vec<i64> = sub.iter().filter_map(|&r| t.num(xi, r)).collect();
                    if let Some(k2) = ladder_cover(&xs) {
                        out.insert(Form::Idea(Guard::Eq(t.names[c].clone(), val.clone()), Box::new(Form::Thr(x.clone(), k2))));
                    }
                }
                Form::Sum(y, s) => {
                    let (Some(yi), Some(si)) = (t.col(y), s.iter().map(|x| t.col(x).map(|i| (x.clone(), i))).collect::<Option<Vec<_>>>()) else { continue };
                    if let Some((z, bv)) = best_drop(t, yi, &si, &sub) {
                        if bv * 100 <= sub.len() as u64 {
                            let rest: Vec<String> = s.iter().filter(|x| !z.contains(x)).cloned().collect();
                            out.insert(Form::Idea(Guard::Eq(t.names[c].clone(), val.clone()), Box::new(Form::Sum(y.clone(), rest))));
                        }
                    }
                }
                _ => {}
            }
        }
        // a sign condition: another number column that is negative on the breaking rows
        for &e in &nums {
            if used.contains(&t.names[e]) {
                continue;
            }
            let inside = rows.iter().filter(|&&r| t.num(e, r).map_or(false, |y| y < 0)).count() as u64;
            if inside * 100 < v * IDEA_EXPLAIN_PCT {
                continue;
            }
            let n_neg = (0..t.rows).filter(|&r| t.num(e, r).map_or(false, |y| y < 0)).count() as u64;
            if n_neg * 2 > *n {
                continue;
            }
            let outside_n = n.saturating_sub(n_neg);
            if outside_n == 0 || (v - inside) * 1000 > outside_n * IDEA_OUTSIDE_PM {
                continue;
            }
            out.insert(Form::Idea(Guard::NonNeg(t.names[e].clone()), Box::new(body.clone())));
        }
        if sets {
            for c in 0..t.names.len() {
                if !(t.types[c] == table::Ty::Int || t.types[c] == table::Ty::Str) || used.contains(&t.names[c]) {
                    continue;
                }
                if let Some(f) = set_idea(t, c, cats.get(c).map_or(false, |m| m.is_some()), &body, *n, rows) {
                    out.insert(f);
                }
            }
        }
    }
    out.into_iter().collect()
}

/// S3: the fewest rows of one rule in one file answered "wrong" that the brain tries to explain.
pub const WRONG_MIN_ROWS: usize = 2;

/// S3 (`live_learn_from_wrong`): the rows of file `sha` the owner answered "wrong" per rule code (findings of that
/// file whose answer is "wrong"), sorted; only rules with at least WRONG_MIN_ROWS rows.
pub fn wrong_rows(st: &State, sha: &str) -> BTreeMap<String, Vec<u64>> {
    let mut m: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for f in st.findings.values().filter(|f| f.sha == sha) {
        if st.answers.get(&f.id).map_or(false, |a| a.verdict == "wrong") {
            m.entry(f.code.clone()).or_default().push(f.row);
        }
    }
    for v in m.values_mut() {
        v.sort();
        v.dedup();
    }
    m.retain(|_, v| v.len() >= WRONG_MIN_ROWS);
    m
}

/// The key a `live_wrongidea` event is done for: rule code, file sha and the rows.
pub fn wrong_key(code: &str, sha: &str, rows: &[u64]) -> String {
    format!("{code} {sha} {}", rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(";"))
}

/// The text of one `live_wrongidea` event (pure: the run and the replay use it): the S1 search on the rows the
/// owner answered "wrong" (minimum WRONG_MIN_ROWS), and the counts of the new ideas on this file.
pub fn wrongidea_text(sha: &str, code: &str, rows: &[u64], t: &Table, sets: bool) -> String {
    let mut lines = Vec::new();
    if let Some(f) = Form::from_code(code) {
        if let Some(b) = bind(&f, t) {
            let n = (0..t.rows).filter(|&r| b.eval(t, r).0).count() as u64;
            let rr: Vec<usize> = rows.iter().map(|&r| r as usize).filter(|&r| r < t.rows).collect();
            let mut broken = BTreeMap::new();
            broken.insert(code.to_string(), (n, rr));
            for idea in own_ideas_min(t, &categories(t), &broken, sets, WRONG_MIN_ROWS as u64).into_iter().take(MAX_IDEAS_PER_FILE) {
                let Some(bi) = bind(&idea, t) else { continue };
                let (mut n, mut v) = (0u64, 0u64);
                for r in 0..t.rows {
                    let (a, x) = bi.eval(t, r);
                    n += a as u64;
                    v += x as u64;
                }
                lines.push(format!("E|{}|{n}|{v}", idea.code()));
            }
        }
    }
    lines.sort();
    let rs = rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(";");
    let mut s = format!("live wrongidea sha={sha} rule={code} rows={rs} sets={} ideas={}\n", if sets { "on" } else { "off" }, lines.len());
    for l in lines {
        s.push_str(&l);
        s.push('\n');
    }
    s
}

/// S1c: at most this many files already checked are read again for the new ideas of one file.
pub const MAX_BACKCHECK_FILES: usize = 6;

/// The text of one `live_backcheck` event (pure: the run and the replay use it): the counts of `codes` (own ideas,
/// at most MAX_FORMS) on the table of the old file `sha`, for the new ideas of the file `of`.
pub fn backcheck_text(sha: &str, of: &str, t: &Table, codes: &[String]) -> String {
    let mut lines = Vec::new();
    for code in codes.iter().filter(|c| c.starts_with("idea|")).take(MAX_FORMS) {
        let Some(f) = Form::from_code(code) else { continue };
        let Some(b) = bind(&f, t) else { continue };
        let (mut n, mut v) = (0u64, 0u64);
        for r in 0..t.rows {
            let (a, x) = b.eval(t, r);
            n += a as u64;
            v += x as u64;
        }
        lines.push(format!("E|{code}|{n}|{v}"));
    }
    lines.sort();
    let mut s = format!("live backcheck sha={sha} of={of} rows={} ideas={}\n", t.rows, lines.len());
    for l in lines {
        s.push_str(&l);
        s.push('\n');
    }
    s
}

/// Check one parsed table against the state folded before it (pure and deterministic).
pub fn check_table(st: &State, t: &Table, sha: &str, day: &str, cap: u64, qpd: u64) -> Check {
    check_table_with(st, t, sha, day, cap, qpd, false, false, false)
}

/// `negu`: also count the categorical values on the negative rows of each number column (Week 2 `neg-unless`).
/// `negw`: also count, per number column d, its negative rows on which another number column is negative too.
#[allow(clippy::too_many_arguments)]
pub fn check_table_with(st: &State, t: &Table, sha: &str, day: &str, cap: u64, qpd: u64, negu: bool, negw: bool, sumif: bool) -> Check {
    check_table_ideas(st, t, sha, day, cap, qpd, negu, negw, sumif, false)
}

/// `idea`: S1 own ideas (`live_idea_search`): after the evaluation, search own-idea rules from the breaking rows of
/// the plain rules and count them on this file too (they are decided on evidence like every other form).
#[allow(clippy::too_many_arguments)]
pub fn check_table_ideas(st: &State, t: &Table, sha: &str, day: &str, cap: u64, qpd: u64, negu: bool, negw: bool, sumif: bool, idea: bool) -> Check {
    check_table_sets(st, t, sha, day, cap, qpd, negu, negw, sumif, idea, false)
}

/// `sets`: S1b value-set conditions (`live_idea_sets`, only with `idea`; header `sets=on`).
#[allow(clippy::too_many_arguments)]
pub fn check_table_sets(st: &State, t: &Table, sha: &str, day: &str, cap: u64, qpd: u64, negu: bool, negw: bool, sumif: bool, idea: bool, sets: bool) -> Check {
    check_table_par(st, t, sha, day, cap, qpd, negu, negw, sumif, idea, sets, false)
}

/// The counts of one bound form over the rows of a table (S3 parallel path): applicable rows, violating rows, the
/// first 64 violating rows (forms not accepted), the breaking rows kept for own ideas, the violating rows (accepted).
struct FormRun {
    n: u64,
    v: u64,
    first: Vec<u64>,
    brk: Vec<usize>,
    viol: Vec<usize>,
}

/// S3 (`live_parallel_check`): every breaking rule searched for own ideas on its own, in parallel; the union of the
/// per-rule results is the result of `own_ideas_with` (its loop body reads only one rule and inserts into a set).
pub fn own_ideas_par(t: &Table, cats: &[Option<BTreeMap<String, u64>>], broken: &BTreeMap<String, (u64, Vec<usize>)>, sets: bool) -> Vec<Form> {
    use rayon::prelude::*;
    let parts: Vec<&String> = broken.keys().collect();
    let found: Vec<Vec<Form>> = parts
        .par_iter()
        .map(|code| {
            let mut one = BTreeMap::new();
            one.insert((*code).clone(), broken[*code].clone());
            own_ideas_with(t, cats, &one, sets)
        })
        .collect();
    let all: BTreeSet<Form> = found.into_iter().flatten().collect();
    all.into_iter().collect()
}

/// `par`: S3 (`live_parallel_check`): the rule evaluation over the rows, the own-idea search and the counts of the
/// candidate ideas run in parallel (rayon); every result is merged in the fixed order of the sequential code, so the
/// returned value is the same as with `par` off.
#[allow(clippy::too_many_arguments)]
pub fn check_table_par(st: &State, t: &Table, sha: &str, day: &str, cap: u64, qpd: u64, negu: bool, negw: bool, sumif: bool, idea: bool, sets: bool, par: bool) -> Check {
    let t0 = std::time::Instant::now();
    let mut out = Check::default();
    let cats = categories(t);
    if negw {
        out.negw = true;
        let nums: Vec<usize> = (0..t.names.len()).filter(|&c| t.types[c] == table::Ty::Int || t.types[c] == table::Ty::Dec2).collect();
        for &d in &nums {
            let neg: Vec<usize> = (0..t.rows).filter(|&r| t.num(d, r).map_or(false, |x| x < 0)).collect();
            if neg.is_empty() {
                continue;
            }
            for &e in &nums {
                if e == d || out.negw_counts.len() >= MAX_NEG_LINES {
                    continue;
                }
                let k = neg.iter().filter(|&&r| t.num(e, r).map_or(false, |y| y < 0)).count() as u64;
                if k > 0 {
                    out.negw_counts.push((t.names[d].clone(), t.names[e].clone(), k));
                }
            }
        }
    }
    if negu {
        out.negu = true;
        'd: for d in 0..t.names.len() {
            if !(t.types[d] == table::Ty::Int || t.types[d] == table::Ty::Dec2) {
                continue;
            }
            let neg: Vec<usize> = (0..t.rows).filter(|&r| t.num(d, r).map_or(false, |x| x < 0)).collect();
            if neg.is_empty() {
                continue;
            }
            for (c, m) in cats.iter().enumerate() {
                if c == d || m.is_none() {
                    continue;
                }
                let mut by: BTreeMap<String, u64> = BTreeMap::new();
                for &r in &neg {
                    *by.entry(t.cat(c, r).unwrap_or_default()).or_insert(0) += 1;
                }
                for (v, n) in by {
                    if out.negs.len() >= MAX_NEG_LINES {
                        break 'd;
                    }
                    out.negs.push((t.names[d].clone(), t.names[c].clone(), v, n));
                }
            }
        }
    }
    for (c, m) in cats.iter().enumerate() {
        if let Some(m) = m {
            for (v, n) in m {
                out.values.push((t.names[c].clone(), v.clone(), *n));
            }
        }
    }
    // the forms: every form evidenced so far, the new proposals of this file (capped), the current dom candidates
    let mut codes: BTreeSet<String> = st.forms.keys().cloned().collect();
    let mut room = MAX_FORMS.saturating_sub(codes.len());
    for f in propose(t, &cats) {
        let c = f.code();
        if !codes.contains(&c) && room > 0 {
            codes.insert(c);
            room -= 1;
            out.new_forms += 1;
        }
    }
    let accepted: BTreeMap<String, (String, String)> = st.accepted.iter().map(|(fam, a)| (a.code.clone(), (fam.clone(), a.rev.clone()))).collect();
    let mut dom_codes: BTreeSet<String> = st.dom.keys().filter_map(|c| st.dom_set(c).map(|s| Form::Dom(c.clone(), s).code())).collect();
    for code in accepted.keys() {
        if code.starts_with("dom|") || code.starts_with("neg-unless|") || code.starts_with("neg-with|") || code.starts_with("sum-if|") {
            dom_codes.insert(code.clone());
        }
    }
    let mut bound: Vec<(String, Form, Bound)> = vec![];
    for c in codes.iter().chain(dom_codes.iter()) {
        if let Some(f) = Form::from_code(c) {
            if let Some(b) = bind(&f, t) {
                bound.push((c.clone(), f, b));
            }
        }
    }
    out.forms_evaluated = bound.len() as u64;
    run::phase("check.prep", t0);
    let t0 = std::time::Instant::now();
    let rows = t.rows;
    let mut flagged = vec![false; rows];
    let mut pairs: Vec<(u64, String, String, String)> = vec![];
    // candidate firings kept for the question choice: code -> (violations, first rows)
    let mut cand: BTreeMap<String, (u64, u64, Vec<u64>)> = BTreeMap::new();
    // S1 own ideas: the breaking rows of the plain rules that ideas may be built from
    let mut broken: BTreeMap<String, (u64, Vec<usize>)> = BTreeMap::new();
    if par {
        use rayon::prelude::*;
        let runs: Vec<FormRun> = bound
            .par_iter()
            .map(|(code, f, b)| {
                let acc = accepted.contains_key(code);
                let look = idea && matches!(f, Form::Thr(..) | Form::Neg(_) | Form::Sum(..));
                let mut fr = FormRun { n: 0, v: 0, first: vec![], brk: vec![], viol: vec![] };
                for r in 0..rows {
                    let (a, x) = b.eval(t, r);
                    if a {
                        fr.n += 1;
                    }
                    if x {
                        if look && fr.brk.len() <= IDEA_MAX_BREAKS {
                            fr.brk.push(r);
                        }
                        fr.v += 1;
                        if acc {
                            fr.viol.push(r);
                        } else if fr.first.len() < 64 {
                            fr.first.push(r as u64);
                        }
                    }
                }
                fr
            })
            .collect();
        // merged in form order, as the sequential loop below
        for ((code, f, _), fr) in bound.iter().zip(runs) {
            let acc = accepted.get(code);
            let look = idea && matches!(f, Form::Thr(..) | Form::Neg(_) | Form::Sum(..));
            if let Some((fam, rev)) = acc {
                for r in fr.viol {
                    flagged[r] = true;
                    pairs.push((r as u64, fam.clone(), code.clone(), rev.clone()));
                }
            }
            if !matches!(f, Form::Dom(..) | Form::NegUnless(..) | Form::NegWith(..) | Form::SumIf(..)) {
                out.evidence.push((code.clone(), fr.n, fr.v));
            }
            if acc.is_none() {
                cand.insert(code.clone(), (fr.n, fr.v, fr.first));
            }
            if look && !fr.brk.is_empty() && fr.brk.len() <= IDEA_MAX_BREAKS {
                broken.insert(code.clone(), (fr.n, fr.brk));
            }
        }
    }
    for (code, f, b) in bound.iter().filter(|_| !par) {
        let (mut n, mut v) = (0u64, 0u64);
        let acc = accepted.get(code);
        let mut first: Vec<u64> = vec![];
        let look = idea && matches!(f, Form::Thr(..) | Form::Neg(_) | Form::Sum(..));
        let mut brk: Vec<usize> = vec![];
        for r in 0..rows {
            let (a, x) = b.eval(t, r);
            if a {
                n += 1;
            }
            if x {
                if look && brk.len() <= IDEA_MAX_BREAKS {
                    brk.push(r);
                }
                v += 1;
                if let Some((fam, rev)) = acc {
                    flagged[r] = true;
                    pairs.push((r as u64, fam.clone(), code.clone(), rev.clone()));
                } else if first.len() < 64 {
                    first.push(r as u64);
                }
            }
        }
        if !matches!(f, Form::Dom(..) | Form::NegUnless(..) | Form::NegWith(..) | Form::SumIf(..)) {
            out.evidence.push((code.clone(), n, v));
        }
        if acc.is_none() {
            cand.insert(code.clone(), (n, v, first));
        }
        if look && !brk.is_empty() && brk.len() <= IDEA_MAX_BREAKS {
            broken.insert(code.clone(), (n, brk));
        }
    }
    run::phase("check.eval", t0);
    let t0 = std::time::Instant::now();
    if idea {
        out.idea = true;
        out.sets = sets;
        let mut room = MAX_FORMS.saturating_sub(codes.len());
        let ti = std::time::Instant::now();
        let found = if par { own_ideas_par(t, &cats, &broken, sets) } else { own_ideas_with(t, &cats, &broken, sets) };
        run::phase("check.idea_search", ti);
        // S3: the counts of every candidate not yet a form, in parallel (the loop below takes them in order)
        let pre: Vec<Option<(u64, u64)>> = if par {
            use rayon::prelude::*;
            found
                .par_iter()
                .map(|f| {
                    if codes.contains(&f.code()) {
                        return None;
                    }
                    let b = bind(f, t)?;
                    let (mut n, mut v) = (0u64, 0u64);
                    for r in 0..rows {
                        let (a, x) = b.eval(t, r);
                        n += a as u64;
                        v += x as u64;
                    }
                    Some((n, v))
                })
                .collect()
        } else {
            vec![]
        };
        for (i, f) in found.into_iter().enumerate() {
            let c = f.code();
            if codes.contains(&c) || room == 0 || out.ideas_new as usize >= MAX_IDEAS_PER_FILE {
                continue;
            }
            let (n, v) = if par {
                let Some(nv) = pre[i] else { continue };
                nv
            } else {
                let Some(b) = bind(&f, t) else { continue };
                let (mut n, mut v) = (0u64, 0u64);
                for r in 0..rows {
                    let (a, x) = b.eval(t, r);
                    n += a as u64;
                    v += x as u64;
                }
                (n, v)
            };
            out.idea_codes.push(c.clone());
            out.evidence.push((c, n, v));
            out.new_forms += 1;
            out.ideas_new += 1;
            room -= 1;
        }
    }
    run::phase("check.ideas", t0);
    let t0 = std::time::Instant::now();
    out.evidence.sort();
    if sumif {
        out.sumif = true;
        sum_counts(t, &cats, &out.evidence, &mut out.sum_counts);
    }
    pairs.sort();
    out.findings_total = pairs.len() as u64;
    for p in &pairs {
        *out.per_family.entry(p.1.clone()).or_insert(0) += 1;
    }
    pairs.truncate(cap as usize);
    out.findings = pairs;
    out.unflagged = flagged.iter().filter(|x| !**x).count() as u64;

    // questions (owner's time budget): a random unflagged row, and the most uncertain item of this file
    let (r_used, o_used) = st.questions_on(day);
    let r_quota = learn::random_share(qpd);
    let o_quota = qpd - r_quota;
    let firing_at = |row: u64| -> Vec<String> {
        let mut v: Vec<String> = bound.iter().filter(|(c, _, b)| !accepted.contains_key(c) && b.eval(t, row as usize).1).map(|(c, _, _)| c.clone()).collect();
        v.truncate(MAX_FIRING);
        v
    };
    if r_used < r_quota && out.unflagged > 0 {
        let seed = short_hash(&["live-row-question", sha, day], 16);
        let k = u64::from_str_radix(&seed, 16).unwrap_or(0) % out.unflagged;
        let row = flagged.iter().enumerate().filter(|(_, f)| !**f).nth(k as usize).map(|(i, _)| i as u64).unwrap_or(0);
        out.questions.push(QPlan { id: question_id(sha, row, "row", day), kind: "row".into(), random: true, target: String::new(), row, firing: firing_at(row), rules: vec![], seed, draw: format!("{k}/{}", out.unflagged) });
    }
    if o_used < o_quota {
        // (answers on the form, rank, code, kind, row, target)
        let mut items: Vec<(u64, u64, String, &str, u64, String)> = vec![];
        let mut seen_fam: BTreeSet<&str> = BTreeSet::new();
        for (row, fam, code, _) in &out.findings {
            if seen_fam.insert(fam.as_str()) {
                let (r, w) = st.fb_of(code);
                items.push((r + w, st.stats(code).support(), code.clone(), "finding", *row, finding_id(sha, *row, fam)));
            }
        }
        for (code, (n, v, first)) in &cand {
            let s = st.stats(code);
            let (pn, pv) = (s.pooled_n + n, s.pooled_v + v);
            if *v == 0 || pn == 0 || pv * 1000 > pn * VIOL_PM * NEAR_FACTOR {
                continue;
            }
            if let Some(&row) = first.iter().find(|&&r| !flagged[r as usize]) {
                let (r, w) = st.fb_of(code);
                items.push((r + w, 10_000 + pv * 1000 / pn, code.clone(), "row", row, String::new()));
            }
        }
        items.sort();
        let taken: Option<u64> = out.questions.first().map(|q| q.row);
        if let Some(it) = items.into_iter().find(|it| Some(it.4) != taken) {
            let (kind, row, target) = (it.3, it.4, it.5);
            let firing = if kind == "row" { firing_at(row) } else { vec![] };
            let mut rules: Vec<(String, String)> = vec![];
            if kind == "finding" {
                for (r, fam, code, _) in &out.findings {
                    if *r == row {
                        let fid = finding_id(sha, row, fam);
                        let one = (fid.clone(), code.clone());
                        if fid == target { rules.insert(0, one) } else { rules.push(one) }
                    }
                }
            }
            out.questions.push(QPlan { id: question_id(sha, row, kind, day), kind: kind.into(), random: false, target, row, firing, rules, seed: String::new(), draw: format!("most uncertain: {} answers, rank {}, {}", it.0, it.1, it.2) });
        }
    }
    run::phase("check.rest", t0);
    out
}
