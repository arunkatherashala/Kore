//! Synthetic schemas and questions with gold SQL for the task models (docs/TASK_MODELS.md).
//! Deterministic: the same seed gives the same rows and questions.

use crate::ask::{self, TableSchema};
use crate::learners::Rng;
use crate::reasoner::{days_from_civil, ymd, Ln};
use kore_core::DataBlock;

type Cat = (&'static str, &'static [&'static str]);

pub struct Schema {
    pub name: &'static str,
    pub fact: &'static str,
    pub id: &'static str,
    pub key: &'static str,
    /// singular word for the key ("customer")
    pub key_word: &'static str,
    pub cat1: Cat,
    pub date: &'static str,
    pub m1: &'static str,
    pub m2: &'static str,
    pub cat2: Cat,
    pub dim: &'static str,
    pub dname: &'static str,
    pub cat3: Cat,
    pub cat4: Cat,
    pub ddate: &'static str,
    /// column -> words a question may use instead of the column name
    pub syn: &'static [(&'static str, &'static [&'static str])],
}

/// Wordings for the operations of a question (docs/COVERAGE_R4.md); `None` in `Gen` = the built-in ones.
pub struct Phrasing {
    pub sum: &'static [&'static str],
    pub avg: &'static [&'static str],
    pub max: &'static [&'static str],
    pub min: &'static [&'static str],
    pub count: &'static [&'static str],
    pub latest: &'static [&'static str],
    pub distinct: &'static [&'static str],
    pub list: &'static [&'static str],
    pub per: &'static [&'static str],
    pub over: &'static [&'static str],
    pub under: &'static [&'static str],
    pub front: &'static [&'static str],
}

