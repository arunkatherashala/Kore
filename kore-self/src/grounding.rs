//! Grounding verification of a reasoner reading (docs/WRONGFIX_R6.md).
//!
//! The grammar and the task models propose a reading; `check` accepts it or refuses it. It only removes answers:
//! it never changes the SQL, never rebinds a column and only returns `Refuse::Other`, so nothing tries to repair it.

use crate::reasoner::{same, stem, It, Ln, Refuse, Role, World, STOP};
use std::collections::{BTreeMap, BTreeSet};

/// Units a mass noun may leave unsaid ("weight" -> `weight_kg`).
const UNITS: &[&str] = &[
    "amount", "amt", "value", "kg", "g", "gram", "grams", "lb", "lbs", "ton", "tons", "tonne", "tonnes", "km", "m", "cm", "mm", "mi", "mile", "miles", "meter", "meters",
    "metre", "metres", "hour", "hours", "hr", "hrs", "h", "min", "mins", "minute", "minutes", "sec", "secs", "second", "seconds", "day", "days", "week", "weeks", "usd",
    "eur", "gbp", "inr", "dollar", "dollars", "euro", "euros", "cent", "cents", "l", "litre", "litres", "liter", "liters", "ml", "kwh", "kw", "pct", "percent",
];
/// Suffixes that make a countable noun a quantity ("bags" -> `bag_count`).
const COUNTS: &[&str] = &["count", "cnt", "qty", "quantity", "num", "number", "total"];
const ID_ENDS: &[&str] = &["id", "ids", "key", "code", "no", "num", "number", "nr", "ref", "zip", "postcode", "phone", "year", "sku", "pin", "uuid", "guid", "serial", "index", "idx"];
const RATIOS: &[&str] = &["pct", "percent", "percentage", "rate", "ratio", "share", "avg", "average", "mean", "median"];
/// Words with more than one plausible operation: never an operation or a filler by a model's choice.
const AMBIGUOUS: &[&str] = &["across", "amount", "value", "worth", "volume", "figure", "size", "level"];
const NEGATIONS: &[&str] = &["not", "no", "non", "without", "except", "excluding", "exclude", "never", "isn", "aren", "wasn", "weren", "didn", "doesn", "don", "neither", "nor", "other", "than"];
/// Dropped words that may stand between a column and its comparison.
const LINKING: &[&str] = &["is", "are", "was", "were", "be", "been", "that", "which", "the", "a", "an", "of", "have", "has", "had"];
/// Dropped words after which a noun phrase describes the noun before it.
const RELATIVE: &[&str] = &["with", "whose", "that", "which", "have", "has", "had", "where"];

fn parts(c: &str) -> Vec<String> { c.to_lowercase().split('_').filter(|p| !p.is_empty()).map(str::to_string).collect() }

/// A surrogate key or code: a number that is not a quantity.
pub(crate) fn id_like(c: &str) -> bool {
    let p = parts(c);
    match p.last() { Some(l) => ID_ENDS.contains(&l.as_str()) && (p.len() > 1 || !matches!(l.as_str(), "number" | "index")), None => false }
}

/// Edit distance with adjacent swaps, and whether a one-step difference is a changed letter.
fn dist(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, r) in d.iter_mut().enumerate() { r[0] = i; }
    for j in 0..=b.len() { d[0][j] = j; }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let mut v = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]));
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] { v = v.min(d[i - 2][j - 2] + 1); }
            d[i][j] = v;
        }
    }
    d[a.len()][b.len()]
}

/// `w` is a misspelling of the schema name `n`: long enough, same first letter, and no other name nearly as close.
fn typo_of(w: &str, n: &str, world: &World) -> bool {
    let len = w.chars().count();
    if len < 5 || w.chars().next() != n.chars().next() { return false; }
    let near = |x: &str| dist(w, x).min(dist(&stem(w), &stem(x)));
    let d = near(n);
    let changed = d == 1 && len == n.chars().count() && { let mut a: Vec<char> = w.chars().collect(); let mut b: Vec<char> = n.chars().collect(); a.sort_unstable(); b.sort_unstable(); a != b };
    if d == 0 || d > 2 || (d == 2 && len < 8) || (changed && len < 7) { return false; }
    let mut names: BTreeSet<String> = STOP.iter().map(|s| s.to_string()).collect();
    for t in &world.tables {
        names.insert(t.name.to_lowercase());
        for (c, _) in &t.columns { names.insert(c.to_lowercase()); names.extend(parts(c)); }
    }
    names.extend(world.values.iter().map(|v| v.2.clone()));
    names.iter().filter(|x| !same(x, n)).all(|x| near(x) > d + 1)
}

