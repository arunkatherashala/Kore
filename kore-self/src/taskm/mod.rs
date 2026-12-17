//! Task models for the KORE Reasoner (docs/TASK_MODELS.md, pre-registered): B1 linking ranker, B2 intent
//! classifier, B3 refusal calibrator. Small logistic models from `learners`; the rule grammar still builds
//! every SQL. B1 only picks a link for a word the rules refused (unknown word or tie) and refuses when the
//! top-2 margin is small; B3 refuses answers whose estimated probability of being right is below theta.

pub mod data;
#[cfg(test)]
mod tests;

use crate::learners::models::Logit;
use crate::learners::{softmax, Learner, Rng};
use crate::reasoner::{raw_tokens, same, stem, Ln, Out, Reasoner, Refuse, World, STOP};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const SHAPES: [&str; 8] = ["aggregate", "aggregate_by", "count", "count_by", "top_n", "latest_per_key", "count_distinct", "list"];
pub const KWS: [&str; 9] = ["sum", "avg", "max", "min", "count", "latest", "distinct", "per", "list"];
pub const MARGIN: f64 = 0.25;
pub const MAX_REPAIRS: usize = 4;
pub const EPOCHS: usize = 30;
const HD: usize = 512;
const NF1: usize = 20;
const NF3: usize = 19;
pub const CTL_KEY: &str = "reasoner_models";

fn kw_words(k: &str) -> &'static [&'static str] {
    match k {
        "sum" => &["total", "sum"],
        "avg" => &["average", "mean", "avg"],
        "max" => &["maximum", "highest", "largest", "max"],
        "min" => &["minimum", "lowest", "smallest", "min"],
        "count" => &["count", "number"],
        "latest" => &["latest", "newest", "recent"],
        "distinct" => &["distinct", "unique", "different"],
        "per" => &["per", "by", "each"],
        "list" => &["list", "show", "display"],
        _ => &[],
    }
}

fn kw_shapes(k: &str) -> &'static [usize] {
    match k {
        "sum" => &[0, 1, 4],
        "avg" | "max" | "min" => &[0, 1],
        "count" => &[2, 3, 6],
        "latest" => &[5],
        "distinct" => &[6, 7],
        "per" => &[1, 3, 4, 5],
        "list" => &[7],
        _ => &[],
    }
}

/// Plan shape -> class (None: a shape the classes do not cover, e.g. as-of or a stored plan).
pub fn shape_class(shape: &str, sql: &str) -> Option<usize> {
    match shape {
        "aggregate" => Some(0),
        "aggregate_by" => Some(1),
        "count" if sql.contains("COUNT(DISTINCT") => Some(6),
        "count" => Some(2),
        "count_by" => Some(3),
        "top_n" => Some(4),
        "latest_per_key" | "latest_row" => Some(5),
        "distinct_rows" | "rows" => Some(7),
        _ => None,
    }
}

// ─── learned aliases (word -> target key counts, from gold links) ─────────────

#[derive(Clone, Debug, Default)]
pub struct Alias {
    pub m: BTreeMap<String, BTreeMap<String, f64>>,
}

pub fn tkey(l: &Ln) -> String {
    match l {
        Ln::Col(_, c) => c.to_lowercase(),
        Ln::Table(t) => format!("@{}", t.to_lowercase()),
        Ln::Val(_, _, v) => format!("={}", v.to_lowercase()),
        Ln::Kw(k) => format!("#{k}"),
        Ln::Ignore => "#ignore".into(),
    }
}

impl Alias {
    pub fn add(&mut self, w: &str, l: &Ln) {
        *self.m.entry(stem(w)).or_default().entry(tkey(l)).or_insert(0.0) += 1.0;
    }
    fn get(&self, w: &str, l: &Ln) -> (f64, f64) {
        match self.m.get(&stem(w)) {
            None => (0.0, 0.0),
            Some(t) => (t.get(&tkey(l)).copied().unwrap_or(0.0), t.values().sum()),
        }
    }
    fn best_kw(&self, w: &str) -> Option<String> {
        let t = self.m.get(&stem(w))?;
        t.iter().filter(|(k, _)| k.starts_with('#')).max_by(|a, b| a.1.total_cmp(b.1)).map(|(k, _)| k[1..].to_string())
    }
}

