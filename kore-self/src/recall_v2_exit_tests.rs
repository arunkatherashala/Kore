//! Exit test pre-registered in docs/RECALL_V2.md (temp home only).

use super::*;

const LESSONS: [(&str, &str); 8] = [
    ("join", "KORE round 41 lesson: hash join on wide keys is still behind DuckDB by 1.8x; the probe side spills too early"),
    ("groupby", "KORE round 42 lesson: group-by with high cardinality keys trails DuckDB; partitioned aggregation tables help"),
    ("parquet", "KORE round 43 lesson: parquet scan decoding of dictionary pages is slow; decode lazily per row group"),
    ("sort", "KORE round 44 lesson: sort of string columns behind DuckDB; use radix prefix keys before comparison"),
    ("window", "KORE round 45 lesson: window functions with partition by are behind; reuse the sorted partition buffer"),
    ("compression", "KORE round 46 lesson: compression ratio of zstd segments beat DuckDB on text but write throughput fell"),
    ("filter", "KORE round 47 lesson: filter pushdown into the scan skipped zone maps; predicate evaluation now vectorised"),
    ("startup", "KORE round 48 lesson: cold startup of the engine takes too long; index runs cut open time"),
];

const QUERIES: [&str; 8] = [
    "KORE round lesson DuckDB still behind on hash join",
    "lesson group-by high cardinality aggregation",
    "parquet scan dictionary decoding lesson",
    "string sort behind DuckDB radix",
    "window function partition lesson",
    "zstd compression write throughput",
    "filter pushdown zone maps predicate",
    "engine cold startup open time",
];

const PROSE: [&str; 32] = [
    "Talked about the KORE roadmap and why the engine matters for the owner",
    "Morning walk, thought about how DuckDB became popular so quickly",
    "Notes on reading a paper about query optimisers and join ordering in general",
    "The owner prefers short replies and tiny outputs during long rounds",
    "Planning a weekend trip; nothing about the engine",
    "Wrote down ideas for the next round of the brain project",
    "A long conversation about learning, memory and what to keep",
    "KORE format files are the only storage allowed for runtime data",
    "Reflection: still behind on documentation for the guide",
    "Discussed a book about databases and how sorting algorithms evolved",
    "Coffee with a friend, talked about music and travel",
    "Thinking about window seats on trains and why they are nicer",
    "The owner said compression of photos on the phone is annoying",
    "Weekly review: many rounds this week, energy was good",
    "Idea: a dashboard for the brain status page",
    "Filtered email inbox, unsubscribed from many lists",
    "Read about startup culture and long working hours",
    "General prose about parquet floors in the new apartment",
    "Talked about group dinners and how to plan them",
    "Lesson from cooking: taste early and often",
    "The garden needs watering every morning in summer",
    "Watched a film about a chess round between two masters",
    "Notes about the meaning of good engineering habits",
    "The owner likes concise summaries with exact numbers",
    "Thoughts on how to keep backups safe and tested",
    "A conversation about the history of the hash function idea",
    "Reminder to renew the library card",
    "Prose about opening the window on a cold morning",
    "Mused about the scan of old family photos",
    "Talked about running a race and keeping a steady pace",
    "Discussed whether to learn a new language this year",
    "A note that rounds of feedback help writing improve",
];

fn top_ids(r: &Value) -> Vec<String> {
    let v: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
    v["results"].as_array().cloned().unwrap_or_default().iter().map(|h| h["text"].as_str().unwrap_or("").to_string()).collect()
}

#[test]
fn recall_v2_exit_test() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("recall-v2-exit");
    // prose first (older), lessons interleaved after
    for (i, p) in PROSE.iter().enumerate() {
        let _ = handle_tool("self_ingest", &json!({"content": p, "kind": "conversation", "importance": 0.9}), &mut kore);
        if i % 4 == 3 {
            let (_, l) = LESSONS[i / 4];
            let _ = handle_tool("self_ingest", &json!({"content": l, "kind": "benchmark", "importance": 0.7}), &mut kore);
        }
    }
    let (mut v2_hits, mut old_hits) = (0, 0);
    for (i, q) in QUERIES.iter().enumerate() {
        let want = LESSONS[i].1;
        let v2 = handle_tool("self_recall_v2", &json!({"query": q, "top_k": 3}), &mut kore);
        if top_ids(&v2).iter().any(|t| t == want) {
            v2_hits += 1;
        }
        let old = handle_tool("self_recall", &json!({"query": q, "top_k": 3}), &mut kore);
        if old.to_string().contains(&want[..40]) {
            old_hits += 1;
        }
    }
    // the kind filter keeps only the lessons
    let k = handle_tool("self_recall_v2", &json!({"query": "KORE round lesson DuckDB still behind", "kind": "benchmark", "top_k": 10}), &mut kore);
    assert!(top_ids(&k).iter().all(|t| LESSONS.iter().any(|(_, l)| l == t)), "{k}");
    eprintln!("RECALL_V2_EXIT v2_hits={v2_hits}/8 old_recall_hits={old_hits}/8");
    assert!(v2_hits >= 7, "recall_v2 top-3 hits {v2_hits}/8 (old self_recall {old_hits}/8)");
}

fn body(r: &Value) -> String {
    r["content"][0]["text"].as_str().unwrap_or("").to_string()
}
fn is_err(r: &Value) -> bool {
    r["isError"].as_bool() == Some(true)
}

#[test]
fn round_ledger_ordering_and_brier() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("round-ledger-test");
    // outcome without prior prediction is refused
    let r = handle_tool("self_round_outcome", &json!({"round": 1, "target": "duckdb", "outcome": "x", "won": true}), &mut kore);
    assert!(is_err(&r) && body(&r).contains("no prediction"), "{r}");
    let cases = [(1, 0.9, true), (2, 0.2, false), (3, 0.6, false)];
    for (round, c, _) in cases {
        let r = handle_tool("self_round_predict", &json!({"round": round, "target": "duckdb", "prediction": "join gap closes", "confidence": c}), &mut kore);
        assert!(!is_err(&r), "{r}");
    }
    // duplicate prediction refused
    let r = handle_tool("self_round_predict", &json!({"round": 1, "target": "duckdb", "prediction": "again", "confidence": 0.5}), &mut kore);
    assert!(is_err(&r), "{r}");
    let pending = handle_tool("self_round_score", &json!({}), &mut kore);
    assert!(body(&pending).contains("\"pending\":3"), "{pending}");
    for (round, _, won) in cases {
        let r = handle_tool("self_round_outcome", &json!({"round": round, "target": "duckdb", "outcome": "measured", "won": won}), &mut kore);
        assert!(!is_err(&r), "{r}");
    }
    // prediction for an already-resolved round/target is refused; second outcome too
    let r = handle_tool("self_round_predict", &json!({"round": 2, "target": "duckdb", "prediction": "late", "confidence": 0.1}), &mut kore);
    assert!(is_err(&r) && body(&r).contains("already resolved"), "{r}");
    let r = handle_tool("self_round_outcome", &json!({"round": 2, "target": "duckdb", "outcome": "again", "won": true}), &mut kore);
    assert!(is_err(&r), "{r}");
    let s: Value = serde_json::from_str(&body(&handle_tool("self_round_score", &json!({}), &mut kore))).unwrap();
    assert_eq!(s["resolved"], 3);
    assert_eq!(s["pending"], 0);
    assert!((s["hit_rate"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-12, "{s}");
    assert!((s["brier"].as_f64().unwrap() - 0.41 / 3.0).abs() < 1e-12, "{s}");
}
