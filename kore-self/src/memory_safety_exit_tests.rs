//! Exit tests for docs/MEMORY_SAFETY.md (temp homes only, via `safety::test_support::init`).

use super::*;
use crate::{handle_tool, persistence, safety, KoreSelf};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

static N: AtomicUsize = AtomicUsize::new(0);

fn owner(tag: &str) -> String {
    safety::test_support::init();
    format!("ms-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst))
}

fn corrupt_copies(path: &Path) -> Vec<PathBuf> {
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    let mut v: Vec<PathBuf> = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(&format!("{name}.corrupt-")))
        .collect();
    v.sort();
    v
}

fn write_raw(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// (i) corrupt memories.kore → renamed .corrupt-* with the original bytes, read-only, a write tool errors.
#[test]
fn exit_i_corrupt_memories_quarantined_read_only() {
    let o = owner("i");
    let path = persistence::data_path(&o);
    let bytes = b"KORE\x00\x01 not a real kore file \xff\xfe".to_vec();
    write_raw(&path, &bytes);
    let mut me = KoreSelf::load_or_new(&o);
    assert!(!path.exists(), "corrupt file must be moved away");
    let c = corrupt_copies(&path);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(std::fs::read(&c[0]).unwrap(), bytes, "original bytes preserved");
    assert!(is_read_only(&path));
    let r = handle_tool("self_ingest", &json!({ "content": "a new memory while read-only" }), &mut me);
    assert!(r["error"].as_str().unwrap_or("").contains(READ_ONLY_MSG), "{r}");
    assert!(me.memories.is_empty());
    me.save();
    assert!(!path.exists(), "a save in read-only mode must not create a new memories.kore");
    assert!(persistence::save(&o, &me.memories, &me.identity, &me.consciousness, &me.dream, &me.shadow, &me.predictive,
        &me.social, &me.mortality, &me.evolution, &me.broadcast, &me.assistant, me.next_id).is_err());
    assert_eq!(std::fs::read(&c[0]).unwrap(), bytes);
}

/// (ii) 6 saves → exactly 5 rotating backups; .bak.1 restores as the 5th save.
#[test]
fn exit_ii_six_saves_five_backups_newest_restores() {
    let o = owner("ii");
    let path = persistence::data_path(&o);
    let mut me = KoreSelf::load_or_new(&o);
    for i in 1..=6 {
        me.raw_ingest(&format!("backup test memory number {i}"), "experience", 0.5);
        me.save();
    }
    for i in 1..=BACKUPS { assert!(backup_path(&path, i).exists(), "bak.{i} missing"); }
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    let baks = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&format!("{name}.bak."))).count();
    assert_eq!(baks, 5);
    // restore .bak.1 into a second owner and load it
    let o2 = owner("ii-restore");
    let p2 = persistence::data_path(&o2);
    std::fs::create_dir_all(p2.parent().unwrap()).unwrap();
    std::fs::copy(backup_path(&path, 1), &p2).unwrap();
    let r = KoreSelf::load_or_new(&o2);
    assert!(!is_read_only(&p2));
    assert_eq!(r.memories.len(), 5);
    assert_eq!(r.memories.last().unwrap().content, "backup test memory number 5");
    assert_eq!(KoreSelf::load_or_new(&o).memories.len(), 6);
}

/// (iii) rebuild from the log on an empty store restores N ingest events; a second run adds 0.
#[test]
fn exit_iii_rebuild_from_log_idempotent() {
    let o = owner("iii");
    let n = 4;
    for i in 0..n {
        crate::log_tools::record_ingest_imp(&o, &format!("decided to keep rotating backups, item {i}"), "decision", Some(0.9)).unwrap();
    }
    let mut me = KoreSelf::load_or_new(&o);
    assert!(me.memories.is_empty());
    let d = handle_tool("self_memory_rebuild", &json!({ "from": "log", "dry_run": true }), &mut me);
    assert_eq!(d["added"], n, "{d}");
    assert!(me.memories.is_empty(), "dry run writes nothing");
    let r = handle_tool("self_memory_rebuild", &json!({ "from": "log" }), &mut me);
    assert_eq!(r["added"], n, "{r}");
    assert_eq!(me.memories.len(), n);
    assert!(me.memories.iter().all(|m| m.kind == "decision" && (m.importance - 0.9).abs() < 1e-9));
    let refused = handle_tool("self_memory_rebuild", &json!({ "from": "log" }), &mut me);
    assert!(refused["error"].is_string(), "{refused}");
    let again = handle_tool("self_memory_rebuild", &json!({ "from": "log", "force": true }), &mut me);
    assert_eq!(again["added"], 0, "{again}");
    assert_eq!(again["skipped_existing"], n);
    assert_eq!(KoreSelf::load_or_new(&o).memories.len(), n, "rebuilt rows were saved");
}