pub const SCHEMAS: [Schema; 8] = [
    Schema { name: "shop", fact: "orders", id: "order_id", key: "customer_id", key_word: "customer", cat1: ("product", &["widget", "gadget", "gizmo"]), date: "order_date", m1: "price", m2: "quantity", cat2: ("status", &["shipped", "pending", "returned"]),
        dim: "customers", dname: "cname", cat3: ("city", &["paris", "lyon", "nice", "lille"]), cat4: ("segment", &["retail", "wholesale"]), ddate: "joined_date",
        syn: &[("price", &["cost", "charge", "spend"]), ("quantity", &["units", "qty"]), ("product", &["item"]), ("status", &["state"]), ("city", &["town", "location"]), ("segment", &["class"])] },
    Schema { name: "clinic", fact: "visits", id: "visit_id", key: "patient_id", key_word: "patient", cat1: ("department", &["cardio", "neuro", "ortho"]), date: "visit_date", m1: "cost", m2: "duration", cat2: ("outcome", &["healed", "referred", "admitted"]),
        dim: "patients", dname: "pname", cat3: ("ward", &["alpha", "beta", "gamma"]), cat4: ("coverage", &["public", "private"]), ddate: "registered_date",
        syn: &[("cost", &["charge", "spend", "bill"]), ("duration", &["length", "minutes"]), ("department", &["specialty"]), ("outcome", &["result"]), ("ward", &["section"]), ("coverage", &["insurance"])] },
    Schema { name: "fleet", fact: "trips", id: "trip_id", key: "driver_id", key_word: "driver", cat1: ("route", &["northern", "southern", "coastal"]), date: "trip_date", m1: "fare", m2: "distance", cat2: ("vehicle", &["van", "truck", "car"]),
        dim: "drivers", dname: "dname", cat3: ("depot", &["central", "harbor", "airport"]), cat4: ("grade", &["senior", "junior"]), ddate: "hired_date",
        syn: &[("fare", &["charge", "price", "cost"]), ("distance", &["miles", "length"]), ("route", &["path"]), ("vehicle", &["kind"]), ("depot", &["base", "location"]), ("grade", &["rank"])] },
    Schema { name: "school", fact: "exams", id: "exam_id", key: "student_id", key_word: "student", cat1: ("subject", &["math", "physics", "history"]), date: "exam_date", m1: "score", m2: "credits", cat2: ("term", &["spring", "autumn"]),
        dim: "students", dname: "sname", cat3: ("house", &["red", "blue", "green"]), cat4: ("cohort", &["evening", "daytime"]), ddate: "enrolled_date",
        syn: &[("score", &["mark", "points"]), ("credits", &["units", "weight"]), ("subject", &["course"]), ("term", &["semester"]), ("house", &["team"]), ("cohort", &["track"])] },
    Schema { name: "energy", fact: "readings", id: "reading_id", key: "meter_id", key_word: "meter", cat1: ("zone", &["urban", "rural", "suburban"]), date: "read_date", m1: "cost", m2: "usage", cat2: ("tariff", &["standard", "economy", "flexible"]),
        dim: "meters", dname: "mname", cat3: ("site", &["plant", "office", "warehouse"]), cat4: ("model", &["smart", "analog"]), ddate: "installed_date",
        syn: &[("cost", &["charge", "bill", "spend"]), ("usage", &["consumption", "load"]), ("zone", &["area", "location"]), ("tariff", &["rate"]), ("site", &["place"]), ("model", &["kind"])] },
    Schema { name: "library", fact: "loans", id: "loan_id", key: "member_id", key_word: "member", cat1: ("genre", &["fiction", "science", "poetry"]), date: "loan_date", m1: "fine", m2: "pages", cat2: ("branch", &["downtown", "uptown", "campus"]),
        dim: "members", dname: "mname", cat3: ("plan", &["basic", "gold"]), cat4: ("level", &["adult", "child"]), ddate: "joined_date",
        syn: &[("fine", &["penalty", "charge"]), ("pages", &["length", "size"]), ("genre", &["category", "kind"]), ("branch", &["location", "site"]), ("plan", &["package"]), ("level", &["rank"])] },
    Schema { name: "hotel", fact: "stays", id: "stay_id", key: "guest_id", key_word: "guest", cat1: ("room", &["suite", "single", "double"]), date: "stay_date", m1: "revenue", m2: "nights", cat2: ("channel", &["online", "agency", "walkin"]),
        dim: "guests", dname: "gname", cat3: ("country", &["spain", "chile", "japan", "kenya"]), cat4: ("tier", &["silver", "platinum"]), ddate: "signup_date",
        syn: &[("revenue", &["turnover", "income", "takings", "earnings"]), ("nights", &["span", "period", "lodging"]), ("room", &["unit", "accommodation"]), ("channel", &["source", "medium"]), ("country", &["nation", "origin"]), ("tier", &["rank", "bracket"])] },
    Schema { name: "insurance", fact: "policies", id: "policy_id", key: "client_id", key_word: "client", cat1: ("cover", &["home", "auto", "travel"]), date: "issue_date", m1: "premium", m2: "ratio", cat2: ("payment", &["monthly", "annual", "quarterly"]),
        dim: "clients", dname: "cname", cat3: ("region", &["north", "east", "west"]), cat4: ("risk", &["low", "high"]), ddate: "onboard_date",
        syn: &[("premium", &["rate", "installment", "dues"]), ("ratio", &["percent", "share", "proportion"]), ("cover", &["protection", "scheme"]), ("payment", &["frequency", "schedule", "billing"]), ("region", &["territory", "district"]), ("risk", &["hazard", "danger"])] },
];

pub const TRAIN: [usize; 3] = [0, 1, 2];
pub const DEV: [usize; 1] = [3];
pub const TEST: [usize; 2] = [4, 5];
/// round 2 (docs/TASK_MODELS_R2.md): round-1 test treated as dev, plus the new frozen test S7-S8
pub const DEV2: [usize; 3] = [3, 4, 5];
pub const TEST2: [usize; 2] = [6, 7];
/// schemas whose questions use the extra unseen phrasings
fn is_ext(si: usize) -> bool { si >= 6 }
const EXT_KEY: [&[&str]; 2] = [&["visitor", "guest"], &["customer", "client"]];
/// a key word a question may use instead of the schema's own (S7-S8 only)
pub fn is_key_trap(w: &str) -> bool { EXT_KEY.iter().any(|k| k.contains(&w)) }
pub const PER_SCHEMA: usize = 120;
const FACT_ROWS: i64 = 200;
const DIM_ROWS: i64 = 15;

