//! Live folder checker (week 1, docs/live_design.md): polls one opted-in folder, checks each new CSV / Parquet
//! file with the rules it has accepted from evidence, logs every finding with its citations, asks the owner a
//! few questions a day and learns from the answers. Rule-based only: no language model, no network.
//!
//! * `table.rs`: untrusted file parsing under caps; `forms.rs`: the bounded rule grammar;
//! * `learn.rs`: the state folded from the log and the rule decisions (pure);
//! * `check_table` below: findings, evidence and questions of one file (pure: the same function serves the
//!   loop and the replay);
//! * `run.rs`: the gate and the polling loop; `report.rs`: report, why, feedback and replay.

pub mod forms;
pub mod learn;
pub mod report;
pub mod run;
pub mod table;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod demo;

use forms::{bind, categories, propose, Bound, Form};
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

/// Check one parsed table against the state folded before it (pure and deterministic).
pub fn check_table(st: &State, t: &Table, sha: &str, day: &str, cap: u64, qpd: u64) -> Check {
    check_table_with(st, t, sha, day, cap, qpd, false, false, false)
}

/// `negu`: also count the categorical values on the negative rows of each number column (Week 2 `neg-unless`).
/// `negw`: also count, per number column d, its negative rows on which another number column is negative too.
#[allow(clippy::too_many_arguments)]
pub fn check_table_with(st: &State, t: &Table, sha: &str, day: &str, cap: u64, qpd: u64, negu: bool, negw: bool, sumif: bool) -> Check {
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
    let rows = t.rows;
    let mut flagged = vec![false; rows];
    let mut pairs: Vec<(u64, String, String, String)> = vec![];
    // candidate firings kept for the question choice: code -> (violations, first rows)
    let mut cand: BTreeMap<String, (u64, u64, Vec<u64>)> = BTreeMap::new();
    for (code, f, b) in &bound {
        let (mut n, mut v) = (0u64, 0u64);
        let acc = accepted.get(code);
        let mut first: Vec<u64> = vec![];
        for r in 0..rows {
            let (a, x) = b.eval(t, r);
            if a {
                n += 1;
            }
            if x {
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
    }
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
    out
}