// ─── features ─────────────────────────────────────────────────────────────────

fn trigrams(s: &str) -> BTreeSet<String> {
    let c: Vec<char> = format!("^{s}$").chars().collect();
    c.windows(3).map(|w| w.iter().collect()).collect()
}

fn jacc(a: &str, b: &str) -> f64 {
    let (x, y) = (trigrams(a), trigrams(b));
    let i = x.intersection(&y).count() as f64;
    let u = x.union(&y).count() as f64;
    if u == 0.0 { 0.0 } else { i / u }
}

fn lev(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + if a[i - 1] == b[j - 1] { 0 } else { 1 });
        }
        prev = cur;
    }
    prev[b.len()]
}

fn names(l: &Ln) -> Vec<String> {
    match l {
        Ln::Col(_, c) => {
            let lc = c.to_lowercase();
            let mut v = vec![lc.clone()];
            v.extend(lc.split('_').filter(|p| p.len() > 1 && lc.contains('_')).map(str::to_string));
            v
        }
        Ln::Table(t) => vec![t.to_lowercase()],
        Ln::Val(_, _, v) => vec![v.to_lowercase()],
        Ln::Kw(k) => kw_words(k).iter().map(|s| s.to_string()).collect(),
        Ln::Ignore => vec![],
    }
}

/// What B1 sees about the question around a word.
pub struct Ctx {
    pub raw: Vec<String>,
    pub b2: Vec<f64>,
}

fn b1_features(w: &str, pos: usize, c: &Ctx, cand: &Ln, world: &World, alias: &Alias) -> Vec<f64> {
    let mut f = vec![0.0; NF1];
    let ns = names(cand);
    for n in &ns {
        f[0] = f64::max(f[0], jacc(w, n));
        let m = w.chars().count().max(n.chars().count()).max(1) as f64;
        f[1] = f64::max(f[1], 1.0 - lev(w, n) as f64 / m);
        let p = w.chars().zip(n.chars()).take_while(|(a, b)| a == b).count() as f64;
        f[2] = f64::max(f[2], p / m);
        if same(w, n) { f[3] = 1.0; }
    }
    let (hit, tot) = alias.get(w, cand);
    f[4] = (1.0 + hit).ln() / 3.0;
    f[5] = if tot > 0.0 { hit / tot } else { 0.0 };
    f[6] = if tot == 0.0 { 1.0 } else { 0.0 };
    let kind = match cand { Ln::Col(..) => 7, Ln::Table(_) => 8, Ln::Val(..) => 9, Ln::Kw(_) => 10, Ln::Ignore => 11 };
    f[kind] = 1.0;
    let prev = if pos > 0 { c.raw[pos - 1].as_str() } else { "" };
    let prev_kw = alias.best_kw(prev);
    let prev_agg = ["total", "sum", "average", "avg", "mean", "maximum", "max", "highest", "largest", "minimum", "min", "lowest", "smallest"].contains(&prev)
        || matches!(prev_kw.as_deref(), Some("sum" | "avg" | "max" | "min"));
    let prev_by = ["by", "per", "each", "every"].contains(&prev) || prev_kw.as_deref() == Some("per");
    if let Ln::Col(t, col) = cand {
        let num = world.numeric(t, col);
        f[12] = if num { 1.0 } else { 0.0 };
        f[13] = if crate::reasoner::is_time_col(col, num) { 1.0 } else { 0.0 };
        if (num && prev_agg) || (!num && prev_by) { f[14] = 1.0; }
        if (num && prev_by) || (!num && prev_agg) { f[15] = 1.0; }
    }
    if let Ln::Kw(k) = cand {
        f[16] = kw_shapes(k).iter().map(|&s| c.b2.get(s).copied().unwrap_or(0.0)).sum();
    }
    f[17] = pos as f64 / c.raw.len().max(1) as f64;
    f[18] = if w.chars().count() <= 3 { 1.0 } else { 0.0 };
    f[19] = if pos == 0 { 1.0 } else { 0.0 };
    f
}

