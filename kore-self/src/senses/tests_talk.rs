//! Tests of T1 voice output through the real gate (controller, KILL, authorize; temp homes, a recording voice).

use super::talk::{self, say_questions, speakable, Spoken, Voice, SAID};
use crate::authorize;
use crate::live::run::{self, run_live_with, Hooks};
use crate::live::table;
use crate::safety;
use std::cell::RefCell;
use std::path::{Path, PathBuf};

fn plenty(_: &Path) -> Option<u64> {
    Some(1_000_000)
}
fn nothing(_: &str) {}

/// Records what it was asked to say; with `kill_on_first`, creates the KILL file and waits for `stop`.
struct Fake {
    said: RefCell<Vec<String>>,
    kill_on_first: Option<PathBuf>,
}

impl Voice for Fake {
    fn speak(&self, text: &str, stop: &dyn Fn() -> bool) -> Spoken {
        self.said.borrow_mut().push(text.to_string());
        if let Some(k) = &self.kill_on_first {
            std::fs::write(k, "stop").unwrap();
            for _ in 0..100 {
                if stop() {
                    return Spoken::Stopped;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            return Spoken::Failed("stop was never seen".into());
        }
        Spoken::Done
    }
}

fn fake() -> Fake {
    Fake { said: RefCell::new(vec![]), kill_on_first: None }
}

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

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
        s.push_str(&format!("{},{},{},{},{},{},{}\n", seed * 10_000 + r as u64, table::ts_text(t0), table::ts_text(t1), table::dec2_text(a as i64), table::dec2_text(f as i64), table::dec2_text(tot as i64), 1 + (x >> 50) % 3));
    }
    s
}

/// An owner whose live log has open questions; `talk` = extra controller lines, `policy` = autonomy policy.
fn setup(owner: &str, talk: &str, policy: &str) -> (PathBuf, tempfile::TempDir) {
    safety::test_support::init();
    let dir = safety::owner_dir(owner);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("autonomy_policy.txt"), "[L2]\nlive_watch\n").unwrap();
    let folder = tempfile::tempdir().unwrap();
    let live = format!("live_watch = on\nlive_folder = {}\nlive_max_polls = 1\nlive_poll_secs = 5\nlive_questions_per_day = 10\n", fwd(folder.path()));
    std::fs::write(dir.join("controller.txt"), &live).unwrap();
    for i in 1..=5 {
        std::fs::write(folder.path().join(format!("d{i}.csv")), csv(i, 400, if i == 5 { &[7, 99] } else { &[] })).unwrap();
    }
    let hooks = Hooks { disk: &plenty, after_parse: &nothing, pause_ms: Some(0) };
    run_live_with(owner, &fwd(folder.path()), &hooks).unwrap();
    assert!(!run::fold(owner).unwrap().questions.is_empty(), "setup needs open questions");
    std::fs::write(dir.join("controller.txt"), format!("{live}{talk}")).unwrap();
    std::fs::write(dir.join("autonomy_policy.txt"), policy).unwrap();
    (dir, folder)
}

fn files(p: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                files(&e.path(), out);
            } else {
                out.push(e.path());
            }
        }
    }
}

fn no_audio_no_json(dir: &Path) {
    let mut v = vec![];
    files(dir, &mut v);
    for f in &v {
        let n = f.to_string_lossy().to_lowercase();
        for ext in [".wav", ".mp3", ".ogg", ".wma", ".m4a", ".flac", ".json", ".jsonl"] {
            assert!(!n.ends_with(ext), "no audio or JSON file may be written: {n}");
        }
    }
}

#[test]
fn voice_is_off_by_default_and_every_gate_fails_closed() {
    let o = "talk-off";
    let (dir, _f) = setup(o, "", "[L2]\nlive_watch\ntalk_voice\n");
    let v = fake();
    // key absent (default off), key off, invalid value, controller missing
    for ctl in [None, Some("talk_voice = off\n"), Some("talk_voice = maybe\n")] {
        let base = std::fs::read_to_string(dir.join("controller.txt")).unwrap();
        let keep: String = base.lines().filter(|l| !l.starts_with("talk_")).map(|l| format!("{l}\n")).collect();
        std::fs::write(dir.join("controller.txt"), format!("{keep}{}", ctl.unwrap_or(""))).unwrap();
        let e = say_questions(o, &v, false).unwrap_err();
        assert!(e.contains("refused"), "{e}");
    }
    let saved = std::fs::read_to_string(dir.join("controller.txt")).unwrap();
    std::fs::remove_file(dir.join("controller.txt")).unwrap();
    assert!(say_questions(o, &v, false).unwrap_err().contains("fail closed"));
    // on, but not listed in the autonomy policy
    let keep: String = saved.lines().filter(|l| !l.starts_with("talk_")).map(|l| format!("{l}\n")).collect();
    std::fs::write(dir.join("controller.txt"), format!("{keep}talk_voice = on\n")).unwrap();
    std::fs::write(dir.join("autonomy_policy.txt"), "[L2]\nlive_watch\n").unwrap();
    assert!(say_questions(o, &v, false).unwrap_err().contains("not allowed"));
    // on and allowed, but KILL exists
    std::fs::write(dir.join("autonomy_policy.txt"), "[L2]\nlive_watch\ntalk_voice\n").unwrap();
    std::fs::write(dir.join(authorize::KILL_FILE), "stop").unwrap();
    assert!(say_questions(o, &v, false).unwrap_err().contains("KILL"));
    assert!(v.said.borrow().is_empty(), "nothing may be spoken when a gate is closed");
    assert!(!talk::senses_dir(o).exists());
}

