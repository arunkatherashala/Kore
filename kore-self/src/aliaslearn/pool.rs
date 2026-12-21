//! L3.2 learning pool (docs/L3_2.md): examples that use the SAME unseen vocabulary as the frozen S7-S8 test, but
//! in three other schemas (other table names, other category values; the column names are shared on purpose,
//! because an alias maps a word to a column name). Deterministic: one fixed seed, nested prefixes (the first 20
//! examples are inside the first 50, which are inside the first 100). Generated before any learner code exists.

use crate::learners::Rng;

pub const SEED: u64 = 0x1a3_2000;

/// (word, kind, target). kind: m = measure column, g = group column, a = aggregate keyword, f = filler (ignored word(s)), k = key column
pub const VOCAB: [(&str, char, &str); 47] = [
    ("turnover", 'm', "revenue"), ("income", 'm', "revenue"), ("takings", 'm', "revenue"), ("earnings", 'm', "revenue"),
    ("span", 'm', "nights"), ("period", 'm', "nights"), ("lodging", 'm', "nights"),
    ("rate", 'm', "premium"), ("installment", 'm', "premium"), ("dues", 'm', "premium"),
    ("percent", 'm', "ratio"), ("share", 'm', "ratio"), ("proportion", 'm', "ratio"),
    ("unit", 'g', "room"), ("accommodation", 'g', "room"), ("source", 'g', "channel"), ("medium", 'g', "channel"),
    ("nation", 'g', "country"), ("origin", 'g', "country"), ("rank", 'g', "tier"), ("bracket", 'g', "tier"),
    ("protection", 'g', "cover"), ("scheme", 'g', "cover"), ("frequency", 'g', "payment"), ("schedule", 'g', "payment"), ("billing", 'g', "payment"),
    ("territory", 'g', "region"), ("district", 'g', "region"), ("hazard", 'g', "risk"), ("danger", 'g', "risk"),
    ("gross", 'a', "SUM"), ("cumulative", 'a', "SUM"), ("greatest", 'a', "MAX"), ("tiniest", 'a', "MIN"),
    ("pray tell", 'f', ""), ("quick question", 'f', ""), ("sliced", 'f', ""), ("segmented", 'f', ""),
    ("visitor", 'k', "guest_id"), ("customer", 'k', "client_id"),
    // extra draws of the common words (the same word may be drawn more than once)
    ("turnover", 'm', "revenue"), ("rate", 'm', "premium"), ("source", 'g', "channel"), ("gross", 'a', "SUM"), ("hazard", 'g', "risk"),
    ("territory", 'g', "region"), ("takings", 'm', "revenue"),
];

/// (table, csv). Columns are shared names; table names and category values differ from S7-S8.
pub fn tables() -> Vec<(&'static str, String)> {
    let mut a = String::from("booking_id,guest_id,room,channel,country,tier,revenue,nights\n");
    for i in 1..=90i64 {
        a.push_str(&format!("{i},{},{},{},{},{},{},{}\n", (i * 5) % 11 + 1, ["penthouse", "dorm", "loft"][(i % 3) as usize], ["phone", "walkin", "partner", "app"][((i / 2) % 4) as usize],
            ["peru", "norway", "india", "egypt"][((i / 3) % 4) as usize], ["bronze", "gold", "diamond"][((i / 4) % 3) as usize], (i * 29) % 400 + 20, (i * 7) % 14 + 1));
    }
    let mut b = String::from("pid,client_id,cover,payment,region,risk,premium,ratio\n");
    for i in 1..=90i64 {
        b.push_str(&format!("{i},{},{},{},{},{},{},{}\n", (i * 3) % 13 + 1, ["life", "boat", "pet"][(i % 3) as usize], ["weekly", "yearly", "quarterly"][((i / 2) % 3) as usize],
            ["alpine", "delta", "coastal", "inland"][((i / 3) % 4) as usize], ["minimal", "severe", "moderate"][((i / 5) % 3) as usize], (i * 17) % 300 + 30, 0.05 + ((i * 11) % 40) as f64 / 100.0));
    }
    let mut c = String::from("entry_id,revenue,premium,nights,ratio,room,cover,channel,payment,region,risk\n");
    for i in 1..=90i64 {
        c.push_str(&format!("{i},{},{},{},{},{},{},{},{},{},{}\n", (i * 23) % 350 + 10, (i * 19) % 280 + 25, (i * 5) % 12 + 1, 0.1 + ((i * 7) % 30) as f64 / 100.0,
            ["cabin", "tent", "villa"][(i % 3) as usize], ["fire", "theft", "flood"][((i / 2) % 3) as usize], ["kiosk", "desk", "web"][((i / 3) % 3) as usize],
            ["monthly", "single"][((i / 4) % 2) as usize], ["lake", "ridge", "plain"][((i / 5) % 3) as usize], ["calm", "stormy"][((i / 6) % 2) as usize]));
    }
    vec![("bookings", a), ("policy_book", b), ("ledger", c)]
}

