//! Tests of the live checker through the real gate (controller, KILL, authorize, temp homes only).

use super::learn::{State, OWNER_SOURCE, SOURCE};
use super::report;
use super::run::{self, run_live_with, Hooks};
use crate::authorize;
use crate::safety;
use crate::versioned::{EventRow, RevisionRow};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn plenty(_: &Path) -> Option<u64> {
    Some(1_000_000)
}
fn nothing(_: &str) {}

fn hooks() -> Hooks<'static> {
    Hooks { disk: &plenty, after_parse: &nothing, pause_ms: Some(0) }
}

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// A fresh owner directory and a watched folder outside it; `extra` controller lines.
fn setup(owner: &str, extra: &str) -> (PathBuf, tempfile::TempDir) {
    safety::test_support::init();
    let dir = safety::owner_dir(owner);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("autonomy_policy.txt"), "[L2]\nlive_watch\n").unwrap();
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(dir.join("controller.txt"), format!("live_watch = on\nlive_folder = {}\nlive_max_polls = 1\nlive_poll_secs = 5\n{extra}", fwd(folder.path()))).unwrap();
    (dir, folder)
}

fn events(owner: &str) -> (Vec<EventRow>, Vec<RevisionRow>) {
    run::load(owner).unwrap()
}

fn live_events(owner: &str) -> Vec<EventRow> {
    events(owner).0.into_iter().filter(|e| e.source == SOURCE || e.source == OWNER_SOURCE).collect()
}

fn audited(owner: &str, tool: &str) -> bool {
    events(owner).0.iter().any(|e| e.source == authorize::SOURCE && e.tags.contains(&format!("tool:controller_{tool}")))
}

/// Deterministic CSV: id, t0 <= t1, amount + fee = total (integer cents), cat in {1,2,3}; `bad` rows break the sum.
fn csv(seed: u64, rows: usize, bad: &[usize]) -> String {
    let mut s = String::from("id,t0,t1,amount,fee,total,cat\n");
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    for r in 0..rows {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let a = 100 + (x >> 33) % 5000;
        let f = 50 + (x >> 40) % 300;
        let tot = if bad.contains(&r) { a + f + 777 } else { a + f };
        let t0 = 1_704_067_200 + (seed as i64) * 86_400 + (r as i64) * 60;
        let t1 = t0 + 300 + ((x >> 20) % 1200) as i64;
        s.push_str(&format!("{},{},{},{},{},{},{}\n", seed * 10_000 + r as u64, super::table::ts_text(t0), super::table::ts_text(t1),
            super::table::dec2_text(a as i64), super::table::dec2_text(f as i64), super::table::dec2_text(tot as i64), 1 + (x >> 50) % 3));
    }
    s
}

fn snapshot(folder: &Path) -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
    let mut v: Vec<_> = std::fs::read_dir(folder).unwrap().flatten().map(|e| (e.file_name().to_string_lossy().to_string(), std::fs::read(e.path()).unwrap_or_default(), e.metadata().unwrap().modified().unwrap())).collect();
    v.sort();
    v
}

fn walk(p: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                walk(&e.path(), out);
            } else {
                out.push(e.path());
            }
        }
    }
}

fn no_json(dir: &Path) {
    let mut files = vec![];
    walk(dir, &mut files);
    for f in &files {
        let n = f.to_string_lossy().to_lowercase();
        assert!(!n.ends_with(".json") && !n.ends_with(".jsonl"), "owner rule: {n}");
    }
    for t in [run::JOURNAL, run::HEALTH] {
        let p = dir.join(run::DIR).join(t);
        if p.exists() {
            let b = kore_store::KoreReader::read_file(&p).unwrap();
            assert!(b.columns.iter().all(|c| !c.name.ends_with(":json")), "{t}: a JSON text column");
        }
    }
}

#[test]
fn off_by_default_nothing_is_read_or_written() {
    let o = "live-off";
    let (dir, folder) = setup(o, "");
    std::fs::write(folder.path().join("a.csv"), csv(1, 50, &[])).unwrap();
    let before = snapshot(folder.path());
    for ctl in [String::new(), "max_steps_per_run = 40\n".to_string(), format!("live_watch = off\nlive_folder = {}\n", fwd(folder.path())), "live_watch = on\nlive_poll_secs = 1\n".to_string()] {
        if ctl.is_empty() {
            let _ = std::fs::remove_file(dir.join("controller.txt"));
        } else {
            std::fs::write(dir.join("controller.txt"), &ctl).unwrap();
        }
        let e = run_live_with(o, &fwd(folder.path()), &hooks()).unwrap_err();
        assert!(e.contains("did not start"), "{e}");
    }
    assert!(audited(o, "live_controller_closed") && audited(o, "live_watch_off"));
    assert!(live_events(o).is_empty());
    assert!(!dir.join(run::DIR).exists());
    assert_eq!(snapshot(folder.path()), before);
    // without the keys the controller parses as before (additive): the defaults of the other keys are unchanged
    let c = crate::being::controller::Controller::parse("max_steps_per_run = 40\n").unwrap();
    assert_eq!(c.max_steps_per_run, 40);
    // the authorize gate: not listed under [L2] is denied
    let (dir, folder) = setup("live-noauth", "");
    std::fs::write(dir.join("autonomy_policy.txt"), "[L2]\nworld_t_run\n").unwrap();
    let e = run_live_with("live-noauth", &fwd(folder.path()), &hooks()).unwrap_err();
    assert!(e.contains("not allowed"), "{e}");
    assert!(live_events("live-noauth").is_empty());
}

#[test]
fn the_folder_must_be_opted_in_and_cannot_escape() {
    let o = "live-folder";
    let (dir, folder) = setup(o, "");
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("x.csv"), csv(1, 30, &[])).unwrap();
    // another folder than the opted-in one
    assert!(run_live_with(o, &fwd(other.path()), &hooks()).unwrap_err().contains("not the live_folder"));
    // `..`, a missing folder, a file instead of a folder
    let dotdot = format!("{}/../{}", fwd(folder.path()), folder.path().file_name().unwrap().to_string_lossy());
    assert!(run_live_with(o, &dotdot, &hooks()).unwrap_err().contains(".."));
    assert!(run_live_with(o, &format!("{}/missing", fwd(folder.path())), &hooks()).is_err());
    std::fs::write(folder.path().join("f.csv"), "a\n1\n").unwrap();
    assert!(run_live_with(o, &fwd(&folder.path().join("f.csv")), &hooks()).is_err());
    // the owner directory itself (or a folder inside it) is refused
    let inside = dir.join("data");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::write(dir.join("controller.txt"), format!("live_watch = on\nlive_folder = {}\nlive_max_polls = 1\n", fwd(&inside))).unwrap();
    assert!(run_live_with(o, &fwd(&inside), &hooks()).unwrap_err().contains("overlaps"));
    assert!(audited(o, "live_folder"));
    // a symlink folder (when the OS allows creating one) is refused
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(other.path(), folder.path().join("link")).is_ok();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(other.path(), folder.path().join("link")).is_ok();
    if made {
        let l = folder.path().join("link");
        std::fs::write(dir.join("controller.txt"), format!("live_watch = on\nlive_folder = {}\nlive_max_polls = 1\n", fwd(&l))).unwrap();
        assert!(run_live_with(o, &fwd(&l), &hooks()).unwrap_err().contains("symbolic link"));
    }
    assert!(live_events(o).iter().all(|e| !e.tags.contains("live_file")));
}

#[test]
fn files_are_checked_once_across_restarts_and_malformed_files_are_refused_without_a_panic() {
    let o = "live-idem";
    let (dir, folder) = setup(o, "live_max_rows_per_file = 1000\n");
    let f = folder.path();
    std::fs::write(f.join("a.csv"), csv(1, 60, &[])).unwrap();
    std::fs::write(f.join("b.CSV"), csv(2, 60, &[])).unwrap();
    std::fs::write(f.join("same_as_a.csv"), csv(1, 60, &[])).unwrap();
    std::fs::write(f.join("notes.txt"), "ignored").unwrap();
    // malformed inputs (fuzz-ish): truncated, garbage, ragged, wide, too many rows, bad UTF-8, garbage Parquet
    let full = csv(3, 60, &[]);
    std::fs::write(f.join("m1_truncated.csv"), &full.as_bytes()[..full.len() / 2 - 3]).unwrap();
    std::fs::write(f.join("m2_garbage.csv"), [0xffu8, 0x00, 0x13, 0x22, 0x0a, 0x22]).unwrap();
    std::fs::write(f.join("m3_ragged.csv"), "a,b\n1,2\n3\n").unwrap();
    std::fs::write(f.join("m4_rows.csv"), csv(4, 1500, &[])).unwrap();
    std::fs::write(f.join("m5_quote.csv"), "a,b\n\"1,2\n").unwrap();
    std::fs::write(f.join("m6.parquet"), b"PAR1\x00\x01garbagePAR1").unwrap();
    let mut x = 7u64;
    let noise: Vec<u8> = (0..3000).map(|_| { x = x.wrapping_mul(6364136223846793005).wrapping_add(1); (x >> 56) as u8 }).collect();
    std::fs::write(f.join("m7_noise.parquet"), &noise).unwrap();
    let blk = kore_core::DataBlock::new(vec![kore_core::Column::int64("a", (0..50).map(Some).collect()), kore_core::Column::float64("m", (0..50).map(|i| Some(i as f64 * 0.25)).collect())]).unwrap();
    kore_parquet::ParquetWriter::write_file(&blk, f.join("ok.parquet")).unwrap();
    let pq = std::fs::read(f.join("ok.parquet")).unwrap();
    std::fs::write(f.join("m8_cut.parquet"), &pq[..pq.len() - 9]).unwrap();
    let before = snapshot(f);
    let v = run_live_with(o, &fwd(f), &hooks()).unwrap();
    assert_eq!(v["stop"], "max_polls", "{v}");
    let st = run::fold(o).unwrap();
    let checked = st.files.values().filter(|x| x.status == "checked").count();
    let refused = st.files.values().filter(|x| x.status == "refused").count();
    assert_eq!((checked, refused), (3, 8), "{:?}", st.files.values().map(|x| (&x.name, &x.status)).collect::<Vec<_>>());
    assert_eq!(snapshot(f), before, "the watched folder is read-only");
    let n0 = live_events(o).iter().filter(|e| e.tags.contains("live_file")).count();
    // restart: nothing new is processed
    let v = run_live_with(o, &fwd(f), &hooks()).unwrap();
    assert_eq!((v["files"].as_u64(), v["refused"].as_u64()), (Some(0), Some(0)), "{v}");
    assert_eq!(live_events(o).iter().filter(|e| e.tags.contains("live_file")).count(), n0);
    // a changed file is a new content: checked once more
    std::fs::write(f.join("a.csv"), csv(5, 60, &[])).unwrap();
    let v = run_live_with(o, &fwd(f), &hooks()).unwrap();
    assert_eq!(v["files"], 1);
    no_json(&dir);
}

