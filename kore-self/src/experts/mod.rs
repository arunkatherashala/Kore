//! Experts team, phase 1 (docs/EXPERTS_V3.md): router -> one expert -> verify on KORE -> answer | refuse.
//! Here: extra synthetic train schemas, schema summaries, dialect rewrites, the router and the verify vote.
#![allow(dead_code)]

use crate::learners::models::Logit;
use crate::learners::{Learner, Rng};
use crate::taskm::data::Schema;

pub const DIALECTS: [&str; 6] = ["kore", "duckdb", "postgres", "spark", "snowflake", "tsql"];

// ─── extra train schemas ─────────────────────────────────────────────────────

const FACTS: &[&str] = &["sales", "shipments", "bookings", "payments", "rentals", "repairs", "claims", "tickets", "deliveries", "purchases",
    "donations", "flights", "games", "sessions", "jobs", "inspections", "subscriptions", "transfers", "harvests", "events", "matches", "calls",
    "invoices", "deposits", "reviews", "enrollments"];
const KEYS: &[&str] = &["store", "agent", "vendor", "client", "owner", "pilot", "player", "user", "worker", "inspector", "farm", "venue", "team",
    "caller", "supplier", "guest", "tenant", "mechanic", "donor", "broker", "courier", "artist", "coach", "nurse", "seller"];