pub struct Ex {
    pub question: String,
    pub sql: String,
    pub table: &'static str,
    pub word: &'static str,
}

const NUMS: [(&str, &[&str]); 3] = [("bookings", &["revenue", "nights"]), ("policy_book", &["premium", "ratio"]), ("ledger", &["revenue", "premium", "nights", "ratio"])];
const CATS: [(&str, &[&str]); 3] = [("bookings", &["room", "channel", "country", "tier"]), ("policy_book", &["cover", "payment", "region", "risk"]), ("ledger", &["room", "cover", "channel", "payment", "region", "risk"])];

fn has(t: &str, tab: &[(&str, &[&str])], col: &str) -> bool { tab.iter().any(|(n, cs)| *n == t && cs.contains(&col)) }

/// The first `n` examples of the fixed sequence (n <= 100).
pub fn examples(n: usize) -> Vec<Ex> {
    let mut r = Rng::new(SEED);
    let mut out = Vec::new();
    while out.len() < n {
        let (word, kind, target) = VOCAB[r.below(VOCAB.len())];
        // a schema that has the target column
        let cands: Vec<&'static str> = ["bookings", "policy_book", "ledger"].into_iter().filter(|t| match kind {
            'm' => has(t, &NUMS, target),
            'g' => has(t, &CATS, target),
            'k' => (*t == "bookings" && target == "guest_id") || (*t == "policy_book" && target == "client_id"),
            _ => true,
        }).collect();
        let t = cands[r.below(cands.len())];
        let nums = NUMS.iter().find(|x| x.0 == t).unwrap().1;
        let cats = CATS.iter().find(|x| x.0 == t).unwrap().1;
        let pick_num = |r: &mut Rng, not: &str| -> &'static str { let v: Vec<&&str> = nums.iter().filter(|c| **c != not).collect(); v[r.below(v.len())] };
        let pick_cat = |r: &mut Rng, not: &str| -> &'static str { let v: Vec<&&str> = cats.iter().filter(|c| **c != not).collect(); v[r.below(v.len())] };
        let (q, sql) = match kind {
            'm' => {
                let c = pick_cat(&mut r, "");
                let (f, fw) = [("SUM", "total"), ("AVG", "average")][r.below(2)];
                (format!("{fw} {word} by {c}"), format!("SELECT {c}, {f}({target}) FROM {t} GROUP BY {c}"))
            }
            'g' => {
                let m = pick_num(&mut r, "");
                (format!("total {m} by {word}"), format!("SELECT {target}, SUM({m}) FROM {t} GROUP BY {target}"))
            }
            'a' => {
                let (m, c) = (pick_num(&mut r, ""), pick_cat(&mut r, ""));
                (format!("{word} {m} by {c}"), format!("SELECT {c}, {target}({m}) FROM {t} GROUP BY {c}"))
            }
            'f' => {
                let (m, c) = (pick_num(&mut r, ""), pick_cat(&mut r, ""));
                match word {
                    "pray tell" | "quick question" => (format!("{word} total {m} by {c}"), format!("SELECT {c}, SUM({m}) FROM {t} GROUP BY {c}")),
                    _ => (format!("total {m} {word} by {c}"), format!("SELECT {c}, SUM({m}) FROM {t} GROUP BY {c}")),
                }
            }
            _ => (format!("how many distinct {word}s"), format!("SELECT COUNT(DISTINCT {target}) FROM {t}")),
        };
        out.push(Ex { question: q, sql, table: t, word });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dump() -> String {
        let mut s = String::from("n\ttable\tword\tquestion\tsql\n");
        for (i, e) in examples(100).iter().enumerate() { s.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", i + 1, e.table, e.word, e.question, e.sql)); }
        s
    }

    /// The pool is pinned by docs/data/l3_2_pool_100.tsv (set L32_DUMP=1 once to write it).
    #[test]
    fn pool_is_pinned_and_nested() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/data/l3_2_pool_100.tsv");
        if std::env::var("L32_DUMP").is_ok() { std::fs::write(&p, dump()).unwrap(); }
        assert_eq!(std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n"), dump());
        let (a, b) = (examples(20), examples(50));
        assert!(a.iter().zip(&b).all(|(x, y)| x.question == y.question));
    }
}