fn hit(w: &str, n: &str, world: &World) -> bool { same(w, n) || typo_of(w, n, world) }

/// Is the link from the word `w` to the column proven by the column's name? `raw` = all words of the question.
pub(crate) fn col_proven(w: &str, raw: &[String], t: &str, c: &str, is_table: bool, world: &World) -> bool {
    let lc = c.to_lowercase();
    if hit(w, &lc, world) { return true; }
    let ps = parts(c);
    if ps.len() < 2 { return false; }
    let Some(m) = ps.iter().position(|p| hit(w, p, world)) else { return false };
    let said = |p: &str| raw.iter().any(|r| same(r, p)) || same(p, &t.to_lowercase());
    let plural = stem(w) != w;
    if id_like(c) { return ps.iter().enumerate().all(|(i, p)| i == m || i + 1 == ps.len() || said(p)); }
    if world.numeric(t, c) {
        return ps.iter().enumerate().all(|(i, p)| {
            let p = p.as_str();
            i == m || said(p) || (i > m && if plural { COUNTS.contains(&p) } else { UNITS.contains(&p) })
        });
    }
    if crate::reasoner::is_time_col(c, false) { return !is_table || said(ps.last().unwrap()); }
    m + 1 == ps.len() || ps.iter().enumerate().all(|(i, p)| i == m || said(p) || p == "name")
}

/// May a task model's reading of the word `w` stand? `seen` = every training example of `w` had this very target.
/// `tie`: the choice was between the links in `cands`.
pub(crate) fn model_pick_ok(w: &str, raw: &[String], pick: &Ln, cands: &[Ln], tie: bool, seen: bool, world: &World) -> bool {
    let is_table = world.tables.iter().any(|t| same(w, &t.name.to_lowercase()));
    let proven = |l: &Ln| match l {
        Ln::Col(t, c) => col_proven(w, raw, t, c, is_table, world),
        Ln::Table(t) => hit(w, &t.to_lowercase(), world),
        Ln::Val(_, _, v) => hit(w, &v.to_lowercase(), world),
        _ => false,
    };
    if tie {
        let key = |l: &Ln| match l { Ln::Col(_, c) if id_like(c) => format!("id:{c}"), l => l.enc() };
        let ok: BTreeSet<String> = cands.iter().filter(|l| proven(l)).map(key).collect();
        return ok.len() == 1 && ok.contains(&key(pick));
    }
    match pick {
        Ln::Kw(_) | Ln::Ignore => seen,
        l => seen || proven(l),
    }
}

/// Everything the grammar decided about one question.
pub(crate) struct Reading<'a, 'w> {
    pub q: &'a str,
    pub raw: &'a [String],
    pub items: &'a [It],
    /// the question word(s) behind each item
    pub words: &'a [String],
    /// words dropped right before each item ("#date" = a date phrase); one more entry for the end of the question
    pub gaps: &'a [Vec<String>],
    pub consumed: &'a [bool],
    pub resolved: &'a [(Role, String, String, usize)],
    pub vals: &'a [(String, Vec<(String, String, String)>, usize)],
    pub tnames: &'a [String],
    pub tabs: &'a [(String, usize)],
    pub join_key: Option<&'a String>,
    pub ranges: &'a [(i64, i64)],
    pub agg: Option<&'a str>,
    /// the aggregated or ranked column
    pub measure: Option<&'a (String, String)>,
    pub plain: &'a [(String, String)],
    pub distinct: Option<&'a (String, String)>,
    pub used_cols: &'a BTreeSet<String>,
    pub shape: &'a str,
    /// stems whose link was taught by the owner or already checked in the repair loop
    pub trusted: &'a BTreeSet<String>,
    pub ov: &'a BTreeMap<String, Ln>,
    pub world: &'a World<'w>,
}