impl Schema {
    pub fn fact_csv(&self) -> String {
        let mut s = format!("{},{},{},{},{},{},{}\n", self.id, self.key, self.cat1.0, self.date, self.m1, self.m2, self.cat2.0);
        let base = days_from_civil(2025, 1, 5);
        for i in 1..=FACT_ROWS {
            let (c1, c2) = (self.cat1.1, self.cat2.1);
            s.push_str(&format!("{i},{},{},{},{},{},{}\n", (i * 7) % DIM_ROWS + 1, c1[(i as usize) % c1.len()], ymd(base + 2 * i), (i * 37) % 500 + 5, (i * 13) % 90 + 1, c2[((i / 3) as usize) % c2.len()]));
        }
        s
    }
    pub fn dim_csv(&self) -> String {
        let mut s = format!("{},{},{},{},{}\n", self.key, self.dname, self.cat3.0, self.cat4.0, self.ddate);
        let base = days_from_civil(2023, 3, 1);
        for k in 1..=DIM_ROWS {
            let (c3, c4) = (self.cat3.1, self.cat4.1);
            s.push_str(&format!("{k},{}{k:02},{},{},{}\n", &self.dname[..1], c3[(k as usize) % c3.len()], c4[(k as usize) % c4.len()], ymd(base + 30 * k)));
        }
        s
    }
    /// (context with both tables, schemas, blocks)
    pub fn load(&self) -> (kore_sql::KqlContext, Vec<TableSchema>, Vec<DataBlock>) {
        let mut ctx = kore_sql::KqlContext::new();
        let (mut schemas, mut blocks) = (Vec::new(), Vec::new());
        for (n, body) in [(self.fact, self.fact_csv()), (self.dim, self.dim_csv())] {
            let b = ask::csv_block(&body).expect("synthetic csv");
            ctx.register(n, b.clone());
            schemas.push(ask::schema_of(n, &b));
            blocks.push(b);
        }
        (ctx, schemas, blocks)
    }
    fn syns(&self, col: &str) -> &'static [&'static str] {
        self.syn.iter().find(|s| s.0 == col).map(|s| s.1).unwrap_or(&[])
    }
}

/// A generated question: text, gold SQL, gold shape class, gold link per content word.
#[derive(Clone, Debug)]
pub struct Q {
    pub schema: usize,
    pub text: String,
    pub sql: String,
    pub shape: usize,
    pub links: Vec<(String, Ln)>,
}

struct B {
    words: Vec<String>,
    links: Vec<(String, Ln)>,
}

impl B {
    fn new() -> B { B { words: vec![], links: vec![] } }
    /// words the rule handles (stopwords, keywords, numbers): no gold link needed
    fn w(&mut self, s: &str) -> &mut B {
        self.words.extend(s.split_whitespace().map(str::to_string));
        self
    }
    /// words with a gold link
    fn l(&mut self, s: &str, l: Ln) -> &mut B {
        for w in s.split_whitespace() {
            self.words.push(w.to_string());
            self.links.push((w.to_lowercase(), l.clone()));
        }
        self
    }
}

const FILLERS: [&str; 7] = ["please", "kindly", "can you tell me", "could you find", "i need", "tell me", "find"];
// (function, rule words, model-only words)
const AGGS: [(&str, &[&str], &[&str]); 4] = [
    ("SUM", &["total", "sum of", "the total"], &["combined", "overall", "aggregate"]),
    ("AVG", &["average", "mean", "avg"], &["typical"]),
    ("MAX", &["maximum", "highest", "largest", "max"], &["peak", "biggest"]),
    ("MIN", &["minimum", "lowest", "smallest", "min"], &["least"]),
];

fn pick<'a, T>(r: &mut Rng, v: &'a [T]) -> &'a T { &v[r.below(v.len())] }

fn typo(r: &mut Rng, w: &str, avoid: &[String]) -> Option<String> {
    let c: Vec<char> = w.chars().collect();
    if c.len() < 5 { return None; }
    for _ in 0..20 {
        let mut x = c.clone();
        let n = 1 + r.below(2);
        for _ in 0..n {
            let i = 1 + r.below(x.len() - 2);
            match r.below(3) {
                0 => { x.remove(i); }
                1 => x.swap(i, i + 1),
                _ => x[i] = (b'a' + r.below(26) as u8) as char,
            }
        }
        let s: String = x.into_iter().collect();
        if s != w && !avoid.contains(&s) { return Some(s); }
    }
    None
}

