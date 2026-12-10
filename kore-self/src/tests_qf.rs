//! QF: full results in json mode and no per-query table copies (docs/live_design.md).
use super::*;
use kore_core::{Column, DataBlock};

fn big_block(n: usize) -> DataBlock {
    let ids: Vec<Option<i64>> = (0..n as i64).map(Some).collect();
    let vs: Vec<Option<f64>> = (0..n).map(|i| if i % 97 == 0 { None } else { Some(i as f64 * 0.123456789) }).collect();
    let ss: Vec<Option<String>> = (0..n).map(|i| Some(format!("row-{i}"))).collect();
    DataBlock::new(vec![Column::int64("id", ids), Column::float64("v", vs), Column::str_col("s", ss)]).unwrap()
}

fn text_of(r: &Value) -> String {
    r["content"][0]["text"].as_str().unwrap_or("").to_string()
}

/// QF-c timing: ms per self_query with one 500k-row session table.
/// Run: cargo test --release --bin kore-self qf_bench -- --ignored --nocapture
#[test]
#[ignore]
fn qf_bench_self_query_500k() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("qf-bench");
    kore.dml_tables.insert("big".into(), big_block(500_000));
    let sqls = [
        "SELECT COUNT(*) AS n FROM big",
        "SELECT id, s FROM big WHERE id < 5",
        "SELECT COUNT(*) AS n, SUM(id) AS t FROM big WHERE id >= 250000",
    ];
    // warm up (and, after the change, build the cached context once)
    for q in &sqls { let _ = handle_tool("self_query", &json!({"sql": q}), &mut kore); }
    let reps = 20;
    for q in &sqls {
        let t = std::time::Instant::now();
        let mut out = String::new();
        for _ in 0..reps { out = text_of(&handle_tool("self_query", &json!({"sql": q}), &mut kore)); }
        let ms = t.elapsed().as_secs_f64() * 1000.0 / reps as f64;
        let h = { use std::hash::{Hash, Hasher}; let mut s = std::collections::hash_map::DefaultHasher::new(); out.hash(&mut s); s.finish() };
        println!("QF-BENCH {ms:.3} ms/query  answer_hash {h:016x}  sql: {q}");
        println!("QF-ANSWER {}", out.replace('\n', " / "));
    }
}

/// QF-c, same process: the old handler body (`old_self_query`) and the new
/// tool call, interleaved round by round so machine load hits both alike.
#[test]
#[ignore]
fn qf_bench_interleaved_500k() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("qf-bench-il");
    kore.dml_tables.insert("big".into(), big_block(500_000));
    let sqls = [
        "SELECT COUNT(*) AS n FROM big",
        "SELECT id, s FROM big WHERE id < 5",
        "SELECT COUNT(*) AS n, SUM(id) AS t FROM big WHERE id >= 250000",
    ];
    for q in &sqls { let _ = handle_tool("self_query", &json!({"sql": q}), &mut kore); let _ = old_self_query(&kore, q); }
    let t = std::time::Instant::now();
    let mut c = kore.dml_tables["big"].clone();
    let clone_ms = t.elapsed().as_secs_f64() * 1000.0;
    c.num_rows = 0; drop(c);
    println!("QF-IL clone of the 500k-row table alone: {clone_ms:.3} ms");
    let reps = 15;
    for q in &sqls {
        let (mut old_t, mut new_t) = (0.0f64, 0.0f64);
        for _ in 0..reps {
            let t = std::time::Instant::now();
            let a = old_self_query(&kore, q);
            old_t += t.elapsed().as_secs_f64();
            let t = std::time::Instant::now();
            let b = text_of(&handle_tool("self_query", &json!({"sql": q}), &mut kore));
            new_t += t.elapsed().as_secs_f64();
            assert_eq!(a, b, "{q}");
        }
        println!("QF-IL old {:.3} ms/query  new {:.3} ms/query  sql: {q}", old_t * 1000.0 / reps as f64, new_t * 1000.0 / reps as f64);
    }
}

fn typed_block() -> DataBlock {
    DataBlock::new(vec![
        Column::int64("i", vec![Some(1), None, Some(-7), Some(i64::MAX)]),
        Column::float64("f", vec![Some(0.1 + 0.2), Some(2.0), None, Some(1.0 / 3.0)]),
        Column::bool_col("b", vec![Some(true), None, Some(false), Some(true)]),
        Column::str_col("s", vec![Some("a".into()), Some("é \"q\"".into()), None, Some("".into())]),
    ]).unwrap()
}