#[test]
fn rules_are_accepted_on_evidence_cited_by_findings_and_retired_by_wrong_feedback_and_the_log_replays() {
    let o = "live-learn";
    let (dir, folder) = setup(o, "live_questions_per_day = 10\n");
    let f = folder.path();
    for i in 1..=4 {
        std::fs::write(f.join(format!("d{i}.csv")), csv(i, 400, &[])).unwrap();
    }
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    let st = run::fold(o).unwrap();
    assert!(st.accepted.contains_key("sum:total"), "{:?}", st.accepted.keys().collect::<Vec<_>>());
    assert!(st.accepted.contains_key("order:t0:t1"));
    assert!(st.findings.is_empty(), "no finding on clean files");
    // a file with two broken sums: two findings citing the accepted revision
    std::fs::write(f.join("d5.csv"), csv(5, 400, &[7, 99])).unwrap();
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    let st = run::fold(o).unwrap();
    let fs: Vec<_> = st.findings.values().filter(|x| x.family == "sum:total").cloned().collect();
    assert_eq!(fs.iter().map(|x| x.row).collect::<Vec<_>>().len(), 2);
    let rev = &st.accepted["sum:total"].rev;
    assert!(fs.iter().all(|x| &x.rev == rev) && !rev.is_empty());
    let why = report::why(o, &fs[0].id).unwrap();
    assert!(why.contains("rule revision") && why.contains("evidence events cited by the revision (") && why.contains("rows applicable"), "{why}");
    // the revision cites the example file events
    let (_, revs) = events(o);
    assert!(revs.iter().any(|r| &r.rev_id == rev && r.author == super::learn::AUTHOR && r.stance.starts_with("accepted")));
    // questions: at most the day budget, a random unflagged row among them
    assert!(!st.questions.is_empty() && st.questions.len() <= 10);
    assert!(st.questions.values().any(|q| q.random));
    // owner feedback: both findings wrong -> the rule is retired at the next step (a revision superseding it)
    for x in &fs {
        assert!(report::feedback(o, &x.id, "wrong", "these totals are fine").unwrap().contains("recorded"));
    }
    assert!(report::feedback(o, &fs[0].id, "right", "").unwrap_err().contains("already answered"));
    assert!(report::feedback(o, "Fnope", "right", "").is_err());
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    let st = run::fold(o).unwrap();
    assert!(!st.accepted.contains_key("sum:total"));
    let (_, revs) = events(o);
    let ret = revs.iter().find(|r| r.key == "live/sum:total" && r.stance.starts_with("retired")).expect("a retirement revision");
    assert_eq!(ret.supersedes.as_deref(), Some(rev.as_str()));
    assert!(ret.rationale.contains("feedback precision"), "{}", ret.rationale);
    // report: numbers, mistakes, unknowns, recall with its sample sizes
    let r = report::report(o, None).unwrap();
    assert!(r.contains("files checked 5") && r.contains("mistakes (findings marked wrong) 2 today") && r.contains("too few samples"), "{r}");
    assert!(r.contains("not known yet"), "{r}");
    // replay: every decision and finding re-derived, 0 mismatches
    let v = report::replay(o, None).unwrap();
    assert_eq!(v["mismatches"], 0, "{v}");
    assert_eq!(v["files_rechecked_from_bytes"], 5, "{v}");
    assert!(v["decisions"].as_u64().unwrap() >= 3);
    // a removed file is checked against the log only, still 0 mismatches
    std::fs::remove_file(f.join("d5.csv")).unwrap();
    let v = report::replay(o, None).unwrap();
    assert_eq!((v["mismatches"].as_u64(), v["files_checked_against_log_only"].as_u64()), (Some(0), Some(1)), "{v}");
    no_json(&dir);
    banned_clean("report", &r);
    banned_clean("why", &why);
}

#[test]
fn kill_before_a_file_mid_file_and_on_the_next_run() {
    // KILL present before the run: refused, audited, nothing checked
    let o = "live-kill";
    let (dir, folder) = setup(o, "");
    let f = folder.path();
    std::fs::write(f.join("a.csv"), csv(1, 50, &[])).unwrap();
    std::fs::write(dir.join("KILL"), "").unwrap();
    assert!(run_live_with(o, &fwd(f), &hooks()).unwrap_err().contains("KILL"));
    assert!(audited(o, "live_kill"));
    assert!(live_events(o).is_empty(), "0 rows added");
    assert!(report::feedback(o, "Fx", "right", "").unwrap_err().contains("KILL"));
    std::fs::remove_file(dir.join("KILL")).unwrap();
    // KILL appearing while a file is read: nothing about that file is written, no further file or step
    std::fs::write(f.join("b.csv"), csv(2, 50, &[])).unwrap();
    let kd = dir.clone();
    let hook = move |_: &str| { std::fs::write(kd.join("KILL"), "").unwrap(); };
    let h = Hooks { disk: &plenty, after_parse: &hook, pause_ms: Some(0) };
    let v = run_live_with(o, &fwd(f), &h).unwrap();
    assert_eq!((v["stop"].as_str(), v["files"].as_u64()), (Some("kill"), Some(0)), "{v}");
    assert!(live_events(o).iter().all(|e| !e.tags.contains("live_file") && !e.tags.contains("live_decide")));
    // the next run is refused while KILL is present
    assert!(run_live_with(o, &fwd(f), &hooks()).unwrap_err().contains("KILL"));
    std::fs::remove_file(dir.join("KILL")).unwrap();
    // KILL after the first file is written: the run stops before that file's decision step and before the next file
    let kd = dir.clone();
    let calls = std::sync::atomic::AtomicU64::new(0);
    let hook2 = move |_: &str| {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            std::fs::write(kd.join("KILL"), "").unwrap();
        }
    };
    let h = Hooks { disk: &plenty, after_parse: &hook2, pause_ms: Some(0) };
    std::fs::write(dir.join("controller.txt"), format!("live_watch = on\nlive_folder = {}\nlive_max_polls = 3\nlive_poll_secs = 5\n", fwd(f))).unwrap();
    let v = run_live_with(o, &fwd(f), &h).unwrap();
    assert_eq!((v["stop"].as_str(), v["files"].as_u64()), (Some("kill"), Some(1)), "{v}");
    let fe = live_events(o).iter().filter(|e| e.tags.contains("live_file")).count();
    assert_eq!(fe, 1);
    std::fs::remove_file(dir.join("KILL")).unwrap();
    let v = report::replay(o, None).unwrap();
    assert_eq!(v["mismatches"], 0, "{v}");
    // the disk guard stops a run too
    let low = |_: &Path| Some(100u64);
    let h = Hooks { disk: &low, after_parse: &nothing, pause_ms: Some(0) };
    assert_eq!(run_live_with(o, &fwd(f), &h).unwrap()["stop"], "disk_low");
}

#[test]
fn row_question_answers_teach_a_common_rule_and_unanswered_questions_never_count_as_right() {
    use crate::versioned::EventRow;
    let ix = std::collections::HashMap::new();
    let e = |id: &str, src: &str, tags: &str, text: String| EventRow { event_id: id.into(), occurred_at: "2026-11-12T00:00:00Z".into(), recorded_at: String::new(), source: src.into(), kind: "note".into(), text, tags: tags.into(), redacted: false };
    let mut st = State::default();
    // a form violated on 3% of rows: never a positive example, so profiling cannot accept it
    for i in 0..6 {
        st.apply(&e(&format!("f{i}"), SOURCE, "live,live_file", format!("live file sha=s{i} status=checked rows=1000\nE|neg|fare|1000|30")), &ix);
    }
    assert!(st.check("neg|fare").is_err());
    for i in 0..4 {
        st.apply(&e(&format!("q{i}"), SOURCE, "live,live_question,day:2026-11-12", format!("live question id=Q{i} kind=row random=no target=- sha=s1 row={i}\nX|neg|fare\nX|thr|fare|1")), &ix);
    }
    // Q3 is never answered: it does not count
    for i in 0..3 {
        st.apply(&e(&format!("a{i}"), OWNER_SOURCE, "live,live_feedback", format!("live feedback target=Q{i} verdict=wrong author=owner")), &ix);
    }
    assert_eq!(st.fb_of("neg|fare"), (3, 0));
    assert!(st.check("neg|fare").is_ok(), "{:?}", st.check("neg|fare"));
    let d = st.decide(64);
    assert!(d.iter().any(|x| x.family == "neg:fare" && x.action == "accept"));
    assert_eq!(st.random_answered, 0);
    assert_eq!(report::recall(&st).contains("too few samples"), true);
    // an answer "right" (row ok) on a row the form fires on counts against it
    st.apply(&e("a9", OWNER_SOURCE, "live,live_feedback", "live feedback target=Q3 verdict=right author=owner".into()), &ix);
    assert_eq!(st.fb_of("neg|fare"), (3, 1));
    assert!(st.check("neg|fare").is_err(), "3 of 4 is below the 0.9 floor");
    // expired questions are not answerable in the fold
    let mut st2 = State::default();
    st2.apply(&e("q", SOURCE, "live,live_question", "live question id=QX kind=row random=yes target=- sha=s row=1\nX|neg|fare".into()), &ix);
    st2.apply(&e("x", SOURCE, "live,live_expired", "live expired id=QX".into()), &ix);
    st2.apply(&e("a", OWNER_SOURCE, "live,live_feedback", "live feedback target=QX verdict=right author=owner".into()), &ix);
    assert!(st2.answers.is_empty() && st2.fb_of("neg|fare") == (0, 0) && st2.random_answered == 0);
}

const BANNED: &[&str] = &[
    "conscious", "truly alive", "sentient", "soul", "alive", "digital life", "living ai", "artificial life", "it thinks", "thinking", "understand", "dream", "aware",
];

fn banned_clean(what: &str, text: &str) {
    let low = text.to_lowercase();
    for b in BANNED {
        assert!(!low.contains(b), "{what} contains banned word '{b}'");
    }
    for (idx, _) in low.match_indices("feel") {
        let before_ok = idx == 0 || !low.as_bytes()[idx - 1].is_ascii_alphanumeric();
        assert!(!before_ok, "{what} contains the word 'feel'");
    }
}

#[test]
fn no_banned_words_in_the_live_sources_design_or_controller_keys() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut n = 0;
    for f in std::fs::read_dir(root.join("src").join("live")).unwrap().flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        if name == "tests.rs" {
            continue; // holds the list itself
        }
        banned_clean(&name, &std::fs::read_to_string(f.path()).unwrap());
        n += 1;
    }
    assert!(n >= 6);
    banned_clean("live_ctl.rs", &std::fs::read_to_string(root.join("src/being/live_ctl.rs")).unwrap());
    if let Ok(d) = std::fs::read_to_string(root.join("../docs/live_design.md")) {
        banned_clean("docs/live_design.md", &d);
    }
}

#[test]
fn the_journal_rows_are_typed_and_readable() {
    let o = "live-journal";
    let (dir, folder) = setup(o, "");
    std::fs::write(folder.path().join("a.csv"), csv(1, 80, &[])).unwrap();
    run_live_with(o, &fwd(folder.path()), &hooks()).unwrap();
    let rows: Vec<Value> = crate::kore_rows::read(&dir.join(run::DIR).join(run::JOURNAL)).unwrap();
    assert!(rows.iter().any(|r| r["kind"] == "file" && r["rows"] == 80));
    for r in &rows {
        for (_, v) in r.as_object().unwrap() {
            assert!(!v.is_object() && !v.is_array());
        }
        banned_clean("journal", &r.to_string());
    }
    let h = crate::kore_rows::read(&dir.join(run::DIR).join(run::HEALTH)).unwrap();
    assert!(h.iter().any(|r| r["final"] == true) && h.iter().any(|r| r["poll"] == 1));
    no_json(&dir);
}

/// d5 of the learning test, with row 7 breaking two accepted rules at once (the sum and the time order).
fn two_rule_file() -> String {
    let mut lines: Vec<String> = csv(5, 400, &[7]).lines().map(str::to_string).collect();
    let mut p: Vec<String> = lines[8].split(',').map(str::to_string).collect();
    p.swap(1, 2);
    lines[8] = p.join(",");
    lines.join("\n") + "\n"
}

fn two_rule_question(o: &str) -> (std::path::PathBuf, tempfile::TempDir, super::learn::Question) {
    let (dir, folder) = setup(o, "live_questions_per_day = 10\n");
    let f = folder.path();
    for i in 1..=4 {
        std::fs::write(f.join(format!("d{i}.csv")), csv(i, 400, &[])).unwrap();
    }
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    std::fs::write(f.join("d5.csv"), two_rule_file()).unwrap();
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    let st = run::fold(o).unwrap();
    let q = st.questions.values().find(|q| q.kind == "finding" && q.row == 7).cloned().expect("a finding question on row 7");
    (dir, folder, q)
}

