//! Coverage round 4 (docs/COVERAGE_R4.md): refusal analysis and before/after measurements.

use crate::reasoner::{raw_tokens, Ln, Reasoner, Refuse, World};
use crate::reasoner_exit_tests as ex;
use crate::taskm::{self, data, Guard};
use std::collections::{BTreeMap, BTreeSet};

/// The round-2 guard chosen on dev (docs/TASK_MODELS_R2.md).
const G2: Guard = Guard { e_min: 0.5, m_oov: 0.8, rel: 0.7 };

/// Class of a question word from its gold link: what kind of knowledge links it.
fn word_class(s: &data::Schema, w: &str, l: &Ln) -> &'static str {
    match l {
        Ln::Kw(_) => "keyword",
        Ln::Ignore => "filler",
        Ln::Table(_) | Ln::Val(..) => "exact",
        Ln::Col(_, c) => {
            let syn = s.syn.iter().find(|x| x.0 == c).map(|x| x.1).unwrap_or(&[]);
            if w == c || w == s.key_word { "exact" }
            else if syn.contains(&w) { "synonym" }
            else if data::is_key_trap(w) { "key-synonym" }
            else if taskm::lev(w, c) <= syn.iter().map(|x| taskm::lev(w, x)).min().unwrap_or(99) { "typo" }
            else { "typo-of-synonym" }
        }
    }
}

/// Refusals of the current system per class of the words the rules cannot link (aggregates only for S7-S8).
#[test]
#[ignore]
fn coverage_refusal_analysis() {
    let r = Reasoner::new(ex::today());
    let pre = taskm::pre_r2();
    let mut m = taskm::train_r2(ex::today(), G2, &pre);
    for (name, ids) in [("dev S4-S6", vec![3usize, 4, 5]), ("frozen S7-S8", vec![6, 7])] {
        let (mut by_class, mut by_reason): (BTreeMap<String, usize>, BTreeMap<String, usize>) = Default::default();
        let mut n = 0;
        for si in ids {
            let l = taskm::load_schema(si);
            let world = World::new(&l.schemas, &l.blocks);
            for q in &l.qs {
                let Err(e) = m.answer(&r, &q.text, &world) else { continue };
                n += 1;
                let mut hard: BTreeSet<&str> = BTreeSet::new();
                for w in raw_tokens(&q.text) {
                    if let Some((_, g)) = q.links.iter().find(|x| x.0 == w) {
                        if r.link(&w, &world, &BTreeMap::new(), &mut Vec::new()).is_empty() || matches!(g, Ln::Kw(_)) {
                            let c = word_class(&data::SCHEMAS[si], &w, g);
                            if c != "exact" { hard.insert(c); }
                        }
                    }
                }
                *by_class.entry(hard.iter().cloned().collect::<Vec<_>>().join("+")).or_default() += 1;
                let msg = e.msg();
                let kind = match &e {
                    Refuse::Unknown(_) => "unknown word",
                    Refuse::Tie(..) => "tie",
                    _ if msg.contains("ambiguous") => "model margin",
                    _ if msg.contains("weak evidence") => "oov guard",
                    _ if msg.contains("ties between columns") => "column tie guard",
                    _ if msg.contains("p(correct)") => "calibrator",
                    _ if msg.contains("one-letter") => "weak fuzzy",
                    _ => "grammar",
                };
                *by_reason.entry(kind.to_string()).or_default() += 1;
                if si < 6 { println!("COVA {} | {} | {msg}", data::SCHEMAS[si].name, q.text); }
            }
        }
        println!("COV {name} refused={n}\nCOV  class {by_class:?}\nCOV  reason {by_reason:?}");
    }
}