fn no(m: impl Into<String>) -> Result<(), Refuse> { Err(Refuse::Other(format!("not verifiable: {}", m.into()))) }

fn is_k(x: Option<&It>, ks: &[&str]) -> bool { matches!(x, Some(It::K(k)) if ks.contains(&k.as_str())) }

const EXTREMES: &[&str] = &["max", "min", "latest", "earliest", "top", "bottom"];
const AGGS: &[&str] = &["sum", "avg", "max", "min"];
const CMPS: &[&str] = &["gt", "lt", "ge", "le", "eq"];

/// The operation an aggregate word or name part stands for ("maximum days" may be the column `max_days`).
fn op_of(w: &str) -> Option<&'static str> {
    Some(match w {
        "max" | "maximum" | "highest" | "largest" => "max",
        "min" | "minimum" | "lowest" | "smallest" => "min",
        "avg" | "average" | "mean" => "avg",
        "total" | "sum" => "sum",
        "count" | "number" | "num" => "count",
        _ => return None,
    })
}

fn year_like(n: &str) -> bool { n.len() == 4 && n.parse::<i64>().map_or(false, |y| (1900..=2100).contains(&y)) }

fn is_date(w: &str) -> bool { w.len() == 10 && w.as_bytes()[4] == b'-' && w.as_bytes()[7] == b'-' }

pub(crate) fn check(r: &Reading) -> Result<(), Refuse> {
    let asof = r.shape == "asof_rows";
    words_accounted(r)?;
    columns_proven(r)?;
    comparisons(r)?;
    dates(r)?;
    if asof { return Ok(()); }
    aggregates(r)?;
    grouping(r)?;
    joins(r)?;
    rows(r)
}

fn table_word(r: &Reading, k: usize) -> Option<String> {
    match r.items.get(k) { Some(It::W(_, l)) => l.iter().find_map(|x| if let Ln::Table(t) = x { Some(t.clone()) } else { None }), _ => None }
}
fn role_at<'a>(r: &'a Reading, k: usize) -> Option<&'a (Role, String, String, usize)> { r.resolved.iter().find(|x| x.3 == k) }
fn val_at(r: &Reading, k: usize) -> Option<(String, String)> { r.vals.iter().find(|v| v.2 == k).and_then(|v| v.1.iter().find(|x| r.tnames.contains(&x.0))).map(|v| (v.0.clone(), v.1.clone())) }
fn gap_has(r: &Reading, k: usize, ws: &[&str]) -> bool { r.gaps.get(k).map_or(false, |g| g.iter().any(|w| ws.contains(&w.as_str()))) }

/// Could the table `u` be joined to `t`? If not, a same-named column there is no second reading.
fn reachable(r: &Reading, t: &str, u: &str) -> bool {
    let ids = |n: &str| -> BTreeSet<String> { r.world.tables.iter().filter(|x| x.name == n).flat_map(|x| x.columns.iter().map(|c| c.0.to_lowercase())).filter(|c| c == "id" || c.ends_with("_id")).collect() };
    t == u || ids(t).intersection(&ids(u)).next().is_some()
}