/// Week 2 answers per rule (docs/live_design.md): a finding question lists every rule that fired on its row;
/// the question id answers rule 1 only, a finding id answers its own rule, --all-rules answers every listed rule.
#[test]
fn a_finding_question_lists_every_rule_that_fired_and_each_answer_reaches_only_its_rule() {
    let o = "live-per-rule";
    let (dir, folder, q) = two_rule_question(o);
    let codes: Vec<&str> = q.rules.iter().map(|r| r.1.as_str()).collect();
    assert!(q.rules.len() >= 2 && q.rules[0].0 == q.target, "{:?}", q.rules);
    assert!(codes.iter().any(|c| c.starts_with("sum|total")) && codes.contains(&"order|t0|t1"), "{codes:?}");
    assert!(q.text.contains("Rules that fired on this row: 1 = ") && q.text.contains("--all-rules"), "{}", q.text);
    // the question id: rule 1 only
    report::feedback(o, &q.id, "wrong", "").unwrap();
    let st = run::fold(o).unwrap();
    assert_eq!(st.fb_of(&q.rules[0].1), (0, 1));
    for (_, c) in &q.rules[1..] {
        assert_eq!(st.fb_of(c), (0, 0), "{c} got the answer of rule 1");
    }
    // rule 2 by its finding id, with its own answer
    report::feedback(o, &q.rules[1].0, "right", "").unwrap();
    let st = run::fold(o).unwrap();
    assert_eq!(st.fb_of(&q.rules[1].1), (1, 0));
    assert!(report::report(o, None).unwrap().contains("    rule 2: "));
    // --all-rules needs a finding question with open rules
    assert!(report::feedback_scoped(o, &q.id, "wrong", true, "").unwrap_err().contains("already answered"));
    let open_f = st.findings.keys().find(|k| !st.answers.contains_key(*k)).cloned().expect("an open finding");
    assert!(report::feedback_scoped(o, &open_f, "wrong", true, "").unwrap_err().contains("only with a question id"));
    let rowq = st.questions.values().find(|x| x.kind == "row" && !st.answers.contains_key(&x.id)).map(|x| x.id.clone());
    if let Some(r) = rowq {
        assert!(report::feedback_scoped(o, &r, "right", true, "").unwrap_err().contains("lists no rules"));
    }
    drop(folder);
    no_json(&dir);

    // another owner: one --all-rules answer reaches every listed rule
    let o2 = "live-per-rule-all";
    let (dir2, folder2, q2) = two_rule_question(o2);
    report::feedback_scoped(o2, &q2.id, "wrong", true, "the row is fine").unwrap();
    let st = run::fold(o2).unwrap();
    for (fid, c) in &q2.rules {
        assert_eq!(st.fb_of(c), (0, 1), "{c}");
        assert!(st.answers.contains_key(fid));
    }
    assert!(st.answers.contains_key(&q2.id));
    let v = report::replay(o2, None).unwrap();
    assert_eq!(v["mismatches"], 0, "{v}");
    drop(folder2);
    no_json(&dir2);
}

/// Week 2 `live-recheck` (docs/live_design.md): a rule accepted after a file was checked gives `+` lines on a
/// re-check; a retired rule gives `-` lines; rules and questions are unchanged; key off and KILL refuse; replay 0.
#[test]
fn recheck_finds_what_later_rules_would_flag_and_changes_nothing_else() {
    let o = "live-recheck";
    let (dir, folder) = setup(o, "live_questions_per_day = 10\n");
    let f = folder.path();
    // d0 has two broken sums before any rule exists: checked, no finding
    std::fs::write(f.join("d0.csv"), csv(9, 400, &[7, 99])).unwrap();
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    assert!(run::fold(o).unwrap().findings.is_empty());
    for i in 1..=4 {
        std::fs::write(f.join(format!("d{i}.csv")), csv(i, 400, &[])).unwrap();
    }
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    let st0 = run::fold(o).unwrap();
    assert!(st0.accepted.contains_key("sum:total"));
    // key off: refused and audited, nothing written
    let n0 = events(o).0.len();
    assert!(run::recheck_with(o, &fwd(f), &hooks()).unwrap_err().contains("live_recheck is not on"));
    assert!(audited(o, "live_recheck_off"));
    let ctl = std::fs::read_to_string(dir.join("controller.txt")).unwrap();
    std::fs::write(dir.join("controller.txt"), format!("{ctl}live_recheck = on\n")).unwrap();
    // KILL: refused before any file is read
    std::fs::write(dir.join("KILL"), "").unwrap();
    assert!(run::recheck_with(o, &fwd(f), &hooks()).unwrap_err().contains("KILL"));
    std::fs::remove_file(dir.join("KILL")).unwrap();
    let n1 = events(o).0.iter().filter(|e| e.source == SOURCE && e.tags.split(',').any(|t| t == "live_recheck")).count();
    assert_eq!(n1, 0, "{n0}");
    // on: d0's broken sums are what the rule accepted later flags
    let v = run::recheck_with(o, &fwd(f), &hooks()).unwrap();
    assert_eq!((v["files"].as_u64(), v["new"].as_u64(), v["cleared"].as_u64()), (Some(5), Some(2), Some(0)), "{v}");
    let st1 = run::fold(o).unwrap();
    assert_eq!(st1.rechecks.len(), 5);
    let r0 = st1.rechecks.iter().find(|r| r.new == 2).unwrap();
    assert_eq!(r0.plus.iter().map(|p| (p.0, p.1.as_str())).collect::<Vec<_>>(), vec![(7, "sum:total"), (99, "sum:total")]);
    // nothing else changed: the same rules, findings and questions
    assert_eq!(st1.accepted, st0.accepted);
    assert_eq!(st1.findings, st0.findings);
    assert_eq!(st1.questions, st0.questions);
    assert!(report::report(o, None).unwrap().contains("re-check (live-recheck, all days): 5 file re-checks, 2 findings"));
    // a file checked with the rule, its findings answered wrong: the rule is retired; a re-check lists them as cleared
    std::fs::write(f.join("d5.csv"), csv(5, 400, &[3, 50])).unwrap();
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    let st = run::fold(o).unwrap();
    let fs: Vec<String> = st.findings.values().filter(|x| x.family == "sum:total").map(|x| x.id.clone()).collect();
    assert_eq!(fs.len(), 2);
    for id in &fs {
        report::feedback(o, id, "wrong", "").unwrap();
    }
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    assert!(!run::fold(o).unwrap().accepted.contains_key("sum:total"));
    let v = run::recheck_with(o, &fwd(f), &hooks()).unwrap();
    assert_eq!(v["cleared"].as_u64(), Some(2), "{v}");
    let st2 = run::fold(o).unwrap();
    let minus: Vec<&String> = st2.rechecks.iter().flat_map(|r| r.minus.iter().map(|m| &m.0)).collect();
    assert!(fs.iter().all(|id| minus.contains(&id)), "{minus:?}");
    // replay re-derives every re-check event
    let v = report::replay(o, None).unwrap();
    assert_eq!((v["mismatches"].as_u64(), v["rechecks"].as_u64()), (Some(0), Some(11)), "{v}");
    no_json(&dir);
}

fn low_disk(_: &Path) -> Option<u64> {
    Some(5000)
}

fn resumes(o: &str) -> usize {
    live_events(o).iter().filter(|e| e.tags.split(',').any(|t| t == "live_resume")).count()
}

/// A run start without its stop event, as a crash or a reboot leaves it.
fn crashed_start(o: &str) {
    // a unique nonce: events with the same text in the same second are one event (idempotent log)
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    run::commit(o, vec![run::ev(SOURCE, "note", format!("live run start folder_hash=x poll_secs=5 nonce=crash{n}"), vec!["live".into(), "live_run".into()])], vec![]).unwrap();
}

#[test]
fn auto_resume_one_run_per_owner_and_a_logged_resume_after_a_run_without_a_stop_event() {
    let o = "live-resume";
    let (dir, folder) = setup(o, "live_auto_resume = on\n");
    let f = fwd(folder.path());
    std::fs::write(folder.path().join("a.csv"), csv(1, 60, &[])).unwrap();
    run_live_with(o, &f, &hooks()).unwrap();
    assert!(dir.join(run::DIR).join(run::LOCK).exists());
    assert_eq!(resumes(o), 0, "a clean previous run is not a resume");
    // P1: a second start while a run holds the lock is refused and audited
    let held = run::take_lock(o).unwrap();
    let e = run_live_with(o, &f, &hooks()).unwrap_err();
    assert!(e.contains("already running"), "{e}");
    assert!(audited(o, "live_running"));
    drop(held);
    // P2: after a run without its stop event the next run resumes and logs it; P4: no file is checked twice
    crashed_start(o);
    std::fs::write(folder.path().join("b.csv"), csv(2, 60, &[])).unwrap();
    let v = run_live_with(o, &f, &hooks()).unwrap();
    assert_eq!(v["files"], 1, "{v}");
    assert_eq!(resumes(o), 1);
    let r = report::replay(o, Some(&f)).unwrap();
    assert_eq!(r["mismatches"], 0, "{r}");
    assert!(report::report(o, None).unwrap().contains("1 resumed after a run without a stop event"));
    // P5: at most 3 resumes a day; the 4th is refused and audited
    for _ in 0..2 {
        crashed_start(o);
        run_live_with(o, &f, &hooks()).unwrap();
    }
    assert_eq!(resumes(o), 3);
    crashed_start(o);
    let e = run_live_with(o, &f, &hooks()).unwrap_err();
    assert!(e.contains("limit 3"), "{e}");
    assert!(audited(o, "live_resume_limit"));
    assert_eq!(resumes(o), 3);
    no_json(&dir);
}

#[test]
fn auto_resume_refused_on_low_disk_and_kill_and_nothing_changes_with_the_key_off() {
    // low disk (above live_min_free_disk_mb, below the resume floor): not resumed
    let o = "live-resume-disk";
    let (_dir, folder) = setup(o, "live_auto_resume = on\n");
    let f = fwd(folder.path());
    crashed_start(o);
    let h = Hooks { disk: &low_disk, after_parse: &nothing, pause_ms: Some(0) };
    let e = run_live_with(o, &f, &h).unwrap_err();
    assert!(e.contains("not resumed"), "{e}");
    assert!(audited(o, "live_resume_disk_low"));
    // P3: KILL present: refused before any resume
    let o = "live-resume-kill";
    let (dir, folder) = setup(o, "live_auto_resume = on\n");
    crashed_start(o);
    std::fs::write(dir.join("KILL"), "").unwrap();
    assert!(run_live_with(o, &fwd(folder.path()), &hooks()).unwrap_err().contains("KILL"));
    assert_eq!(resumes(o), 0);
    // P6: key off: no lock file, no resume event, the run goes on as before
    let o = "live-resume-off";
    let (dir, folder) = setup(o, "");
    crashed_start(o);
    run_live_with(o, &fwd(folder.path()), &hooks()).unwrap();
    assert!(!dir.join(run::DIR).join(run::LOCK).exists(), "key off: no lock file");
    // a held lock does not matter with the key off
    let held = run::take_lock(o).unwrap();
    std::fs::write(folder.path().join("a.csv"), csv(1, 60, &[])).unwrap();
    let v = run_live_with(o, &fwd(folder.path()), &hooks()).unwrap();
    assert_eq!(v["files"], 1, "{v}");
    assert_eq!(resumes(o), 0);
    drop(held);
    assert!(!report::report(o, None).unwrap().contains("runs:"));
}

/// A table with three hidden patterns the own-idea search must find without being told: on cat = 1 rows the
/// total leaves out c; d is negative only where e is negative; x is larger only on some cat = 1 rows.
fn idea_csv(rows: usize, shift: usize) -> String {
    let mut s = String::from("y,a,b,c,cat,d,e,x\n");
    for i in 0..rows {
        let r = i + shift;
        let cat = if r % 10 < 3 { 1 } else { 2 };
        let a = 100 + (r % 5) as i64 * 100;
        let (b, c) = (200i64, 300i64);
        let y = if cat == 1 { a + b } else { a + b + c };
        let e = if r % 25 == 0 { -1 } else { 1 };
        let d = if e < 0 { -5 } else { 5 };
        let x = if cat == 1 && r % 20 == 1 { 40 } else { 5 };
        let m = |v: i64| super::table::dec2_text(v);
        s.push_str(&format!("{},{},{},{},{cat},{d},{e},{x}\n", m(y), m(a), m(b), m(c)));
    }
    s
}