fn hash(s: &str) -> usize {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    (h % HD as u64) as usize
}

pub fn b2_features(q: &str) -> Vec<f64> {
    let mut v = vec![0.0; HD];
    let raw = raw_tokens(q);
    for w in &raw {
        if w.chars().all(|c| c.is_ascii_digit()) { v[hash("<num>")] += 1.0; } else { v[hash(&format!("w:{w}"))] += 1.0; }
    }
    for p in raw.windows(2) { v[hash(&format!("b:{} {}", p[0], p[1]))] += 1.0; }
    for w in &raw {
        for t in trigrams(w) { v[hash(&format!("c:{t}"))] += 0.5; }
    }
    let n = v.iter().map(|x| x * x).sum::<f64>().sqrt().max(1e-9);
    v.iter_mut().for_each(|x| *x /= n);
    v
}

/// Every target an unknown word may stand for.
fn all_cands(world: &World) -> Vec<Ln> {
    let mut v = Vec::new();
    for t in &world.tables {
        v.push(Ln::Table(t.name.clone()));
        for (c, _) in &t.columns {
            if crate::ask::ident_ok(c) { v.push(Ln::Col(t.name.clone(), c.clone())); }
        }
    }
    for (t, c, _, val) in &world.values { v.push(Ln::Val(t.clone(), c.clone(), val.clone())); }
    v.extend(KWS.iter().map(|k| Ln::Kw(k.to_string())));
    v.push(Ln::Ignore);
    v
}

// ─── the models ──────────────────────────────────────────────────────────────

pub struct Models {
    pub b1: Logit,
    pub b2: Logit,
    pub b3: Logit,
    pub alias: Alias,
    pub theta: f64,
}

/// How the answer came about (B3 input).
#[derive(Clone, Debug, Default)]
pub struct Trace {
    pub repairs: Vec<(String, Ln, f64, f64, bool)>, // word, pick, margin, top prob, alias unseen
    pub rule_answered: bool,
}

fn logit_of(p: &[f64]) -> f64 {
    let (a, b) = (p[0].max(1e-12), p[1].max(1e-12));
    (b / a).ln()
}

impl Models {
    pub fn empty() -> Models {
        Models { b1: Logit::new(NF1, 2, 0.1), b2: Logit::new(HD, SHAPES.len(), 0.2), b3: Logit::new(NF3, 2, 0.1), alias: Alias::default(), theta: 0.5 }
    }

    pub fn intent(&mut self, q: &str) -> Vec<f64> { self.b2.predict(&b2_features(q)) }

    /// Probabilities over the candidates of one word.
    fn rank(&mut self, w: &str, pos: usize, c: &Ctx, cands: &[Ln], world: &World) -> Vec<f64> {
        let mut z: Vec<f64> = cands.iter().map(|l| { let x = b1_features(w, pos, c, l, world, &self.alias); logit_of(&self.b1.predict(&x)) }).collect();
        softmax(&mut z);
        z
    }