type Pool = (&'static str, &'static [&'static str]);
const CATS: &[Pool] = &[("region", &["area"]), ("channel", &["medium"]), ("category", &["group"]), ("priority", &["urgency"]), ("color", &["colour"]),
    ("size", &["dimension"]), ("method", &["way"]), ("carrier", &["shipper"]), ("tier", &["class"]), ("mode", &["manner"]), ("sector", &["industry"]),
    ("brand", &["make"]), ("platform", &["system"]), ("season", &["period"]), ("shift", &["slot"]), ("stage", &["phase"]), ("origin", &["source"]),
    ("country", &["nation"]), ("market", &[]), ("cabin", &[]), ("surface", &["ground"]), ("format", &[]), ("source", &[]), ("kind", &["type"])];
const MEAS: &[Pool] = &[("amount", &["value"]), ("revenue", &["income", "earnings"]), ("weight", &["mass"]), ("hours", &["time"]), ("rating", &["stars"]),
    ("tip", &["gratuity"]), ("discount", &["reduction"]), ("fee", &["charge"]), ("profit", &["margin", "gain"]), ("salary", &["pay", "wage"]),
    ("speed", &["pace"]), ("tax", &["levy"]), ("calories", &["energy"]), ("seats", &["places"]), ("bonus", &["reward"]), ("total", &[])];
const VALS: &[&str] = &["north", "south", "east", "west", "online", "retail", "express", "standard", "premium", "basic", "small", "medium", "large",
    "high", "low", "urgent", "normal", "card", "cash", "wire", "summer", "winter", "day", "night", "early", "late", "new", "used", "green", "amber",
    "silver", "bronze", "domestic", "foreign", "indoor", "outdoor", "manual", "auto", "solo", "group", "local", "remote", "clay", "grass", "hard",
    "first", "second", "third", "vip", "lite", "pro", "mini", "mega", "alpha", "delta", "omega", "orange", "violet", "coral", "ivory"];
const SYL: &[&str] = &["ka", "lo", "mi", "ra", "tu", "ve", "zo", "pa", "ni", "sh", "dor", "ben", "qua", "lix", "mor", "tan", "gel", "fi", "ru", "xo"];
/// names the test schemas (energy, library) use: never generated for train
const TEST_NAMES: &[&str] = &["readings", "meters", "loans", "members", "zone", "tariff", "site", "model", "usage", "genre", "branch", "plan", "level",
    "fine", "pages", "cost", "reading_id", "meter_id", "loan_id", "member_id", "read_date", "loan_date", "installed_date", "mname"];

fn leak(s: String) -> &'static str { Box::leak(s.into_boxed_str()) }
fn pick<'a, T>(r: &mut Rng, v: &'a [T]) -> &'a T { &v[r.below(v.len())] }

fn pseudo(r: &mut Rng, used: &mut Vec<String>) -> String {
    loop {
        let n = 2 + r.below(2);
        let w: String = (0..n).map(|_| *pick(r, SYL)).collect();
        if !used.contains(&w) && !TEST_NAMES.contains(&w.as_str()) {
            used.push(w.clone());
            return w;
        }
    }
}

/// `n` extra train schemas (deterministic). Every third uses pseudo-words for names and values.
pub fn extra_schemas(n: usize, seed: u64) -> Vec<Schema> {
    let mut r = Rng::new(seed);
    let mut out = Vec::new();
    for i in 0..n {
        let ps = i % 3 == 2;
        let mut used: Vec<String> = Vec::new();
        let mut word = |r: &mut Rng, pool: &[&'static str], used: &mut Vec<String>| -> String {
            if ps { return pseudo(r, used); }
            loop {
                let w = pick(r, pool).to_string();
                if !used.contains(&w) && !TEST_NAMES.contains(&w.as_str()) { used.push(w.clone()); return w; }
            }
        };
        let fact = if ps { format!("{}s", word(&mut r, FACTS, &mut used)) } else { word(&mut r, FACTS, &mut used) };
        let fsing = fact.trim_end_matches('s').to_string();
        let kw = word(&mut r, KEYS, &mut used);
        let mut colpool = |r: &mut Rng, pool: &[Pool], used: &mut Vec<String>| -> (String, &'static [&'static str]) {
            if ps { return (pseudo(r, used), &[]); }
            loop {
                let (c, s) = *pick(r, pool);
                if !used.iter().any(|u| u == c) && !TEST_NAMES.contains(&c) { used.push(c.to_string()); return (c.to_string(), s); }
            }
        };
        let mut vals = |r: &mut Rng, used: &mut Vec<String>| -> &'static [&'static str] {
            let k = 2 + r.below(3);
            let v: Vec<&'static str> = (0..k).map(|_| leak(word(r, VALS, used))).collect();
            Box::leak(v.into_boxed_slice())
        };
        let (c1, s1) = colpool(&mut r, CATS, &mut used);
        let (c2, s2) = colpool(&mut r, CATS, &mut used);
        let (c3, s3) = colpool(&mut r, CATS, &mut used);
        let (c4, s4) = colpool(&mut r, CATS, &mut used);
        let (m1, sm1) = colpool(&mut r, MEAS, &mut used);
        let (m2, sm2) = colpool(&mut r, MEAS, &mut used);
        let v1 = vals(&mut r, &mut used);
        let v2 = vals(&mut r, &mut used);
        let v3 = vals(&mut r, &mut used);
        let v4 = vals(&mut r, &mut used);
        let ddate = *pick(&mut r, &["start_date", "created_date", "signup_date", "opened_date"]);
        let syn: Vec<(&'static str, &'static [&'static str])> = [(&m1, sm1), (&m2, sm2), (&c1, s1), (&c2, s2), (&c3, s3), (&c4, s4)]
            .into_iter().filter(|(_, s)| !s.is_empty()).map(|(c, s)| (leak(c.clone()), s)).collect();
        out.push(Schema {
            name: leak(format!("x{i}")),
            fact: leak(fact.clone()),
            id: leak(format!("{fsing}_id")),
            key: leak(format!("{kw}_id")),
            key_word: leak(kw.clone()),
            cat1: (leak(c1), v1),
            date: leak(format!("{fsing}_date")),
            m1: leak(m1),
            m2: leak(m2),
            cat2: (leak(c2), v2),
            dim: leak(format!("{kw}s")),
            dname: leak(format!("{}name", &kw[..1])),
            cat3: (leak(c3), v3),
            cat4: (leak(c4), v4),
            ddate,
            syn: Box::leak(syn.into_boxed_slice()),
        });
    }
    out
}

/// `fact(id, key, cat1[v|v], date, m1, m2, cat2[v|v]) ; dim(key, dname, cat3[..], cat4[..], ddate)`
pub fn summary(s: &Schema) -> String {
    let c = |x: (&str, &[&str])| format!("{}[{}]", x.0, x.1.join("|"));
    format!("{}({}, {}, {}, {}, {}, {}, {}) ; {}({}, {}, {}, {}, {})", s.fact, s.id, s.key, c(s.cat1), s.date, s.m1, s.m2, c(s.cat2),
        s.dim, s.key, s.dname, c(s.cat3), c(s.cat4), s.ddate)
}

pub fn prompt(dialect: &str, s: &Schema, question: &str) -> String {
    format!("<{dialect}> {} | {question} =>", summary(s))
}

// ─── dialect rewrites ────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Tk { Word(String), Str(String), Other(String) }

fn lex(sql: &str) -> Vec<Tk> {
    let c: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\'' {
            let mut j = i + 1;
            while j < c.len() && c[j] != '\'' { j += 1; }
            out.push(Tk::Str(c[i + 1..j.min(c.len())].iter().collect()));
            i = j + 1;
        } else if c[i].is_alphanumeric() || c[i] == '_' {
            let mut j = i;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') { j += 1; }
            out.push(Tk::Word(c[i..j].iter().collect()));
            i = j;
        } else {
            out.push(Tk::Other(c[i].to_string()));
            i += 1;
        }
    }
    out
}