#[test]
fn own_ideas_find_the_hidden_conditions_from_the_breaking_rows_only() {
    let t = super::table::parse_csv(idea_csv(200, 0).as_bytes(), 1000).unwrap();
    let st = State::default();
    let on = super::check_table_ideas(&st, &t, "s", "2026-12-04", 100, 0, false, false, false, true);
    let off = super::check_table_with(&st, &t, "s", "2026-12-04", 100, 0, false, false, false);
    let codes: Vec<&str> = on.evidence.iter().map(|e| e.0.as_str()).collect();
    for want in ["idea|ne:cat:1|sum~y~a;b;c", "idea|eq:cat:1|sum~y~a;b", "idea|nn:e|neg~d", "idea|ne:cat:1|thr~x~10", "idea|eq:cat:1|thr~x~50"] {
        assert!(codes.contains(&want), "{want} not found in {:?}", codes.iter().filter(|c| c.starts_with("idea|")).collect::<Vec<_>>());
    }
    // each own idea holds where it applies (0 breaks) and its plain rule does not
    let ev = |c: &str| on.evidence.iter().find(|e| e.0 == c).map(|e| (e.1, e.2)).unwrap();
    assert_eq!(ev("idea|ne:cat:1|sum~y~a;b;c"), (140, 0));
    assert_eq!(ev("idea|eq:cat:1|sum~y~a;b"), (60, 0));
    assert_eq!(ev("idea|nn:e|neg~d").1, 0);
    assert_eq!(ev("sum|y|a;b;c").1, 60);
    // the codes round-trip, the text says what the rule is, the family rules hold
    let f = super::forms::Form::from_code("idea|nn:e|neg~d").unwrap();
    assert_eq!(f.code(), "idea|nn:e|neg~d");
    assert_eq!(f.text(), "d >= 0 unless e < 0");
    assert_eq!(f.family(), "neg:d");
    assert!(super::learn::refines("idea|nn:e|neg~d", "neg|d"));
    let g = super::forms::Form::from_code("idea|eq:cat:1|thr~x~50").unwrap();
    assert_eq!(g.family(), "idea:eq:cat:1:thr:x");
    assert!(super::forms::Form::from_code("idea|nn:d|neg~d").is_none(), "the condition may not use the body column");
    assert!(super::forms::Form::from_code("idea|nn:e|order~a~b").is_none(), "only thr, neg and sum bodies");
    // key off: the same check as before, no own idea
    assert!(off.evidence.iter().all(|e| !e.0.starts_with("idea|")));
    assert_eq!(off.evidence, on.evidence.iter().filter(|e| !e.0.starts_with("idea|")).cloned().collect::<Vec<_>>());
    assert_eq!((off.findings_total, off.questions.len()), (on.findings_total, on.questions.len()));
    assert!(on.idea && on.ideas_new >= 5 && !off.idea);
}

#[test]
fn own_ideas_are_learned_through_the_gate_and_the_log_replays() {
    let o = "live-idea";
    let (dir, folder) = setup(o, "live_idea_search = on\nlive_robust_evidence = on\n");
    let f = fwd(folder.path());
    for k in 0..6 {
        std::fs::write(folder.path().join(format!("f{k}.csv")), idea_csv(200, k * 13)).unwrap();
    }
    let v = run_live_with(o, &f, &hooks()).unwrap();
    let st = run::fold(o).unwrap();
    assert_eq!(v["files"], 6, "{v}");
    let acc: Vec<&str> = st.accepted.values().map(|a| a.code.as_str()).collect();
    assert!(acc.contains(&"idea|ne:cat:1|sum~y~a;b;c") || acc.contains(&"idea|eq:cat:1|sum~y~a;b"), "{acc:?}");
    // "d >= 0 unless e < 0" or the same condition as a value of e ("unless e = -1"): both found by the search
    assert!(acc.iter().any(|c| *c == "idea|nn:e|neg~d" || *c == "idea|ne:e:-1|neg~d"), "{acc:?}");
    assert!(acc.iter().any(|c| c.starts_with("idea|ne:cat:1|thr~x~")), "{acc:?}");
    let r = report::replay(o, Some(&f)).unwrap();
    assert_eq!(r["mismatches"], 0, "{r}");
    no_json(&dir);
}

/// S1b: x > 20.00 mostly on two values of a many-valued column (loc 1 and 265), 2 breaks elsewhere.
fn set_csv(rows: usize) -> String {
    let mut s = String::from("loc,x\n");
    for r in 0..rows {
        let loc = match r % 100 {
            0 => 1,
            50 => 265,
            k => k + 2,
        };
        let big = (loc == 1 || loc == 265) && (r / 100) % 5 == 0 || r == 7 || r == 1507;
        s.push_str(&format!("{loc},{}\n", if big { "30.00" } else { "5.00" }));
    }
    s
}

#[test]
fn own_idea_sets_find_the_value_set_of_a_many_valued_column() {
    let t = super::table::parse_csv(set_csv(3000).as_bytes(), 10000).unwrap();
    let st = State::default();
    let on = super::check_table_sets(&st, &t, "s", "2026-12-04", 100, 0, false, false, false, true, true);
    let s1 = super::check_table_ideas(&st, &t, "s", "2026-12-04", 100, 0, false, false, false, true);
    let ev = |c: &str| on.evidence.iter().find(|e| e.0 == c).map(|e| (e.1, e.2));
    assert_eq!(ev("thr|x|2000"), Some((3000, 14)));
    assert_eq!(ev("idea|out:loc:1;265|thr~x~2000"), Some((2940, 2)), "{:?}", on.evidence.iter().filter(|e| e.0.starts_with("idea|")).collect::<Vec<_>>());
    // the code round-trips; it is an exception of the threshold family and refines the plain rule
    let f = super::forms::Form::from_code("idea|out:loc:1;265|thr~x~2000").unwrap();
    assert_eq!(f.code(), "idea|out:loc:1;265|thr~x~2000");
    assert_eq!(f.text(), "x <= 2000 (stored units) unless loc in {1, 265}");
    assert_eq!(f.family(), "thr:x");
    assert!(super::learn::refines("idea|out:loc:1;265|thr~x~2000", "thr|x|2000"));
    for bad in ["idea|out:loc:265;1|thr~x~2000", "idea|out:loc:|thr~x~2000", "idea|out:loc:1;2;3;4|thr~x~2000", "idea|out:x:1|thr~x~2000"] {
        assert!(super::forms::Form::from_code(bad).is_none(), "{bad}");
    }
    // no set from single break rows (each value needs 2 breaking rows) and no set with the key off
    assert!(on.evidence.iter().all(|e| !e.0.contains("out:loc:9;")));
    assert!(on.sets && !s1.sets);
    assert!(s1.evidence.iter().all(|e| !e.0.contains("|out:")));
    assert_eq!(s1.evidence, on.evidence.iter().filter(|e| !e.0.contains("|out:")).cloned().collect::<Vec<_>>());
    assert_eq!((s1.findings_total, s1.questions.len()), (on.findings_total, on.questions.len()));
}

/// S1c: like idea_csv, but x breaks (x = 40 on some cat = 1 rows) only when `breaks`.
fn idea_csv_b(rows: usize, shift: usize, breaks: bool) -> String {
    let s = idea_csv(rows, shift);
    if breaks {
        return s;
    }
    let mut out = String::new();
    for (i, l) in s.lines().enumerate() {
        out.push_str(if i > 0 && l.ends_with(",40") { &l[..l.len() - 3] } else { l });
        if i > 0 && l.ends_with(",40") {
            out.push_str(",5");
        }
        out.push('\n');
    }
    out
}

#[test]
fn own_idea_backcheck_gives_a_new_idea_the_evidence_of_the_files_already_seen() {
    let mut acc_of = Vec::new();
    for on in [false, true] {
        let o = if on { "live-bc-on" } else { "live-bc-off" };
        let (dir, folder) = setup(o, &format!("live_idea_search = on\nlive_robust_evidence = on\nlive_idea_backcheck = {}\n", if on { "on" } else { "off" }));
        let f = fwd(folder.path());
        for k in 0..5 {
            std::fs::write(folder.path().join(format!("f{k}.csv")), idea_csv_b(200, k * 13, k >= 3)).unwrap();
        }
        let v = run_live_with(o, &f, &hooks()).unwrap();
        assert_eq!(v["files"], 5, "{v}");
        let st = run::fold(o).unwrap();
        let acc: Vec<String> = st.accepted.values().map(|a| a.code.clone()).collect();
        let r = report::replay(o, Some(&f)).unwrap();
        assert_eq!(r["mismatches"], 0, "{r}");
        if on {
            // the thr idea is born on f3 and read again on f2, f1, f0 (the most recent first)
            assert!(st.backchecks >= 3, "{}", st.backchecks);
            assert_eq!(r["backchecks"], st.backchecks, "{r}");
            assert_eq!(r["backchecks_log_only"], 0, "{r}");
        } else {
            assert_eq!(st.backchecks, 0);
            assert_eq!(r["backchecks"], 0, "{r}");
        }
        acc_of.push(acc.iter().any(|c| c.starts_with("idea|ne:cat:1|thr~x~")));
        no_json(&dir);
    }
    // without the back-check the idea born on f3 has 2 files of evidence (f3, f4): not accepted; with it, 5
    assert_eq!(acc_of, vec![false, true]);
    // the event text is a pure function of the bytes and the codes
    let t = super::table::parse_csv(idea_csv_b(200, 0, false).as_bytes(), 1000).unwrap();
    let a = super::backcheck_text("s0", "s3", &t, &["idea|ne:cat:1|thr~x~1000".to_string(), "thr|x|1000".to_string()]);
    assert_eq!(a, "live backcheck sha=s0 of=s3 rows=200 ideas=1\nE|idea|ne:cat:1|thr~x~1000|140|0\n");
}

/// S3: the rows the owner answered "wrong" are explained by the S1 search (minimum 2 rows); the text is pure.
#[test]
fn wrong_answers_become_own_ideas_with_two_rows() {
    use super::learn::{Answer, Finding};
    let t = super::table::parse_csv(idea_csv(200, 0).as_bytes(), 1000).unwrap();
    let mut st = State::default();
    for (i, row) in [1u64, 21, 41].iter().enumerate() {
        let id = format!("F{i}");
        st.findings.insert(id.clone(), Finding { id: id.clone(), event_id: format!("e{i}"), sha: "s1".into(), row: *row, family: "thr:x".into(), code: "thr|x|10".into(), rev: "r".into(), day: String::new() });
        // the third is answered right: only 2 rows are "wrong"
        let verdict = if i < 2 { "wrong" } else { "right" };
        st.answers.insert(id, Answer { event_id: format!("a{i}"), verdict: verdict.into(), note: String::new(), at: String::new() });
    }
    let w = super::wrong_rows(&st, "s1");
    assert_eq!(w.get("thr|x|10"), Some(&vec![1, 21]));
    assert!(super::wrong_rows(&st, "other").is_empty());
    let text = super::wrongidea_text("s1", "thr|x|10", &[1, 21], &t, false);
    assert!(text.starts_with("live wrongidea sha=s1 rule=thr|x|10 rows=1;21 sets=off ideas="), "{text}");
    assert!(text.contains("\nE|idea|ne:cat:1|thr~x~10|140|0\n"), "{text}");
    assert_eq!(text, super::wrongidea_text("s1", "thr|x|10", &[1, 21], &t, false));
    // one row is not enough
    let one = super::wrongidea_text("s1", "thr|x|10", &[1], &t, false);
    assert!(one.contains(" ideas=0\n"), "{one}");
    assert_eq!(super::wrong_key("thr|x|10", "s1", &[1, 21]), "thr|x|10 s1 1;21");
}

// ─── P2 + C2 (docs/live_design.md): a power cut between the saves of a live run, and fuel ───────────────────

const P2_CTL: &str = "live_idea_search = on\nlive_robust_evidence = on\nlive_idea_sets = on\nlive_idea_backcheck = on\nlive_auto_resume = on\n";

/// What must not depend on where the power went: rules, evidence counts, findings, back-checks, files.
fn p2_digest(o: &str) -> String {
    let st = run::fold(o).unwrap();
    let mut s = String::new();
    for (fam, a) in &st.accepted {
        s.push_str(&format!("A {fam} {}\n", a.code));
    }
    for (code, x) in &st.forms {
        s.push_str(&format!("F {code} {} {} {} {} {} {} {} {} {} {} {:?} {:?}\n", x.train_pos, x.train_neg, x.held_pos, x.held_neg, x.pooled_n, x.pooled_v,
            x.train_pos_rows, x.train_neg_rows, x.held_pos_rows, x.held_neg_rows, x.recent, x.hist));
    }
    let mut f: Vec<String> = st.findings.values().map(|x| format!("R {} {} {}", x.sha, x.row, x.code)).collect();
    f.sort();
    for x in f {
        s.push_str(&x);
        s.push('\n');
    }
    for (a, b) in &st.backchecked {
        s.push_str(&format!("B {a} {b}\n"));
    }
    s.push_str(&format!("O {:?}\n", st.file_order));
    s
}