    /// Rules first; on an unknown word or a tie, B1 picks a link (or refuses on a small margin).
    pub fn repair(&mut self, r: &Reasoner, q: &str, world: &World) -> Result<(Out, Trace, Vec<f64>), Refuse> {
        let b2 = self.intent(q);
        let mut tr = Trace::default();
        if let Ok(o) = r.answer(q, world) {
            tr.rule_answered = true;
            return Ok((o, tr, b2));
        }
        let raw = raw_tokens(q);
        let c = Ctx { raw: raw.clone(), b2: b2.clone() };
        let mut ov: BTreeMap<String, Ln> = BTreeMap::new();
        for _ in 0..=MAX_REPAIRS {
            let e = match r.reason(q, world, &ov) {
                Ok(o) => return Ok((o, tr, b2)),
                Err(e) => e,
            };
            if tr.repairs.len() >= MAX_REPAIRS { return Err(e); }
            let (w, cands) = match &e {
                Refuse::Unknown(w) => (w.clone(), all_cands(world)),
                Refuse::Tie(w, o) if o.len() > 1 => (w.clone(), o.clone()),
                _ => return Err(e),
            };
            let Some(pos) = raw.iter().position(|x| *x == w) else { return Err(e) };
            if ov.contains_key(&stem(&w)) { return Err(e); }
            let p = self.rank(&w, pos, &c, &cands, world);
            let mut idx: Vec<usize> = (0..p.len()).collect();
            idx.sort_by(|a, b| p[*b].total_cmp(&p[*a]));
            let top = p[idx[0]];
            let second = idx.get(1).map_or(0.0, |&i| p[i]);
            if top - second < MARGIN {
                return Err(Refuse::Other(format!("models: '{w}' is ambiguous (margin {:.2})", top - second)));
            }
            let pick = cands[idx[0]].clone();
            let unseen = self.alias.get(&w, &pick).1 == 0.0;
            tr.repairs.push((w.clone(), pick.clone(), top - second, top, unseen));
            ov.insert(stem(&w), pick);
        }
        Err(Refuse::Other("models: too many repairs".into()))
    }

    pub fn b3_features(o: &Out, tr: &Trace, b2: &[f64], q: &str) -> Vec<f64> {
        let mut f = vec![0.0; NF3];
        f[0] = tr.repairs.len() as f64 / MAX_REPAIRS as f64;
        f[1] = tr.repairs.iter().map(|r| r.2).fold(1.0, f64::min);
        f[2] = tr.repairs.iter().map(|r| r.3).fold(1.0, f64::min);
        let shape = o.plan["shape"].as_str().unwrap_or("");
        let sc = shape_class(shape, &o.sql);
        f[3] = sc.map_or(0.0, |s| b2[s]);
        f[4] = if tr.rule_answered { 1.0 } else { 0.0 };
        f[5] = raw_tokens(q).iter().filter(|w| !STOP.contains(&w.as_str())).count() as f64 / 10.0;
        f[6] = if o.sql.contains(" JOIN ") { 1.0 } else { 0.0 };
        match sc { Some(s) => f[7 + s] = 1.0, None => f[15] = 1.0 }
        let am = (0..b2.len()).max_by(|a, b| b2[*a].total_cmp(&b2[*b])).unwrap_or(0);
        f[16] = if sc == Some(am) { 1.0 } else { 0.0 };
        f[17] = if tr.repairs.iter().any(|r| r.1 == Ln::Ignore) { 1.0 } else { 0.0 };
        f[18] = if tr.repairs.iter().any(|r| r.4 && matches!(r.1, Ln::Col(..) | Ln::Val(..) | Ln::Table(_))) { 1.0 } else { 0.0 };
        f
    }

    /// Rules + B1/B2 + B3: the answer, or a refusal.
    pub fn answer(&mut self, r: &Reasoner, q: &str, world: &World) -> Result<Out, Refuse> {
        let (mut o, tr, b2) = self.repair(r, q, world)?;
        let p = self.b3.predict(&Self::b3_features(&o, &tr, &b2, q))[1];
        if p < self.theta {
            return Err(Refuse::Other(format!("models: p(correct) {p:.2} < {:.2}", self.theta)));
        }
        o.plan["models"] = json!({
            "p_correct": (p * 1000.0).round() / 1000.0,
            "repairs": tr.repairs.iter().map(|r| json!({"token": r.0, "matched": r.1.enc(), "margin": (r.2 * 1000.0).round() / 1000.0})).collect::<Vec<_>>(),
        });
        Ok(o)
    }

    // ── persistence: typed .kore rows {model, i, w} plus alias rows {model, word, target, w} ──

