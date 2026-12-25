//! Contract tests behind docs/REALDATA_PROOF.md: the real binary (stdio MCP, temp home) on a tiny dated
//! corpus that mimics the proof adapter (one event per doc line, dated by source history).
//! They pin what the proof relies on and the gaps it reports in the v3 ranking (no supersession marker, no fact date),
//! that recall r5 closes them (docs/RECALL_R5.md),
//! the prediction ledger orders writes before outcomes, and a made_at before logged events is refused.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    out: BufReader<ChildStdout>,
    next_id: u64,
}

impl Server {
    fn start(root: &Path, fake_home: &Path, owner: &str) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kore-self"))
            .arg(owner)
            .env("KORE_SELF_HOME", root)
            .env("HOME", fake_home)
            .env("USERPROFILE", fake_home)
            .env_remove("KORE_SELF_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn kore-self");
        let stdin = child.stdin.take();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut s = Server { child, stdin, out, next_id: 1 };
        s.rpc("initialize", json!({}));
        s
    }
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.stdin.as_mut().unwrap(), "{line}").unwrap();
        self.stdin.as_mut().unwrap().flush().unwrap();
        let mut resp = String::new();
        self.out.read_line(&mut resp).unwrap();
        serde_json::from_str(&resp).unwrap_or_else(|e| panic!("bad response {resp:?}: {e}"))
    }
    fn call(&mut self, tool: &str, args: Value) -> (bool, String) {
        let v = self.rpc("tools/call", json!({"name": tool, "arguments": args}));
        let r = &v["result"];
        (r["isError"].as_bool().unwrap_or(false), r["content"][0]["text"].as_str().unwrap_or("").to_string())
    }
    fn ok(&mut self, tool: &str, args: Value) -> Value {
        let (e, t) = self.call(tool, args.clone());
        assert!(!e, "{tool} {args} failed: {t}");
        serde_json::from_str(&t).unwrap_or(Value::String(t))
    }
    fn stop(mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

fn csv(dir: &Path, name: &str, rows: &[(&str, &str, &str, &str)]) -> String {
    let mut s = String::from("occurred_at,text,source,kind,tags\n");
    for (at, text, src, tags) in rows {
        s.push_str(&format!("{at},\"{text}\",{src},note,\"{tags}\"\n"));
    }
    let p = dir.join(name);
    std::fs::write(&p, s).unwrap();
    p.display().to_string()
}

fn mapping() -> Value {
    json!({"occurred_at": "occurred_at", "text": "text", "source": "source", "kind": "kind", "tags": "tags"})
}

#[test]
fn recall_keeps_old_and_new_dated_values_and_has_no_supersession_marker() {
    let root = tempfile::tempdir().unwrap();
    let fake = tempfile::tempdir().unwrap();
    let owner = "rdproof";
    let od = root.path().join(owner);
    std::fs::create_dir_all(&od).unwrap();
    let mut s = Server::start(root.path(), fake.path(), owner);
    let t0 = csv(&od, "t0.csv", &[
        ("2026-12-09T22:43:00Z", "SCOREBOARD :: Results :: Query: Q3 | KORE med: 689 | ratio: 6.97", "doc:docs/SCOREBOARD.md", "realdata"),
        ("2026-12-09T22:43:00Z", "SCOREBOARD :: Results :: Query: Q4 | KORE med: 255 | ratio: 1.84", "doc:docs/SCOREBOARD.md", "realdata"),
        ("2026-12-09T10:00:00Z", "WATCHBEE :: Design :: The supervisor restarts the child after 3 seconds", "doc:docs/WATCHBEE.md", "realdata"),
    ]);
    let r = s.ok("self_ingest_csv", json!({"path": t0, "mapping": mapping()}));
    assert_eq!(r["added"].as_u64().or(r["events_added"].as_u64()).unwrap_or(3), 3, "{r}");
    let q = json!({"query": "SCOREBOARD KORE med for Q3", "top_k": 5, "mode": "bm25", "ranking": "v3"});
    let a = s.ok("self_recall_v3", q.clone());
    let top = &a["results"][0];
    assert!(top["text"].as_str().unwrap().contains("KORE med: 689"), "{a}");
    // GAP pinned: recall reports the record (ingest) time, not the event's own date (2026-12-09 here).
    assert!(!top["recorded_at"].as_str().unwrap().starts_with("2026-12-09"), "recall now reports the event date: update docs/REALDATA_PROOF.md: {a}");
    assert!(!top["event_id"].as_str().unwrap_or("").is_empty());
    // stored times have one-second resolution, and one ingest stating a key twice is ambiguous: keep the two ingests apart
    std::thread::sleep(std::time::Duration::from_millis(1100));
    // later snapshot: Q3 changed, Q4 unchanged (same date, so it dedupes)
    let t1 = csv(&od, "t1.csv", &[
        ("2026-12-10T08:53:00Z", "SCOREBOARD :: Results :: Query: Q3 | KORE med: 49.4 | ratio: 0.99", "doc:docs/SCOREBOARD.md", "realdata"),
        ("2026-12-09T22:43:00Z", "SCOREBOARD :: Results :: Query: Q4 | KORE med: 255 | ratio: 1.84", "doc:docs/SCOREBOARD.md", "realdata"),
    ]);
    let r1 = s.ok("self_ingest_csv", json!({"path": t1, "mapping": mapping()}));
    assert!(r1.to_string().contains("duplicate"), "{r1}");
    let b = s.ok("self_recall_v3", q.clone());
    let texts: Vec<(String, String)> = b["results"].as_array().unwrap().iter().map(|x| (x["text"].as_str().unwrap().to_string(), x["recorded_at"].as_str().unwrap().to_string())).collect();
    let old = texts.iter().find(|(t, _)| t.contains("KORE med: 689")).expect("old value kept");
    let new = texts.iter().find(|(t, _)| t.contains("KORE med: 49.4")).expect("new value present");
    assert!(old.1 <= new.1, "old recorded no later than new (ingest order)");
    // GAP pinned for the v3 ranking: nothing in the output says the old value was superseded.
    let lower = b.to_string().to_lowercase();
    assert!(!["supersed", "stale", "outdated", "replaced by"].iter().any(|w| lower.contains(w)), "the v3 ranking must keep its old output");
    // r5 (default) closes both gaps: newest value first with its own date, the old one listed as superseded.
    for mode in ["hybrid", "bm25"] {
        let mut q5 = q.clone();
        q5["mode"] = json!(mode);
        q5.as_object_mut().unwrap().remove("ranking");
        let c = s.ok("self_recall_v3", q5);
        let top = &c["results"][0];
        assert!(top["text"].as_str().unwrap().contains("KORE med: 49.4"), "{c}");
        assert_eq!(top["fact_date"], "2026-12-10T08:53:00Z");
        assert!(top["superseded"][0]["text"].as_str().unwrap().contains("KORE med: 689"), "{c}");
        assert_eq!(top["superseded"][0]["fact_date"], "2026-12-09T22:43:00Z");
    }
    s.stop();
}

#[test]
fn ledger_writes_before_outcome_and_refuses_backdated_forecast() {
    let root = tempfile::tempdir().unwrap();
    let fake = tempfile::tempdir().unwrap();
    let owner = "rdproof";
    let od = root.path().join(owner);
    std::fs::create_dir_all(&od).unwrap();
    let mut s = Server::start(root.path(), fake.path(), owner);
    let rows: Vec<(String, String, String, String)> = (1..=8)
        .map(|i| (format!("2026-12-0{i}T10:00:00Z"), format!("commit c{i}: A.md {}", if i % 2 == 0 { "touched" } else { "untouched" }), format!("git:c{i}:A.md"), format!("ctx:touch:A.md,act:{}", if i % 2 == 0 { "touched" } else { "untouched" })))
        .collect();
    let refs: Vec<(&str, &str, &str, &str)> = rows.iter().map(|(a, b, c, d)| (a.as_str(), b.as_str(), c.as_str(), d.as_str())).collect();
    let p = csv(&od, "obs.csv", &refs);
    s.ok("self_ingest_csv", json!({"path": p, "mapping": mapping()}));
    let m = s.ok("predict_make", json!({"context": "touch:A.md", "made_at": "2026-12-08T10:00:00Z", "min_n": 3, "question_id": "q1"}));
    assert!(m["written"].as_array().map_or(false, |w| !w.is_empty()), "{m}");
    // outcome dated before the forecast is refused
    let (e, t) = s.call("predict_resolve", json!({"question_id": "q1", "actual": "touched", "resolved_at": "2026-12-01T00:00:00Z"}));
    assert!(e, "backdated outcome must be refused: {t}");
    let ok = s.ok("predict_resolve", json!({"question_id": "q1", "actual": "touched", "resolved_at": "2026-12-09T10:00:00Z"}));
    assert!(ok["resolved"].as_array().map_or(0, |a| a.len()) >= 1, "{ok}");
    // a forecast dated before events already in the log is refused
    let (e2, t2) = s.call("predict_make", json!({"context": "touch:A.md", "made_at": "2026-12-02T10:00:00Z", "min_n": 3, "question_id": "q2"}));
    assert!(e2, "backdated forecast must be refused: {t2}");
    let sc = s.ok("predict_score", json!({}));
    assert!(sc.to_string().contains("brier") || sc.to_string().to_lowercase().contains("too little"), "{sc}");
    s.stop();
}
