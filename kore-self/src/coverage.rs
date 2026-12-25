//! Coverage round 4 (docs/COVERAGE_R4.md): a closed-class lexicon and a unique-typo link for the Reasoner, plus the
//! checks that keep "never guess". Only active when `Reasoner::cov` is on (controller key `reasoner_coverage`).
//! Synonyms of a column are NOT handled here: nothing in the schema or the data can confirm them.

use crate::reasoner::{same, stem, Ln, Refuse, World, STOP};

pub const CTL_KEY: &str = "reasoner_coverage";

/// True only when the owner's controller.txt parses and sets `reasoner_coverage = on` (fail closed).
pub fn enabled_from_text(text: Option<&str>) -> bool {
    let Some(text) = text else { return false };
    if crate::being::controller::Controller::parse(text).is_err() { return false; }
    text.lines().filter_map(|l| l.split('#').next().unwrap_or("").split_once('=')).find(|(k, _)| k.trim() == CTL_KEY).map_or(false, |(_, v)| v.trim() == "on")
}

/// Words that only open a request. Dropped at the start of a question, never inside it.
const OPENERS: &[&str] = &[
    "hi", "hello", "hey", "ok", "okay", "so", "well", "kindly", "please", "pray", "can", "could", "would", "will", "may", "might", "you", "u",
    "need", "want", "wanted", "wish", "like", "love", "d", "ll", "m", "s", "re", "am", "know", "see", "learn", "find", "get", "fetch", "pull", "up", "out", "tell", "us",
    "let", "grab", "bring", "compute", "calculate", "work", "figure", "determine", "check", "look", "looking", "interested", "curious",
    "about", "quick", "question", "just", "help", "wondering", "wonder", "if", "report", "return", "retrieve", "provide", "share", "hoping", "trying",
    "try", "understand", "asking", "ask", "request", "requesting", "quickly", "simply", "now", "whats", "id",
];
const CLOSERS: &[&str] = &["please", "thanks", "thank", "you", "kindly", "cheers"];