/// V5: no word that carries meaning may be dropped or have two readings.
fn words_accounted(r: &Reading) -> Result<(), Refuse> {
    if ["%", "!=", "<>", "~"].iter().any(|s| r.q.contains(s)) { return no("a sign the grammar does not read"); }
    for (i, w) in r.raw.iter().enumerate() {
        let than = w == "than" && i > 0 && matches!(r.raw[i - 1].as_str(), "more" | "less" | "fewer" | "greater" | "higher" | "lower" | "smaller");
        if NEGATIONS.contains(&w.as_str()) && !than { return no(format!("'{w}' changes the meaning")); }
    }
    for (w, l) in r.ov {
        if matches!(l, Ln::Kw(_) | Ln::Ignore) && AMBIGUOUS.contains(&w.as_str()) {
            let each = r.raw.windows(2).any(|p| stem(&p[0]) == *w && matches!(p[1].as_str(), "each" | "every"));
            if !(w == "across" && each) { return no(format!("'{w}' has more than one meaning")); }
        }
    }
    // names in the schema that are spelled like a dropped word or an operation word
    let mut names: BTreeSet<String> = r.world.values.iter().filter(|v| r.tnames.contains(&v.0)).map(|v| v.2.clone()).collect();
    let mut pieces: BTreeSet<String> = BTreeSet::new();
    for t in r.world.tables.iter().filter(|t| r.tnames.contains(&t.name)) {
        names.insert(t.name.to_lowercase());
        for (c, _) in &t.columns { names.insert(c.to_lowercase()); pieces.extend(parts(c)); }
    }
    let named = |w: &str| names.iter().any(|n| same(w, n));
    for g in r.gaps {
        for w in g.iter().filter(|w| w.len() >= 4) {
            let rowish = matches!(stem(w).as_str(), "value" | "record" | "entry" | "row");
            if named(w) || (rowish && pieces.iter().any(|p| same(w, p))) { return no(format!("'{w}' is a name in the table but was not used")); }
            if stem(w) == "value" && r.shape != "distinct_rows" { return no("'value' names no column"); }
        }
    }
    for (k, x) in r.items.iter().enumerate() {
        match x {
            It::K(op) => {
                let w = &r.words[k];
                if named(w) { return no(format!("'{w}' is both an operation and a name in the table")); }
                if (op == "month" || op == "year") && !r.consumed[k] { return no(format!("'{w}' has no role")); }
                if op == "distinct" && !matches!(r.shape, "count" | "count_by" | "distinct_rows") { return no("'distinct' has no role"); }
            }
            It::W(w, l) => {
                let home = val_at(r, k).map(|v| v.0);
                let v = l.iter().filter(|x| matches!(x, Ln::Val(u, ..) if home.as_ref().map_or(true, |t| reachable(r, t, u)))).count();
                if v > 1 || (v > 0 && l.iter().any(|x| !matches!(x, Ln::Val(..)))) { return no(format!("'{w}' is a value and also something else")); }
                if l.iter().any(|x| matches!(x, Ln::Table(_))) && l.iter().any(|x| matches!(x, Ln::Col(_, c) if same(w, &c.to_lowercase()))) { return no(format!("'{w}' is a table and a column")); }
            }
            It::N(_) => {}
        }
    }
    // "or" only joins two values of one column, or two numbers
    for k in 0..r.gaps.len() {
        if !gap_has(r, k, &["or"]) { continue; }
        let ok = k > 0 && match (r.items.get(k - 1), r.items.get(k)) {
            (Some(It::N(_)), Some(It::N(_))) => true,
            (Some(It::W(..)), Some(It::W(..))) => val_at(r, k - 1).is_some() && val_at(r, k - 1) == val_at(r, k),
            _ => false,
        };
        if !ok { return no("'or' between different things"); }
    }
    // a time column that is named but plays no part
    let timed = !r.ranges.is_empty() || r.items.iter().any(|x| is_k(Some(x), &["latest", "earliest", "month", "year", "asof"]));
    for x in r.resolved.iter().filter(|x| x.0 == Role::Plain) {
        if crate::reasoner::is_time_col(&x.2, r.world.numeric(&x.1, &x.2)) && !timed { return no(format!("column '{}' has no role", x.2)); }
    }
    Ok(())
}

/// V3: every bound column is proven by its name, and no fully named column is left out.
fn columns_proven(r: &Reading) -> Result<(), Refuse> {
    for (_, t, c, k) in r.resolved {
        let Some(It::W(w, l)) = r.items.get(*k) else { continue };
        if r.trusted.contains(&stem(w)) { continue; }
        if !col_proven(w, r.raw, t, c, table_word(r, *k).is_some(), r.world) { return no(format!("'{w}' does not name the column '{c}'")); }
        let elsewhere = l.iter().any(|x| matches!(x, Ln::Col(u, _) if u != t && reachable(r, t, u)));
        if elsewhere && !id_like(c) && !r.tabs.iter().any(|x| &x.0 == t) { return no(format!("'{w}' is a column of two tables")); }
    }
    // a column that filters is not also what is asked for ("... for observer code 38")
    for p in r.plain {
        if matches!(r.shape, "latest_row" | "latest_per_key" | "rows" | "distinct_rows") && r.resolved.iter().any(|x| matches!(x.0, Role::Num(_) | Role::Cmp(..)) && (&x.1, &x.2) == (&p.0, &p.1)) { return no(format!("the column '{}' has two roles", p.1)); }
    }
    for t in &r.world.tables {
        for (c, _) in &t.columns {
            let ps = parts(c);
            if ps.len() < 2 || r.used_cols.contains(c) { continue; }
            if r.raw.windows(ps.len()).any(|w| w.iter().zip(&ps).all(|(a, b)| same(a, b) || op_of(a).map_or(false, |o| op_of(b) == Some(o)))) { return no(format!("the column '{c}' is named but not used")); }
        }
    }
    Ok(())
}

