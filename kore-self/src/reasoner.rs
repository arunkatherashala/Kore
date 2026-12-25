//! KORE Reasoner: our own deterministic question -> SQL engine, no model, no network (docs/REASONER.md).
//!
//! Schema linking (tokens -> tables / columns / text values / learned aliases) feeds a small rule grammar that
//! builds a typed plan; SQL is generated from the plan and runs through `self_ask_data` (S1 verify, P1 evidence).
//! Unknown words, ties and shapes no rule fits are refused with the reason; nothing is guessed. Learning stores
//! aliases and question -> SQL mappings in `.kore` tables under the owner directory, every change logged.

use crate::ask::{ident_ok, qi, SqlProposer, TableSchema};
use crate::ties::Check;
use crate::versioned::{self as vl, NewEvent};
use kore_core::DataBlock;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

const MAX_VALUES: usize = 64;
const VALUE_SCAN_ROWS: usize = 100_000;
const AGG_KWS: [&str; 7] = ["sum", "avg", "max", "min", "count", "latest", "distinct"];

// ─── dates ───────────────────────────────────────────────────────────────────

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

pub fn ymd(z: i64) -> String {
    let (y, m, d) = civil_from_days(z);
    format!("{y:04}-{m:02}-{d:02}")
}

fn parse_date(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' { return None; }
    let y: i64 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) { return None; }
    Some(days_from_civil(y, m, d))
}

/// Day number of an ISO timestamp's date part (falls back to 1970-01-01).
pub fn today_days(iso: &str) -> i64 {
    iso.get(..10).and_then(parse_date).unwrap_or(0)
}

fn month_end(y: i64, m: u32) -> i64 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    days_from_civil(ny, nm, 1) - 1
}

fn month_no(w: &str) -> Option<u32> {
    const M: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
    M.iter().position(|m| *m == w || (w.len() == 3 && w != "may" && m.starts_with(w))).map(|i| i as u32 + 1)
}

// ─── links ───────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ln {
    Col(String, String),
    Table(String),
    Val(String, String, String),
    Kw(String),
    Ignore,
}

/// An alias to a column name in any table (learned from other schemas, docs/L3_2.md).
pub(crate) fn is_generic(l: &Ln) -> bool { matches!(l, Ln::Col(t, _) if t == "*") }