struct Gen<'a> {
    s: &'a Schema,
    si: usize,
    r: Rng,
    avoid: Vec<String>,
    ext: bool,
    phr: Option<&'static Phrasing>,
    keys: &'static [&'static str],
}

impl<'a> Gen<'a> {
    /// surface word for a column: its name, a synonym or a typo of the name
    fn col(&mut self, b: &mut B, t: &str, c: &str) {
        let x = self.r.f();
        let syns = self.s.syns(c);
        let l = Ln::Col(t.into(), c.into());
        if x < 0.3 && !syns.is_empty() {
            let mut w = pick(&mut self.r, syns).to_string();
            if self.ext && self.r.f() < 0.15 {
                if let Some(t) = typo(&mut self.r, &w, &self.avoid) { w = t; }
            }
            b.l(&w, l);
        } else if x < 0.5 {
            match typo(&mut self.r, c, &self.avoid) { Some(w) => b.l(&w, l), None => b.l(c, l) };
        } else {
            b.l(c, l);
        }
    }
    fn filler(&mut self, b: &mut B) {
        if let Some(p) = self.phr { if self.r.f() < 0.3 { let f = *pick(&mut self.r, p.front); b.l(f, Ln::Ignore); } return; }
        if self.ext && self.r.f() < 0.15 { let f = *pick(&mut self.r, &["pray tell", "quick question"]); b.l(f, Ln::Ignore); return; }
        if self.r.f() < 0.3 { let f = *pick(&mut self.r, &FILLERS); b.l(f, Ln::Ignore); }
    }
    fn agg(&mut self, b: &mut B, sum_only: bool) -> &'static str {
        let (f, rule, model) = if sum_only { AGGS[0] } else { AGGS[self.r.below(4)] };
        if let Some(p) = self.phr { let w = *pick(&mut self.r, match f { "SUM" => p.sum, "AVG" => p.avg, "MAX" => p.max, _ => p.min }); b.w(w); return f; }
        if self.ext && self.r.f() < 0.15 {
            let w = match f { "SUM" => *pick(&mut self.r, &["gross", "cumulative"]), "AVG" => "mean", "MAX" => "greatest", _ => "tiniest" };
            if w != "mean" { b.l(w, Ln::Kw(f.to_lowercase())); } else { b.w(w); }
        } else if self.r.f() < 0.3 {
            let w = *pick(&mut self.r, model);
            b.l(w, Ln::Kw(f.to_lowercase()));
        } else {
            b.w(pick(&mut self.r, rule));
        }
        f
    }
    fn by(&mut self, b: &mut B) {
        if let Some(p) = self.phr { b.w(pick(&mut self.r, p.per)); return; }
        if self.ext && self.r.f() < 0.2 {
            match self.r.below(3) { 0 => { b.l("sliced", Ln::Ignore).w("by"); } 1 => { b.l("segmented", Ln::Ignore).w("by"); } _ => { b.w("across").l("each", Ln::Kw("per".into())); } }
            return;
        }
        match self.r.below(10) {
            0 | 1 => { b.l("across", Ln::Kw("per".into())); }
            2 => { b.l("split", Ln::Ignore).w("by"); }
            _ => { b.w(pick(&mut self.r, &["by", "per", "for each", "grouped by", "broken down by"])); }
        }
    }
    fn count(&mut self, b: &mut B) {
        if let Some(p) = self.phr { b.w(pick(&mut self.r, p.count)); return; }
        if self.ext && self.r.f() < 0.2 { b.l("amount", Ln::Kw("count".into())).w("of"); return; }
        if self.r.f() < 0.25 { b.l("tally", Ln::Kw("count".into())).w("of"); } else { b.w(pick(&mut self.r, &["how many", "number of", "count of"])); }
    }
    fn fact_word(&mut self, b: &mut B) { b.l(self.s.fact, Ln::Table(self.s.fact.into())); }
    /// a text column (fact or dim) to group by: (table, column, joined?)
    fn dimcol(&mut self, allow_join: bool) -> (&'static str, &'static str, bool) {
        let s = self.s;
        let opts: Vec<(&str, &str, bool)> = if allow_join {
            vec![(s.fact, s.cat1.0, false), (s.fact, s.cat2.0, false), (s.dim, s.cat3.0, true), (s.dim, s.cat4.0, true)]
        } else {
            vec![(s.fact, s.cat1.0, false), (s.fact, s.cat2.0, false)]
        };
        *pick(&mut self.r, &opts)
    }
    fn measure(&mut self) -> &'static str { if self.r.below(2) == 0 { self.s.m1 } else { self.s.m2 } }

    fn one(&mut self, k: usize) -> Q {
        let s = self.s;
        let (f, key, d) = (s.fact, s.key, s.date);
        let mut b = B::new();
        self.filler(&mut b);
        let join = format!("FROM {f} t JOIN {} a ON t.{key} = a.{key}", s.dim);
        let (sql, shape) = match k % 12 {
            0 => {
                let fun = self.agg(&mut b, false);
                let m = self.measure();
                self.col(&mut b, f, m);
                (format!("SELECT {fun}({m}) FROM {f}"), 0)
            }
            1 => {
                let fun = self.agg(&mut b, false);
                let m = self.measure();
                self.col(&mut b, f, m);
                let (c, vals) = if self.r.below(2) == 0 { s.cat1 } else { s.cat2 };
                let v = *pick(&mut self.r, vals);
                b.w("for").l(v, Ln::Val(f.into(), c.into(), v.into()));
                if self.r.below(2) == 0 { self.fact_word(&mut b); }
                (format!("SELECT {fun}({m}) FROM {f} WHERE {c} = '{v}'"), 0)
            }
            2 => {
                let fun = self.agg(&mut b, false);
                let m = self.measure();
                self.col(&mut b, f, m);
                let y = if self.r.below(2) == 0 { 2025 } else { 2026 };
                b.w(&format!("in {y}"));
                (format!("SELECT {fun}({m}) FROM {f} WHERE {d} >= '{y}-01-01' AND {d} <= '{y}-12-31'"), 0)
            }
            3 | 4 => {
                let fun = self.agg(&mut b, false);
                let m = self.measure();
                self.col(&mut b, f, m);
                self.by(&mut b);
                let (t, c, j) = self.dimcol(k % 12 == 4);
                self.col(&mut b, t, c);
                if j {
                    (format!("SELECT a.{c}, {fun}(t.{m}) {join} GROUP BY a.{c}"), 1)
                } else {
                    (format!("SELECT {c}, {fun}({m}) FROM {f} GROUP BY {c}"), 1)
                }
            }
            5 => {
                self.count(&mut b);
                let w = if self.r.below(2) == 0 {
                    let (c, vals) = if self.r.below(2) == 0 { s.cat1 } else { s.cat2 };
                    let v = *pick(&mut self.r, vals);
                    b.l(v, Ln::Val(f.into(), c.into(), v.into()));
                    format!(" WHERE {c} = '{v}'")
                } else {
                    String::new()
                };
                self.fact_word(&mut b);
                (format!("SELECT COUNT(*) FROM {f}{w}"), 2)
            }
            6 => {
                self.count(&mut b);
                self.fact_word(&mut b);
                let m = self.measure();
                b.w("with");
                self.col(&mut b, f, m);
                let n = if m == s.m1 { *pick(&mut self.r, &[100, 200, 300, 400]) } else { *pick(&mut self.r, &[20, 40, 60]) };
                let (op, sym) = *pick(&mut self.r, &[("over", ">"), ("above", ">"), ("greater than", ">"), ("under", "<"), ("below", "<")]);
                let op = match self.phr { Some(p) => *pick(&mut self.r, if sym == ">" { p.over } else { p.under }), None => op };
                b.w(&format!("{op} {n}"));
                (format!("SELECT COUNT(*) FROM {f} WHERE {m} {sym} {n}"), 2)
            }
            7 => {
                self.count(&mut b);
                self.fact_word(&mut b);
                self.by(&mut b);
                let (t, c, j) = self.dimcol(true);
                self.col(&mut b, t, c);
                if j {
                    (format!("SELECT a.{c}, COUNT(*) {join} GROUP BY a.{c}"), 3)
                } else {
                    (format!("SELECT {c}, COUNT(*) FROM {f} GROUP BY {c}"), 3)
                }
            }
            8 => {
                let n = 2 + self.r.below(2);
                b.w(&format!("top {n}"));
                let (t, c, j) = self.dimcol(true);
                self.col(&mut b, t, c);
                b.w("by");
                self.agg(&mut b, true);
                let m = self.measure();
                self.col(&mut b, f, m);
                if j {
                    (format!("SELECT a.{c}, SUM(t.{m}) AS s {join} GROUP BY a.{c} ORDER BY s DESC, a.{c} LIMIT {n}"), 4)
                } else {
                    (format!("SELECT {c}, SUM({m}) AS s FROM {f} GROUP BY {c} ORDER BY s DESC, {c} LIMIT {n}"), 4)
                }
            }
            9 => {
                if let Some(p) = self.phr { b.w(pick(&mut self.r, p.latest)); } else if self.r.f() < 0.25 { b.l("final", Ln::Kw("latest".into())); } else { b.w(pick(&mut self.r, &["latest", "most recent", "newest"])); }
                let m = self.measure();
                self.col(&mut b, f, m);
                if self.phr.is_some() { self.by(&mut b); } else { b.w(pick(&mut self.r, &["for each", "per", "for every"])); }
                let g = if self.r.below(2) == 0 {
                    let kw = if !self.keys.is_empty() && self.r.f() < 0.4 { *pick(&mut self.r, self.keys) } else if self.ext && self.r.f() < 0.4 { *pick(&mut self.r, EXT_KEY[self.si - 6]) } else { s.key_word };
                    b.l(kw, Ln::Col(f.into(), key.into()));
                    key
                } else {
                    let (_, c, _) = self.dimcol(false);
                    self.col(&mut b, f, c);
                    c
                };
                (format!("SELECT t.{g}, t.{m}, t.{d} FROM {f} t JOIN (SELECT {g} AS a, MAX({d}) AS dd FROM {f} GROUP BY {g}) x ON t.{g} = x.a AND t.{d} = x.dd"), 5)
            }
            10 => {
                if let Some(p) = self.phr { b.w(pick(&mut self.r, p.distinct)); } else { match self.r.below(4) {
                    0 => { b.w("how many").l("separate", Ln::Kw("distinct".into())); }
                    1 => { b.w("number of unique"); }
                    _ => { b.w("how many distinct"); }
                } }
                let (_, c, _) = self.dimcol(false);
                self.col(&mut b, f, c);
                (format!("SELECT COUNT(DISTINCT {c}) FROM {f}"), 6)
            }
            _ => {
                if let Some(p) = self.phr { b.w(pick(&mut self.r, p.list)); } else if self.r.below(4) == 0 { b.l("enumerate", Ln::Kw("list".into())).w("the distinct"); } else { b.w(pick(&mut self.r, &["list the distinct", "list the different", "show the unique"])); }
                let (_, c, _) = self.dimcol(false);
                self.col(&mut b, f, c);
                (format!("SELECT DISTINCT {c} FROM {f}"), 7)
            }
        };
        if self.r.f() < 0.1 { b.l("please", Ln::Ignore); }
        Q { schema: self.si, text: b.words.join(" "), sql, shape, links: b.links }
    }
}