/// phrase -> keywords. Longest first within a start word; every entry has one meaning in a data question.
const PHRASES: &[(&str, &[&str])] = &[
    // sum
    ("grand total of", &["sum"]), ("grand total", &["sum"]), ("sum total of", &["sum"]), ("sum total", &["sum"]), ("total sum of", &["sum"]),
    ("total sum", &["sum"]), ("combined total", &["sum"]), ("overall total", &["sum"]), ("overall sum of", &["sum"]), ("overall sum", &["sum"]),
    ("cumulative total", &["sum"]), ("combined", &["sum"]), ("cumulative", &["sum"]), ("summed", &["sum"]), ("summed up", &["sum"]),
    ("aggregate", &["sum"]), ("aggregated", &["sum"]), ("overall", &["sum"]), ("added up", &["sum"]),
    // avg
    ("overall average", &["avg"]), ("overall mean", &["avg"]), ("arithmetic mean of", &["avg"]), ("arithmetic mean", &["avg"]), ("mean value of", &["avg"]),
    ("average value of", &["avg"]), ("averaged", &["avg"]), ("on average", &["avg"]),
    // max / min
    ("overall maximum", &["max"]), ("overall highest", &["max"]), ("overall minimum", &["min"]), ("overall lowest", &["min"]),
    ("single highest", &["max"]), ("single largest", &["max"]), ("single biggest", &["max"]), ("single lowest", &["min"]), ("single smallest", &["min"]),
    ("very highest", &["max"]), ("very lowest", &["min"]), ("absolute highest", &["max"]), ("absolute lowest", &["min"]),
    ("biggest", &["max"]), ("greatest", &["max"]), ("peak", &["max"]), ("maximal", &["max"]), ("tiniest", &["min"]), ("least", &["min"]), ("minimal", &["min"]),
    ("littlest", &["min"]),
    // count distinct, count
    ("how many kinds of", &["count", "distinct"]), ("how many types of", &["count", "distinct"]), ("how many sorts of", &["count", "distinct"]),
    ("how many varieties of", &["count", "distinct"]), ("number of kinds of", &["count", "distinct"]), ("number of types of", &["count", "distinct"]),
    ("distinct count of", &["count", "distinct"]), ("unique count of", &["count", "distinct"]),
    ("total number of", &["count"]), ("total count of", &["count"]), ("overall number of", &["count"]), ("overall count of", &["count"]),
    ("combined number of", &["count"]), ("tally of", &["count"]), ("tally", &["count"]), ("headcount of", &["count"]), ("count up", &["count"]), ("count the", &["count"]),
    ("count all", &["count"]), ("count how many", &["count"]), ("counting", &["count"]), ("numbers of", &["count"]),
    // distinct
    ("different kinds of", &["distinct"]), ("different types of", &["distinct"]), ("different sorts of", &["distinct"]), ("distinct kinds of", &["distinct"]),
    ("distinct types of", &["distinct"]), ("unique kinds of", &["distinct"]), ("unique types of", &["distinct"]),
    ("different values of", &["distinct"]), ("distinct values of", &["distinct"]), ("unique values of", &["distinct"]), ("distinct values for", &["distinct"]),
    ("unique values for", &["distinct"]), ("different values for", &["distinct"]), ("every distinct", &["distinct"]), ("every different", &["distinct"]),
    ("every unique", &["distinct"]), ("each distinct", &["distinct"]), ("each unique", &["distinct"]), ("each different", &["distinct"]),
    ("separate", &["distinct"]), ("non duplicate", &["distinct"]), ("deduplicated", &["distinct"]),
    // list
    ("enumerate", &["list"]), ("list out", &["list"]), ("write out", &["list"]), ("spell out", &["list"]), ("itemize", &["list"]),
    // latest
    ("most recent", &["latest"]), ("most recently", &["latest"]), ("more than", &["gt"]), ("less than", &["lt"]), ("at most", &["le"]), ("at least", &["ge"]),
    ("most up to date", &["latest"]), ("most current", &["latest"]), ("latest recorded", &["latest"]), ("latest known", &["latest"]), ("latest available", &["latest"]),
    ("last recorded", &["latest"]), ("last known", &["latest"]), ("most recently recorded", &["latest"]), ("most lately", &["latest"]), ("freshest", &["latest"]), ("final", &["latest"]),
    // per
    ("separately for each", &["per"]), ("separately for every", &["per"]), ("for every single", &["per"]), ("for each single", &["per"]), ("for each individual", &["per"]),
    ("for each and every", &["per"]), ("for each distinct", &["per"]), ("for every distinct", &["per"]), ("for each different", &["per"]), ("for every different", &["per"]),
    ("for each unique", &["per"]), ("for each separate", &["per"]), ("per distinct", &["per"]), ("per unique", &["per"]), ("per each", &["per"]), ("per individual", &["per"]),
    ("by individual", &["per"]), ("by each", &["per"]), ("by every", &["per"]), ("in each", &["per"]), ("in every", &["per"]), ("within each", &["per"]), ("within every", &["per"]),
    ("across each", &["per"]), ("across every", &["per"]), ("across", &["per"]), ("split by", &["per"]), ("split out by", &["per"]), ("split up by", &["per"]),
    ("split per", &["per"]), ("splitted by", &["per"]), ("broken out by", &["per"]), ("broken up by", &["per"]), ("broken down per", &["per"]), ("broken down for each", &["per"]),
    ("breakdown by", &["per"]), ("segmented by", &["per"]), ("sliced by", &["per"]), ("partitioned by", &["per"]), ("grouped per", &["per"]), ("grouped on", &["per"]),
    ("grouping by", &["per"]), ("group by", &["per"]), ("categorized by", &["per"]), ("categorised by", &["per"]), ("classified by", &["per"]),
    ("bucketed by", &["per"]), ("separated by", &["per"]), ("organized by", &["per"]), ("organised by", &["per"]),
    // comparisons with a number
    ("no more than", &["le"]), ("not more than", &["le"]), ("no greater than", &["le"]), ("no higher than", &["le"]),
    ("no less than", &["ge"]), ("not less than", &["ge"]), ("no fewer than", &["ge"]), ("no lower than", &["ge"]),
    ("strictly greater than", &["gt"]), ("strictly more than", &["gt"]), ("strictly above", &["gt"]), ("strictly over", &["gt"]),
    ("strictly less than", &["lt"]), ("strictly below", &["lt"]), ("strictly under", &["lt"]),
    ("bigger than", &["gt"]), ("larger than", &["gt"]), ("in excess of", &["gt"]), ("exceed", &["gt"]), ("surpassing", &["gt"]), ("surpasses", &["gt"]),
    ("beyond", &["gt"]), ("north of", &["gt"]), ("beneath", &["lt"]), ("south of", &["lt"]), ("short of", &["lt"]),
    ("falling below", &["lt"]), ("falling under", &["lt"]), ("falls below", &["lt"]), ("staying below", &["lt"]), ("staying under", &["lt"]),
];

