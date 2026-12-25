//! Exit test pre-registered in docs/RECALL_V3.md (temp home only).

use super::*;
use crate::recall_v3::{self as r3, Parts, Weights};

// (item form, morph form, synonym without a shared stem)
const SUBJ: [(&str, &str, &str); 40] = [
    ("backup", "backups", "archive"), ("invoice", "invoices", "bill"), ("garden", "gardening", "yard"),
    ("car", "cars", "automobile"), ("doctor", "doctors", "physician"), ("meeting", "meetings", "gathering"),
    ("budget", "budgeting", "finances"), ("server", "servers", "host"), ("database", "databases", "datastore"),
    ("report", "reporting", "summary"), ("laptop", "laptops", "notebook"), ("password", "passwords", "passphrase"),
    ("photo", "photos", "picture"), ("ticket", "tickets", "booking"), ("train", "trains", "railway"),
    ("flight", "flights", "airplane"), ("salary", "salaries", "wages"), ("exercise", "exercising", "workout"),
    ("medicine", "medicines", "pills"), ("bicycle", "bicycles", "bike"), ("email", "emails", "message"),
    ("cache", "caching", "buffer"), ("query", "queries", "lookup"), ("index", "indexes", "catalog"),
    ("dashboard", "dashboards", "panel"), ("phone", "phones", "mobile"), ("rent", "renting", "lease"),
    ("grocery", "groceries", "provisions"), ("library", "libraries", "bookstore"), ("bug", "bugs", "defect"),
    ("test", "testing", "verification"), ("deploy", "deployment", "release"), ("network", "networking", "connectivity"),
    ("storage", "storing", "disk"), ("payment", "payments", "transfer"), ("compiler", "compilers", "translator"),
    ("schedule", "scheduling", "timetable"), ("holiday", "holidays", "vacation"), ("recipe", "recipes", "dish"),
    ("insurance", "insured", "coverage"),
];

// (item form, morph form, Telugu-English mix, synonym)
const ACT: [(&str, &str, &str, &str); 15] = [
    ("faster", "fast", "fast ga cheyyi", "quicker"),
    ("fixed", "fixing", "fix cheyyali", "repaired"),
    ("cleaned", "cleaning", "clean cheyyi", "tidied"),
    ("cancelled", "cancel", "cancel chesesa", "called off"),
    ("renewed", "renewal", "renew cheyyali", "extended"),
    ("checked", "checking", "check chesava", "inspected"),
    ("planned", "planning", "plan veyyi", "organized"),
    ("bought", "buying", "konnanu", "purchased"),
    ("moved", "moving", "move chesanu", "relocated"),
    ("updated", "updating", "update cheyyi", "refreshed"),
    ("broken", "breaking", "break ayyindi", "damaged"),
    ("shared", "sharing", "share chesanu", "distributed"),
    ("deleted", "deleting", "delete cheyyi", "removed"),
    ("installed", "installing", "install chesanu", "set up"),
    ("cheaper", "cheap", "cheap ga", "inexpensive"),
];

const FILLER: [&str; 12] = [
    "before lunch", "with the team", "on sunday evening", "after a long day", "during the weekly review",
    "while travelling", "early in the morning", "late at night", "as discussed yesterday", "for next month",
    "after the call", "on a quiet afternoon",
];
const TSUF: [&str; 4] = ["lo", "ki", "ni", "ku"];
const CATS: [&str; 4] = ["typo", "morph", "telugu", "synonym"];

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn typo_word(w: &str, r: &mut Rng) -> String {
    let mut c: Vec<char> = w.chars().collect();
    if c.len() <= 3 {
        let i = r.below(c.len());
        c.insert(i, c[i]);
    } else {
        let i = 1 + r.below(c.len() - 2);
        match r.below(3) {
            0 => {
                c.remove(i);
            }
            1 => c.swap(i, i + 1),
            _ => c.insert(i, c[i]),
        }
    }
    c.into_iter().collect()
}