fn p2_setup(o: &str, extra: &str) -> (PathBuf, tempfile::TempDir, String) {
    let (dir, folder) = setup(o, &format!("{P2_CTL}{extra}"));
    for k in 0..6 {
        std::fs::write(folder.path().join(format!("f{k}.csv")), idea_csv_b(200, k * 13, k >= 3)).unwrap();
    }
    let f = fwd(folder.path());
    (dir, folder, f)
}

/// Runs with the power cut at save `cut` (None: no cut), then again until a run ends normally.
fn p2_run(o: &str, f: &str, cut: Option<u64>) -> u64 {
    run::SAVES.with(|s| s.set(0));
    run::CUT_AT.with(|c| c.set(cut));
    let first = run_live_with(o, f, &hooks());
    let saves = run::SAVES.with(|s| s.get());
    run::CUT_AT.with(|c| c.set(None));
    let mut last = if cut.is_some() { run_live_with(o, f, &hooks()) } else { first };
    for _ in 0..4 {
        if last.is_ok() {
            break;
        }
        last = run_live_with(o, f, &hooks());
    }
    assert!(last.is_ok(), "{o}: no normal run after the cut: {last:?}");
    saves
}

/// The saves k where the digest or the replay differ from the reference run.
fn p2_sweep(tag: &str, extra: &str) -> (u64, Vec<(u64, String)>) {
    let ro = format!("live-p2{tag}-ref");
    let (_d, _fo, f) = p2_setup(&ro, extra);
    let saves = p2_run(&ro, &f, None);
    let want = p2_digest(&ro);
    assert!(want.contains("\nB "), "the reference run has back-checks: {want}");
    let mut bad = vec![];
    for k in 1..=saves {
        let o = format!("live-p2{tag}-{k}");
        let (_d, _fo, f) = p2_setup(&o, extra);
        p2_run(&o, &f, Some(k));
        let got = p2_digest(&o);
        let mm = report::replay(&o, Some(&f)).unwrap()["mismatches"].clone();
        if got != want || mm != 0 {
            let first_diff = got.lines().zip(want.lines()).find(|(a, b)| a != b).map(|(a, b)| format!("got {a} | want {b}")).unwrap_or_else(|| format!("lines {} vs {}", got.lines().count(), want.lines().count()));
            bad.push((k, format!("replay mismatches {mm}; {first_diff}")));
        }
    }
    eprintln!("P2{tag}: saves={saves} failing={} {:?}", bad.len(), bad.iter().map(|b| b.0).collect::<Vec<_>>());
    (saves, bad)
}

#[test]
fn p2_a_power_cut_between_saves_ends_like_the_run_without_a_cut() {
    let (saves, bad) = p2_sweep("on", "live_finish_pending = on\n");
    assert!(saves >= 10, "{saves}");
    assert!(bad.is_empty(), "{bad:#?}");
}

/// The gap P2 found, kept as a record: with `live_finish_pending` off (the default) some cuts end differently.
#[test]
fn p2_a_without_finish_pending_some_cuts_end_differently() {
    let (_, bad) = p2_sweep("off", "");
    assert!(!bad.is_empty());
}

#[test]
fn c2_fuel_of_one_file_per_run_ends_like_one_long_run() {
    let ro = "live-c2-ref";
    let (_d, _fo, f) = p2_setup(ro, "");
    p2_run(ro, &f, None);
    let want = p2_digest(ro);
    let o = "live-c2-fuel";
    let (_d2, _fo2, f2) = p2_setup(o, "live_max_files_per_run = 1\n");
    let mut runs = 0;
    while run::fold(o).unwrap().files.len() < 6 {
        let v = run_live_with(o, &f2, &hooks()).unwrap();
        assert_eq!(v["files"], 1, "{v}");
        runs += 1;
        assert!(runs <= 6, "more runs than files");
    }
    assert_eq!(runs, 6);
    assert_eq!(report::replay(o, Some(&f2)).unwrap()["mismatches"], 0);
    assert_eq!(p2_digest(o), want);
}

// ─── C1 (docs/live_design.md): the brain capsule ─────────────────────────────────────────────────────────────

fn c1_home(o: &str) -> std::collections::BTreeMap<String, Vec<u8>> {
    let dir = safety::owner_dir(o);
    let mut v = vec![];
    walk(&dir, &mut v);
    v.into_iter()
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            n != run::LOCK && !n.ends_with(".tmp")
        })
        .map(|p| (p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read(&p).unwrap()))
        .collect()
}