const KWS: &[&str] = &["SELECT", "FROM", "WHERE", "AND", "OR", "GROUP", "BY", "ORDER", "LIMIT", "JOIN", "ON", "AS", "DESC", "ASC", "DISTINCT",
    "HAVING", "QUALIFY", "OVER", "PARTITION", "IN", "NOT", "NULL", "TOP"];

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && s.chars().enumerate().all(|(i, ch)| i == 4 || i == 7 || ch.is_ascii_digit())
}

/// Latest-per-key gold `SELECT t.g, t.m, t.d FROM f t JOIN (SELECT g AS a, MAX(d) AS dd FROM f GROUP BY g) x ON ...` -> (g, m, d, f)
fn latest_parts(sql: &str) -> Option<(String, String, String, String)> {
    let rest = sql.strip_prefix("SELECT t.")?;
    if !sql.contains(") x ON t.") { return None; }
    let (cols, rest) = rest.split_once(" FROM ")?;
    let cs: Vec<&str> = cols.split(", t.").collect();
    if cs.len() != 3 { return None; }
    let f = rest.split_whitespace().next()?;
    Some((cs[0].into(), cs[1].into(), cs[2].into(), f.into()))
}

/// Rule-based rewrite of a KORE gold query into `dialect` (docs/EXPERTS_V3.md).
pub fn rewrite(sql: &str, dialect: &str) -> String {
    let mut s = sql.to_string();
    if let Some((g, m, d, f)) = latest_parts(sql) {
        match dialect {
            "duckdb" | "snowflake" => s = format!("SELECT {g}, {m}, {d} FROM {f} QUALIFY RANK() OVER (PARTITION BY {g} ORDER BY {d} DESC) = 1"),
            "spark" => s = format!("SELECT {g}, {m}, {d} FROM (SELECT {g}, {m}, {d}, RANK() OVER (PARTITION BY {g} ORDER BY {d} DESC) AS rk FROM {f}) x WHERE rk = 1"),
            _ => {}
        }
    }
    let mut limit = None;
    if dialect == "tsql" {
        if let Some(i) = s.rfind(" LIMIT ") {
            limit = Some(s[i + 7..].trim().to_string());
            s.truncate(i);
        }
    }
    let toks = lex(&s);
    let mut out = String::new();
    for (i, t) in toks.iter().enumerate() {
        match t {
            Tk::Str(v) if is_date(v) => out.push_str(&match dialect {
                "duckdb" => format!("DATE '{v}'"),
                "postgres" => format!("'{v}'::date"),
                "spark" => format!("to_date('{v}')"),
                "snowflake" => format!("'{v}'::DATE"),
                "tsql" => format!("CAST('{v}' AS DATE)"),
                _ => format!("'{v}'"),
            }),
            Tk::Str(v) => out.push_str(&format!("'{v}'")),
            Tk::Word(w) => {
                let func = toks.get(i + 1) == Some(&Tk::Other("(".into()));
                let ident = !KWS.contains(&w.as_str()) && !func && !w.chars().all(|c| c.is_ascii_digit()) && w != "RANK";
                match (dialect, ident) {
                    ("spark", true) => out.push_str(&format!("`{w}`")),
                    ("tsql", true) => out.push_str(&format!("[{w}]")),
                    _ => out.push_str(w),
                }
            }
            Tk::Other(o) => out.push_str(o),
        }
    }
    if let Some(n) = limit {
        out = out.replacen("SELECT ", &format!("SELECT TOP {n} "), 1);
    }
    out
}