/// (iii-b) rebuild is the recovery step out of read-only mode.
#[test]
fn exit_iii_rebuild_lifts_read_only() {
    let o = owner("iiib");
    crate::log_tools::record_ingest_imp(&o, "a memory that survives in the log", "experience", None).unwrap();
    let path = persistence::data_path(&o);
    write_raw(&path, b"garbage");
    let mut me = KoreSelf::load_or_new(&o);
    assert!(is_read_only(&path));
    let r = handle_tool("self_memory_rebuild", &json!({ "from": "log" }), &mut me);
    assert_eq!(r["added"], 1, "{r}");
    assert!(!is_read_only(&path));
    assert!(path.exists(), "saved after recovery");
    assert_eq!(corrupt_copies(&path).len(), 1, "corrupt copy kept");
}

/// (iv) brain.lock pinning another build id refuses writes unless allowed.
#[test]
fn exit_iv_dev_guard_decision() {
    let d = tempfile::tempdir().unwrap();
    assert!(dev_guard(d.path(), false).is_ok(), "no brain.lock: no guard");
    std::fs::write(d.path().join("brain.lock"), format!("binary = x\nsha256 = {}\n", "0".repeat(64))).unwrap();
    let e = dev_guard(d.path(), false).unwrap_err();
    assert!(e.contains(ALLOW_FLAG), "{e}");
    assert!(dev_guard(d.path(), true).is_ok());
    std::fs::write(d.path().join("brain.lock"), format!("binary = x\nsha256 = {}\n", exe_sha().unwrap())).unwrap();
    assert!(dev_guard(d.path(), false).is_ok(), "matching build id passes");
}

/// (v) other state files: corrupt life_state.kore and becoming.kore are quarantined and their writes refused.
#[test]
fn exit_v_other_state_files_guarded() {
    let o = owner("v");
    let dir = safety::owner_dir(&o);
    let life = dir.join("life_state.kore");
    let becoming = dir.join("becoming.kore");
    let plan = dir.join("current_plan.kore");
    write_raw(&life, b"not kore at all");
    write_raw(&becoming, b"KORE truncated");
    write_raw(&plan, b"");
    let me = KoreSelf::load_or_new(&o);
    for p in [&life, &becoming, &plan] {
        assert!(!p.exists(), "{} not moved", p.display());
        assert_eq!(corrupt_copies(p).len(), 1, "{}", p.display());
        assert!(is_read_only(p));
    }
    assert_eq!(std::fs::read(&corrupt_copies(&life)[0]).unwrap(), b"not kore at all");
    crate::save_life_state(&o, &me.life_state);
    assert!(!life.exists(), "life_state write refused");
    assert!(persistence::save_becoming(&o, &me.needs, &me.temporal_self, &me.story, &me.becoming).is_err());
    assert!(!becoming.exists());
    // the memory store itself was fine (absent) and stays writable
    assert!(!is_read_only(&persistence::data_path(&o)));
    // release_all through the recovery tool lifts the others
    let mut me = me;
    let r = handle_tool("self_memory_rebuild", &json!({ "from": "log", "release_all": true }), &mut me);
    assert!(r["error"].is_null(), "{r}");
    assert!(!is_read_only(&life) && !is_read_only(&becoming));
    assert!(becoming.exists(), "becoming saved after release");
}

/// (v) format versions: the previous-format payload fixture loads; an older save loads writable;
/// a newer save that parses loads read-only in place.
#[test]
fn exit_v_format_versions() {
    // previous-format fixture (dev's write_payload), copied so the fixture is never touched
    let fx = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures_dev/kore-self/brain/payload.kore");
    let d = tempfile::tempdir().unwrap();
    let copy = d.path().join("payload.kore");
    std::fs::copy(&fx, &copy).unwrap();
    let got = guarded_load(&copy, |p| crate::aru_store::read_payload(p).map_err(|e| e.to_string())).unwrap().unwrap();
    assert!(got.contains("\"steps\":[1,2,3]"), "{got}");
    assert!(!is_read_only(&copy));

    for (tag, delta, ro) in [("old", -1i64, false), ("new", 1, true)] {
        let o = owner(tag);
        let path = persistence::data_path(&o);
        let mut me = KoreSelf::load_or_new(&o);
        me.raw_ingest("a memory in a versioned save", "experience", 0.5);
        me.save();
        let payload = crate::aru_store::read_payload(&path).unwrap().unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&payload).unwrap();
        v["version"] = json!(persistence::SAVE_VERSION as i64 + delta);
        crate::aru_store::write_payload(&path, &v.to_string()).unwrap();
        let r = KoreSelf::load_or_new(&o);
        assert_eq!(r.memories.len(), 1, "{tag}");
        assert_eq!(is_read_only(&path), ro, "{tag}");
        assert!(path.exists() && corrupt_copies(&path).is_empty(), "{tag}: never renamed");
    }
}