#[test]
fn open_questions_are_spoken_once_recorded_as_kore_rows_and_no_audio_is_stored() {
    let o = "talk-on";
    let (dir, _f) = setup(o, "talk_voice = on\ntalk_max_chars = 300\n", "[L2]\nlive_watch\ntalk_voice\n");
    // dry run: listed, nothing spoken
    let v = fake();
    let dry = say_questions(o, &v, true).unwrap();
    assert!(dry.contains("dry run") && v.said.borrow().is_empty(), "{dry}");
    let n_open = talk::open_questions(o, 300).unwrap().len();
    assert!(n_open > 0);
    let out = say_questions(o, &v, false).unwrap();
    assert_eq!(v.said.borrow().len(), n_open, "{out}");
    assert!(v.said.borrow().iter().all(|t| t.starts_with("Question ") && t.chars().count() <= 300 + 8));
    assert!(out.contains("1 = ") && out.contains("[spoken]"), "{out}");
    let rows = crate::kore_rows::read(&talk::senses_dir(o).join(SAID)).unwrap();
    assert_eq!(rows.iter().filter(|r| r["outcome"] == "spoken").count(), n_open);
    assert!(rows.iter().all(|r| r["text_sha"].as_str().map_or(false, |s| s.len() == 16) && r.get("text").is_none()));
    let b = kore_store::KoreReader::read_file(&talk::senses_dir(o).join(SAID)).unwrap();
    assert!(b.columns.iter().all(|c| !c.name.ends_with(":json")));
    // an answered question is not spoken again
    let first = talk::open_questions(o, 300).unwrap()[0].0.clone();
    crate::live::report::feedback(o, &first, "right", "").unwrap();
    assert!(talk::open_questions(o, 300).unwrap().iter().all(|(id, _)| id != &first));
    no_audio_no_json(&dir);
}

#[test]
fn kill_stops_the_voice_mid_question_and_nothing_after_it_is_spoken() {
    let o = "talk-kill";
    let (dir, _f) = setup(o, "talk_voice = on\n", "[L2]\nlive_watch\ntalk_voice\n");
    let n_open = talk::open_questions(o, 600).unwrap().len();
    assert!(n_open >= 2, "needs two questions, has {n_open}");
    let v = Fake { said: RefCell::new(vec![]), kill_on_first: Some(dir.join(authorize::KILL_FILE)) };
    let out = say_questions(o, &v, false).unwrap();
    assert_eq!(v.said.borrow().len(), 1, "only the first question was started: {out}");
    assert!(out.contains("stopped: the KILL file exists"), "{out}");
    let rows = crate::kore_rows::read(&talk::senses_dir(o).join(SAID)).unwrap();
    assert_eq!(rows.iter().filter(|r| r["outcome"] == "stopped_by_kill").count(), n_open);
    // and the next call is refused before anything is spoken
    assert!(say_questions(o, &v, false).unwrap_err().contains("KILL"));
    assert_eq!(v.said.borrow().len(), 1);
}

#[test]
fn speakable_text_has_no_control_characters_and_is_cut_on_a_char_boundary() {
    assert_eq!(speakable("a\u{0}b\nc\td", 100), "a b c d");
    let s = speakable(&"తెలుగు ".repeat(50), 20);
    assert!(s.ends_with(" ... cut") && s.chars().count() == 28);
}

/// T1b (owner, 2026-11-14): by default a question is spoken with its rule names only; `--values` adds the row values;
/// every finding question names its rules as words.
#[test]
fn questions_are_spoken_with_rule_names_and_row_values_only_on_request() {
    let o = "talk-t1b";
    let (dir, _f) = setup(o, "talk_voice = on\ntalk_max_chars = 2000\n", "[L2]\nlive_watch\ntalk_voice\n");
    assert_eq!(talk::rule_words("neg|Airport_fee"), "Airport fee at least 0");
    assert_eq!(talk::rule_words("thr|trip_distance|5000"), "trip distance at most 5000");
    let plain = talk::open_questions_with(o, 2000, false).unwrap();
    let with = talk::open_questions_with(o, 2000, true).unwrap();
    assert_eq!(plain.len(), with.len());
    assert!(plain.iter().all(|(_, t)| !t.contains("Row values")), "{plain:?}");
    assert!(with.iter().all(|(_, t)| t.contains("Row values: ")), "{with:?}");
    let st = run::fold(o).unwrap();
    for (id, t) in &plain {
        let q = &st.questions[id];
        if q.kind == "finding" {
            assert!(t.contains("Flagged row ") && t.contains("Rule 1: "), "{t}");
        } else {
            assert!(t.contains("was not flagged") && t.ends_with("Is it fine?"), "{t}");
        }
    }
    assert!(plain.iter().any(|(id, _)| st.questions[id].kind == "finding"), "the setup has a finding question");
    let v = fake();
    let out = talk::say_questions_with(o, &v, true, false).unwrap();
    assert!(out.contains("dry run") && v.said.borrow().is_empty());
    no_audio_no_json(&dir);
}