    pub fn rows(&self) -> Vec<Value> {
        let mut v = Vec::new();
        for (name, m) in [("b1", &self.b1), ("b2", &self.b2), ("b3", &self.b3)] {
            for (i, w) in m.params().unwrap_or_default().iter().enumerate() {
                v.push(json!({"model": name, "i": i as i64, "w": w, "word": "", "target": ""}));
            }
        }
        v.push(json!({"model": "theta", "i": 0, "w": self.theta, "word": "", "target": ""}));
        for (w, t) in &self.alias.m {
            for (k, n) in t {
                v.push(json!({"model": "alias", "i": 0, "w": n, "word": w, "target": k}));
            }
        }
        v
    }

    pub fn from_rows(rows: &[Value]) -> Result<Models, String> {
        let mut m = Models::empty();
        let mut ps: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
        for r in rows {
            let name = r["model"].as_str().ok_or("row without model")?;
            let w = r["w"].as_f64().ok_or("row without w")?;
            match name {
                "theta" => m.theta = w,
                "alias" => {
                    let (a, b) = (r["word"].as_str().unwrap_or(""), r["target"].as_str().unwrap_or(""));
                    m.alias.m.entry(a.to_string()).or_default().insert(b.to_string(), w);
                }
                _ => ps.entry(name.to_string()).or_default().push((r["i"].as_i64().unwrap_or(0), w)),
            }
        }
        for (name, l) in [("b1", &mut m.b1), ("b2", &mut m.b2), ("b3", &mut m.b3)] {
            let mut p = ps.remove(name).ok_or(format!("{name} missing"))?;
            p.sort_by_key(|x| x.0);
            l.set_params(&p.iter().map(|x| x.1).collect::<Vec<_>>())?;
        }
        Ok(m)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(d) = path.parent() { std::fs::create_dir_all(d).map_err(|e| e.to_string())?; }
        crate::kore_rows::write(path, &self.rows())
    }

    pub fn load(path: &Path) -> Result<Models, String> {
        Models::from_rows(&crate::kore_rows::read(path)?)
    }
}

// ─── training ────────────────────────────────────────────────────────────────

/// One schema's questions with its world and gold rows.
pub struct Loaded {
    pub qs: Vec<data::Q>,
    pub ctx: kore_sql::KqlContext,
    pub schemas: Vec<crate::ask::TableSchema>,
    pub blocks: Vec<kore_core::DataBlock>,
}

pub fn load_schema(si: usize) -> Loaded {
    let (ctx, schemas, blocks) = data::SCHEMAS[si].load();
    Loaded { qs: data::questions(si), ctx, schemas, blocks }
}

pub fn run_rows(ctx: &kore_sql::KqlContext, sql: &str) -> Option<Vec<Vec<String>>> {
    kore_sql::execute(sql, ctx).ok().map(|b| crate::kore_query::block_to_rows(&b))
}

fn shuffle<T>(v: &mut [T], r: &mut Rng) {
    for i in (1..v.len()).rev() {
        let j = r.below(i + 1);
        v.swap(i, j);
    }
}

fn fit(l: &mut Logit, xs: &mut Vec<(Vec<f64>, usize)>, seed: u64) {
    let mut r = Rng::new(seed);
    for _ in 0..EPOCHS {
        shuffle(xs, &mut r);
        for (x, y) in xs.iter() { l.learn(x, *y); }
    }
}

/// Fit alias counts, B2 and B1 on the given schemas (B3 untouched).
pub fn fit_b1_b2(sets: &[&Loaded]) -> Models {
    let mut m = Models::empty();
    for s in sets {
        for q in &s.qs {
            for (w, l) in &q.links { m.alias.add(w, l); }
        }
    }
    let mut x2: Vec<(Vec<f64>, usize)> = sets.iter().flat_map(|s| s.qs.iter().map(|q| (b2_features(&q.text), q.shape))).collect();
    fit(&mut m.b2, &mut x2, 2);
    let mut x1: Vec<(Vec<f64>, usize)> = Vec::new();
    for s in sets {
        let world = World::new(&s.schemas, &s.blocks);
        let cands = all_cands(&world);
        for q in &s.qs {
            let raw = raw_tokens(&q.text);
            let c = Ctx { raw: raw.clone(), b2: m.intent(&q.text) };
            for (w, gold) in &q.links {
                let Some(pos) = raw.iter().position(|x| x == w) else { continue };
                for l in &cands {
                    x1.push((b1_features(w, pos, &c, l, &world, &m.alias), usize::from(l == gold)));
                }
            }
        }
    }
    fit(&mut m.b1, &mut x1, 1);
    m
}