fn c1_key(d: &Path, name: &str, n: usize, seed: u8) -> Vec<u8> {
    let k: Vec<u8> = (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect();
    std::fs::write(d.join(name), &k).unwrap();
    crate::capsule::read_key(&d.join(name)).unwrap_or(k)
}

fn c1_content(o: &str) -> String {
    crate::log_tools::open(o).unwrap().open_latest().content_hash()
}

/// A brain after 3 files, exported to `cap.kore` in `kd`.
fn c1_brain(o: &str, extra: &str) -> (tempfile::TempDir, String, tempfile::TempDir, Vec<u8>) {
    let (_dir, folder) = setup(o, &format!("{P2_CTL}{extra}"));
    for k in 0..3 {
        std::fs::write(folder.path().join(format!("f{k}.csv")), idea_csv_b(200, k * 13, k >= 3)).unwrap();
    }
    let f = fwd(folder.path());
    run_live_with(o, &f, &hooks()).unwrap();
    let kd = tempfile::tempdir().unwrap();
    let key = c1_key(kd.path(), "key.bin", 32, 7);
    let v = crate::capsule::export(o, &kd.path().join("cap.kore"), &key).unwrap();
    assert!(v["files"].as_u64().unwrap() >= 3, "{v}");
    (folder, f, kd, key)
}

#[test]
fn c1_a_the_capsule_moves_the_brain_and_it_goes_on_the_same() {
    let (a, b) = ("live-c1a-src", "live-c1a-dst");
    safety::test_support::init();
    let _ = std::fs::remove_dir_all(safety::owner_dir(b));
    let (folder, f, kd, key) = c1_brain(a, "");
    let v = crate::capsule::import(b, &kd.path().join("cap.kore"), &key).unwrap();
    assert_eq!(v["from_owner"], a);
    assert_eq!(c1_home(a), c1_home(b), "byte-identical home");
    assert_eq!(c1_content(a), c1_content(b));
    assert_eq!(p2_digest(a), p2_digest(b));
    assert_eq!(report::replay(b, Some(&f)).unwrap()["mismatches"], 0);
    // both get the same 3 more files
    for k in 3..6 {
        std::fs::write(folder.path().join(format!("f{k}.csv")), idea_csv_b(200, k * 13, k >= 3)).unwrap();
    }
    run_live_with(a, &f, &hooks()).unwrap();
    run_live_with(b, &f, &hooks()).unwrap();
    let (da, db) = (p2_digest(a), p2_digest(b));
    assert!(da.contains("\nB "), "back-checks after the move: {da}");
    assert_eq!(da, db);
    assert_eq!(report::replay(b, Some(&f)).unwrap()["mismatches"], 0);
}

#[test]
fn c1_b_a_flipped_byte_is_refused_or_changes_nothing() {
    let a = "live-c1b-src";
    let (_folder, _f, kd, key) = c1_brain(a, "");
    let cap = std::fs::read(kd.path().join("cap.kore")).unwrap();
    let want = c1_home(a);
    let (mut refused, mut same) = (0, 0);
    for i in 0..300usize {
        let pos = i * cap.len() / 300;
        let mut c = cap.clone();
        c[pos] ^= 0x01;
        let p = kd.path().join(format!("t{i}.kore"));
        std::fs::write(&p, &c).unwrap();
        let o = format!("live-c1b-t{i}");
        let _ = std::fs::remove_dir_all(safety::owner_dir(&o));
        match crate::capsule::import(&o, &p, &key) {
            Err(_) => {
                assert!(!safety::owner_dir(&o).exists(), "flip at {pos}: refused but a home was written");
                refused += 1;
            }
            Ok(_) => {
                assert_eq!(c1_home(&o), want, "flip at {pos}: imported with different content");
                same += 1;
            }
        }
        let _ = std::fs::remove_dir_all(safety::owner_dir(&o));
    }
    eprintln!("C1b: bytes={} flips=300 refused={refused} identical={same} different=0", cap.len());
    assert_eq!(refused + same, 300);
}

#[test]
fn c1_c_d_e_wrong_key_short_key_no_signature_full_target_and_bad_paths_are_refused() {
    let a = "live-c1c-src";
    let (_folder, _f, kd, key) = c1_brain(a, "");
    let cap = kd.path().join("cap.kore");
    let gone = |o: &str| {
        let _ = std::fs::remove_dir_all(safety::owner_dir(o));
        o.to_string()
    };
    // C1c
    let other = c1_key(kd.path(), "other.bin", 32, 9);
    let o = gone("live-c1c-x");
    assert!(crate::capsule::import(&o, &cap, &other).unwrap_err().contains("signature"));
    assert!(!safety::owner_dir(&o).exists());
    std::fs::write(kd.path().join("short.bin"), vec![1u8; 31]).unwrap();
    assert!(crate::capsule::read_key(&kd.path().join("short.bin")).is_err());
    assert!(crate::capsule::import(&o, &cap, &key[..31]).is_err());
    assert!(crate::capsule::export(a, &kd.path().join("c2.kore"), &key[..31]).is_err());
    let mut rows = crate::kore_rows::read(&cap).unwrap();
    rows.pop();
    let nosig = kd.path().join("nosig.kore");
    crate::kore_rows::write(&nosig, &rows).unwrap();
    assert!(crate::capsule::import(&o, &nosig, &key).unwrap_err().contains("signature"));
    assert!(!safety::owner_dir(&o).exists());
    // the export never overwrites
    assert!(crate::capsule::export(a, &cap, &key).unwrap_err().contains("not overwritten"));
    // C1d: a target with files
    let before = c1_home(a);
    assert!(crate::capsule::import(a, &cap, &key).unwrap_err().contains("already has files"));
    assert_eq!(c1_home(a), before);
    // C1e: signed with the right key, holding a bad path
    for bad in ["../evil.txt", "/etc/evil", "C:/evil", "log/../../evil"] {
        let mut rows = crate::kore_rows::read(&cap).unwrap();
        rows[1]["path"] = Value::String(bad.into());
        let list: Vec<(String, u64, String)> =
            rows[1..rows.len() - 1].iter().map(|r| (r["path"].as_str().unwrap().to_string(), r["len"].as_u64().unwrap(), r["sha256"].as_str().unwrap().to_string())).collect();
        let sig = crate::capsule::hex(&crate::capsule::hmac_sha256(&key, crate::capsule::canonical(a, &list).as_bytes()));
        let n = rows.len();
        rows[n - 1]["hmac_sha256"] = Value::String(sig);
        let p = kd.path().join("bad.kore");
        let _ = std::fs::remove_file(&p);
        crate::kore_rows::write(&p, &rows).unwrap();
        assert!(crate::capsule::import(&o, &p, &key).unwrap_err().contains("unsafe path"), "{bad}");
        assert!(!safety::owner_dir(&o).exists());
    }
}

#[test]
fn c1_f_the_time_gap_is_noted_only_with_the_key() {
    for on in [false, true] {
        let o = if on { "live-c1f-on" } else { "live-c1f-off" };
        let (_dir, folder) = setup(o, if on { "live_note_gap = on\n" } else { "" });
        std::fs::write(folder.path().join("f0.csv"), csv(1, 60, &[])).unwrap();
        let f = fwd(folder.path());
        run_live_with(o, &f, &hooks()).unwrap();
        run_live_with(o, &f, &hooks()).unwrap();
        let gaps: Vec<String> = live_events(o).into_iter().filter(|e| e.tags.contains("live_gap")).map(|e| e.text).collect();
        if on {
            assert!(!gaps.is_empty() && gaps.len() <= 2, "{gaps:?}");
            assert!(gaps.iter().all(|t| t.starts_with("live gap secs=") && t.contains(" last=")), "{gaps:?}");
        } else {
            assert!(gaps.is_empty());
        }
        assert_eq!(report::replay(o, Some(&f)).unwrap()["mismatches"], 0);
    }
}

/// G1 (docs/live_design.md): the gap is measured from the newest event before the run, not from the run's own audit.
#[test]
fn g1_the_gap_starts_at_the_newest_event_before_the_run() {
    let o = "live-g1";
    let (_dir, folder) = setup(o, "live_note_gap = on
");
    std::fs::write(folder.path().join("f0.csv"), csv(1, 60, &[])).unwrap();
    let f = fwd(folder.path());
    run_live_with(o, &f, &hooks()).unwrap();
    let before = events(o).0.last().unwrap().recorded_at.clone();
    // timestamps have whole seconds: wait so that the second run's own events get a later time than `before`
    std::thread::sleep(std::time::Duration::from_millis(1100));
    run_live_with(o, &f, &hooks()).unwrap();
    let evs = events(o).0;
    let gap = evs.iter().rev().find(|e| e.tags.contains("live_gap")).expect("a gap note").text.clone();
    assert!(gap.ends_with(&format!(" last={before}")), "{gap} (newest event before the run: {before})");
    assert_eq!(report::replay(o, Some(&f)).unwrap()["mismatches"], 0);
}

// ─── C3 (docs/live_design.md): signed hand-edited files ──────────────────────────────────────────────────────

fn c3_key(p: Option<&Path>) {
    crate::signed::TEST_KEY.with(|k| *k.borrow_mut() = p.map(|x| x.to_path_buf()));
}

fn c3_allow(o: &str) -> (bool, String) {
    let d = authorize::authorize(o, authorize::BEING_ACTOR, "live_watch", &serde_json::json!({}));
    (d.outcome == authorize::Outcome::Allow, d.reason)
}

#[test]
fn c3_signed_hand_files_catch_a_change_made_outside_the_tools() {
    let o = "live-c3";
    let (dir, folder) = setup(o, "");
    std::fs::write(folder.path().join("f0.csv"), csv(1, 60, &[])).unwrap();
    let f = fwd(folder.path());
    let kd = tempfile::tempdir().unwrap();
    let key = c1_key(kd.path(), "sign.bin", 32, 3);
    let kp = kd.path().join("sign.bin");
    // C3a: switch off, the old behaviour
    c3_key(None);
    assert!(c3_allow(o).0);
    run_live_with(o, &f, &hooks()).unwrap();
    // C3d: switch on, nothing signed yet: deny all, the run does not start
    c3_key(Some(&kp));
    let (ok, why) = c3_allow(o);
    assert!(!ok && why.contains("signature"), "{why}");
    assert!(run_live_with(o, &f, &hooks()).unwrap_err().contains("signature"));
    // C3b: signed: as before
    std::fs::write(dir.join("thinker.txt"), "command = C:/nothing/here.exe\n").unwrap();
    let v = crate::signed::sign(o, &key).unwrap();
    assert_eq!(v["signed"], serde_json::json!(["autonomy_policy.txt", "controller.txt", "thinker.txt"]), "{v}");
    assert!(c3_allow(o).0);
    run_live_with(o, &f, &hooks()).unwrap();
    // C3c: one change outside the tools, per file
    let pol = std::fs::read(dir.join("autonomy_policy.txt")).unwrap();
    std::fs::write(dir.join("autonomy_policy.txt"), [pol.clone(), b"talk_voice\n".to_vec()].concat()).unwrap();
    let (ok, why) = c3_allow(o);
    assert!(!ok && why.contains("changed after it was signed"), "{why}");
    std::fs::write(dir.join("autonomy_policy.txt"), &pol).unwrap();
    assert!(c3_allow(o).0);
    let ctl = std::fs::read(dir.join("controller.txt")).unwrap();
    std::fs::write(dir.join("controller.txt"), [ctl.clone(), b"# x\n".to_vec()].concat()).unwrap();
    assert!(run_live_with(o, &f, &hooks()).unwrap_err().contains("signature"));
    assert!(crate::being_v2_tools::load_controller_text(o).is_none());
    std::fs::write(dir.join("controller.txt"), &ctl).unwrap();
    run_live_with(o, &f, &hooks()).unwrap();
    let e = crate::chat::thinker_cmd::load_config(o).unwrap_err();
    assert!(!e.contains("signature"), "signed thinker: only its own problem (no such command): {e}");
    std::fs::write(dir.join("thinker.txt"), "command = C:/other/evil.exe\n").unwrap();
    assert!(crate::chat::thinker_cmd::load_config(o).unwrap_err().contains("changed after it was signed"));
    // C3e: present but not signed; a signed file deleted
    std::fs::write(dir.join("advisor.txt"), "command = C:/nothing/here.exe\n").unwrap();
    assert!(crate::chat::thinker_cmd::load_config_file(o, "advisor.txt").unwrap_err().contains("not in the signed list"));
    std::fs::remove_file(dir.join("thinker.txt")).unwrap();
    assert!(crate::chat::thinker_cmd::load_config(o).unwrap().is_none());
    // C3d: wrong key, short key, key inside the data root
    let other = kd.path().join("other.bin");
    c1_key(kd.path(), "other.bin", 32, 99);
    c3_key(Some(&other));
    let (ok, why) = c3_allow(o);
    assert!(!ok && why.contains("does not match the key"), "{why}");
    std::fs::write(kd.path().join("short.bin"), vec![5u8; 31]).unwrap();
    c3_key(Some(&kd.path().join("short.bin")));
    assert!(!c3_allow(o).0);
    let inside = safety::data_root().join("c3-key-inside.bin");
    std::fs::write(&inside, &key).unwrap();
    c3_key(Some(&inside));
    let (ok, why) = c3_allow(o);
    assert!(!ok && why.contains("inside the data root"), "{why}");
    // C3f: reserved for tools; another owner name needs its own signature
    assert!(safety::safe_path(o, crate::signed::SIGNED_FILE).unwrap_err().contains("reserved"));
    c3_key(Some(&kp));
    let o2 = "live-c3-copy";
    let d2 = safety::owner_dir(o2);
    let _ = std::fs::remove_dir_all(&d2);
    std::fs::create_dir_all(&d2).unwrap();
    for n in ["autonomy_policy.txt", "controller.txt", crate::signed::SIGNED_FILE] {
        std::fs::copy(dir.join(n), d2.join(n)).unwrap();
    }
    let (ok, why) = c3_allow(o2);
    assert!(!ok && why.contains("does not match the key"), "{why}");
    crate::signed::sign(o2, &key).unwrap();
    assert!(c3_allow(o2).0);
    c3_key(None);
}

// ─── K1a: every file of the owner directory is KORE, except the hand-edited ones and log/MANIFEST (until K1c) ─

#[test]
fn k1a_after_live_runs_the_owner_directory_holds_only_kore_files() {
    let o = "live-k1a";
    let (dir, _fo, f) = p2_setup(o, "live_finish_pending = on\nlive_note_gap = on\n");
    run_live_with(o, &f, &hooks()).unwrap();
    run_live_with(o, &f, &hooks()).unwrap();
    let mut all = vec![];
    walk(&dir, &mut all);
    assert!(all.len() > 10);
    let bad: Vec<String> = all
        .iter()
        .map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"))
        .filter(|r| !r.ends_with(".kore") && r != "log/MANIFEST" && !safety::HAND_EDITED_FILES.contains(&r.as_str()))
        .collect();
    assert!(bad.is_empty(), "not KORE: {bad:?}");
}

/// FC (docs/live_design.md): the owner corrects an earlier answer with a new event; the credit moves, the log replays.
#[test]
fn fc_owner_correction_replaces_the_standing_answer_and_the_log_replays() {
    let o = "live-fc";
    let (dir, folder) = setup(o, "live_questions_per_day = 10\n");
    let f = folder.path();
    for i in 1..=4 {
        std::fs::write(f.join(format!("d{i}.csv")), csv(i, 400, &[])).unwrap();
    }
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    std::fs::write(f.join("d5.csv"), csv(5, 400, &[7, 99])).unwrap();
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    let st = run::fold(o).unwrap();
    let mut fs: Vec<_> = st.findings.values().filter(|x| x.family == "sum:total").cloned().collect();
    fs.sort_by_key(|x| x.row);
    assert_eq!(fs.len(), 2);
    let code = fs[0].code.clone();
    assert!(report::feedback(o, &fs[0].id, "wrong", "fine").unwrap().contains("recorded"));
    // FC1: key off -> refused, nothing written
    let n0 = live_events(o).len();
    let e = report::correct(o, &fs[0].id, "right", "").unwrap_err();
    assert!(e.contains("live_allow_correction"), "{e}");
    assert_eq!(live_events(o).len(), n0);
    let ctl = std::fs::read_to_string(dir.join("controller.txt")).unwrap();
    std::fs::write(dir.join("controller.txt"), format!("{ctl}live_allow_correction = on\n")).unwrap();
    // FC3: unanswered, same verdict, KILL
    assert!(report::correct(o, &fs[1].id, "right", "").unwrap_err().contains("no answer"));
    assert!(report::correct(o, &fs[0].id, "wrong", "").unwrap_err().contains("already answered wrong"));
    assert!(report::correct(o, &fs[0].id, "maybe", "").is_err());
    std::fs::write(dir.join("KILL"), "").unwrap();
    assert!(report::correct(o, &fs[0].id, "right", "").unwrap_err().contains("KILL"));
    std::fs::remove_file(dir.join("KILL")).unwrap();
    assert_eq!(live_events(o).len(), n0);
    let st = run::fold(o).unwrap();
    assert_eq!(st.fb_of(&code), (0, 1));
    let old_event = st.answers[&fs[0].id].event_id.clone();
    // FC1: wrong -> right moves the rule's feedback 0/1 -> 1/0; every id of that answer shows the new verdict
    assert!(report::correct(o, &fs[0].id, "right", "flag is correct").unwrap().contains("wrong -> right"));
    let st = run::fold(o).unwrap();
    assert_eq!(st.fb_of(&code), (1, 0));
    assert_eq!(st.corrections, 1);
    let a = &st.answers[&fs[0].id];
    assert_eq!((a.verdict.as_str(), a.note.as_str()), ("right", "flag is correct"));
    for q in st.questions.values().filter(|q| q.kind == "finding" && q.target == fs[0].id) {
        if let Some(x) = st.answers.get(&q.id) {
            assert_eq!(x.verdict, "right");
        }
    }
    // FC3: a correction whose `replaces` is not the standing answer changes nothing
    let stale = format!("live correction target={} verdict=wrong replaces={old_event} author=owner nonce=x\nnote: stale", fs[0].id);
    run::commit(o, vec![run::ev(OWNER_SOURCE, "outcome", stale, vec!["live".into(), "live_correction".into()])], vec![]).unwrap();
    let st = run::fold(o).unwrap();
    assert_eq!(st.fb_of(&code), (1, 0));
    assert_eq!(st.corrections, 1);
    // FC2: a random unflagged-row answer: right -> wrong raises the miss count, back to right lowers it again
    let rq = st.questions.values().find(|q| q.random && !st.answers.contains_key(&q.id)).expect("a random question").id.clone();
    report::feedback(o, &rq, "right", "").unwrap();
    let m0 = run::fold(o).unwrap().random_missed;
    report::correct(o, &rq, "wrong", "should be flagged").unwrap();
    assert_eq!(run::fold(o).unwrap().random_missed, m0 + 1);
    report::correct(o, &rq, "right", "").unwrap();
    let st = run::fold(o).unwrap();
    assert_eq!(st.random_missed, m0);
    assert_eq!(st.corrections, 3);
    // FC4: one more step, then the replay re-derives every decision: 0 mismatches
    run_live_with(o, &fwd(f), &hooks()).unwrap();
    let v = report::replay(o, None).unwrap();
    assert_eq!(v["mismatches"], 0, "{v}");
}

// ─── L1 (docs/live_design.md): an owner answer counts for every form of the family that the row breaks ────────

/// L1: 3000 rows, loc = r % 100 + 2 (loc 265 at r % 100 = 50), x = 5.00; `k` >= 4 breaks x = 30.00 on the
/// first three loc 265 rows (the exception "unless loc in {265}" is born); `odd` also breaks row 7 (loc 9).
fn l1_csv(k: usize, odd: bool) -> String {
    let mut s = String::from("id,loc,x\n");
    let mut seen = 0;
    for r in 0..3000usize {
        let loc = if r % 100 == 50 { 265 } else { r % 100 + 2 };
        let mut big = odd && r == 7;
        if k >= 4 && loc == 265 && seen < 3 {
            seen += 1;
            big = true;
        }
        s.push_str(&format!("{},{loc},{}\n", k * 10_000 + r, if big { "30.00" } else { "5.00" }));
    }
    s
}

/// L1a and L1d through the gate (Day4 shape): the plain threshold is accepted, its exception idea replaces it, the
/// owner (a synthetic test answer) says "wrong" on row 7, which both break. Key off: the plain form wins back
/// (unchanged). Key on: no form that breaks on row 7 is chosen unless its precision is >= 0.9. Both logs replay.
#[test]
fn l1_through_the_gate_the_answered_row_is_not_flagged_again_with_the_key_and_the_log_replays() {
    let mut fam_of = vec![];
    for on in [false, true] {
        let o = if on { "live-l1-on" } else { "live-l1-off" };
        let (dir, folder) = setup(o, &format!("live_idea_search = on\nlive_idea_sets = on\nlive_family_feedback = {}\n", if on { "on" } else { "off" }));
        let f = fwd(folder.path());
        let acc = |o: &str| run::fold(o).unwrap().accepted.get("thr:x").map(|a| a.code.clone()).unwrap_or_default();
        for k in 0..4 {
            std::fs::write(folder.path().join(format!("f{k}.csv")), l1_csv(k, false)).unwrap();
        }
        run_live_with(o, &f, &hooks()).unwrap();
        assert_eq!(acc(o), "thr|x|500", "the plain threshold first");
        for k in 4..8 {
            std::fs::write(folder.path().join(format!("f{k}.csv")), l1_csv(k, false)).unwrap();
        }
        run_live_with(o, &f, &hooks()).unwrap();
        let x = acc(o);
        assert!(x.starts_with("idea|out:loc:") && x.contains("265") && x.ends_with("|thr~x~500"), "its exception idea after it: {x}");
        std::fs::write(folder.path().join("f8.csv"), l1_csv(8, true)).unwrap();
        run_live_with(o, &f, &hooks()).unwrap();
        let st = run::fold(o).unwrap();
        let fid = st.findings.values().find(|v| v.family == "thr:x" && v.row == 7 && v.code == x).map(|v| v.id.clone()).expect("a finding of the exception on row 7");
        assert!(report::feedback(o, &fid, "wrong", "the row is fine").unwrap().contains("recorded"));
        std::fs::write(folder.path().join("f9.csv"), l1_csv(9, false)).unwrap();
        run_live_with(o, &f, &hooks()).unwrap();
        let st = run::fold(o).unwrap();
        let now = acc(o);
        let t = super::learn::row_table(st.finding_rows.get(&fid).unwrap()).unwrap();
        let breaks = |c: &str| super::forms::Form::from_code(c).and_then(|g| super::forms::bind(&g, &t)).map_or(false, |b| b.eval(&t, 0).1);
        assert!(breaks("thr|x|500") && breaks(&x));
        if on {
            let (r, w) = st.fb_of_with(&now, true);
            assert!(now.is_empty() || !breaks(&now) || (r + w > 0 && r * 10 >= 9 * (r + w)), "L1a: {now} breaks on the answered row with {r}+/{w}-");
            assert_eq!(st.fb_of_with("thr|x|500", true), (0, 1));
            assert_eq!(st.fb_of("thr|x|500"), (0, 0));
            assert!(st.history.iter().any(|(_, d, _)| d.action == "replace" && d.old == x), "{:?}", st.history.iter().map(|h| &h.1).collect::<Vec<_>>());
        } else {
            assert_eq!(now, "thr|x|500", "key off: the decision is the same as before (the plain form wins back)");
        }
        let r = report::replay(o, Some(&f)).unwrap();
        assert_eq!(r["mismatches"], 0, "L1d: {r}");
        eprintln!("L1 gate test, key {}: family thr:x now {now}", if on { "on" } else { "off" });
        fam_of.push(now);
        no_json(&dir);
    }
    assert_ne!(fam_of[0], fam_of[1]);
}

// ─── S3 (docs/live_design.md): `live_parallel_check`, a faster file check with the same results ──────────────────

/// One run of an S3 sequence, in a later second than the run before: two runs ending in the same second write the
/// same `live gap` text in the same second, which the log keeps once (event ids are content hashes), so the log
/// would depend on the speed of the run, not on the key.
fn s3_run(o: &str, f: &str) -> Value {
    std::thread::sleep(std::time::Duration::from_millis(1100));
    run_live_with(o, f, &hooks()).unwrap()
}

/// One S3 sequence: 10 files, one with broken sums, a synthetic "wrong" test answer on two of its findings, 4 more files,
/// then one more run with nothing new (the cached fold on files already seen). Returns the log digest, the replay
/// output, the P2 digest and a summary.
fn s3_sequence(o: &str, folder: &tempfile::TempDir, on: bool) -> (String, String, String, String) {
    s3_sequence_keys(o, folder, &format!("live_parallel_check = {}\n", if on { "on" } else { "off" }))
}

/// The S3 sequence with the given extra controller lines (`keys`, each ending in a newline).
fn s3_sequence_keys(o: &str, folder: &tempfile::TempDir, keys: &str) -> (String, String, String, String) {
    let (dir, other) = setup(o, "");
    drop(other);
    // both sides use the same owner name and the same folder path (both are in the authorize audit and the log)
    for e in std::fs::read_dir(folder.path()).unwrap().flatten() {
        std::fs::remove_file(e.path()).unwrap();
    }
    let f = fwd(folder.path());
    let ctl = format!("live_watch = on\nlive_folder = {f}\nlive_max_polls = 1\nlive_poll_secs = 5\n{P2_CTL}live_finish_pending = on\nlive_learn_from_wrong = on\nlive_note_gap = on\n{keys}");
    std::fs::write(dir.join("controller.txt"), ctl).unwrap();
    for k in 0..6 {
        std::fs::write(folder.path().join(format!("f{k}.csv")), idea_csv_b(200, k * 13, k >= 3)).unwrap();
    }
    for i in 1..=4 {
        std::fs::write(folder.path().join(format!("d{i}.csv")), csv(i, 400, &[])).unwrap();
    }
    s3_run(o, &f);
    std::fs::write(folder.path().join("d5.csv"), csv(5, 400, &[7, 99, 150])).unwrap();
    s3_run(o, &f);
    let st = run::fold(o).unwrap();
    let mut by: std::collections::BTreeMap<(String, String), Vec<String>> = Default::default();
    for x in st.findings.values() {
        by.entry((x.sha.clone(), x.code.clone())).or_default().push(x.id.clone());
    }
    let ids = by.into_values().find(|v| v.len() >= 2).expect("a rule with two findings in one file");
    for id in ids.iter().take(2) {
        assert!(report::feedback(o, id, "wrong", "test answer").unwrap().contains("recorded"));
    }
    for k in 6..9 {
        std::fs::write(folder.path().join(format!("f{k}.csv")), idea_csv_b(200, k * 13, k != 7)).unwrap();
    }
    std::fs::write(folder.path().join("d6.csv"), csv(6, 400, &[5])).unwrap();
    s3_run(o, &f);
    let v = s3_run(o, &f);
    assert_eq!(v["files"], 0, "{v}");
    let r = report::replay(o, Some(&f)).unwrap();
    let st = run::fold(o).unwrap();
    let tags = |t: &str| live_events(o).iter().filter(|e| e.tags.split(',').any(|x| x == t)).count();
    let sum = format!("files={} findings={} questions={} steps={} accepted={} backchecks={} wrongideas={} decides={}", st.files.len(), st.findings.len(), st.questions.len(), st.steps, st.accepted.len(), tags("live_backcheck"), tags("live_wrongidea"), tags("live_decide"));
    no_json(&dir);
    (super::s3_bench::log_digest(o).1, r.to_string(), p2_digest(o), sum)
}

/// S3a and S3b: with `live_parallel_check` on, the log content (times and run-only values left out), the replay
/// output, the findings, decisions and questions are the same as with the key off; the key-on log replays with 0
/// mismatches (the replay checks it with the sequential code).
#[test]
fn s3_parallel_check_gives_the_same_log_and_the_log_replays() {
    let folder = tempfile::tempdir().unwrap();
    let off = s3_sequence("live-s3", &folder, false);
    let on = s3_sequence("live-s3", &folder, true);
    eprintln!("S3a: off {} | on {}", off.3, on.3);
    for x in ["findings=0 ", "questions=0 ", "backchecks=0 ", "wrongideas=0 "] {
        assert!(!off.3.contains(x), "the sequence must exercise this: {x} in {}", off.3);
    }
    assert_eq!(off.3, on.3);
    assert_eq!(off.2, on.2, "S3a: findings, rules, evidence");
    assert_eq!(off.1, on.1, "S3a: replay output");
    let first = off.0.lines().zip(on.0.lines()).find(|(a, b)| a != b).map(|(a, b)| format!("off {a} | on {b}")).unwrap_or_else(|| format!("lines {} vs {}", off.0.lines().count(), on.0.lines().count()));
    let h = |s: &str| crate::versioned::sha256_hex(&[s.as_bytes()]);
    eprintln!("S3a: log digest off {} on {} ({} lines)", &h(&off.0)[..16], &h(&on.0)[..16], off.0.lines().count());
    assert!(off.0 == on.0, "S3a: log digest differs: {first}");
    let r: Value = serde_json::from_str(&on.1).unwrap();
    assert_eq!(r["mismatches"], 0, "S3b: {r}");
    assert!(r["decisions"].as_u64().unwrap() > 0 && r["findings"].as_u64().unwrap() > 0, "{r}");
}

/// S3: the parallel check is the same value as the sequential one on the tables and states of a sequence.
#[test]
fn s3_parallel_check_table_is_the_same_value() {
    safety::test_support::init();
    let mut st = State::default();
    for k in 0..6usize {
        let t = super::table::parse_csv(idea_csv_b(200, k * 13, k >= 2).as_bytes(), 1000).unwrap();
        for (idea, sets) in [(false, false), (true, false), (true, true)] {
            let a = super::check_table_par(&st, &t, "s", "2026-12-09", 100, 10, true, true, true, idea, sets, false);
            let b = super::check_table_par(&st, &t, "s", "2026-12-09", 100, 10, true, true, true, idea, sets, true);
            assert_eq!(a, b, "file {k} idea {idea} sets {sets}");
            assert_eq!(a, super::check_table_sets(&st, &t, "s", "2026-12-09", 100, 10, true, true, true, idea, sets));
        }
        // fold the file in so the next check sees accepted rules and evidence
        let c = super::check_table_sets(&st, &t, "s", "2026-12-09", 100, 10, false, false, false, true, true);
        let ev = EventRow { event_id: format!("e{k}"), occurred_at: String::new(), recorded_at: String::new(), source: SOURCE.into(), kind: "note".into(), text: run::file_text(&format!("sha{k}"), "csv", "f.csv", &t, &c, 100, 10, Some(st.n_live)), tags: "live,live_file,day:2026-12-09".into(), redacted: false };
        st.apply(&ev, &Default::default());
        for d in st.decide(200) {
            let _ = d;
        }
    }
    let t = super::table::parse_csv(idea_csv_b(200, 7, true).as_bytes(), 1000).unwrap();
    let mut broken = std::collections::BTreeMap::new();
    let cats = super::forms::categories(&t);
    for f in super::forms::propose(&t, &cats) {
        let Some(b) = super::forms::bind(&f, &t) else { continue };
        let (mut n, mut rows) = (0u64, vec![]);
        for r in 0..t.rows {
            let (a, x) = b.eval(&t, r);
            n += a as u64;
            if x {
                rows.push(r);
            }
        }
        if !rows.is_empty() {
            broken.insert(f.code(), (n, rows));
        }
    }
    assert!(!broken.is_empty());
    for sets in [false, true] {
        let a = super::own_ideas_with(&t, &cats, &broken, sets);
        assert!(!a.is_empty());
        assert_eq!(a, super::own_ideas_par(&t, &cats, &broken, sets));
    }
}

// ─── LB (docs/live_design.md): batched commits in the live loop ─────────────────────────────────────────────

const LB_CTL: &str = "live_idea_search = on\nlive_robust_evidence = on\nlive_idea_sets = on\nlive_idea_backcheck = on\nlive_learn_from_wrong = on\nlive_finish_pending = on\n";

/// Drop the value of `key=` up to the next whitespace (random or timing fields by design).
fn lb_strip(s: &str, key: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(key) {
        out.push_str(&rest[..i + key.len()]);
        rest = &rest[i + key.len()..];
        let j = rest.find(char::is_whitespace).unwrap_or(rest.len());
        out.push('_');
        rest = &rest[j..];
    }
    out.push_str(rest);
    out
}

/// LBa: the content of a live home with timestamps left out and every event or revision id mapped to its position.
fn lb_content(o: &str) -> String {
    let (ev, rv) = events(o);
    let causes: Vec<crate::versioned::CauseRow> = {
        let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        crate::log_tools::open(o).unwrap().open_latest().rows()
    };
    // the log keeps causes sorted by id (a hash over occurred_at): compare them as sorted positions
    let at: std::collections::HashMap<&str, usize> = ev.iter().enumerate().map(|(i, e)| (e.event_id.as_str(), i)).collect();
    let mut s = String::new();
    for e in ev.iter().filter(|e| e.source == SOURCE || e.source == OWNER_SOURCE) {
        s.push_str(&format!("EV {} {} {} {} {}\n", e.event_id, e.source, e.kind, e.tags, lb_strip(&lb_strip(&e.text, "nonce="), "wall_ms=")));
    }
    for r in &rv {
        let mut c: Vec<usize> = causes.iter().filter(|c| c.rev_id == r.rev_id).map(|c| at.get(c.event_id.as_str()).copied().unwrap_or(usize::MAX)).collect();
        c.sort();
        s.push_str(&format!("RV {} {} {} {} {} {} {:?} {:?}\n", r.rev_id, r.entity_type, r.key, r.stance, r.confidence, r.rationale, r.supersedes, r.author));
        s.push_str(&format!("RC {:?}\n", c));
    }
    let st = run::fold(o).unwrap();
    s.push_str(&p2_digest(o));
    for (step, d, rev) in &st.history {
        s.push_str(&format!("H {step} {d:?} {rev}\n"));
    }
    for q in st.questions.values() {
        s.push_str(&format!("Q {} {} {} {} {} {} {} {:?} {:?} {:?} {:?}\n", q.id, q.event_id, q.kind, q.random, q.target, q.sha, q.row, q.firing, q.rules, q.text, q.row_text));
    }
    for f in st.findings.values() {
        s.push_str(&format!("FD {} {} {} {} {} {} {} {}\n", f.id, f.event_id, f.sha, f.row, f.family, f.code, f.rev, f.day));
    }
    for (k, a) in &st.answers {
        s.push_str(&format!("AN {k} {} {}\n", a.event_id, a.verdict));
    }
    s.push_str(&format!("N steps={} n_live={} backchecks={} wrong_done={:?}\n", st.steps, st.n_live, st.backchecks, st.wrong_done));
    // ids last, the longest first (no id is replaced inside a longer one)
    let mut ids: Vec<(String, String)> = ev.iter().enumerate().map(|(i, e)| (e.event_id.clone(), format!("E{i}"))).collect();
    ids.extend(rv.iter().enumerate().map(|(i, r)| (r.rev_id.clone(), format!("V{i}"))));
    ids.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    for (id, p) in ids {
        if !id.is_empty() {
            s = s.replace(&id, &p);
        }
    }
    s
}

/// LBa steps (L1 files): f0..f4 (the plain threshold is accepted after f0..f3 and breaks on f4), a synthetic test
/// "wrong" answer on two findings of one rule in one file, then f5, f6 (wrong-answer ideas and back-checks).
/// Both homes watch the same folder path (`shared`, emptied first), since the run start text names its hash.
fn lb_steps(o: &str, extra: &str, shared: &Path) -> (String, u64) {
    let (dir, _own) = setup(o, &format!("{LB_CTL}{extra}"));
    let _ = std::fs::remove_dir_all(shared);
    std::fs::create_dir_all(shared).unwrap();
    let f = fwd(shared);
    std::fs::write(dir.join("controller.txt"), format!("live_watch = on\nlive_folder = {f}\nlive_max_polls = 1\nlive_poll_secs = 5\n{LB_CTL}{extra}")).unwrap();
    run::SAVES.with(|s| s.set(0));
    for k in 0..5 {
        std::fs::write(shared.join(format!("f{k}.csv")), l1_csv(k, false)).unwrap();
    }
    assert_eq!(run_live_with(o, &f, &hooks()).unwrap()["files"], 5);
    let st = run::fold(o).unwrap();
    let mut by: std::collections::BTreeMap<(String, String), Vec<String>> = Default::default();
    for x in st.findings.values() {
        by.entry((x.sha.clone(), x.code.clone())).or_default().push(x.id.clone());
    }
    let two = by.values().find(|v| v.len() >= 2).expect("two findings of one rule in one file").clone();
    for id in &two[..2] {
        assert!(report::feedback(o, id, "wrong", "synthetic test answer").unwrap().contains("recorded"));
    }
    for k in 5..7 {
        std::fs::write(shared.join(format!("f{k}.csv")), l1_csv(k, false)).unwrap();
    }
    assert_eq!(run_live_with(o, &f, &hooks()).unwrap()["files"], 2);
    let saves = run::SAVES.with(|s| s.get());
    (f, saves)
}

#[test]
fn lb_a_b_key_on_gives_the_same_content_order_and_ids_as_key_off_and_replays() {
    super::batch::GIVEN.with(|g| g.borrow_mut().clear());
    super::batch::STORED.with(|g| g.borrow_mut().clear());
    super::batch::COMMITS.with(|c| c.set(0));
    super::batch::POINTS.with(|p| p.borrow_mut().clear());
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("watched");
    let (_, saves_off) = lb_steps("live-lb-off", "", &shared);
    assert!(super::batch::GIVEN.with(|g| g.borrow().is_empty()), "key off: nothing is kept");
    let (f1, saves_on) = lb_steps("live-lb-on", "live_batch_commit = on\n", &shared);
    let (off, on) = (lb_content("live-lb-off"), lb_content("live-lb-on"));
    assert!(on.contains("live_wrongidea") && on.contains("live_backcheck") && on.contains("live_decide") && on.contains("live_question"), "all steps happen");
    if off != on {
        let d = off.lines().zip(on.lines()).find(|(a, b)| a != b).map(|(a, b)| format!("off {a}\non  {b}")).unwrap_or_else(|| format!("lines {} vs {}", off.lines().count(), on.lines().count()));
        panic!("LBa: key on differs from key off:\n{d}");
    }
    // the ids the reads saw are the ids the log stored, and each is in the log
    let (given, stored) = (super::batch::GIVEN.with(|g| g.borrow().clone()), super::batch::STORED.with(|g| g.borrow().clone()));
    assert!(!given.is_empty());
    assert_eq!(given, stored, "LBa: kept ids = stored ids");
    let ids: std::collections::HashSet<String> = events("live-lb-on").0.into_iter().map(|e| e.event_id).collect();
    assert!(given.iter().all(|i| ids.contains(i)));
    // LBb
    let r = report::replay("live-lb-on", Some(&f1)).unwrap();
    assert_eq!(r["mismatches"], 0, "LBb: {r}");
    let commits = super::batch::COMMITS.with(|c| c.get());
    let points = super::batch::POINTS.with(|p| p.borrow().clone());
    // one per checked file, and one for the S3 wrong-answer search, which runs before the already seen f0 of
    // the second run (no file event; key off saves the same events there)
    assert_eq!(commits, 7 + 1 + points.len() as u64, "one batched commit per checked file plus the flush points {points:?}");
    eprintln!("LB numbers (test home, 7 files): saves key off {saves_off}, key on {saves_on} ({commits} batched commits, flush points {points:?})");
    assert!(saves_on < saves_off);
}

#[test]
fn lb_c_a_crash_before_the_batched_commit_leaves_the_log_and_the_file_is_checked_once_on_restart() {
    let ctl = "live_batch_commit = on\n";
    // reference: the same files without a crash
    let (_d, _fo, f) = p2_setup("live-lbc-ref", ctl);
    p2_run("live-lbc-ref", &f, None);
    let want = p2_digest("live-lbc-ref");
    let o = "live-lbc";
    let (_d2, _fo2, f2) = p2_setup(o, ctl);
    super::batch::CRASH.with(|c| c.set(true));
    let r = run_live_with(o, &f2, &hooks());
    super::batch::CRASH.with(|c| c.set(false));
    assert!(r.is_err(), "the crash ends the run: {r:?}");
    let (ev, _) = events(o);
    assert!(!ev.iter().any(|e| e.source == SOURCE && e.tags.split(',').any(|t| t != "live" && t != "live_run" && !t.starts_with("day:"))), "no event of the file is in the log");
    {
        let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        crate::log_tools::open(o).unwrap().verify().unwrap();
    }
    let v = run_live_with(o, &f2, &hooks()).unwrap();
    assert_eq!(v["files"], 6, "{v}");
    let (ev, _) = events(o);
    let mut per: std::collections::BTreeMap<String, usize> = Default::default();
    for e in ev.iter().filter(|e| e.source == SOURCE && e.tags.split(',').any(|t| t == "live_file")) {
        *per.entry(e.text.lines().next().unwrap_or("").to_string()).or_default() += 1;
    }
    assert_eq!(per.len(), 6);
    assert!(per.values().all(|n| *n == 1), "each file checked exactly once: {per:?}");
    assert_eq!(report::replay(o, Some(&f2)).unwrap()["mismatches"], 0);
    assert_eq!(p2_digest(o), want);
}

#[test]
fn lb_c_p2_power_cut_at_every_save_with_the_key_on_ends_like_the_run_without_a_cut() {
    let (saves, bad) = p2_sweep("lb", "live_finish_pending = on\nlive_batch_commit = on\n");
    assert!(saves >= 6, "{saves}");
    assert!(bad.is_empty(), "{bad:#?}");
}

// ─── Day6 merge (docs/live_design.md "Day6 merge"): `live_parallel_check` and `live_batch_commit` together ─────────

/// With both keys on, the S3 fold cache must not hide the saves kept for the batch (the MANIFEST is unchanged until
/// the batch commits): the same S3 sequence gives the same log, replay output, P2 digest and summary as both keys
/// off, and the key-on log replays with 0 mismatches.
#[test]
fn day6_parallel_check_and_batch_commit_together_give_the_same_log_as_both_off() {
    let folder = tempfile::tempdir().unwrap();
    let off = s3_sequence_keys("live-d6m", &folder, "live_parallel_check = off\nlive_batch_commit = off\n");
    let on = s3_sequence_keys("live-d6m", &folder, "live_parallel_check = on\nlive_batch_commit = on\n");
    eprintln!("Day6 merge: off {} | on {}", off.3, on.3);
    for x in ["findings=0 ", "questions=0 ", "backchecks=0 ", "wrongideas=0 "] {
        assert!(!off.3.contains(x), "the sequence must exercise this: {x} in {}", off.3);
    }
    assert_eq!(off.3, on.3);
    assert_eq!(off.2, on.2, "findings, rules, evidence");
    assert_eq!(off.1, on.1, "replay output");
    let first = off.0.lines().zip(on.0.lines()).find(|(a, b)| a != b).map(|(a, b)| format!("off {a} | on {b}")).unwrap_or_else(|| format!("lines {} vs {}", off.0.lines().count(), on.0.lines().count()));
    assert!(off.0 == on.0, "log digest differs: {first}");
    let r: Value = serde_json::from_str(&on.1).unwrap();
    assert_eq!(r["mismatches"], 0, "{r}");
    assert!(r["decisions"].as_u64().unwrap() > 0 && r["findings"].as_u64().unwrap() > 0, "{r}");
}
