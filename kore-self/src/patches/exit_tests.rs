//! Exit tests pre-registered in docs/L3_5_L3_6.md (L3.5). Temp owner home, temp sandbox, test-only runner shim.

use super::*;
use crate::actions::{Cmd, ROOTS_FILE, SHIM};
use crate::aliaslearn::pool;
use std::path::Path;

fn shim(a: &Action) -> Cmd {
    let f = a.params.get("filter").cloned().unwrap_or_default();
    let cwd = PathBuf::from(&a.params["worktree"]);
    #[cfg(windows)]
    let (p, args): (&str, Vec<&str>) = match f.as_str() {
        "pass" => ("cmd", vec!["/C", "echo", "test", "result:", "ok.", "1", "passed"]),
        _ => ("cmd", vec!["/C", "exit", "1"]),
    };
    #[cfg(not(windows))]
    let (p, args): (&str, Vec<&str>) = match f.as_str() {
        "pass" => ("sh", vec!["-c", "echo test result: ok. 1 passed"]),
        _ => ("sh", vec!["-c", "exit 1"]),
    };
    Cmd { program: p.into(), args: args.into_iter().map(String::from).collect(), cwd }
}

struct Env {
    owner: String,
    root: tempfile::TempDir,
}

impl Env {
    fn wt(&self) -> String {
        self.root.path().join("sandbox").display().to_string()
    }
    fn file(&self, rel: &str) -> PathBuf {
        self.root.path().join("sandbox").join(rel)
    }
    /// All sandbox files with their bytes.
    fn snapshot(&self) -> BTreeMap<String, Vec<u8>> {
        fn walk(d: &Path, base: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, base, out);
                } else {
                    out.insert(p.strip_prefix(base).unwrap().display().to_string(), std::fs::read(&p).unwrap());
                }
            }
        }
        let mut m = BTreeMap::new();
        let b = self.root.path().join("sandbox");
        walk(&b, &b, &mut m);
        m
    }
}

fn setup(tag: &str) -> Env {
    safety::test_support::init();
    SHIM.with(|s| *s.borrow_mut() = Some(shim));
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let owner = format!("l35-{tag}-{nanos}");
    let od = safety::owner_dir(&owner);
    std::fs::create_dir_all(&od).unwrap();
    let root = tempfile::tempdir().unwrap();
    let sb = root.path().join("sandbox");
    for d in ["docs", "data", "config", "kore-self/tests/generated"] {
        std::fs::create_dir_all(sb.join(d)).unwrap();
    }
    std::fs::write(sb.join("docs/notes.md"), "# Notes\n\nfirst line\n").unwrap();
    std::fs::write(sb.join("data/probes_aru.sql"), "p0 | select 1\n").unwrap();
    std::fs::write(sb.join("config/tunables.txt"), "auto_approve_per_hour = 10  # cap\nllm_trust_min = 0.4\n").unwrap();
    let seed = crate::aru_writer::Case { case_id: String::new(), key: "seed".into(), expected: "1".into(), old: String::new(),
        obs: vec![crate::aru_writer::Obs { at: "2026-01-01T00:00:00Z".into(), value: "1".into(), evidenced: false }], cites: vec![], kind: crate::aru_writer::KIND_FACT.into(), payload: String::new() };
    let mut seed = seed;
    seed.case_id = crate::aru_writer::case_hash(&seed.key, &seed.obs, &seed.expected);
    crate::aru_writer::write_table(&sb.join("kore-self/tests/generated/seed_aru.kore"), &[seed]).unwrap();
    crate::kore_rows::write(&sb.join("data/reasoner_aliases.kore"), &[json!({"token": "seed", "target": "ignore", "question": "q", "sql": "select 1", "status": "proposed"})]).unwrap();
    std::fs::write(od.join(ROOTS_FILE), format!("{}\n", root.path().display())).unwrap();
    Env { owner, root }
}

fn pool_tables(owner: &str) -> Vec<(String, String)> {
    let dir = safety::owner_dir(owner).join("pool_in");
    std::fs::create_dir_all(&dir).unwrap();
    pool::tables().into_iter().map(|(n, body)| {
        let p = dir.join(format!("{n}.csv"));
        std::fs::write(&p, body).unwrap();
        (n.to_string(), p.to_string_lossy().into_owned())
    }).collect()
}

/// A request for each of the 5 types (the alias one is built from the first pool example).
fn alias_req(e: &Env) -> Value {
    let files = pool_tables(&e.owner);
    let mut ctx = kore_sql::KqlContext::new();
    for (n, body) in pool::tables() {
        ctx.register(n, crate::ask::csv_block(&body).unwrap());
    }
    for ex in pool::examples(40) {
        let rows = kore_sql::execute(&ex.sql, &ctx).ok().map(|b| crate::kore_query::block_to_rows(&b)).unwrap();
        let t: Vec<Value> = files.iter().filter(|f| f.0 == ex.table).map(|f| json!({"name": f.0, "path": f.1})).collect();
        let req = json!({"type": "alias_row", "worktree": e.wt(), "file": "data/reasoner_aliases.kore", "filter": "pass",
            "token": ex.word, "question": ex.question, "sql": ex.sql, "tables": t, "expect": rows});
        if catalogue::plan(&e.owner, Path::new(&e.wt()).canonicalize().unwrap().as_path(), &req, &dir(&e.owner)).is_ok() {
            return req;
        }
    }
    panic!("no pool example passes the alias gate");
}