impl Ln {
    pub fn enc(&self) -> String {
        match self {
            Ln::Col(t, c) => format!("col:{t}.{c}"),
            Ln::Table(t) => format!("table:{t}"),
            Ln::Val(t, c, v) => format!("value:{t}.{c}={v}"),
            Ln::Kw(k) => format!("kw:{k}"),
            Ln::Ignore => "ignore".into(),
        }
    }
    pub fn dec(s: &str) -> Option<Ln> {
        if s == "ignore" { return Some(Ln::Ignore); }
        let (k, r) = s.split_once(':')?;
        match k {
            "col" => r.split_once('.').map(|(t, c)| Ln::Col(t.into(), c.into())),
            "table" => Some(Ln::Table(r.into())),
            "kw" => Some(Ln::Kw(r.into())),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Refuse {
    Unknown(String),
    Tie(String, Vec<Ln>),
    Other(String),
}

impl Refuse {
    pub fn msg(&self) -> String {
        match self {
            Refuse::Unknown(w) => format!("unknown word '{w}'"),
            Refuse::Tie(w, o) => format!("'{w}' ties between {}", o.iter().map(Ln::enc).collect::<Vec<_>>().join(", ")),
            Refuse::Other(m) => m.clone(),
        }
    }
}

pub struct Out {
    pub sql: String,
    pub plan: Value,
    pub tables: Vec<String>,
    pub cols: Vec<String>,
    /// learned aliases this answer relied on
    pub used: Vec<(String, Ln)>,
    /// what must hold on the data for this to be the only answer (docs/TIES_R7.md)
    pub checks: Vec<Check>,
}

pub(crate) fn stem(w: &str) -> String {
    if w.len() > 4 && w.ends_with("ies") { return format!("{}y", &w[..w.len() - 3]); }
    if w.len() > 4 && w.ends_with("es") {
        let s = &w[..w.len() - 2];
        if s.ends_with('s') || s.ends_with('x') || s.ends_with("ch") || s.ends_with("sh") { return s.to_string(); }
    }
    if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") { return w[..w.len() - 1].to_string(); }
    w.to_string()
}

pub(crate) fn same(w: &str, n: &str) -> bool {
    w == n || stem(w) == n || stem(w) == stem(n)
}

fn edit1(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a == b { return true; }
    let (la, lb) = (a.len(), b.len());
    if la.abs_diff(lb) > 1 { return false; }
    let (mut i, mut j, mut diff) = (0, 0, 0);
    while i < la && j < lb {
        if a[i] == b[j] { i += 1; j += 1; continue; }
        diff += 1;
        if diff > 1 { return false; }
        if la == lb { i += 1; j += 1; } else if la > lb { i += 1; } else { j += 1; }
    }
    diff + (la - i) + (lb - j) <= 1
}

pub(crate) fn is_time_col(c: &str, numeric: bool) -> bool {
    let c = c.to_lowercase();
    !numeric && (c.contains("date") || c.contains("time") || c.ends_with("_at") || c == "day")
}

// ─── the reasoner ────────────────────────────────────────────────────────────

pub struct Reasoner {
    pub today: i64,
    pub aliases: Vec<(String, Ln, i64)>,
    pub plans: Vec<(String, String, i64)>,
    /// refuse readings whose grounding is not proven (docs/WRONGFIX_R6.md). Always on for answers; off only
    /// while fitting the task models. Learning from an example does not use it: the example checks the reading.
    pub verify: bool,
}

/// Everything the grammar sees about the tables.
pub struct World<'a> {
    pub tables: Vec<&'a TableSchema>,
    /// (table, column, lowercase value, value as stored)
    pub values: Vec<(String, String, String, String)>,
    /// (table, column) with no repeated and no empty cell in the scanned rows
    pub unique: BTreeSet<(String, String)>,
}

impl<'a> World<'a> {
    pub fn new(tables: &'a [TableSchema], blocks: &[DataBlock]) -> World<'a> {
        let ok: Vec<&TableSchema> = tables.iter().filter(|t| ident_ok(&t.name)).collect();
        let mut values = Vec::new();
        let mut unique = BTreeSet::new();
        for (t, b) in tables.iter().zip(blocks) {
            if !ident_ok(&t.name) { continue; }
            let mut rows = crate::kore_query::block_to_rows(b);
            rows.truncate(VALUE_SCAN_ROWS);
            for (ci, (c, _)) in t.columns.iter().enumerate() {
                let mut seen: BTreeSet<&str> = BTreeSet::new();
                if rows.len() > 1 && rows.iter().all(|r| r.get(ci).map_or(false, |v| !v.is_empty() && v != "NULL" && seen.insert(v.as_str()))) {
                    unique.insert((t.name.clone(), c.clone()));
                }
            }
            for (ci, (c, numeric)) in t.columns.iter().enumerate() {
                if *numeric || !ident_ok(c) || is_time_col(c, false) { continue; }
                let set: BTreeSet<&str> = rows.iter().filter_map(|r| r.get(ci).map(String::as_str)).filter(|v| !v.is_empty() && *v != "NULL").collect();
                if set.len() > MAX_VALUES { continue; }
                for v in set {
                    let lv = v.to_lowercase();
                    if lv.chars().all(|ch| ch.is_alphanumeric() || ch == '_') && lv.chars().any(|ch| ch.is_alphabetic()) {
                        values.push((t.name.clone(), c.clone(), lv, v.to_string()));
                    }
                }
            }
        }
        World { tables: ok, values, unique }
    }
    fn table(&self, n: &str) -> Option<&&'a TableSchema> { self.tables.iter().find(|t| t.name == n) }
    pub(crate) fn numeric(&self, t: &str, c: &str) -> bool {
        self.table(t).and_then(|s| s.columns.iter().find(|x| x.0 == c)).map_or(false, |x| x.1)
    }
    fn time_cols(&self, t: &str) -> Vec<String> {
        self.table(t).map(|s| s.columns.iter().filter(|(c, n)| ident_ok(c) && is_time_col(c, *n)).map(|c| c.0.clone()).collect()).unwrap_or_default()
    }
    /// every target an unknown word may stand for during learning
    fn all_targets(&self) -> Vec<Ln> {
        let mut v = Vec::new();
        for t in &self.tables {
            v.push(Ln::Table(t.name.clone()));
            for (c, _) in &t.columns {
                if ident_ok(c) { v.push(Ln::Col(t.name.clone(), c.clone())); }
            }
        }
        v.extend(AGG_KWS.iter().map(|k| Ln::Kw(k.to_string())));
        v.push(Ln::Ignore);
        v
    }
}

#[derive(Debug, Clone)]
pub(crate) enum It {
    K(String),
    N(String),
    W(String, Vec<Ln>),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Role {
    Plain,
    Group,
    Num(Vec<String>),
    Cmp(&'static str, String),
    Distinct,
}

struct Mention {
    word: String,
    role: Role,
    cands: Vec<(String, String)>,
    pos: usize,
}

pub(crate) const STOP: &[&str] = &[
    "what", "is", "are", "was", "were", "the", "a", "an", "of", "all", "there", "in", "for", "with", "have", "has", "had", "do", "does",
    "did", "me", "give", "and", "or", "to", "how", "which", "where", "that", "this", "these", "those", "whose", "on", "at", "it", "its",
    "i", "we", "our", "my", "please", "rows", "row", "records", "record", "entries", "entry", "value", "values", "be", "been", "than",
    "during", "within", "into",
];

pub(crate) fn raw_tokens(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let cs: Vec<char> = q.to_lowercase().chars().collect();
    for (i, &c) in cs.iter().enumerate() {
        let digit_around = i > 0 && cs[i - 1].is_ascii_digit() && cs.get(i + 1).map_or(false, |n| n.is_ascii_digit());
        if c.is_alphanumeric() || c == '_' || ((c == '-' || c == '.') && digit_around) {
            cur.push(c);
        } else {
            if !cur.is_empty() { out.push(std::mem::take(&mut cur)); }
            if c == '>' || c == '<' || c == '=' {
                if c == '=' && matches!(out.last().map(String::as_str), Some(">") | Some("<")) {
                    let l = out.pop().unwrap();
                    out.push(format!("{l}="));
                } else {
                    out.push(c.to_string());
                }
            }
        }
    }
    if !cur.is_empty() { out.push(cur); }
    out
}

fn is_num(w: &str) -> bool {
    !w.is_empty() && w.parse::<f64>().map_or(false, |f| f.is_finite()) && w.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-')
}

/// The stored-plan key: sorted distinct content tokens.
pub fn plan_key(q: &str) -> String {
    let set: BTreeSet<String> = raw_tokens(q).into_iter().filter(|w| !STOP.contains(&w.as_str())).collect();
    set.into_iter().collect::<Vec<_>>().join(" ")
}

impl Reasoner {
    pub fn new(today: i64) -> Reasoner {
        Reasoner { today, aliases: Vec::new(), plans: Vec::new(), verify: true }
    }

    pub(crate) fn link(&self, w: &str, world: &World, ov: &BTreeMap<String, Ln>, used: &mut Vec<(String, Ln)>) -> Vec<Ln> {
        let sw = stem(w);
        if let Some(l) = ov.get(&sw) { return vec![l.clone()]; }
        let al: Vec<Ln> = self.aliases.iter().filter(|a| a.0 == sw && a.2 > 0 && !is_generic(&a.1)).map(|a| a.1.clone()).collect();
        if !al.is_empty() {
            for a in &al { used.push((sw.clone(), a.clone())); }
            return al;
        }
        let mut out = Vec::new();
        for t in &world.tables {
            if same(w, &t.name.to_lowercase()) { out.push(Ln::Table(t.name.clone())); }
        }
        // columns: keep the best score level only
        let mut best = 0;
        let mut cols = Vec::new();
        for t in &world.tables {
            for (c, _) in &t.columns {
                if !ident_ok(c) { continue; }
                let lc = c.to_lowercase();
                let parts: Vec<&str> = lc.split('_').filter(|p| !p.is_empty()).collect();
                let s = if same(w, &lc) {
                    3
                } else if parts.len() > 1 && parts.iter().any(|p| same(w, p)) {
                    2
                } else if w.len() >= 3 && lc.starts_with(w) && w.len() < lc.len() && !w.chars().all(|c| c.is_ascii_digit()) {
                    2
                } else if w.len() >= 4 && (edit1(w, &lc) || edit1(&sw, &lc) || parts.iter().any(|p| p.len() >= 4 && edit1(w, p))) {
                    1
                } else {
                    0
                };
                if s == 0 { continue; }
                if s > best { best = s; cols.clear(); }
                if s == best { cols.push(Ln::Col(t.name.clone(), c.clone())); }
            }
        }
        out.extend(cols);
        for (t, c, lv, v) in &world.values {
            if w == lv || sw == *lv || stem(lv) == sw { out.push(Ln::Val(t.clone(), c.clone(), v.clone())); }
        }
        if out.is_empty() {
            // L3.2: an alias to a column NAME (`col:*.name`) applies only when the word has no direct link
            for a in self.aliases.iter().filter(|a| a.0 == sw && a.2 > 0) {
                if let Ln::Col(star, name) = &a.1 {
                    if star != "*" { continue; }
                    for t in &world.tables {
                        for (c, _) in &t.columns {
                            if ident_ok(c) && c.eq_ignore_ascii_case(name) {
                                out.push(Ln::Col(t.name.clone(), c.clone()));
                                used.push((sw.clone(), a.1.clone()));
                            }
                        }
                    }
                }
            }
        }
        if out.is_empty() && (w == "month" || w == "year") { out.push(Ln::Kw(w.to_string())); }
        out
    }

    /// Question -> plan -> SQL, or a refusal with the reason.
    pub fn reason(&self, q: &str, world: &World, ov: &BTreeMap<String, Ln>) -> Result<Out, Refuse> {
        self.read(q, world, ov, self.verify)
    }

    /// `verify` false = the grammar's reading without the grounding check.
    fn read(&self, q: &str, world: &World, ov: &BTreeMap<String, Ln>, verify: bool) -> Result<Out, Refuse> {
        if world.tables.is_empty() { return Err(Refuse::Other("no usable table".into())); }
        let raw = raw_tokens(q);
        let today = self.today;
        // 1) dates
        let mut ranges: Vec<(i64, i64)> = Vec::new();
        let mut rest: Vec<String> = Vec::new();
        // positions in `rest` right before which a date phrase was taken out
        let mut date_at: Vec<(usize, usize)> = Vec::new();
        let mut i = 0;
        let at = |k: usize| raw.get(k).map(String::as_str).unwrap_or("");
        while i < raw.len() {
            let w = at(i);
            if ranges.len() > date_at.len() { date_at.push((rest.len(), ranges.len())); }
            let d = |k: usize| parse_date(at(k));
            if (w == "between" || w == "from") && d(i + 1).is_some() && (at(i + 2) == "and" || at(i + 2) == "to") && d(i + 3).is_some() {
                let (a, b) = (d(i + 1).unwrap(), d(i + 3).unwrap());
                ranges.push((a.min(b), a.max(b)));
                i += 4;
                continue;
            }
            if matches!(w, "after" | "since" | "before" | "on") && d(i + 1).is_some() {
                let x = d(i + 1).unwrap();
                ranges.push(match w { "after" => (x + 1, i64::MAX), "since" => (x, i64::MAX), "before" => (i64::MIN, x - 1), _ => (x, x) });
                i += 2;
                continue;
            }
            if let Some(x) = parse_date(w) { ranges.push((x, x)); i += 1; continue; }
            if matches!(w, "last" | "past") && is_num(at(i + 1)) && matches!(at(i + 2), "days" | "day" | "weeks" | "week") {
                let n: i64 = at(i + 1).parse::<f64>().map(|f| f as i64).unwrap_or(0);
                let n = if at(i + 2).starts_with("week") { n * 7 } else { n };
                ranges.push((today - n, today));
                i += 3;
                continue;
            }
            let (ty, tm, _) = civil_from_days(today);
            if matches!(w, "last" | "this" | "previous" | "current") && matches!(at(i + 1), "month" | "year") {
                let back = w == "last" || w == "previous";
                if at(i + 1) == "month" {
                    let (y, m) = if back { if tm == 1 { (ty - 1, 12) } else { (ty, tm - 1) } } else { (ty, tm) };
                    ranges.push((days_from_civil(y, m, 1), month_end(y, m)));
                } else {
                    let y = if back { ty - 1 } else { ty };
                    ranges.push((days_from_civil(y, 1, 1), days_from_civil(y, 12, 31)));
                }
                i += 2;
                continue;
            }
            if w == "today" { ranges.push((today, today)); i += 1; continue; }
            if w == "yesterday" { ranges.push((today - 1, today - 1)); i += 1; continue; }
            if let Some(m) = month_no(w) {
                let yr = at(i + 1).parse::<i64>().ok().filter(|y| (1900..=2100).contains(y) && at(i + 1).len() == 4);
                let prev_in = i > 0 && matches!(at(i - 1), "in" | "during" | "for");
                if yr.is_some() || prev_in {
                    let y = yr.unwrap_or(ty);
                    ranges.push((days_from_civil(y, m, 1), month_end(y, m)));
                    i += if yr.is_some() { 2 } else { 1 };
                    continue;
                }
            }
            if w.len() == 4 && i > 0 && matches!(at(i - 1), "in" | "during" | "for" | "of" | "year") {
                if let Ok(y) = w.parse::<i64>() {
                    if (1900..=2100).contains(&y) {
                        ranges.push((days_from_civil(y, 1, 1), days_from_civil(y, 12, 31)));
                        i += 1;
                        continue;
                    }
                }
            }
            rest.push(w.to_string());
            i += 1;
        }
        if ranges.len() > date_at.len() { date_at.push((rest.len(), ranges.len())); }
        // 2) keywords; `kgap` = the dropped words before each of them, `kword` = the words it was read from
        let mut kw: Vec<String> = Vec::new();
        let mut kgap: Vec<Vec<String>> = Vec::new();
        let mut kword: Vec<String> = Vec::new();
        let mut gap: Vec<String> = Vec::new();
        let mut i = 0;
        while i < rest.len() {
            let a = rest[i].as_str();
            let b = rest.get(i + 1).map(String::as_str).unwrap_or("");
            let c = rest.get(i + 2).map(String::as_str).unwrap_or("");
            if date_at.iter().any(|d| d.0 == i) { gap.push("#date".into()); }
            let three = match (a, b, c) {
                ("at", "that" | "the", "time") => Some("asof"),
                _ => None,
            };
            if let Some(k) = three { kw.push(format!("#{k}")); kgap.push(std::mem::take(&mut gap)); kword.push(format!("{a} {b} {c}")); i += 3; continue; }
            let two = match (a, b) {
                ("how", "many") | ("number", "of") | ("count", "of") => Some("count"),
                ("most", "recent") | ("most", "recently") => Some("latest"),
                ("for", "each") | ("for", "every") | ("grouped", "by") | ("broken", "down") => Some("per"),
                ("as", "of") => Some("asof"),
                ("greater", "than") | ("more", "than") | ("higher", "than") => Some("gt"),
                ("less", "than") | ("fewer", "than") | ("lower", "than") | ("smaller", "than") => Some("lt"),
                ("at", "least") => Some("ge"),
                ("at", "most") => Some("le"),
                ("equal", "to") => Some("eq"),
                _ => None,
            };
            if let Some(k) = two { kw.push(format!("#{k}")); kgap.push(std::mem::take(&mut gap)); kword.push(format!("{a} {b}")); i += 2; continue; }
            let one = match a {
                "total" | "sum" => Some("sum"),
                "average" | "avg" | "mean" => Some("avg"),
                "max" | "maximum" | "highest" | "largest" => Some("max"),
                "min" | "minimum" | "lowest" | "smallest" => Some("min"),
                "count" => Some("count"),
                "distinct" | "unique" | "different" => Some("distinct"),
                "latest" | "newest" | "recent" | "recently" | "last" => Some("latest"),
                "earliest" | "oldest" | "first" => Some("earliest"),
                "per" | "by" | "each" | "every" => Some("per"),
                "top" => Some("top"),
                "bottom" => Some("bottom"),
                "list" | "show" | "display" => Some("list"),
                "over" | "above" | "exceeds" | "exceeding" | ">" => Some("gt"),
                "under" | "below" | "<" => Some("lt"),
                ">=" => Some("ge"),
                "<=" => Some("le"),
                "=" | "equals" => Some("eq"),
                _ => None,
            };
            if one.is_some() || !STOP.contains(&a) {
                kw.push(one.map_or(a.to_string(), |k| format!("#{k}")));
                kgap.push(std::mem::take(&mut gap));
                kword.push(a.to_string());
            } else {
                gap.push(a.to_string());
            }
            i += 1;
        }
        if date_at.iter().any(|d| d.0 == rest.len()) { gap.push("#date".into()); }
        // 3) link
        let mut used = Vec::new();
        let mut matches: Vec<Value> = Vec::new();
        let mut items: Vec<It> = Vec::new();
        let mut gaps: Vec<Vec<String>> = Vec::new();
        let mut iwords: Vec<String> = Vec::new();
        let mut held: Vec<String> = Vec::new();
        for (w, (g, src)) in kw.iter().zip(kgap.into_iter().zip(kword)) {
            held.extend(g);
            if gaps.len() == items.len() { gaps.push(Vec::new()); iwords.push(String::new()); }
            *gaps.last_mut().unwrap() = held.clone();
            *iwords.last_mut().unwrap() = src;
            if let Some(k) = w.strip_prefix('#') { items.push(It::K(k.into())); held.clear(); continue; }
            if is_num(w) { items.push(It::N(w.clone())); held.clear(); continue; }
            let links = self.link(w, world, ov, &mut used);
            if links.is_empty() { return Err(Refuse::Unknown(w.clone())); }
            if links.len() == 1 {
                match &links[0] {
                    Ln::Kw(k) => { matches.push(json!({"token": w, "matched": links[0].enc()})); items.push(It::K(k.clone())); held.clear(); continue; }
                    Ln::Ignore => { held.push(w.clone()); continue; }
                    _ => {}
                }
            }
            matches.push(json!({"token": w, "matched": links.iter().map(Ln::enc).collect::<Vec<_>>()}));
            items.push(It::W(w.clone(), links));
            held.clear();
        }
        gaps.truncate(items.len());
        iwords.truncate(items.len());
        held.extend(gap);
        gaps.push(held);
        // 4) grammar
        let has = |k: &str| items.iter().any(|x| matches!(x, It::K(y) if y == k));
        let asof = has("asof");
        let list = has("list");
        let count = has("count");
        let latest = if has("latest") { Some(true) } else if has("earliest") { Some(false) } else { None };
        let agg = items.iter().find_map(|x| match x {
            It::K(k) if matches!(k.as_str(), "sum" | "avg" | "max" | "min") => Some(k.to_uppercase()),
            _ => None,
        });
        let mut consumed = vec![false; items.len()];
        let has_col = |l: &[Ln]| l.iter().any(|x| matches!(x, Ln::Col(..)));
        let cols_of = |l: &[Ln]| -> Vec<(String, String)> { l.iter().filter_map(|x| if let Ln::Col(t, c) = x { Some((t.clone(), c.clone())) } else { None }).collect() };
        let mut mentions: Vec<Mention> = Vec::new();
        let mut buckets: Vec<&'static str> = Vec::new();
        // top / bottom N
        let mut top: Option<(String, bool)> = None;
        for (k, x) in items.iter().enumerate() {
            if let It::K(t) = x {
                if (t == "top" || t == "bottom") && top.is_none() {
                    match items.get(k + 1) {
                        Some(It::N(n)) if n.parse::<u64>().map_or(false, |n| (1..=1000).contains(&n)) => {
                            top = Some((n.clone(), t == "top"));
                            consumed[k] = true;
                            consumed[k + 1] = true;
                            let mut j = k + 2;
                            while j < items.len() {
                                match &items[j] {
                                    It::W(w, l) if has_col(l) => { mentions.push(Mention { word: w.clone(), role: Role::Group, cands: cols_of(l), pos: j }); consumed[j] = true; }
                                    It::W(_, l) if l.iter().all(|x| matches!(x, Ln::Table(_))) => {}
                                    _ => break,
                                }
                                j += 1;
                            }
                        }
                        _ => return Err(Refuse::Other("top / bottom needs a number".into())),
                    }
                }
            }
        }
        // comparisons
        for k in 0..items.len() {
            let op = match &items[k] { It::K(t) => match t.as_str() { "gt" => ">", "lt" => "<", "ge" => ">=", "le" => "<=", "eq" => "=", _ => continue }, _ => continue };
            let n = match items.get(k + 1) { Some(It::N(n)) => n.clone(), _ => return Err(Refuse::Other("a comparison needs a number".into())) };
            let col = (0..k).rev().find(|&j| !consumed[j] && matches!(&items[j], It::W(_, l) if has_col(l)));
            let j = col.ok_or_else(|| Refuse::Other("a comparison needs a column before it".into()))?;
            if let It::W(w, l) = &items[j] {
                mentions.push(Mention { word: w.clone(), role: Role::Cmp(op, n), cands: cols_of(l), pos: j });
            }
            consumed[j] = true;
            consumed[k] = true;
            consumed[k + 1] = true;
        }
        // word followed by numbers: equality / IN filter
        for k in 0..items.len() {
            if consumed[k] { continue; }
            if let It::W(w, l) = &items[k] {
                let mut nums = Vec::new();
                let mut j = k + 1;
                while let Some(It::N(n)) = items.get(j) {
                    if consumed[j] { break; }
                    nums.push(n.clone());
                    j += 1;
                }
                if nums.is_empty() { continue; }
                if !has_col(l) { return Err(Refuse::Other(format!("numbers after '{w}' but it is not a column"))); }
                mentions.push(Mention { word: w.clone(), role: Role::Num(nums), cands: cols_of(l), pos: k });
                for c in consumed.iter_mut().take(j).skip(k) { *c = true; }
            }
        }
        if let Some(k) = items.iter().enumerate().position(|(k, x)| !consumed[k] && matches!(x, It::N(_))) {
            if let It::N(n) = &items[k] { return Err(Refuse::Other(format!("number '{n}' has no column"))); }
        }
        // group by
        let mut per_seen = false;
        for k in 0..items.len() {
            if !matches!(&items[k], It::K(t) if t == "per") { continue; }
            per_seen = true;
            consumed[k] = true;
            let mut j = k + 1;
            while j < items.len() {
                if consumed[j] { j += 1; continue; }
                match &items[j] {
                    It::W(w, l) if has_col(l) => {
                        mentions.push(Mention { word: w.clone(), role: Role::Group, cands: cols_of(l), pos: j });
                        consumed[j] = true;
                    }
                    It::W(_, l) if l.iter().all(|x| matches!(x, Ln::Table(_))) => {}
                    It::K(b) if b == "month" || b == "year" => {
                        buckets.push(if b == "month" { "month" } else { "year" });
                        consumed[j] = true;
                    }
                    _ => break,
                }
                j += 1;
            }
        }
        let groups_n = mentions.iter().filter(|m| m.role == Role::Group).count() + buckets.len();
        if per_seen && groups_n == 0 && top.is_none() && !asof {
            return Err(Refuse::Other("'by' / 'per' names no column".into()));
        }
        // distinct target
        if let Some(k) = items.iter().position(|x| matches!(x, It::K(t) if t == "distinct")) {
            let j = (k + 1..items.len()).find(|&j| !consumed[j] && matches!(&items[j], It::W(_, l) if has_col(l)));
            let j = j.ok_or_else(|| Refuse::Other("'distinct' names no column".into()))?;
            if let It::W(w, l) = &items[j] {
                mentions.push(Mention { word: w.clone(), role: Role::Distinct, cands: cols_of(l), pos: j });
            }
            consumed[j] = true;
        }
        // remaining words: table > column > value
        let mut tabs: Vec<(String, usize)> = Vec::new();
        let mut vals: Vec<(String, Vec<(String, String, String)>, usize)> = Vec::new();
        let mut adj: Vec<(usize, String)> = Vec::new();
        for k in 0..items.len() {
            if let It::W(w, l) = &items[k] {
                let ts: Vec<&String> = l.iter().filter_map(|x| if let Ln::Table(t) = x { Some(t) } else { None }).collect();
                if consumed[k] {
                    continue;
                }
                if !ts.is_empty() {
                    if ts.len() > 1 { return Err(Refuse::Tie(w.clone(), ts.iter().map(|t| Ln::Table((*t).clone())).collect())); }
                    tabs.push((ts[0].clone(), k));
                    adj.push((k + 1, ts[0].clone()));
                } else if has_col(l) {
                    mentions.push(Mention { word: w.clone(), role: Role::Plain, cands: cols_of(l), pos: k });
                } else {
                    let vs: Vec<(String, String, String)> = l.iter().filter_map(|x| if let Ln::Val(t, c, v) = x { Some((t.clone(), c.clone(), v.clone())) } else { None }).collect();
                    if vs.is_empty() { return Err(Refuse::Unknown(w.clone())); }
                    vals.push((w.clone(), vs, k));
                }
            }
        }
        // a table word right before a column word narrows it ("transaction date")
        for m in mentions.iter_mut() {
            if let Some((_, t)) = adj.iter().find(|(p, _)| *p == m.pos) {
                let narrowed: Vec<(String, String)> = m.cands.iter().filter(|c| &c.0 == t).cloned().collect();
                if !narrowed.is_empty() { m.cands = narrowed; }
            }
        }
        // 5) table set
        let mut tset: Vec<(String, usize)> = Vec::new();
        let add = |tset: &mut Vec<(String, usize)>, t: &str, pos: usize| {
            if let Some(e) = tset.iter_mut().find(|e| e.0 == t) { e.1 = e.1.min(pos); } else { tset.push((t.to_string(), pos)); }
        };
        for (t, p) in &tabs { add(&mut tset, t, *p); }
        loop {
            let before = tset.len();
            for m in &mentions {
                let ts: BTreeSet<&String> = m.cands.iter().map(|c| &c.0).collect();
                if ts.len() == 1 { add(&mut tset, ts.iter().next().unwrap(), m.pos); }
            }
            for (_, vs, p) in &vals {
                let ts: BTreeSet<&String> = vs.iter().map(|c| &c.0).collect();
                if ts.len() == 1 { add(&mut tset, ts.iter().next().unwrap(), *p); }
            }
            if tset.len() == before { break; }
        }
        if tset.is_empty() {
            if world.tables.len() == 1 {
                tset.push((world.tables[0].name.clone(), 0));
            } else if let Some(m) = mentions.first() {
                return Err(Refuse::Tie(m.word.clone(), m.cands.iter().map(|c| Ln::Col(c.0.clone(), c.1.clone())).collect()));
            } else if let Some(v) = vals.first() {
                return Err(Refuse::Tie(v.0.clone(), v.1.iter().map(|c| Ln::Val(c.0.clone(), c.1.clone(), c.2.clone())).collect()));
            } else {
                return Err(Refuse::Other("no table or column named".into()));
            }
        }
        tset.sort_by_key(|e| e.1);
        let tnames: Vec<String> = tset.iter().map(|e| e.0.clone()).collect();
        if tnames.len() > 2 { return Err(Refuse::Other(format!("needs {} tables", tnames.len()))); }
        // join
        let join_key: Option<String> = if tnames.len() == 2 {
            let (a, b) = (world.table(&tnames[0]).unwrap(), world.table(&tnames[1]).unwrap());
            let shared: Vec<String> = a.columns.iter().filter(|c| ident_ok(&c.0) && b.columns.iter().any(|d| d.0 == c.0)).map(|c| c.0.clone()).collect();
            let keys: Vec<String> = if asof {
                shared.iter().filter(|c| !is_time_col(c, world.numeric(&tnames[0], c))).cloned().collect()
            } else {
                shared.iter().filter(|c| { let l = c.to_lowercase(); l == "id" || l.ends_with("_id") }).cloned().collect()
            };
            if keys.len() != 1 { return Err(Refuse::Other(format!("no single join key between {} and {}", tnames[0], tnames[1]))); }
            Some(keys[0].clone())
        } else {
            None
        };
        if asof && tnames.len() != 2 { return Err(Refuse::Other("'as of' needs two tables with a shared key and time columns".into())); }
        // resolve mentions inside the table set
        let mut resolved: Vec<(Role, String, String, usize)> = Vec::new();
        for m in &mentions {
            let inset: Vec<&(String, String)> = m.cands.iter().filter(|c| tnames.contains(&c.0)).collect();
            if inset.is_empty() {
                return Err(Refuse::Tie(m.word.clone(), m.cands.iter().map(|c| Ln::Col(c.0.clone(), c.1.clone())).collect()));
            }
            let pick = if inset.len() == 1 {
                inset[0]
            } else if inset.iter().all(|c| Some(&c.1) == join_key.as_ref()) {
                inset[0]
            } else {
                return Err(Refuse::Tie(m.word.clone(), inset.iter().map(|c| Ln::Col(c.0.clone(), c.1.clone())).collect()));
            };
            resolved.push((m.role.clone(), pick.0.clone(), pick.1.clone(), m.pos));
        }
        let mut vfilters: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        for (w, vs, _) in &vals {
            let inset: Vec<&(String, String, String)> = vs.iter().filter(|c| tnames.contains(&c.0)).collect();
            if inset.len() != 1 {
                let o: Vec<&(String, String, String)> = if inset.is_empty() { vs.iter().collect() } else { inset };
                return Err(Refuse::Tie(w.clone(), o.iter().map(|c| Ln::Val(c.0.clone(), c.1.clone(), c.2.clone())).collect()));
            }
            let e = vfilters.entry((inset[0].0.clone(), inset[0].1.clone())).or_default();
            if !e.contains(&inset[0].2) { e.push(inset[0].2.clone()); }
        }
        // 6) plan
        let joined = tnames.len() == 2;
        let alias = |t: &str| -> String { format!("t{}", tnames.iter().position(|x| x == t).unwrap_or(0)) };
        let cref = |t: &str, c: &str| -> String { if joined { format!("{}.{}", alias(t), qi(c)) } else { qi(c) } };
        // every column a word linked to counts as used (learning checks them against the example)
        let mut used_cols: BTreeSet<String> = resolved.iter().map(|r| r.2.clone()).collect();
        let is_tc = |t: &str, c: &str| is_time_col(c, world.numeric(t, c));
        // time column
        let tc_mentioned: Vec<(String, String)> = resolved.iter().filter(|r| r.0 == Role::Plain && is_tc(&r.1, &r.2)).map(|r| (r.1.clone(), r.2.clone())).collect();
        let need_tc = !ranges.is_empty() || !buckets.is_empty() || latest.is_some() || asof;
        let tc: Option<(String, String)> = if !need_tc {
            None
        } else if asof {
            None
        } else if let Some(t) = tc_mentioned.first() {
            Some(t.clone())
        } else {
            let all: Vec<(String, String)> = tnames.iter().flat_map(|t| world.time_cols(t).into_iter().map(move |c| (t.clone(), c))).collect();
            if all.len() != 1 {
                return Err(if all.is_empty() { Refuse::Other("no date / time column".into()) } else { Refuse::Tie("date".into(), all.iter().map(|c| Ln::Col(c.0.clone(), c.1.clone())).collect()) });
            }
            Some(all[0].clone())
        };
        let mut where_: Vec<String> = Vec::new();
        let mut filters_json: Vec<Value> = Vec::new();
        for ((t, c), vs) in &vfilters {
            let lit: Vec<String> = vs.iter().map(|v| format!("'{}'", v.replace('\'', "''"))).collect();
            let f = if lit.len() == 1 { format!("{} = {}", cref(t, c), lit[0]) } else { format!("{} IN ({})", cref(t, c), lit.join(", ")) };
            used_cols.insert(c.clone());
            filters_json.push(json!(f));
            where_.push(f);
        }
        for (role, t, c, _) in &resolved {
            let f = match role {
                Role::Num(ns) => if ns.len() == 1 { format!("{} = {}", cref(t, c), ns[0]) } else { format!("{} IN ({})", cref(t, c), ns.join(", ")) },
                Role::Cmp(op, n) => {
                    if !world.numeric(t, c) { return Err(Refuse::Other(format!("'{c}' is not numeric"))); }
                    format!("{} {op} {n}", cref(t, c))
                }
                _ => continue,
            };
            used_cols.insert(c.clone());
            filters_json.push(json!(f));
            where_.push(f);
        }
        if !ranges.is_empty() {
            let (t, c) = tc.clone().ok_or_else(|| Refuse::Other("dates need one date column".into()))?;
            used_cols.insert(c.clone());
            for (lo, hi) in &ranges {
                let r = cref(&t, &c);
                let f = match (*lo == i64::MIN, *hi == i64::MAX) {
                    (false, false) if lo == hi => format!("{r} = '{}'", ymd(*lo)),
                    (false, false) => format!("{r} >= '{}' AND {r} <= '{}'", ymd(*lo), ymd(*hi)),
                    (true, false) => format!("{r} <= '{}'", ymd(*hi)),
                    (false, true) => format!("{r} >= '{}'", ymd(*lo)),
                    _ => continue,
                };
                filters_json.push(json!(f));
                where_.push(f);
            }
        }
        let groups: Vec<(String, String)> = resolved.iter().filter(|r| r.0 == Role::Group).map(|r| (r.1.clone(), r.2.clone())).collect();
        let mut gexprs: Vec<String> = Vec::new();
        for (t, c) in &groups {
            let e = cref(t, c);
            if !gexprs.contains(&e) { gexprs.push(e); }
            used_cols.insert(c.clone());
        }
        for b in &buckets {
            let (t, c) = tc.clone().ok_or_else(|| Refuse::Other("'by month' needs one date column".into()))?;
            used_cols.insert(c.clone());
            gexprs.push(format!("SUBSTR({}, 1, {})", cref(&t, &c), if *b == "month" { 7 } else { 4 }));
        }
        // plain mentions: measures (numeric) and other columns, in question order, deduped, without the time column
        let mut plain: Vec<(String, String)> = Vec::new();
        for r in resolved.iter().filter(|r| r.0 == Role::Plain) {
            let p = (r.1.clone(), r.2.clone());
            if is_tc(&p.0, &p.1) || plain.contains(&p) || groups.contains(&p) { continue; }
            plain.push(p);
        }
        let measures: Vec<&(String, String)> = plain.iter().filter(|p| world.numeric(&p.0, &p.1)).collect();
        let others: Vec<&(String, String)> = plain.iter().filter(|p| !world.numeric(&p.0, &p.1)).collect();
        let distinct_col = resolved.iter().find(|r| r.0 == Role::Distinct).map(|r| (r.1.clone(), r.2.clone()));
        let mut checks: Vec<Check> = Vec::new();
        let from = if joined {
            let k = join_key.clone().unwrap();
            used_cols.insert(k.clone());
            if asof {
                let (lt, rt) = (world.time_cols(&tnames[0]), world.time_cols(&tnames[1]));
                if lt.len() != 1 || rt.len() != 1 { return Err(Refuse::Other("'as of' needs one time column in each table".into())); }
                used_cols.insert(lt[0].clone());
                used_cols.insert(rt[0].clone());
                let (k, l, r) = (qi(&k), qi(&lt[0]), qi(&rt[0]));
                // two rows of the right table with one key and time are exchangeable
                checks.push(Check::NoRows { sql: format!("SELECT {k}, {r} FROM {} GROUP BY {k}, {r} HAVING COUNT(*) > 1", qi(&tnames[1])) });
                format!("{} t0 ASOF JOIN {} t1 ON t0.{k} = t1.{k} AND t0.{l} >= t1.{r}", qi(&tnames[0]), qi(&tnames[1]))
            } else {
                let k = qi(&k);
                format!("{} t0 JOIN {} t1 ON t0.{k} = t1.{k}", qi(&tnames[0]), qi(&tnames[1]))
            }
        } else {
            qi(&tnames[0])
        };
        let wh = if where_.is_empty() { String::new() } else { format!(" WHERE {}", where_.join(" AND ")) };
        let one_measure = |what: &str| -> Result<(String, String), Refuse> {
            match measures.len() {
                1 => Ok(measures[0].clone()),
                0 => Err(Refuse::Other(format!("{what} needs a numeric column"))),
                _ => Err(Refuse::Tie(what.into(), measures.iter().map(|m| Ln::Col(m.0.clone(), m.1.clone())).collect())),
            }
        };
        let no_others = || -> Result<(), Refuse> {
            match others.first() { Some(o) => Err(Refuse::Other(format!("column '{}' has no role in the question", o.1))), None => Ok(()) }
        };
        let gl = gexprs.join(", ");
        let (shape, sql) = if asof {
            let lt = world.time_cols(&tnames[0])[0].clone();
            let k = join_key.clone().unwrap();
            let first = world.table(&tnames[0]).unwrap().columns.iter().find(|c| ident_ok(&c.0)).map(|c| c.0.clone()).unwrap();
            let mut proj: Vec<String> = Vec::new();
            for (t, c) in [(&tnames[0], &first), (&tnames[0], &lt), (&tnames[0], &k)] {
                let e = format!("{}.{}", alias(t), qi(c));
                if !proj.contains(&e) { proj.push(e); }
                used_cols.insert(c.clone());
            }
            for (t, c) in &plain {
                if *c == k { continue; }
                let e = format!("{}.{}", alias(t), qi(c));
                if !proj.contains(&e) { proj.push(e); }
                used_cols.insert(c.clone());
            }
            if agg.is_some() || count || !groups.is_empty() { return Err(Refuse::Other("'as of' with aggregates is not supported".into())); }
            ("asof_rows", format!("SELECT {} FROM {from}{wh} ORDER BY t0.{}", proj.join(", "), qi(&first)))
        } else if let Some((n, desc)) = &top {
            if gexprs.is_empty() { return Err(Refuse::Other("top N needs the column to rank".into())); }
            no_others()?;
            let (expr, name) = if measures.is_empty() {
                if !count { return Err(Refuse::Other("top N by what?".into())); }
                ("COUNT(*)".to_string(), qi("row_count"))
            } else {
                let (t, c) = one_measure("top N")?;
                used_cols.insert(c.clone());
                let f = agg.clone().unwrap_or_else(|| "SUM".into());
                (format!("{f}({})", cref(&t, &c)), qi(&format!("{}_{c}", f.to_lowercase())))
            };
            let dir = if *desc { "DESC" } else { "ASC" };
            let ranked = format!("SELECT {gl}, {expr} AS {name} FROM {from}{wh} GROUP BY {gl} ORDER BY {name} {dir}, {gl}");
            let k: usize = n.parse().map_err(|_| Refuse::Other("top / bottom needs a number".into()))?;
            checks.push(Check::Cut { sql: format!("{ranked} LIMIT {}", k + 1), n: k });
            ("top_n", format!("{ranked} LIMIT {n}"))
        } else if let Some(desc) = latest {
            if joined { return Err(Refuse::Other("latest across two tables is not supported".into())); }
            if agg.is_some() || count || !buckets.is_empty() { return Err(Refuse::Other("latest with aggregates is not supported".into())); }
            let tcol = qi(&tc.clone().unwrap().1);
            let dir = if desc { "DESC" } else { "ASC" };
            for p in &plain { used_cols.insert(p.1.clone()); }
            let extra: Vec<String> = plain.iter().map(|p| qi(&p.1)).collect();
            if gexprs.is_empty() {
                let proj = if extra.is_empty() { "*".to_string() } else { extra.join(", ") };
                checks.push(Check::Cut { sql: format!("SELECT {tcol} FROM {from}{wh} ORDER BY {tcol} {dir} LIMIT 2"), n: 1 });
                ("latest_row", format!("SELECT {proj} FROM {from}{wh} ORDER BY {tcol} {dir} LIMIT 1"))
            } else {
                let proj = if extra.is_empty() { "*".to_string() } else { format!("{gl}, {}, {tcol}", extra.join(", ")) };
                checks.push(Check::OnePerGroup { sql: format!("SELECT {gl}, {tcol} FROM {from}{wh} QUALIFY RANK() OVER (PARTITION BY {gl} ORDER BY {tcol} {dir}) = 1") });
                ("latest_per_key", format!("SELECT {proj} FROM {from}{wh} QUALIFY ROW_NUMBER() OVER (PARTITION BY {gl} ORDER BY {tcol} {dir}) = 1 ORDER BY {gl}"))
            }
        } else if let Some(f) = &agg {
            no_others()?;
            let (t, c) = one_measure(&f.to_lowercase())?;
            used_cols.insert(c.clone());
            let e = format!("{f}({}) AS {}", cref(&t, &c), qi(&format!("{}_{c}", f.to_lowercase())));
            if gexprs.is_empty() {
                ("aggregate", format!("SELECT {e} FROM {from}{wh}"))
            } else {
                ("aggregate_by", format!("SELECT {gl}, {e} FROM {from}{wh} GROUP BY {gl} ORDER BY {gl}"))
            }
        } else if count {
            let target: Option<(String, String)> = if let Some(d) = &distinct_col {
                Some(d.clone())
            } else if tabs.is_empty() && plain.len() == 1 && gexprs.is_empty() {
                Some(plain[0].clone())
            } else {
                if !(tabs.len() + vals.len() > 0 || !where_.is_empty() || !gexprs.is_empty()) && !plain.is_empty() {
                    return Err(Refuse::Other("count of what?".into()));
                }
                if let Some(o) = plain.first() { return Err(Refuse::Other(format!("column '{}' has no role in the question", o.1))); }
                None
            };
            let e = match &target {
                Some((t, c)) => { used_cols.insert(c.clone()); format!("COUNT(DISTINCT {}) AS {}", cref(t, c), qi(&format!("distinct_{c}"))) }
                None => format!("COUNT(*) AS {}", qi("row_count")),
            };
            if gexprs.is_empty() {
                ("count", format!("SELECT {e} FROM {from}{wh}"))
            } else {
                ("count_by", format!("SELECT {gl}, {e} FROM {from}{wh} GROUP BY {gl} ORDER BY {gl}"))
            }
        } else if distinct_col.is_some() || list {
            if !gexprs.is_empty() { return Err(Refuse::Other("listing with 'by' is not supported".into())); }
            let mut cols: Vec<String> = Vec::new();
            if let Some((t, c)) = &distinct_col { cols.push(cref(t, c)); used_cols.insert(c.clone()); }
            for (t, c) in &plain {
                let e = cref(t, c);
                if !cols.contains(&e) { cols.push(e); used_cols.insert(c.clone()); }
            }
            if distinct_col.is_some() {
                let l = cols.join(", ");
                ("distinct_rows", format!("SELECT DISTINCT {l} FROM {from}{wh} ORDER BY {l}"))
            } else if cols.is_empty() {
                ("rows", format!("SELECT * FROM {from}{wh}"))
            } else {
                ("rows", format!("SELECT {} FROM {from}{wh}", cols.join(", ")))
            }
        } else {
            return Err(Refuse::Other("no rule fits the question".into()));
        };
        if verify {
            let measure: Option<(String, String)> = if matches!(shape, "top_n" | "aggregate" | "aggregate_by") { measures.first().map(|m| (*m).clone()) } else { None };
            let trusted: BTreeSet<String> = ov.keys().cloned().chain(self.aliases.iter().filter(|a| a.2 > 0).map(|a| a.0.clone())).collect();
            crate::grounding::check(&crate::grounding::Reading {
                q,
                raw: &raw,
                items: &items,
                words: &iwords,
                gaps: &gaps,
                consumed: &consumed,
                resolved: &resolved,
                vals: &vals,
                tnames: &tnames,
                tabs: &tabs,
                join_key: join_key.as_ref(),
                ranges: &ranges,
                agg: agg.as_deref(),
                measure: measure.as_ref(),
                plain: &plain,
                distinct: distinct_col.as_ref(),
                used_cols: &used_cols,
                shape,
                trusted: &trusted,
                ov,
                world,
            })?;
        }
        let plan = json!({
            "shape": shape,
            "tables": tnames,
            "join": join_key.as_ref().map(|k| json!({"kind": if asof { "asof" } else { "inner" }, "key": k})),
            "group_by": gexprs,
            "filters": filters_json,
            "top": top.as_ref().map(|t| json!({"n": t.0, "desc": t.1})),
            "matches": matches,
        });
        Ok(Out { sql, plan, tables: tnames, cols: used_cols.into_iter().collect(), used, checks })
    }

    /// Stored question -> SQL first (identical content tokens), then the grammar.
    pub fn answer(&self, q: &str, world: &World) -> Result<Out, Refuse> {
        let key = plan_key(q);
        if let Some(p) = self.plans.iter().find(|p| p.0 == key && p.2 > 0) {
            return Ok(Out { sql: p.1.clone(), plan: json!({"shape": "stored", "key": key}), tables: vec![], cols: vec![], used: vec![], checks: vec![Check::AnyOrder] });
        }
        self.reason(q, world, &BTreeMap::new())
    }

    /// Learning search: readings where unknown words stand for a column / table / keyword and ties take one
    /// side; a reading fits when its result equals `target` and every table / column it uses appears in
    /// `example_sql`. Returns the one fitting assignment (empty = already answered as is).
    pub fn search(&self, q: &str, world: &World, example_sql: &str, run: &mut dyn FnMut(&str) -> Option<Vec<Vec<String>>>, target: &[Vec<String>]) -> Result<BTreeMap<String, Ln>, String> {
        let words: BTreeSet<String> = example_sql.to_lowercase().split(|c: char| !(c.is_alphanumeric() || c == '_')).map(str::to_string).collect();
        let mut stack: Vec<BTreeMap<String, Ln>> = vec![BTreeMap::new()];
        let mut seen: BTreeSet<Vec<(String, Ln)>> = BTreeSet::new();
        let mut fits: Vec<BTreeMap<String, Ln>> = Vec::new();
        let mut nodes = 0;
        while let Some(ov) = stack.pop() {
            nodes += 1;
            if nodes > 5000 { break; }
            if !seen.insert(ov.clone().into_iter().collect()) { continue; }
            // the example's own result checks each reading here
            match self.read(q, world, &ov, false) {
                Ok(out) => {
                    let names_ok = out.tables.iter().chain(out.cols.iter()).all(|n| words.contains(&n.to_lowercase()));
                    if names_ok && run(&out.sql).map_or(false, |rows| rows_equal(&rows, target)) {
                        fits.push(ov);
                    }
                }
                Err(Refuse::Unknown(w)) if ov.len() < 3 => {
                    for t in world.all_targets() {
                        let mut o = ov.clone();
                        o.insert(stem(&w), t);
                        stack.push(o);
                    }
                }
                Err(Refuse::Tie(w, opts)) if ov.len() < 3 => {
                    for t in opts {
                        let mut o = ov.clone();
                        o.insert(stem(&w), t);
                        stack.push(o);
                    }
                }
                Err(_) => {}
            }
        }
        let mut uniq: Vec<BTreeMap<String, Ln>> = Vec::new();
        for f in fits { if !uniq.contains(&f) { uniq.push(f); } }
        if uniq.iter().any(|f| f.is_empty()) { return Ok(BTreeMap::new()); }
        let pick: Vec<&BTreeMap<String, Ln>> = if uniq.len() > 1 { uniq.iter().filter(|f| !f.values().any(|l| *l == Ln::Ignore)).collect() } else { uniq.iter().collect() };
        match pick.len() {
            1 => Ok(pick[0].clone()),
            0 => Err("no reading of the question gives the example's result".into()),
            n => Err(format!("{n} readings fit the example; not learned: {}", pick.iter().map(|f| f.iter().map(|(k, v)| format!("{k}={}", v.enc())).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(" | "))),
        }
    }
}

/// Sorted row sets equal, numbers within 1e-6.
pub fn rows_equal(a: &[Vec<String>], b: &[Vec<String>]) -> bool {
    if a.len() != b.len() { return false; }
    let norm = |r: &[Vec<String>]| -> Vec<Vec<String>> {
        let mut v: Vec<Vec<String>> = r.iter().map(|row| row.iter().map(|c| match c.parse::<f64>() { Ok(f) if f.is_finite() => format!("{:.6}", f), _ => c.clone() }).collect()).collect();
        v.sort();
        v
    };
    let (x, y) = (norm(a), norm(b));
    x.iter().zip(y.iter()).all(|(r, s)| r.len() == s.len() && r.iter().zip(s).all(|(p, q)| p == q || matches!((p.parse::<f64>(), q.parse::<f64>()), (Ok(f), Ok(g)) if (f - g).abs() <= 1e-6 * (1.0 + f.abs().max(g.abs())))))
}

// ─── proposer + storage ──────────────────────────────────────────────────────

pub struct ReasonerProposer {
    pub today: i64,
    pub r: Reasoner,
    last: RefCell<Option<Value>>,
    checks: RefCell<Vec<Check>>,
    /// task models (docs/TASK_MODELS.md), only when the controller sets `reasoner_models = on`
    pub models: RefCell<Option<crate::taskm::Models>>,
}

fn store_dir(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("reasoner")
}

impl ReasonerProposer {
    pub fn new(r: Reasoner) -> ReasonerProposer {
        ReasonerProposer { today: r.today, r, last: RefCell::new(None), checks: RefCell::new(Vec::new()), models: RefCell::new(None) }
    }
    /// The owner's learned aliases and mappings (none yet = empty).
    pub fn load(owner: &str, today: i64) -> ReasonerProposer {
        let mut r = Reasoner::new(today);
        let dir = store_dir(owner);
        for row in crate::kore_rows::read(&dir.join("aliases.kore")).unwrap_or_default() {
            if let (Some(t), Some(l), Some(w)) = (row["token"].as_str(), row["target"].as_str().and_then(Ln::dec), row["weight"].as_i64()) {
                r.aliases.push((t.to_string(), l, w));
            }
        }
        for row in crate::kore_rows::read(&dir.join("plans.kore")).unwrap_or_default() {
            if let (Some(k), Some(s), Some(w)) = (row["key"].as_str(), row["sql"].as_str(), row["weight"].as_i64()) {
                r.plans.push((k.to_string(), s.to_string(), w));
            }
        }
        let p = ReasonerProposer::new(r);
        *p.models.borrow_mut() = crate::taskm::for_owner(owner, today);
        p
    }
}

impl SqlProposer for ReasonerProposer {
    fn name(&self) -> &str { "reasoner" }
    fn propose(&self, question: &str, tables: &[TableSchema]) -> Option<String> {
        self.propose_data(question, tables, &[])
    }
    fn propose_data(&self, question: &str, tables: &[TableSchema], blocks: &[DataBlock]) -> Option<String> {
        let world = if blocks.len() == tables.len() { World::new(tables, blocks) } else { World { tables: tables.iter().filter(|t| ident_ok(&t.name)).collect(), values: vec![], unique: BTreeSet::new() } };
        let got = match self.models.borrow_mut().as_mut() {
            Some(m) => m.answer(&self.r, question, &world),
            None => self.r.answer(question, &world),
        };
        match got {
            Ok(o) => {
                let mut p = o.plan;
                p["sql"] = json!(o.sql);
                *self.last.borrow_mut() = Some(p);
                *self.checks.borrow_mut() = o.checks;
                Some(o.sql)
            }
            Err(e) => {
                *self.last.borrow_mut() = Some(json!({ "refused": e.msg() }));
                None
            }
        }
    }
    fn explain(&self) -> Option<Value> { self.last.borrow().clone() }
    fn checks(&self, _question: &str, _tables: &[TableSchema]) -> Vec<Check> { self.checks.borrow().clone() }
}

pub(crate) fn save(owner: &str, r: &Reasoner) -> Result<(), String> {
    let dir = store_dir(owner);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let write = |name: &str, rows: Vec<Value>| -> Result<(), String> {
        let p = dir.join(name);
        if rows.is_empty() {
            if p.exists() { std::fs::remove_file(&p).map_err(|e| e.to_string())?; }
            return Ok(());
        }
        crate::kore_rows::write(&p, &rows)
    };
    write("aliases.kore", r.aliases.iter().map(|a| json!({"token": a.0, "target": a.1.enc(), "weight": a.2})).collect())?;
    write("plans.kore", r.plans.iter().map(|p| json!({"key": p.0, "sql": p.1, "weight": p.2})).collect())
}

fn log_event(owner: &str, v: &Value) -> Result<String, String> {
    let ev = NewEvent { source: "reasoner".into(), occurred_at: vl::now_iso(), kind: "statement".into(), text: v.to_string(), tags: vec!["reasoner_learn".into()], redacted: false };
    let mut log = crate::log_tools::open(owner).map_err(|e| e.to_string())?;
    let info = log.append_events(&[ev]).map_err(|e| e.to_string())?;
    Ok(info.event_ids.first().cloned().unwrap_or_default())
}

fn run_rows(ctx: &kore_sql::KqlContext, sql: &str) -> Option<Vec<Vec<String>>> {
    kore_sql::execute(sql, ctx).ok().map(|b| crate::kore_query::block_to_rows(&b))
}

/// Teach: the caller's SQL is the right answer to `question`. Stores the new aliases and the mapping.
pub fn learn(owner: &str, question: &str, tables: &[(String, String)], sql: &str, today: i64) -> Result<Value, String> {
    let (ctx, schemas, blocks) = crate::ask::load_tables(owner, tables)?;
    let target = run_rows(&ctx, sql).ok_or("the example SQL failed")?;
    let mut p = ReasonerProposer::load(owner, today);
    let world = World::new(&schemas, &blocks);
    let fit = p.r.search(question, &world, sql, &mut |s| run_rows(&ctx, s), &target)?;
    let mut added = Vec::new();
    for (tok, l) in &fit {
        match p.r.aliases.iter_mut().find(|a| &a.0 == tok && &a.1 == l) {
            Some(a) => a.2 = a.2.max(0) + 1,
            None => p.r.aliases.push((tok.clone(), l.clone(), 1)),
        }
        added.push(json!({"token": tok, "target": l.enc()}));
    }
    let key = plan_key(question);
    p.r.plans.retain(|x| x.0 != key);
    p.r.plans.push((key.clone(), sql.trim().trim_end_matches(';').to_string(), 1));
    save(owner, &p.r)?;
    let ev = json!({"event": "learn", "question": question, "key": key, "aliases": added});
    let eid = log_event(owner, &ev)?;
    // L3.2: every alias the owner teaches is also recorded with its evidence event and source (rollback-able)
    crate::aliaslearn::record_owner(owner, question, sql, &fit, &eid);
    Ok(json!({"learned": true, "aliases": added, "key": key}))
}

/// The reasoner's answer to `question` was right (promote what it used) or wrong (demote, drop the mapping).
pub fn confirm(owner: &str, question: &str, tables: &[(String, String)], correct: bool, today: i64) -> Result<Value, String> {
    let (_ctx, schemas, blocks) = crate::ask::load_tables(owner, tables)?;
    let mut p = ReasonerProposer::load(owner, today);
    let world = World::new(&schemas, &blocks);
    let key = plan_key(question);
    let used = p.r.read(question, &world, &BTreeMap::new(), false).map(|o| o.used).unwrap_or_default();
    let d = if correct { 1 } else { -1 };
    let mut changed = Vec::new();
    for (tok, l) in &used {
        if let Some(a) = p.r.aliases.iter_mut().find(|a| &a.0 == tok && &a.1 == l) {
            a.2 += d;
            changed.push(json!({"token": tok, "target": l.enc(), "weight": a.2}));
        }
    }
    let mut dropped = false;
    if !correct {
        let n = p.r.plans.len();
        p.r.plans.retain(|x| x.0 != key);
        dropped = p.r.plans.len() != n;
    }
    save(owner, &p.r)?;
    let ev = json!({"event": if correct { "confirm" } else { "demote" }, "question": question, "key": key, "aliases": changed, "mapping_dropped": dropped});
    log_event(owner, &ev)?;
    Ok(json!({"confirmed": correct, "aliases": changed, "mapping_dropped": dropped}))
}
