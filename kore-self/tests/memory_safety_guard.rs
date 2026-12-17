//! Exit test (iv) of docs/MEMORY_SAFETY.md with the real binary: a temp home whose brain.lock pins
//! another build id is refused (exit 3, nothing written) unless `--allow-home-write` is given.
use std::process::Command;

fn run(home: &std::path::Path, extra: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_kore-self"))
        .args(["guardtest", "status"]).args(extra)
        .env("KORE_SELF_HOME", home)
        .env("HOME", home).env("USERPROFILE", home)
        .env_remove("KORE_SELF_DEV_GUARD").env_remove("KORE_SELF_WATCHBEE_MANAGED").env_remove("KORE_SELF_TOKEN")
        .output().expect("run kore-self")
}

#[test]
fn dev_guard_refuses_foreign_home_unless_allowed() {
    let d = tempfile::tempdir().unwrap();
    let owner_dir = d.path().join("guardtest");
    std::fs::create_dir_all(&owner_dir).unwrap();
    std::fs::write(owner_dir.join("brain.lock"), format!("binary = elsewhere\nsha256 = {}\n", "ab".repeat(32))).unwrap();
    let before: Vec<_> = std::fs::read_dir(&owner_dir).unwrap().flatten().map(|e| e.file_name()).collect();
    let o = run(d.path(), &[]);
    assert_eq!(o.status.code(), Some(3), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("--allow-home-write"));
    let after: Vec<_> = std::fs::read_dir(&owner_dir).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(before, after, "nothing written to the home");
    let o = run(d.path(), &["--allow-home-write"]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
}