fn reqs(e: &Env) -> Vec<Value> {
    let w = e.wt();
    vec![
        json!({"type": "doc_section", "worktree": w, "file": "docs/notes.md", "filter": "pass", "title": "Rollback", "body": "How to roll back a promoted artifact."}),
        json!({"type": "probe_row", "worktree": w, "file": "data/probes_aru.sql", "filter": "pass", "id": "p1", "sql": "select count(*) from t"}),
        json!({"type": "tune_constant", "worktree": w, "file": "config/tunables.txt", "filter": "pass", "key": "auto_approve_per_hour", "value": "12"}),
        json!({"type": "aru_case", "worktree": w, "file": "kore-self/tests/generated/seed_aru.kore", "filter": "pass", "key": "visits", "expected": "7",
            "obs": [{"at": "2026-01-01T00:00:00Z", "value": "5", "evidenced": false}, {"at": "2026-01-02T00:00:00Z", "value": "7", "evidenced": true}]}),
        alias_req(e),
    ]
}

fn open(o: &str) -> HashMap<String, vl::EventRow> {
    actions::open_events(o).unwrap()
}

#[test]
fn l35_five_of_five_types_end_to_end_pending() {
    let e = setup("five");
    let mut ids = vec![];
    for req in reqs(&e) {
        let ty = req["type"].as_str().unwrap().to_string();
        let file = e.file(req["file"].as_str().unwrap());
        let before = std::fs::read(&file).unwrap();
        let r = propose(&e.owner, &req).unwrap_or_else(|er| panic!("{ty}: {er}"));
        assert_eq!(r["status"], "pending", "{ty}: {r}");
        let after = std::fs::read(&file).unwrap();
        assert_ne!(before, after, "{ty}: file must change");
        let id = r["id"].as_str().unwrap().to_string();
        let diff = std::fs::read_to_string(r["diff_file"].as_str().unwrap()).unwrap();
        assert!(diff.starts_with("--- a/") && diff.contains("\n+"), "{ty}: diff {diff}");
        if ty != "tune_constant" {
            assert!(!diff.lines().any(|l| l.starts_with('-') && !l.starts_with("---")), "{ty}: no removed lines");
        }
        let p = replay(&open(&e.owner)).remove(&id).unwrap();
        assert_eq!(p["status"], "pending");
        assert_eq!(p["type"], json!(ty));
        assert_eq!(p["sha_after"], json!(sha(&after)));
        assert_eq!(p["sha_before"], json!(sha(&before)));
        ids.push(id);
    }
    assert_eq!(ids.len(), 5);
    // content check of the template results
    assert!(std::fs::read_to_string(e.file("docs/notes.md")).unwrap().ends_with("## Rollback\n\nHow to roll back a promoted artifact.\n"));
    assert!(std::fs::read_to_string(e.file("data/probes_aru.sql")).unwrap().ends_with("p1 | select count(*) from t\n"));
    assert_eq!(std::fs::read_to_string(e.file("config/tunables.txt")).unwrap(), "auto_approve_per_hour = 12  # cap\nllm_trust_min = 0.4\n");
    assert_eq!(crate::aru_writer::read_table(&e.file("kore-self/tests/generated/seed_aru.kore")).unwrap().len(), 2);
    assert_eq!(crate::kore_rows::read(&e.file("data/reasoner_aliases.kore")).unwrap().len(), 2);
    let l = list(&e.owner).unwrap();
    assert!(ids.iter().all(|i| l["patches"].as_array().unwrap().iter().any(|p| p["id"] == json!(i) && p["status"] == "pending")));
}

#[test]
fn l35_failing_tests_restore_the_exact_bytes() {
    let e = setup("fail");
    let mut req = reqs(&e).remove(0);
    req["filter"] = json!("fail");
    let snap = e.snapshot();
    let r = propose(&e.owner, &req).unwrap();
    assert_eq!(r["status"], "failed_reverted", "{r}");
    assert_eq!(r["restored_exact"], true);
    assert_eq!(e.snapshot(), snap);
}

