//! Exit tests pre-registered in docs/ARU_WRITER.md (temp home and temp dirs only).

use super::*;
use crate::aru_writer::{self, Obs};

fn body(r: &Value) -> Value {
    let t = r["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(t).unwrap_or_else(|_| json!({"error": t}))
}

fn aru(o: &str, a: Value) -> Value {
    body(&log_tools::handle("self_aru_write", &a, o).unwrap())
}

fn set_ctl(o: &str, text: &str) {
    let dir = safety::owner_dir(o);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("controller.txt"), text).unwrap();
}

fn ev(o: &str, text: &str, at: &str, tags: Vec<String>) -> String {
    let r = body(&log_tools::handle("self_event_add", &json!({"text": text, "kind": "statement", "tags": tags, "occurred_at": at}), o).unwrap());
    r["event_id"].as_str().or_else(|| r["event_ids"][0].as_str()).unwrap_or_else(|| panic!("{r}")).to_string()
}

fn event_count(o: &str) -> usize {
    crate::vpr::open_verified(o).unwrap().events.len()
}

#[test]
fn aru_writer_exit_tests() {
    safety::test_support::init();
    let o = "aru-writer-exit";
    let gen = tempfile::tempdir().unwrap();
    let out = gen.path().join("kore-self").join("tests").join("generated");
    let outs = out.display().to_string();

    // planted contradiction: A = 10, then evidence, then A = 12 citing it; B is stable (no case)
    let a10 = ev(o, "fact: A = 10", "2026-12-01T00:00:00Z", vec![]);
    ev(o, "fact: B = 3", "2026-12-01T00:00:00Z", vec![]);
    let evd = ev(o, "re-measured A with the bench: 12", "2026-12-02T00:00:00Z", vec![]);
    let a12 = ev(o, "fact: A = 12", "2026-12-03T00:00:00Z", vec![format!("evidence:{evd}")]);

    // (v) kill switch: missing controller and aru_writer = off refuse
    let r = aru(o, json!({"out_dir": outs}));
    assert!(r["error"].as_str().unwrap_or("").contains("refused"), "{r}");
    set_ctl(o, "aru_writer = off\n");
    let r = aru(o, json!({"out_dir": outs, "dry_run": true}));
    assert!(r["error"].as_str().unwrap_or("").contains("aru_writer is off"), "{r}");
    assert!(!out.exists());
    set_ctl(o, "aru_writer = on\n");

    // (iv) dry run lists the case and writes no file and no event
    let n0 = event_count(o);
    let r = aru(o, json!({"out_dir": outs, "dry_run": true}));
    assert_eq!(r["written"], false, "{r}");
    assert_eq!(r["new_cases"].as_array().unwrap().len(), 1, "{r}");
    assert!(!out.exists() && event_count(o) == n0, "dry run wrote something");

    // (iii) allow-list and name refusals
    for bad in [json!({"out_dir": gen.path().join("elsewhere").display().to_string()}),
                json!({"out_dir": outs, "file": "main.rs"}),
                json!({"out_dir": outs, "file": "regress_cases.kore"}),
                json!({"out_dir": outs, "file": "../x_aru.kore"}),
                json!({"out_dir": format!("{outs}/../../tests/generated")})] {
        let r = aru(o, bad.clone());
        assert!(r["error"].as_str().unwrap_or("").starts_with("refused"), "{bad} -> {r}");
    }
    assert!(!out.exists());

    // (i) one _aru case; harness fails on the old behaviour, passes on the fixed resolver
    let r = aru(o, json!({"out_dir": outs}));
    assert_eq!(r["written"], true, "{r}");
    let cases = r["new_cases"].as_array().unwrap();
    assert_eq!(cases.len(), 1, "{r}");
    assert_eq!((cases[0]["key"].as_str(), cases[0]["old"].as_str(), cases[0]["expected"].as_str()), (Some("A"), Some("10"), Some("12")));
    let cites: Vec<&str> = cases[0]["cites"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    for id in [&a10, &evd, &a12] {
        assert!(cites.contains(&id.as_str()), "{cites:?}");
    }
    let rec = crate::vpr::open_verified(o).unwrap().events.get(r["event_id"].as_str().unwrap()).cloned().unwrap();
    assert!(rec.text.contains(r["sha256"].as_str().unwrap()) && rec.tags.contains(&format!("cites:{a12}")), "{rec:?}");
    let old_fixture = |obs: &[Obs]| obs.first().map(|o| o.value.clone());
    assert!(crate::aru_regress_harness::run_dir(&out, &old_fixture).is_err(), "old behaviour must fail");
    assert_eq!(crate::aru_regress_harness::run_dir(&out, &aru_writer::resolve), Ok((1, 1)));

    // (ii) second run: no duplicate, file unchanged, no new event
    let bytes = std::fs::read(out.join(aru_writer::DEFAULT_FILE)).unwrap();
    let n1 = event_count(o);
    let r = aru(o, json!({"out_dir": outs}));
    assert_eq!((r["written"].as_bool(), r["new_cases"].as_array().map(|a| a.len())), (Some(false), Some(0)), "{r}");
    assert_eq!(std::fs::read(out.join(aru_writer::DEFAULT_FILE)).unwrap(), bytes);
    assert_eq!(event_count(o), n1);
    assert_eq!(aru_writer::read_table(&out.join(aru_writer::DEFAULT_FILE)).unwrap().len(), 1);

    // (vi) every produced file name ends with _aru (and a non-aru file fails the harness)
    for e in std::fs::read_dir(&out).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        assert!(n.rsplit_once('.').unwrap().0.ends_with("_aru"), "{n}");
    }
    std::fs::write(out.join("stray.rs"), "fn main() {}").unwrap();
    assert!(crate::aru_regress_harness::run_dir(&out, &aru_writer::resolve).is_err());

    // default dir is the owner's aru_out
    let r = aru(o, json!({"dry_run": true}));
    assert!(r["path"].as_str().unwrap().contains("aru_out"), "{r}");
}