// ─── router ──────────────────────────────────────────────────────────────────

pub const ROUTER_D: usize = 4096;
pub const EXPERTS: [&str; 2] = ["none", "sql"];

pub fn router_features(text: &str) -> Vec<f64> {
    let words: Vec<String> = text.to_lowercase().split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')).filter(|w| !w.is_empty()).map(str::to_string).collect();
    let mut x = vec![0.0; ROUTER_D];
    let mut h = |s: &str| {
        let mut v: u64 = 1469598103934665603;
        for b in s.bytes() { v = (v ^ b as u64).wrapping_mul(1099511628211); }
        x[(v % ROUTER_D as u64) as usize] = 1.0;
    };
    for (i, w) in words.iter().enumerate() {
        h(w);
        if i > 0 { h(&format!("{} {}", words[i - 1], w)); }
    }
    let n = x.iter().sum::<f64>().sqrt().max(1.0);
    x.iter_mut().for_each(|v| *v /= n);
    x
}

/// Two logistic heads: expert {none, sql} and SQL dialect (index into DIALECTS).
pub struct Router { pub expert: Logit, pub dialect: Logit }

impl Router {
    /// `data`: (text, expert index, dialect index for sql requests)
    pub fn fit(data: &[(String, usize, usize)], epochs: usize, seed: u64) -> Router {
        let mut rt = Router { expert: Logit::new(ROUTER_D, 2, 0.5), dialect: Logit::new(ROUTER_D, DIALECTS.len(), 0.5) };
        let xs: Vec<Vec<f64>> = data.iter().map(|d| router_features(&d.0)).collect();
        let mut idx: Vec<usize> = (0..data.len()).collect();
        let mut r = Rng::new(seed);
        for _ in 0..epochs {
            for i in (1..idx.len()).rev() { let j = r.below(i + 1); idx.swap(i, j); }
            for &i in &idx {
                rt.expert.learn(&xs[i], data[i].1);
                if data[i].1 == 1 { rt.dialect.learn(&xs[i], data[i].2); }
            }
        }
        rt
    }
    pub fn route(&mut self, text: &str) -> (usize, usize) {
        let x = router_features(text);
        let am = |p: Vec<f64>| p.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i).unwrap_or(0);
        (am(self.expert.predict(&x)), am(self.dialect.predict(&x)))
    }
}

// ─── verify vote ─────────────────────────────────────────────────────────────

/// Index of the candidate to answer with: the largest group of equal results, if it has >= `v` votes and no tie
/// for first place. `None` = refuse. Candidates that failed to run are `None` and never vote.
pub fn vote(results: &[Option<Vec<Vec<String>>>], v: usize) -> Option<usize> {
    let mut groups: Vec<(usize, usize)> = Vec::new(); // (first index, votes)
    for (i, r) in results.iter().enumerate() {
        let Some(r) = r else { continue };
        match groups.iter_mut().find(|(j, _)| crate::reasoner::rows_equal(results[*j].as_ref().unwrap(), r)) {
            Some(g) => g.1 += 1,
            None => groups.push((i, 1)),
        }
    }
    groups.sort_by(|a, b| b.1.cmp(&a.1));
    match groups.as_slice() {
        [] => None,
        [a, b, ..] if a.1 == b.1 => None,
        [a, ..] if a.1 >= v => Some(a.0),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