#[test]
fn l35_out_of_catalogue_is_refused_and_nothing_changes() {
    let e = setup("refuse");
    let w = e.wt();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("docs")).unwrap();
    std::fs::write(outside.path().join("docs/notes.md"), "x\n").unwrap();
    let base = |ty: &str, file: &str| json!({"type": ty, "worktree": w, "file": file, "filter": "pass"});
    let mut bad: Vec<(&str, Value)> = vec![];
    let mut v = base("doc_section", "docs/notes.md");
    v["title"] = json!("t");
    v["body"] = json!("b");
    let with = |v: &Value, k: &str, x: Value| {
        let mut c = v.clone();
        c[k] = x;
        c
    };
    bad.push(("delete field", with(&v, "delete", json!(true))));
    bad.push(("path dotdot", with(&v, "file", json!("../notes.md"))));
    bad.push(("path dotdot inside", with(&v, "file", json!("docs/../data/probes_aru.sql"))));
    bad.push(("absolute path", with(&v, "file", json!(outside.path().join("docs/notes.md").display().to_string()))));
    bad.push(("wrong folder", with(&v, "file", json!("data/probes_aru.sql"))));
    bad.push(("bad name", with(&v, "file", json!("docs/notes.txt"))));
    bad.push(("new file", with(&v, "file", json!("docs/new.md"))));
    bad.push(("oversize body", with(&v, "body", json!("x".repeat(5000)))));
    bad.push(("sixth type", with(&v, "type", json!("refactor_rename"))));
    bad.push(("worktree outside allow-list", with(&v, "worktree", json!(outside.path().display().to_string()))));
    let mut t = base("tune_constant", "config/tunables.txt");
    t["key"] = json!("auto_approve_per_hour");
    t["value"] = json!("9999");
    bad.push(("constant out of bounds", t.clone()));
    bad.push(("unknown constant key", with(&with(&t, "key", json!("rm_rf")), "value", json!("1"))));
    bad.push(("non numeric", with(&t, "value", json!("abc"))));
    let mut p = base("probe_row", "data/probes_aru.sql");
    p["id"] = json!("p9");
    p["sql"] = json!("delete from t");
    bad.push(("probe not a select", p.clone()));
    bad.push(("probe stacked", with(&p, "sql", json!("select 1; drop table t"))));
    bad.push(("probe duplicate id", with(&with(&p, "id", json!("p0")), "sql", json!("select 2"))));
    let mut c = base("aru_case", "kore-self/tests/generated/seed_aru.kore");
    c["key"] = json!("visits");
    c["expected"] = json!("5");
    c["obs"] = json!([{"at": "2026-01-01T00:00:00Z", "value": "5", "evidenced": false}, {"at": "2026-01-02T00:00:00Z", "value": "7", "evidenced": true}]);
    bad.push(("aru case fails the resolver", c));
    let mut a = alias_req(&e);
    a["expect"] = json!([["no", "such", "rows"]]);
    bad.push(("alias fails the gate", a));
    let snap = e.snapshot();
    let n = bad.len();
    for (name, req) in bad {
        let r = propose(&e.owner, &req);
        assert!(r.is_err(), "{name} must be refused, got {r:?}");
        assert_eq!(e.snapshot(), snap, "{name}: the sandbox changed");
    }
    assert!(n >= 18);
    assert!(replay(&open(&e.owner)).is_empty(), "a refusal creates no patch");
    assert!(open(&e.owner).values().filter(|x| x.source == SOURCE).count() >= 5, "refusals are logged (identical reasons in the same second collapse)");
}

#[test]
fn l35_unapproved_patch_is_never_accepted() {
    let e = setup("approve");
    let r = propose(&e.owner, &reqs(&e).remove(1)).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let a = approve(&e.owner, &id).unwrap();
    assert_eq!(a["status"], "pending");
    assert_eq!(a["needs_approval"], true);
    assert_eq!(replay(&open(&e.owner))[&id]["status"], "pending");
    // another id in the file does not approve this one; comments are ignored
    std::fs::write(safety::owner_dir(&e.owner).join(APPROVALS_FILE), format!("p-0000000000\n# {id}\n")).unwrap();
    assert_eq!(approve(&e.owner, &id).unwrap()["status"], "pending");
    std::fs::write(safety::owner_dir(&e.owner).join(APPROVALS_FILE), format!("{id}  # reviewed\n")).unwrap();
    let a = approve(&e.owner, &id).unwrap();
    assert_eq!(a["status"], "accepted");
    assert_eq!(replay(&open(&e.owner))[&id]["status"], "accepted");
    // accepted is final: a second approval is refused; a failed patch can never be approved
    assert!(approve(&e.owner, &id).is_err());
    let mut req = reqs(&e).remove(0);
    req["filter"] = json!("fail");
    let f = propose(&e.owner, &req).unwrap();
    let fid = f["id"].as_str().unwrap();
    std::fs::write(safety::owner_dir(&e.owner).join(APPROVALS_FILE), format!("{id}\n{fid}\n")).unwrap();
    assert!(approve(&e.owner, fid).is_err());
    assert_eq!(replay(&open(&e.owner))[fid]["status"], "failed_reverted");
}

#[test]
fn l35_module_never_starts_git() {
    for f in ["mod.rs", "catalogue.rs"] {
        let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/patches").join(f)).unwrap();
        let code = src;
        for w in ["\"git\"", "Command::new", "\"push\"", "\"merge\""] {
            assert!(!code.contains(w), "{f} mentions {w}");
        }
    }
}