/// (answered, correct) for one question; `models` None = rule only.
pub fn judge(r: &Reasoner, m: Option<&mut Models>, s: &Loaded, world: &World, q: &data::Q) -> (bool, bool) {
    let got = match m { Some(m) => m.answer(r, &q.text, world), None => r.answer(&q.text, world) };
    match got {
        Err(_) => (false, false),
        Ok(o) => {
            let ok = match (run_rows(&s.ctx, &o.sql), run_rows(&s.ctx, &q.sql)) {
                (Some(a), Some(b)) => crate::reasoner::rows_equal(&a, &b),
                _ => false,
            };
            (true, ok)
        }
    }
}

/// The full pre-registered training on the train schemas: cross-fitted B3 and theta, final B1/B2.
pub fn train(today: i64) -> Models {
    let sets: Vec<Loaded> = data::TRAIN.iter().map(|&i| load_schema(i)).collect();
    let r = Reasoner::new(today);
    let mut x3: Vec<(Vec<f64>, usize)> = Vec::new();
    for k in 0..sets.len() {
        let others: Vec<&Loaded> = sets.iter().enumerate().filter(|(j, _)| *j != k).map(|(_, s)| s).collect();
        let mut m = fit_b1_b2(&others);
        let s = &sets[k];
        let world = World::new(&s.schemas, &s.blocks);
        for q in &s.qs {
            if let Ok((o, tr, b2)) = m.repair(&r, &q.text, &world) {
                let ok = match (run_rows(&s.ctx, &o.sql), run_rows(&s.ctx, &q.sql)) {
                    (Some(a), Some(b)) => crate::reasoner::rows_equal(&a, &b),
                    _ => false,
                };
                x3.push((Models::b3_features(&o, &tr, &b2, &q.text), usize::from(ok)));
            }
        }
    }
    let all: Vec<&Loaded> = sets.iter().collect();
    let mut m = fit_b1_b2(&all);
    let mut xs = x3.clone();
    fit(&mut m.b3, &mut xs, 3);
    let n_train: usize = sets.iter().map(|s| s.qs.len()).sum();
    let ps: Vec<(f64, usize)> = x3.iter().map(|(x, y)| (m.b3.predict(x)[1], *y)).collect();
    m.theta = 0.95;
    for t in (10..=19).map(|i| i as f64 * 0.05) {
        let wrong = ps.iter().filter(|(p, y)| *p >= t && *y == 0).count();
        if wrong as f64 <= 0.005 * n_train as f64 {
            m.theta = t;
            break;
        }
    }
    m
}

// ─── integration (controller key, default off) ──────────────────────────────

/// True only when the owner's controller.txt parses and sets `reasoner_models = on` (fail closed).
pub fn enabled_from_text(text: Option<&str>) -> bool {
    let Some(text) = text else { return false };
    if crate::being::controller::Controller::parse(text).is_err() {
        return false;
    }
    text.lines().filter_map(|l| l.split('#').next().unwrap_or("").split_once('=')).find(|(k, _)| k.trim() == CTL_KEY).map_or(false, |(_, v)| v.trim() == "on")
}

pub fn store_path(owner: &str) -> std::path::PathBuf {
    crate::safety::owner_dir(owner).join("reasoner").join("models.kore")
}

/// The owner's models when the key is on: read `reasoner/models.kore`, or train once and store it.
pub fn for_owner(owner: &str, today: i64) -> Option<Models> {
    if !enabled_from_text(crate::being_v2_tools::load_controller_text(owner).as_deref()) {
        return None;
    }
    let p = store_path(owner);
    if let Ok(m) = Models::load(&p) {
        return Some(m);
    }
    let m = train(today);
    let _ = m.save(&p);
    Some(m)
}
