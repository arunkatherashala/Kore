//! Tests of recall r5 (docs/RECALL_R5.md) through the tool surface, in temp homes.
use crate::recall_r5::{self as r5, Rec};
use crate::recall_v2::Doc;
use crate::{handle_tool, safety, KoreSelf};
use serde_json::{json, Value};

fn rec(id: &str, at: &str, rec_at: &str, tags: &[&str], text: &str) -> Rec {
    Rec { doc: Doc { event_id: id.into(), kind: "note".into(), tags: tags.iter().map(|s| s.to_string()).collect(), recorded_at: rec_at.into(), text: text.into() }, occurred_at: at.into(), source: "doc:S.md".into() }
}

fn body(r: &Value) -> Value {
    let t = r["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{r}"));
    serde_json::from_str(t).unwrap_or_else(|_| panic!("{t}"))
}

#[test]
fn chains_follow_fact_date_and_leave_ambiguous_and_free_text_alone() {
    let (b1, b2) = ("2026-12-24T01:00:00Z", "2026-12-24T02:00:00Z");
    let recs = vec![
        rec("new", "2026-12-10T00:00:00Z", b1, &[], "S :: R :: Query: Q3 | ms: 49"),
        // an older state stored later must not win
        rec("old", "2026-12-09T00:00:00Z", b2, &[], "S :: R :: Query: Q3 | ms: 689"),
        rec("other row", "2026-12-11T00:00:00Z", b2, &[], "S :: R :: Query: Q30 | ms: 7"),
        rec("other section", "2026-12-11T00:00:00Z", b2, &[], "S :: R2 :: Query: Q3 | ms: 8"),
        rec("other columns", "2026-12-11T00:00:00Z", b2, &[], "S :: R :: Query: Q3 | MB: 8"),
        rec("dup a", "2026-12-09T00:00:00Z", b1, &[], "S :: R :: Engine: KORE | rows: 1"),
        rec("dup b", "2026-12-09T00:00:00Z", b1, &[], "S :: R :: Engine: KORE | rows: 2"),
        rec("dup c", "2026-12-10T00:00:00Z", b2, &[], "S :: R :: Engine: KORE | rows: 3"),
        rec("line old", "2026-12-09T00:00:00Z", b1, &[], "S :: R :: Load took KORE 12.5 s today"),
        rec("line new", "2026-12-10T00:00:00Z", b2, &[], "S :: R :: Load took KORE 9 s today"),
        rec("note a", "2026-12-09T00:00:00Z", b1, &[], "I have 3 plants at home"),
        rec("note b", "2026-12-10T00:00:00Z", b2, &[], "I have 4 plants at home"),
        rec("tag a", "2026-12-09T00:00:00Z", b1, &["fact_key:editor"], "my editor is vim"),
        rec("tag b", "2026-12-10T00:00:00Z", b2, &["fact_key:editor"], "I moved to helix"),
    ];
    let c = r5::chains(&recs);
    let cur: Vec<&str> = c.current.iter().map(|&i| recs[i].doc.event_id.as_str()).collect();
    assert_eq!(cur, ["new", "new", "other row", "other section", "other columns", "dup a", "dup b", "dup c", "line new", "line new", "note a", "note b", "tag b", "tag b"]);
    assert_eq!(c.history[&0], vec![1]);
}