fn old_self_query(kore: &KoreSelf, sql: &str) -> String {
    // the pre-QF handler, verbatim: fresh context, every session table cloned
    let mut ctx = kore_sql::executor::KqlContext::new();
    ctx.register("memories", kore_query::memories_to_block(&kore.memories));
    for (name, block) in &kore.dml_tables { ctx.register(name, block.clone()); }
    match ctx.query(sql) {
        Ok(block) => kore_query::block_to_display(&block),
        Err(e) => format!("Query error: {e}"),
    }
}

#[test]
fn qf_a_default_text_output_unchanged() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("qf-a-text");
    kore.ingest("a memory about tests", "conversation", 0.7);
    kore.dml_tables.insert("t".into(), typed_block());
    kore.dml_tables.insert("big".into(), big_block(300));
    for q in ["SELECT * FROM t", "SELECT * FROM big", "SELECT kind, importance FROM memories", "SELECT COUNT(*) AS n FROM big", "SELECT nope FROM missing"] {
        let want = old_self_query(&kore, q);
        let a = text_of(&handle_tool("self_query", &json!({"sql": q}), &mut kore));
        let b = text_of(&handle_tool("self_query", &json!({"sql": q, "format": "text", "limit": 1}), &mut kore));
        assert_eq!(a, want, "{q}");
        assert_eq!(b, want, "{q}");
    }
    let r = handle_tool("self_query", &json!({"sql": "SELECT * FROM t", "format": "xml"}), &mut kore);
    assert_eq!(r["isError"], true);
}