/// V1: a threshold belongs to the column it stands next to.
fn comparisons(r: &Reading) -> Result<(), Refuse> {
    for k in 0..r.items.len() {
        if is_k(r.items.get(k), CMPS) {
            let Some(It::N(n)) = r.items.get(k + 1) else { return no("a comparison without a number") };
            let Some((_, t, c, j)) = k.checked_sub(1).and_then(|j| role_at(r, j)).filter(|x| matches!(x.0, Role::Cmp(..))) else { return no(format!("no column right before the comparison with {n}")) };
            let It::W(w, _) = &r.items[*j] else { return no("a comparison without a column") };
            if table_word(r, *j).is_some() { return no(format!("'{w}' compared with {n} is a kind of row, not a quantity")); }
            if !r.gaps[k].iter().all(|g| LINKING.contains(&g.as_str())) || !r.gaps[k + 1].is_empty() { return no(format!("the comparison with {n} is not next to '{w}'")); }
            if id_like(c) && !same(w, &c.to_lowercase()) { return no(format!("'{c}' is a key, not a quantity")); }
            if r.words[k] == "over" && year_like(n) { return no(format!("'over {n}' may be a year")); }
            if *j > 0 {
                let before = r.items.get(j - 1);
                if is_k(before, &["sum", "avg", "max", "min", "count", "distinct", "latest", "earliest", "top", "bottom", "per"]) && !gap_has(r, *j, RELATIVE) && !gap_has(r, *j, &["for", "and"]) {
                    return no(format!("the comparison with {n} is on an aggregate of '{w}'"));
                }
                if gap_has(r, *j, &["and", "or"]) && matches!(before, Some(It::W(_, l)) if l.iter().any(|x| matches!(x, Ln::Col(..)))) && table_word(r, j - 1).is_none() {
                    return no(format!("the comparison with {n} may be on two columns"));
                }
            }
            after_number(r, k + 2, t, c, n)?;
        }
    }
    for (_, t, c, k) in r.resolved.iter().filter(|x| matches!(x.0, Role::Num(_))) {
        let mut j = k + 1;
        while let Some(It::N(n)) = r.items.get(j) {
            if !r.gaps[j].iter().all(|g| matches!(g.as_str(), "is" | "are" | "was" | "were" | "of" | "and" | "or")) { return no(format!("{n} is not next to its column")); }
            if !id_like(c) && year_like(n) { return no(format!("{n} may be a year")); }
            j += 1;
        }
        if !r.world.numeric(t, c) { return no(format!("'{c}' is not numeric")); }
        let next_qty = matches!(r.items.get(j), Some(It::W(_, l)) if l.iter().any(|x| matches!(x, Ln::Col(t, c) if r.world.numeric(t, c) && !id_like(c))));
        if r.gaps[j].is_empty() && next_qty { return no("a number between two columns"); }
        if !id_like(c) { after_number(r, j, t, c, "the number")?; }
    }
    Ok(())
}

/// A noun right after a number is its unit: it must be the compared column itself.
fn after_number(r: &Reading, k: usize, t: &str, c: &str, n: &str) -> Result<(), Refuse> {
    if !r.gaps[k].is_empty() { return Ok(()); }
    match r.items.get(k) {
        None => Ok(()),
        Some(It::K(o)) if o == "per" || o == "asof" => Ok(()),
        Some(It::W(_, l)) if table_word(r, k).is_none() && l.iter().any(|x| matches!(x, Ln::Col(a, b) if a == t && b == c)) => Ok(()),
        _ => no(format!("the word after {n} is not the compared column '{c}'")),
    }
}