fn typo_phrase(p: &str, r: &mut Rng) -> String {
    p.split(' ').map(|w| typo_word(w, r)).collect::<Vec<_>>().join(" ")
}

/// 320 items (subject, action) and 160 queries (text, gold item, category).
pub(super) fn benchmark() -> (Vec<String>, Vec<(String, usize, &'static str)>) {
    let mut r = Rng(20261217);
    let mut combos: Vec<(usize, usize)> = (0..SUBJ.len()).flat_map(|s| (0..ACT.len()).map(move |a| (s, a))).collect();
    for i in (1..combos.len()).rev() {
        let j = r.below(i + 1);
        combos.swap(i, j);
    }
    combos.truncate(320);
    let items: Vec<String> = combos
        .iter()
        .enumerate()
        .map(|(i, &(s, a))| match i % 3 {
            0 => format!("Notes about the {}: {} {}", SUBJ[s].0, ACT[a].0, FILLER[i % FILLER.len()]),
            1 => format!("The {} got {} {}", SUBJ[s].0, ACT[a].0, FILLER[i % FILLER.len()]),
            _ => format!("Reminder: {} {} {}", SUBJ[s].0, ACT[a].0, FILLER[i % FILLER.len()]),
        })
        .collect();
    let mut queries = vec![];
    for q in 0..160 {
        let gold = q * 2;
        let (s, a) = combos[gold];
        let cat = CATS[(q / 2) % 4]; // each category: 20 train (even q) + 20 test (odd q)
        let text = match cat {
            "typo" => format!("the {} {}", typo_word(SUBJ[s].0, &mut r), typo_phrase(ACT[a].0, &mut r)),
            "morph" => format!("{} {}", SUBJ[s].1, ACT[a].1),
            "telugu" => format!("{}{} {}", SUBJ[s].0, TSUF[q % TSUF.len()], ACT[a].2),
            _ => format!("{} {}", SUBJ[s].2, ACT[a].3),
        };
        queries.push((text, gold, cat));
    }
    (items, queries)
}

pub(super) fn recall_at3(ranked: &[Vec<usize>], golds: &[usize], sel: &[usize]) -> f64 {
    sel.iter().filter(|&&q| ranked[q].iter().take(3).any(|&g| g == golds[q])).count() as f64 / sel.len().max(1) as f64
}

fn hits(ranked: &[Vec<usize>], golds: &[usize], sel: &[usize]) -> Vec<f64> {
    sel.iter().map(|&q| if ranked[q].iter().take(3).any(|&g| g == golds[q]) { 1.0 } else { 0.0 }).collect()
}

fn ci(h: &[f64], seed: u64) -> (f64, f64, f64) {
    let n = h.len();
    let mean = h.iter().sum::<f64>() / n as f64;
    let mut r = Rng(seed);
    let mut m: Vec<f64> = (0..2000).map(|_| (0..n).map(|_| h[r.below(n)]).sum::<f64>() / n as f64).collect();
    m.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (mean, m[49], m[1949])
}

fn paired_ci(a: &[f64], b: &[f64], seed: u64) -> (f64, f64, f64) {
    let d: Vec<f64> = a.iter().zip(b).map(|(x, y)| x - y).collect();
    ci(&d, seed)
}

#[test]
fn recall_v3_exit_test() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("recall-v3-exit");
    let owner = kore.owner.clone();
    let (items, queries) = benchmark();
    for it in &items {
        let _ = handle_tool("self_ingest", &json!({"content": it, "kind": "conversation"}), &mut kore);
    }
    let docs = crate::recall_v2::load_docs(&owner).unwrap();
    let by_text: std::collections::HashMap<&str, usize> = docs.iter().enumerate().map(|(i, d)| (d.text.as_str(), i)).collect();
    let item_doc: Vec<usize> = items.iter().map(|t| by_text[t.as_str()]).collect();
    assert_eq!(docs.len(), 320, "all items in the log");

    // incremental store: self_ingest already wrote every E1 vector
    let (st1, added1) = r3::sync(&owner, "e1", r3::E1_MODEL, &docs, &r3::e1_embed).unwrap();
    assert_eq!(added1, 0, "E1 vectors written on ingest");
    let sp1 = r3::space_for(&docs, &st1);
    let lm = r3::tinylm();
    let sp2 = match &lm {
        Ok(lm) => {
            let (st2, added2) = r3::sync(&owner, "e2", &lm.tag, &docs, &|s: &str| lm.embed(s)).unwrap();
            assert_eq!(added2, 320);
            let (_, again) = r3::sync(&owner, "e2", &lm.tag, &docs, &|s: &str| lm.embed(s)).unwrap();
            assert_eq!(again, 0, "E2 store is incremental");
            Some(r3::space_for(&docs, &st2))
        }
        Err(e) => {
            println!("[recall_v3] {e}");
            None
        }
    };

    // score parts per query
    let golds: Vec<usize> = queries.iter().map(|q| item_doc[q.1]).collect();
    let parts: Vec<Vec<Parts>> = queries
        .iter()
        .map(|(q, _, _)| {
            let mut p = r3::base_parts(&docs, q, 7.0);
            for (x, c) in p.iter_mut().zip(r3::cosines(&sp1, &r3::e1_embed(q))) {
                x.e1 = c;
            }
            if let (Some(sp2), Ok(lm)) = (&sp2, &lm) {
                for (x, c) in p.iter_mut().zip(r3::cosines(sp2, &lm.embed(q))) {
                    x.e2 = c;
                }
            }
            p
        })
        .collect();
    let rank_w = |w: &Weights| -> Vec<Vec<usize>> {
        parts.iter().map(|p| r3::top_k(&docs, &p.iter().map(|x| x.score(w)).collect::<Vec<_>>(), 3)).collect()
    };
    let train: Vec<usize> = (0..queries.len()).filter(|i| i % 2 == 0).collect();
    let test: Vec<usize> = (0..queries.len()).filter(|i| i % 2 == 1).collect();

    // v2 baseline: recall_v2::rank with default params
    let v2: Vec<Vec<usize>> = queries
        .iter()
        .map(|(q, _, _)| {
            let ix: std::collections::HashMap<&str, usize> = docs.iter().enumerate().map(|(i, d)| (d.event_id.as_str(), i)).collect();
            crate::recall_v2::rank(&docs, q, &crate::recall_v2::Params { top_k: 3, ..Default::default() }).iter().map(|h| ix[h.doc.event_id.as_str()]).collect()
        })
        .collect();
    let e1 = rank_w(&Weights { bm25: 0.0, e1: 1.0, e2: 0.0, rec: 0.0, imp: 0.0 });
    let e2 = rank_w(&Weights { bm25: 0.0, e1: 0.0, e2: 1.0, rec: 0.0, imp: 0.0 });

    // grid search on train only
    let tune = |use_e2: bool| -> Weights {
        let g_b = [0.0, 0.25, 0.5, 1.0];
        let g_1 = [0.0, 0.5, 1.0, 2.0];
        let g_2: &[f64] = if use_e2 { &[0.0, 0.5, 1.0, 2.0] } else { &[0.0] };
        let (g_r, g_i) = ([0.0, 0.1, 0.3], [0.0, 0.2]);
        let mut best: Option<(f64, f64, Weights)> = None;
        for &b in &g_b { for &x1 in &g_1 { for &x2 in g_2 { for &rc in &g_r { for &im in &g_i {
            let w = Weights { bm25: b, e1: x1, e2: x2, rec: rc, imp: im };
            if b + x1 + x2 == 0.0 { continue; }
            let r = recall_at3(&rank_w(&w), &golds, &train);
            let tot = b + x1 + x2 + rc + im;
            if best.map_or(true, |(br, bt, _)| r > br || (r == br && tot < bt)) {
                best = Some((r, tot, w));
            }
        }}}}}
        best.unwrap().2
    };
    let w_h = tune(sp2.is_some());
    let w_h1 = tune(false);
    let hy = rank_w(&w_h);
    let hy1 = rank_w(&w_h1);

    let (hv2, he1, he2, hhy, hhy1) = (hits(&v2, &golds, &test), hits(&e1, &golds, &test), hits(&e2, &golds, &test), hits(&hy, &golds, &test), hits(&hy1, &golds, &test));
    let c_v2 = ci(&hv2, 1);
    let c_e1 = ci(&he1, 2);
    let c_e2 = ci(&he2, 3);
    let c_hy = ci(&hhy, 4);
    let c_hy1 = ci(&hhy1, 5);
    let d = paired_ci(&hhy, &hv2, 6);
    let d_e2 = paired_ci(&hhy, &hhy1, 7);
    let f = |c: (f64, f64, f64)| format!("{:.3} [{:.3}, {:.3}]", c.0, c.1, c.2);
    println!("[recall_v3] test n={} recall@3: v2 {} | E1 {} | E2 {} | hybrid {} | hybrid-noE2 {}", test.len(), f(c_v2), f(c_e1), if sp2.is_some() { f(c_e2) } else { "skipped".into() }, f(c_hy), f(c_hy1));
    println!("[recall_v3] paired hybrid-v2 {} | hybrid-(hybrid noE2) {}", f(d), f(d_e2));
    println!("[recall_v3] weights hybrid {:?} | noE2 {:?} | train r@3 {:.3}", w_h, w_h1, recall_at3(&hy, &golds, &train));
    for cat in CATS {
        let sel: Vec<usize> = test.iter().copied().filter(|&q| queries[q].2 == cat).collect();
        println!("[recall_v3] {cat:8} n={} v2 {:.3} E1 {:.3} E2 {:.3} hybrid {:.3}", sel.len(), recall_at3(&v2, &golds, &sel), recall_at3(&e1, &golds, &sel), recall_at3(&e2, &golds, &sel), recall_at3(&hy, &golds, &sel));
    }

    // tool surface
    for mode in ["hybrid", "bm25", "e1", "e2"] {
        let r = handle_tool("self_recall_v3", &json!({"query": queries[1].0, "top_k": 3, "mode": mode}), &mut kore);
        let s = r.to_string();
        if mode == "e2" && sp2.is_none() {
            assert!(s.contains("E2 skipped"), "{s}");
        } else {
            assert!(s.contains("\\\"results\\\""), "{mode}: {s}");
        }
    }
    let bad = handle_tool("self_recall_v3", &json!({"query": "x", "mode": "nope"}), &mut kore).to_string();
    assert!(bad.contains("must be one of"), "{bad}");

    // win rule (pre-registered): CI-separated
    assert!(c_hy.1 > c_v2.2, "win rule failed: hybrid {} vs v2 {}", f(c_hy), f(c_v2));
}

/// Latency (docs/RECALL_V3.md step 7): run by hand with `--ignored --nocapture`.
#[test]
#[ignore]
fn recall_v3_latency_50k() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join("e1");
    let rows: Vec<(String, Vec<f32>)> = (0..50_000).map(|i| (format!("ev{i:06}"), r3::e1_embed(&format!("memory note {i} about topic {}", i % 977)))).collect();
    let t0 = std::time::Instant::now();
    r3::append_segment(&d, &rows, r3::E1_MODEL).unwrap();
    let w = t0.elapsed();
    let t1 = std::time::Instant::now();
    let st = r3::read_store(&d, r3::E1_MODEL).unwrap();
    let l = t1.elapsed();
    assert_eq!(st.ids.len(), 50_000);
    let q = r3::e1_embed("memory note about topic 42");
    let t2 = std::time::Instant::now();
    let reps = 20;
    for _ in 0..reps {
        let _ = r3::brute_top_k(&st, &q, 10);
    }
    let s = t2.elapsed() / reps;
    println!("[recall_v3] 50k x 256: write {:?}, load {:?}, brute top-10 {:?} per query", w, l, s);
}