#[test]
fn doc_snapshots_supersede_keep_history_and_old_ranking_is_unchanged() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("recall-r5-docs");
    let dir = safety::owner_dir(&kore.owner).join("docs_in");
    std::fs::create_dir_all(&dir).unwrap();
    let write = |q3: &str| std::fs::write(dir.join("BOARD.md"), format!("# Board\n## Results\n| Query | KORE med | DuckDB med |\n|---|---|---|\n| Q3 | {q3} | 98.8 |\n| Q4 | 255 | 138 |\n\nThe supervisor restarts the child after a crash\n")).unwrap();
    let mut ingest = |kore: &mut KoreSelf, at: &str| body(&handle_tool("self_ingest_folder", &json!({"path": dir.display().to_string(), "split": "doc_lines", "snapshot_date": at}), kore));
    write("689");
    assert_eq!(ingest(&mut kore, "2026-12-09")["added"], 3);
    assert_eq!(ingest(&mut kore, "2026-12-09T12:00:00Z")["added"], 0, "unchanged lines are not stored again");
    write("49.4");
    let r = ingest(&mut kore, "2026-12-10");
    assert_eq!((&r["added"], &r["duplicate"]), (&json!(1), &json!(2)), "{r}");

    let q = json!({"query": "In BOARD, under Results, what is the KORE med for Q3?", "top_k": 3});
    let a = body(&handle_tool("self_recall_v3", &q, &mut kore));
    let top = &a["results"][0];
    assert!(top["text"].as_str().unwrap().contains("KORE med: 49.4"), "{a}");
    assert_eq!(top["fact_date"], "2026-12-10T00:00:00Z");
    assert_eq!(top["fact_date_basis"], "snapshot");
    assert!(top["ingested_at"].as_str().unwrap() > "2026-12-20", "{a}");
    assert!(top["superseded"][0]["text"].as_str().unwrap().contains("KORE med: 689"), "{a}");
    assert_eq!(top["superseded"][0]["fact_date"], "2026-12-09T00:00:00Z");
    assert_eq!(a["results"].as_array().unwrap().iter().filter(|x| x["text"].as_str().unwrap().contains("Query: Q3")).count(), 1);

    // back to the first value: a new event, and the latest again
    write("689");
    assert_eq!(ingest(&mut kore, "2026-12-11")["added"], 1);
    let b = body(&handle_tool("self_recall_v3", &q, &mut kore));
    assert_eq!(b["results"][0]["fact_date"], "2026-12-11T00:00:00Z", "{b}");
    assert_eq!(b["results"][0]["superseded_count"], 2);
    assert_eq!(crate::recall_v2::load_docs(&kore.owner).unwrap().len(), 5, "append-only: every value is still stored");

    // old behaviour: every version is its own row, no new fields
    let mut o = q.clone();
    o["ranking"] = json!("v3");
    o["top_k"] = json!(10);
    let old = body(&handle_tool("self_recall_v3", &o, &mut kore));
    assert!(old.get("abstention").is_none() && old["results"][0].get("fact_date").is_none(), "{old}");
    assert_eq!(old["results"].as_array().unwrap().len(), 5);
    o["ranking"] = json!("nope");
    assert!(handle_tool("self_recall_v3", &o, &mut kore).to_string().contains("'ranking' must be"));
    let bad = handle_tool("self_ingest_folder", &json!({"path": dir.display().to_string(), "split": "doc_lines"}), &mut kore).to_string();
    assert!(bad.contains("snapshot_date"), "{bad}");
}

/// Exit test 6 of docs/RECALL_R5.md: the new default must not lose the meaning recall (typo, word form, Telugu, synonym)
/// that the v3 benchmark measures. Train split printed for the weight choice; the test split decides.
#[test]
fn recall_r5_keeps_meaning_recall() {
    use crate::recall_v3::{self as r3, Weights};
    use crate::recall_v3_exit_tests::{benchmark, recall_at3};
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("recall-r5-meaning");
    let owner = kore.owner.clone();
    let (items, queries) = benchmark();
    for it in &items {
        let _ = handle_tool("self_ingest", &json!({"content": it, "kind": "conversation"}), &mut kore);
    }
    let recs = r5::load(&owner).unwrap();
    let docs: Vec<Doc> = recs.iter().map(|r| r.doc.clone()).collect();
    assert_eq!(r5::chains(&recs).history.len(), 0, "free notes are never superseded");
    let golds: Vec<usize> = queries.iter().map(|q| docs.iter().position(|d| d.text == items[q.1]).unwrap()).collect();
    let mut e2_on = true;
    let feats: Vec<_> = queries
        .iter()
        .map(|(q, _, _)| {
            let mut w = r3::DEFAULT_W;
            let (p, _, _) = r3::all_parts(&docs, q, &mut w, "hybrid", &owner).unwrap();
            e2_on = w.e2 > 0.0;
            (p, r5::lexical(&recs, q).0)
        })
        .collect();
    let rank = |w: &r5::R5Weights| -> Vec<Vec<usize>> {
        feats.iter().map(|(p, l)| r3::top_k(&docs, &p.iter().zip(l).map(|(p, l)| r5::score(p, l, w)).collect::<Vec<_>>(), 3)).collect()
    };
    let split = |r: usize| (0..queries.len()).filter(|i| i % 2 == r).collect::<Vec<_>>();
    let (train, test) = (split(0), split(1));
    let old = rank(&r5::R5Weights { base: r3::DEFAULT_W, bm25: 0.0, cov: 0.0, key: 0.0 });
    println!("[recall_r5] E2 {e2_on}; train recall@3: old {:.3}", recall_at3(&old, &golds, &train));
    for e1 in [0.0, 0.5, 1.0, 2.0, 4.0, 8.0] {
        let d = r5::DEFAULT_W;
        let w = r5::R5Weights { base: Weights { e1, e2: e1 / 4.0, ..d.base }, ..d };
        println!("[recall_r5] train e1 {e1}: {:.3}", recall_at3(&rank(&w), &golds, &train));
    }
    let new = rank(&r5::DEFAULT_W);
    let (n, o) = (recall_at3(&new, &golds, &test), recall_at3(&old, &golds, &test));
    println!("[recall_r5] test recall@3: new {n:.3} old {o:.3} (n {})", test.len());
    assert!(n >= o - 0.02, "meaning recall lost: new {n:.3} vs old {o:.3}");
}