/// Date phrases: one range, stated in full.
fn dates(r: &Reading) -> Result<(), Refuse> {
    if r.ranges.len() > 1 {
        let ok = r.ranges.len() == 2 && {
            let lo = r.ranges.iter().find(|x| x.1 == i64::MAX);
            let hi = r.ranges.iter().find(|x| x.0 == i64::MIN);
            matches!((lo, hi), (Some(l), Some(h)) if l.0 <= h.1)
        };
        if !ok { return no("more than one date phrase"); }
    }
    let at = |k: usize| r.raw.get(k).map(String::as_str).unwrap_or("");
    for i in 0..r.raw.len() {
        let w = at(i);
        if is_date(w) && i > 0 {
            let pair = i >= 3 && matches!(at(i - 1), "and" | "to") && is_date(at(i - 2)) && matches!(at(i - 3), "between" | "from");
            if matches!(at(i - 1), "to" | "than" | "or" | "and" | "by") && !pair { return no(format!("the role of the date {w} is unclear")); }
        }
        const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
        let month = MONTHS.iter().any(|m| *m == w || (w.len() == 3 && m.starts_with(w) && w != "may"));
        if month && i > 0 && matches!(at(i - 1), "in" | "during" | "for") && !year_like(at(i + 1)) { return no(format!("'{w}' has no year")); }
    }
    let tcs: BTreeSet<(&String, &String)> = r.resolved.iter().filter(|x| x.0 == Role::Plain && crate::reasoner::is_time_col(&x.2, r.world.numeric(&x.1, &x.2))).map(|x| (&x.1, &x.2)).collect();
    if tcs.len() > 1 && r.shape != "asof_rows" { return no("two date columns are named"); }
    Ok(())
}

/// V2 and V4: one clear aggregate over a quantity.
fn aggregates(r: &Reading) -> Result<(), Refuse> {
    let kinds: BTreeSet<&str> = r.items.iter().filter_map(|x| match x { It::K(k) if AGGS.contains(&k.as_str()) => Some(k.as_str()), _ => None }).collect();
    if kinds.len() > 1 { return no("two different aggregates"); }
    let is_measure = |k: usize| matches!((role_at(r, k), r.measure), (Some(x), Some(m)) if x.0 == Role::Plain && x.1 == m.0 && x.2 == m.1);
    let counts: Vec<usize> = (0..r.items.len()).filter(|&k| is_k(r.items.get(k), &["count"])).collect();
    if r.agg.is_some() {
        for &k in &counts {
            // "total number of bags", or "bag count" where the column is called so
            let number_of = k > 0 && is_k(r.items.get(k - 1), AGGS) && is_measure(k + 1);
            let own_name = k > 0 && is_measure(k - 1) && r.measure.map_or(false, |m| parts(&m.1).iter().any(|p| same(&r.words[k], p)));
            if !number_of && !own_name { return no("a count and another aggregate"); }
        }
    }
    if let Some((_, c)) = r.measure {
        let f = r.agg.unwrap_or("SUM");
        let full = r.raw.iter().any(|w| same(w, &c.to_lowercase()));
        if id_like(c) && !(full && matches!(f, "MAX" | "MIN")) { return no(format!("'{c}' is a key, not a quantity")); }
        if f == "SUM" && parts(c).iter().any(|p| RATIOS.contains(&p.as_str())) { return no(format!("a sum of '{c}' has no meaning")); }
    }
    if r.shape == "top_n" && r.agg.is_none() && (counts.is_empty() || r.measure.is_some()) { return no("top N by which aggregate?"); }
    if let Some(k) = (0..r.items.len()).find(|&k| is_k(r.items.get(k), &["top", "bottom"])) {
        // the ranking is stated after "top N <column>"; an aggregate before it is about something else
        let before = r.items[..k].iter().any(|x| !is_k(Some(x), &["list"]));
        if before { return no("an aggregate over a top N"); }
    }
    if r.agg == Some("AVG") && !counts.is_empty() && r.resolved.iter().any(|x| x.0 == Role::Group) { return no("an average number per group may be a total divided by the groups"); }
    if matches!(r.shape, "count" | "count_by") {
        let target = r.distinct.or(if r.shape == "count" && r.tabs.is_empty() && r.plain.len() == 1 { r.plain.first() } else { None });
        if let Some((t, c)) = target {
            if r.distinct.is_none() && r.world.numeric(t, c) && !id_like(c) { return no(format!("the number of '{c}' may be a sum or a count")); }
            if r.plain.iter().any(|p| (&p.0, &p.1) != (t, c)) { return no("a column has no role"); }
        }
    }
    if let Some(k) = (0..r.items.len()).find(|&k| is_k(r.items.get(k), &["distinct"])) {
        // "distinct count of X" = "count of distinct X"
        let mut j = k + 1 + usize::from(is_k(r.items.get(k + 1), &["count"]));
        // "distinct transaction types": the row noun only qualifies the column
        if role_at(r, j).is_none() && table_word(r, j).is_some() && r.gaps[j + 1].is_empty() { j += 1; }
        if !matches!(role_at(r, j), Some(x) if x.0 == Role::Distinct) { return no("'distinct' is not next to its column"); }
    }
    // "which <noun> has the highest ..." and "<noun> with the highest ..." ask for the noun, not for the extreme
    for k in 0..r.items.len() {
        if !is_k(r.items.get(k), EXTREMES) { continue; }
        if k > 0 && matches!(r.items.get(k - 1), Some(It::W(..))) && gap_has(r, k, RELATIVE) { return no(format!("'{}' describes the thing before it", r.words[k])); }
        let ask = r.raw.iter().position(|w| matches!(w.as_str(), "what" | "which" | "who" | "whose" | "where"));
        if let Some(i) = ask {
            let opens = r.raw[..i].iter().all(|w| STOP.contains(&w.as_str()) || matches!(w.as_str(), "show" | "list" | "display"));
            if opens && !matches!(r.raw.get(i + 1).map(String::as_str), Some("is" | "are" | "was" | "were")) { return no(format!("'{} ...' asks for the thing, not for the extreme", r.raw[i])); }
        }
    }
    Ok(())
}