/// The questions of one schema (PER_SCHEMA, deterministic per schema).
pub fn questions(si: usize) -> Vec<Q> {
    questions_n(si, PER_SCHEMA, 0x7a5c_0000 + si as u64)
}

/// `n` questions of one schema from an explicit seed (the L3.1 seeding uses a seed other than the frozen sets').
pub fn questions_n(si: usize, n: usize, seed: u64) -> Vec<Q> {
    questions_of(&SCHEMAS[si], si, n, seed, is_ext(si), None, &[])
}

/// `n` questions of any schema; `phr` replaces the built-in wordings, `keys` are other words for the key.
pub fn questions_of(s: &'static Schema, si: usize, n: usize, seed: u64, ext: bool, phr: Option<&'static Phrasing>, keys: &'static [&'static str]) -> Vec<Q> {
    let mut avoid: Vec<String> = vec![s.fact.into(), s.dim.into(), s.key_word.into()];
    for (c, v) in [s.cat1, s.cat2, s.cat3, s.cat4] {
        avoid.push(c.into());
        avoid.extend(v.iter().map(|x| x.to_string()));
    }
    for c in [s.id, s.key, s.date, s.m1, s.m2, s.dname, s.ddate] { avoid.push(c.into()); }
    let mut g = Gen { s, si, r: Rng::new(seed), avoid, ext, phr, keys };
    (0..n).map(|k| g.one(k)).collect()
}