#[test]
fn qf_a_json_is_typed_and_pages() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("qf-a-json");
    kore.dml_tables.insert("t".into(), typed_block());
    let j: Value = serde_json::from_str(&text_of(&handle_tool("self_query", &json!({"sql": "SELECT i, f, b, s FROM t", "format": "json"}), &mut kore))).unwrap();
    assert_eq!(j["total_rows"], 4);
    assert_eq!(j["returned"], 4);
    let types: Vec<&str> = j["columns"].as_array().unwrap().iter().map(|c| c["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["int", "float", "bool", "text"]);
    let rows = j["rows"].as_array().unwrap();
    assert!(rows[0][0].is_i64() && rows[0][0] == 1);
    assert!(rows[1][0].is_null());
    assert_eq!(rows[3][0].as_i64(), Some(i64::MAX));
    assert_eq!(rows[0][1].as_f64(), Some(0.1 + 0.2)); // 0.30000000000000004, not 0.3000
    assert_eq!(rows[3][1].as_f64(), Some(1.0 / 3.0));
    assert!(rows[1][1].is_f64() && rows[1][1] == 2.0);
    assert!(rows[2][1].is_null());
    assert_eq!(rows[0][2], true);
    assert!(rows[1][2].is_null());
    assert_eq!(rows[1][3], "é \"q\"");
    assert!(rows[2][3].is_null());
    // paging
    let p: Value = serde_json::from_str(&text_of(&handle_tool("self_query", &json!({"sql": "SELECT i FROM t", "format": "json", "offset": 1, "limit": 2}), &mut kore))).unwrap();
    assert_eq!((p["total_rows"].as_u64(), p["offset"].as_u64(), p["returned"].as_u64()), (Some(4), Some(1), Some(2)));
    assert_eq!(p["rows"], json!([[null], [-7]]));
    let e: Value = serde_json::from_str(&text_of(&handle_tool("self_query", &json!({"sql": "SELECT i FROM t", "format": "json", "offset": 10}), &mut kore))).unwrap();
    assert_eq!((e["offset"].as_u64(), e["returned"].as_u64()), (Some(4), Some(0)));
    assert_eq!(handle_tool("self_query", &json!({"sql": "SELECT i FROM t", "format": "json", "limit": -1}), &mut kore)["isError"], true);
}

#[test]
fn qf_b_5000_rows_complete_in_json_self_query() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("qf-b-query");
    kore.dml_tables.insert("big".into(), big_block(5000));
    let raw = text_of(&handle_tool("self_query", &json!({"sql": "SELECT * FROM big", "format": "json"}), &mut kore));
    let j: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!((j["total_rows"].as_u64(), j["returned"].as_u64()), (Some(5000), Some(5000)));
    let rows = j["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 5000);
    let ids: std::collections::BTreeSet<i64> = rows.iter().map(|r| r[0].as_i64().unwrap()).collect();
    assert_eq!(ids, (0..5000).collect());
    for r in rows {
        let i = r[0].as_i64().unwrap() as usize;
        if i % 97 == 0 { assert!(r[1].is_null()); } else { assert!(r[1].is_f64()); }
        assert_eq!(r[2].as_str().unwrap(), format!("row-{i}"));
    }
    // floats checked on the raw text: serde_json's default parser is not exact
    // on read, but the written form must be the shortest exact round-trip
    let mut seen = 0;
    let body = raw.split("\"rows\":[[").nth(1).unwrap().split("]],\"total_rows\"").next().unwrap();
    for cell in body.split("],[") {
        let parts: Vec<&str> = cell.split(',').collect();
        let (i, f) = (parts[0].parse::<usize>().unwrap(), parts[1]);
        if i % 97 == 0 { assert_eq!(f, "null"); } else { assert_eq!(f.parse::<f64>().unwrap(), i as f64 * 0.123456789, "row {i}: {f}"); }
        seen += 1;
    }
    assert_eq!(seen, 5000);
    // the default text output still stops at 100 rows, as before
    assert!(text_of(&handle_tool("self_query", &json!({"sql": "SELECT * FROM big"}), &mut kore)).ends_with("... (5000 rows total)"));
}

#[test]
fn qf_b_5000_rows_complete_in_json_self_sql() {
    safety::test_support::init();
    let o = "qf-b-sql";
    let mut log = crate::log_tools::open(o).unwrap();
    let evs: Vec<crate::versioned::NewEvent> = (0..5000).map(|i| crate::versioned::NewEvent {
        source: "user".into(), occurred_at: "2024-01-01T00:00:00Z".into(), kind: "note".into(),
        text: format!("qf event {i}"), tags: vec![], redacted: false,
    }).collect();
    log.append_events(&evs).unwrap();
    drop(log);
    let call = |a: Value| crate::log_tools::handle("self_sql", &a, o).unwrap()["content"][0]["text"].as_str().unwrap().to_string();
    let j: Value = serde_json::from_str(&call(json!({"sql": "SELECT text FROM events", "format": "json"}))).unwrap();
    assert_eq!((j["total_rows"].as_u64(), j["returned"].as_u64()), (Some(5000), Some(5000)));
    let texts: std::collections::BTreeSet<String> = j["rows"].as_array().unwrap().iter().map(|r| r[0].as_str().unwrap().to_string()).collect();
    assert_eq!(texts, (0..5000).map(|i| format!("qf event {i}")).collect());
    assert!(j["version"].as_u64().is_some());
    // default text output is untouched (cut at 200 rows) and equals format:"text"
    let t = call(json!({"sql": "SELECT text FROM events"}));
    assert!(t.contains("output cut at 200 of 5000 rows"), "{}", &t[t.len().saturating_sub(200)..]);
    assert_eq!(t, call(json!({"sql": "SELECT text FROM events", "format": "text"})));
    let p: Value = serde_json::from_str(&call(json!({"sql": "SELECT text FROM events", "format": "json", "offset": 4990, "limit": 50}))).unwrap();
    assert_eq!(p["returned"], 10);
}

#[test]
fn qf_c_cached_context_matches_and_follows_changes() {
    safety::test_support::init();
    let mut kore = KoreSelf::load_or_new("qf-c-cache");
    kore.ingest("first memory", "conversation", 0.5);
    kore.dml_tables.insert("t".into(), big_block(4));
    let q = "SELECT COUNT(*) AS n FROM t";
    let before = text_of(&handle_tool("self_query", &json!({"sql": q}), &mut kore));
    assert_eq!(before, old_self_query(&kore, q));
    assert!(kore.query_ctx.is_some(), "context is kept between queries");
    // a DML change drops the cache, and the next query sees it
    let r = handle_tool("self_dml", &json!({"sql": "INSERT INTO t VALUES (5, 0.5, 'z')"}), &mut kore);
    assert!(r.get("isError").is_none(), "{r}");
    assert!(kore.query_ctx.is_none());
    let after = text_of(&handle_tool("self_query", &json!({"sql": q}), &mut kore));
    assert_eq!(after, old_self_query(&kore, q));
    assert_ne!(after, before);
    // memories are rebuilt every query: a new memory shows without any DML
    let mq = "SELECT COUNT(*) AS n FROM memories";
    let m1 = text_of(&handle_tool("self_query", &json!({"sql": mq}), &mut kore));
    kore.ingest("second memory", "conversation", 0.5);
    let m2 = text_of(&handle_tool("self_query", &json!({"sql": mq}), &mut kore));
    assert_ne!(m1, m2);
    assert_eq!(m2, old_self_query(&kore, mq));
    // self_sql_explain uses the same context and gives the same row count
    let e = text_of(&handle_tool("self_sql_explain", &json!({"sql": "SELECT * FROM t"}), &mut kore));
    assert!(e.contains("RESULT: 5 rows"), "{e}");
}