/// V7: groups are named columns that really group rows.
fn grouping(r: &Reading) -> Result<(), Refuse> {
    let groups: Vec<&(Role, String, String, usize)> = r.resolved.iter().filter(|x| x.0 == Role::Group).collect();
    let is_group = |k: usize| groups.iter().any(|g| g.3 == k) || (is_k(r.items.get(k), &["month", "year"]) && r.consumed[k]);
    for k in (0..r.items.len()).filter(|&k| is_k(r.items.get(k), &["per"])) {
        let mut j = k + 1;
        // "broken down by": one marker in two words
        if is_k(r.items.get(j), &["per"]) && r.gaps[j].is_empty() { continue; }
        if table_word(r, j).is_some() && !is_group(j) { j += 1; if !r.gaps[j].is_empty() { return no("'per' a kind of row that is no column"); } }
        let ranked = r.shape == "top_n" && is_k(r.items.get(j), &["sum", "avg", "max", "min", "count"]);
        if !is_group(j) && !ranked { return no(format!("'{}' is not followed by its column", r.words[k])); }
        if r.words[k] == "by" && table_word(r, j).is_some() && matches!(r.items.get(j), Some(It::W(w, _)) if stem(w) != *w) { return no("'by' may name who did it"); }
    }
    for g in &groups {
        if g.3 > 0 && groups.iter().any(|h| h.3 + 1 == g.3 && (&h.1, &h.2) != (&g.1, &g.2)) && !gap_has(r, g.3, &["and"]) { return no("two groups without 'and'"); }
        if r.world.numeric(&g.1, &g.2) && !id_like(&g.2) { return no(format!("groups by the quantity '{}'", g.2)); }
        let own = match r.measure { Some(m) => m.0 == g.1, None => r.tnames.len() == 1 || r.world.unique.contains(&(g.1.clone(), g.2.clone())) && counted(r).map_or(true, |t| t == g.1) };
        if own && r.world.unique.contains(&(g.1.clone(), g.2.clone())) { return no(format!("every row has its own '{}'", g.2)); }
    }
    let names: BTreeSet<(&String, &String)> = groups.iter().map(|g| (&g.1, &g.2)).collect();
    if r.shape == "top_n" && (names.len() != 1 || r.items.iter().any(|x| is_k(Some(x), &["month", "year"]))) { return no("top N needs exactly one group"); }
    Ok(())
}