/// Everyday words that are never read as a typo of a schema name.
const REAL_WORDS: &[&str] = &[
    "median", "gross", "current", "running", "rolling", "typical", "normal", "usual", "active", "inactive", "actual", "annual", "monthly", "weekly", "daily", "quarterly",
    "yearly", "hourly", "weekend", "weekday", "morning", "evening", "night", "nightly", "before", "after", "between", "until", "since", "without", "except", "excluding", "including", "exclude",
    "include", "never", "always", "often", "only", "other", "others", "another", "same", "similar", "more", "most", "less", "fewer", "many", "much", "some", "none", "both", "either",
    "neither", "percent", "percentage", "ratio", "rate", "rates", "share", "growth", "change", "changes", "increase", "decrease", "difference", "variance", "deviation", "trend", "forecast", "predicted",
    "expected", "planned", "target", "budget", "profit", "margin", "discount", "refund", "refunded", "refunds", "return", "returned", "returns", "cancelled", "canceled", "pending", "failed", "late", "early",
    "delayed", "overdue", "paid", "unpaid", "open", "closed", "local", "foreign", "domestic", "national", "international", "global", "male", "female", "adult", "child", "young",
    "older", "younger", "email", "phone", "address", "price", "prices", "cost", "costs", "sales", "sale", "revenue", "income", "salary", "wage", "weight", "height", "width", "length", "depth",
    "speed", "color", "colour", "size", "shape", "place", "point", "points", "count", "counts", "country", "county", "city", "state", "region", "street", "house", "store", "stock", "order",
    "orders", "item", "items", "product", "products", "project", "projects", "process", "progress", "person", "people", "staff", "manager", "employee", "worker", "owner", "user", "users", "member", "members",
    "number", "numbers", "name", "names", "type", "types", "kind", "level", "grade", "score", "scores", "store", "stage", "status", "station", "section", "sector", "season", "reason", "result", "results",
    "review", "reviews", "rating", "ratings", "quality", "quantity", "station", "stations", "duration", "distance", "direction", "position", "condition", "edition", "version", "session", "sessions",
    "where", "when", "while", "their", "there", "these", "those", "three", "first", "second", "third", "large", "small", "short", "long", "high", "higher", "lower", "great", "good", "better", "worst", "best",
    "month", "months", "week", "weeks", "year", "years", "hour", "hours", "minute", "minutes", "date", "dates", "time", "times", "day", "days",
];