/// The table whose rows a count is about: the kind of row named next to "how many" / "count".
fn counted(r: &Reading) -> Option<String> {
    let k = (0..r.items.len()).find(|&k| is_k(r.items.get(k), &["count"]))?;
    if r.words[k] == "count" && k > 0 && r.gaps[k].is_empty() { if let Some(t) = table_word(r, k - 1) { return Some(t); } }
    let mut j = k + 1;
    while j < r.items.len() && val_at(r, j).is_some() { j += 1; }
    table_word(r, j)
}

/// V6: a join must not repeat the rows that are added up or counted.
fn joins(r: &Reading) -> Result<(), Refuse> {
    let Some(key) = r.join_key else { return Ok(()) };
    if key.eq_ignore_ascii_case("id") { return no("both tables have their own 'id'"); }
    let base = match (r.measure, r.shape) {
        (Some(m), _) => { if matches!(r.agg, Some("MAX" | "MIN")) { return Ok(()); } m.0.clone() }
        (None, "count" | "count_by") if r.distinct.is_some() => return Ok(()),
        (None, "count" | "count_by" | "top_n") => match counted(r) { Some(t) => t, None => return no("which rows are counted?") },
        _ => return no("rows of two tables"),
    };
    for t in r.tnames.iter().filter(|t| **t != base) {
        if !r.world.unique.contains(&(t.clone(), key.clone())) { return no(format!("the join repeats rows of '{base}'")); }
    }
    Ok(())
}

/// Shapes that return rows.
fn rows(r: &Reading) -> Result<(), Refuse> {
    let row_word = r.gaps.iter().flatten().any(|w| matches!(stem(w).as_str(), "record" | "entry" | "row"));
    match r.shape {
        "latest_row" | "latest_per_key" => {
            let ks: Vec<usize> = (0..r.items.len()).filter(|&k| is_k(r.items.get(k), &["latest", "earliest"])).collect();
            if ks.len() != 1 { return no("two 'latest' words"); }
            // a date column asked for or grouped by is not the hidden ordering of "latest"
            for (role, t, c, k) in r.resolved {
                if !crate::reasoner::is_time_col(c, r.world.numeric(t, c)) { continue; }
                let says_date = matches!(&r.items[*k], It::W(w, _) if w.split('_').any(|p| matches!(stem(p).as_str(), "date" | "time" | "day" | "at")));
                if *role == Role::Group || says_date { return no(format!("the date column '{c}' has two roles")); }
            }
            if r.plain.is_empty() {
                if r.raw.iter().any(|w| matches!(stem(w).as_str(), "date" | "time" | "day")) { return no("asks for a date, not for a row"); }
                let next = (ks[0] + 1..r.items.len()).find(|&k| table_word(r, k).is_some()).filter(|&k| (ks[0] + 1..k).all(|j| matches!(r.items[j], It::W(..))));
                match next {
                    Some(k) => if matches!(&r.items[k], It::W(w, _) if stem(w) != *w) { return no("how many latest rows?"); },
                    None => if !row_word { return no("the latest what?"); },
                }
            } else if let Some(k) = (ks[0] + 1..r.items.len()).find(|&k| matches!(r.items[k], It::W(..))) {
                // "latest <row noun> in <column> ..." asks for the row, not for that column
                if table_word(r, k).is_some() && !(r.gaps[k + 1].is_empty() && matches!(role_at(r, k + 1), Some(x) if x.0 == Role::Plain)) { return no("the latest row or its column?"); }
            }
        }
        "rows" => {
            if r.plain.is_empty() {
                if r.tabs.is_empty() && !row_word { return no("list what?"); }
            } else if !r.plain.iter().any(|p| r.world.unique.contains(p)) {
                return no("the list may repeat values");
            }
        }
        "distinct_rows" => if !r.plain.is_empty() { return no("distinct over several columns"); },
        _ => {}
    }
    Ok(())
}