/// The question's tokens with the lexicon applied: keywords become `#kw`, openers and closers go away.
pub(crate) fn rewrite(raw: &[String], world: &World, known: &dyn Fn(&str) -> bool) -> Result<Vec<String>, Refuse> {
    let mut v: Vec<String> = raw.to_vec();
    let mut i = 0;
    while i < v.len() {
        let w = v[i].as_str();
        if known(w) { break; }
        if OPENERS.contains(&w) { v.remove(i); } else if STOP.contains(&w) && !matches!(w, "how" | "which") { i += 1; } else { break; }
    }
    while v.last().map_or(false, |w| CLOSERS.contains(&w.as_str()) && !known(w)) { v.pop(); }
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let w = v[i].as_str();
        let next = v.get(i + 1).map(String::as_str).unwrap_or("");
        if (w == "across" || w == "over") && matches!(next, "all" | "the" | "both" | "every" | "entire") && !(w == "across" && next == "every") {
            return Err(Refuse::Other(format!("'{w} {next}' may mean one total or one per group")));
        }
        // "amount of orders": a count only when a table follows
        if matches!(w, "amount" | "quantity" | "volume") && next == "of" && !known(w) {
            let is_t = |k: usize| v.get(k).map_or(false, |x| world.tables.iter().any(|t| same(x, &t.name.to_lowercase())));
            let is_v = |k: usize| v.get(k).map_or(false, |x| world.values.iter().any(|y| same(x, &y.2)));
            if is_t(i + 2) || (is_v(i + 2) && is_t(i + 3)) {
                if out.last().map_or(false, |x| matches!(x.as_str(), "total" | "#sum")) { out.pop(); }
                out.push("#count".into());
                i += 2;
                continue;
            }
        }
        let mut best: Option<(usize, &[&str])> = None;
        for (p, k) in PHRASES {
            let n = p.split(' ').count();
            if best.map_or(true, |b| n > b.0) && p.split(' ').enumerate().all(|(j, x)| v.get(i + j).map_or(false, |y| y == x)) { best = Some((n, k)); }
        }
        match best {
            // a schema name spelled like the word wins
            Some((n, k)) if !v[i..i + n].iter().any(|x| !STOP.contains(&x.as_str()) && known(x)) => {
                out.extend(k.iter().map(|x| format!("#{x}")));
                i += n;
            }
            _ => { out.push(w.to_string()); i += 1; }
        }
    }
    Ok(out)
}

/// Exact (stemmed) match with a table, column, column part or value.
pub(crate) fn is_name(w: &str, world: &World) -> bool {
    world.tables.iter().any(|t| same(w, &t.name.to_lowercase()) || t.columns.iter().any(|(c, _)| {
        let lc = c.to_lowercase();
        same(w, &lc) || lc.split('_').any(|p| p != "id" && !p.is_empty() && same(w, p))
    })) || world.values.iter().any(|v| same(w, &v.2))
}

/// Edit distance where a swap of two neighbours is one edit.
fn osa(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, r) in d.iter_mut().enumerate() { r[0] = i; }
    for j in 0..=b.len() { d[0][j] = j; }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let c = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + c);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] { d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1); }
        }
    }
    d[a.len()][b.len()]
}

/// The columns / tables a misspelled word stands for: one name, clearly nearest; empty when nothing or more than one is near.
pub(crate) fn typo(w: &str, world: &World) -> Vec<Ln> {
    let n = w.chars().count();
    if n < 4 || !w.chars().all(|c| c.is_ascii_alphabetic()) || REAL_WORDS.contains(&w) || STOP.contains(&w) || OPENERS.contains(&w) { return vec![]; }
    if PHRASES.iter().any(|(p, _)| p.split(' ').any(|x| x == w)) { return vec![]; }
    let mut near: Vec<(usize, String, Option<Ln>)> = Vec::new();
    let dist = |name: &str| osa(w, name).min(osa(&stem(w), name));
    for t in &world.tables {
        let lt = t.name.to_lowercase();
        near.push((dist(&lt), lt, Some(Ln::Table(t.name.clone()))));
        for (c, _) in &t.columns {
            let lc = c.to_lowercase();
            let l = Some(Ln::Col(t.name.clone(), c.clone()));
            if lc.contains('_') { for p in lc.split('_').filter(|p| p.len() >= 5) { near.push((dist(p), p.to_string(), l.clone())); } }
            near.push((dist(&lc), lc, l));
        }
    }
    for v in &world.values { near.push((dist(&v.2), v.2.clone(), None)); }
    let Some(best) = near.iter().min_by_key(|x| x.0).cloned() else { return vec![] };
    let len = best.1.chars().count();
    let max = if len >= 7 { 2 } else if len >= 5 { 1 } else { 0 };
    if best.0 == 0 || best.0 > max || w.chars().next() != best.1.chars().next() { return vec![]; }
    // another name within one more edit: not clear enough
    if near.iter().any(|x| stem(&x.1) != stem(&best.1) && x.0 <= best.0 + 1) { return vec![]; }
    let hits: Vec<Ln> = near.iter().filter(|x| x.1 == best.1).filter_map(|x| x.2.clone()).collect();
    if near.iter().any(|x| x.1 == best.1 && x.2.is_none()) { vec![] } else { hits }
}
