//! Memory safety (docs/MEMORY_SAFETY.md): a state file that fails to load is renamed to
//! `<name>.corrupt-<UTC>` and its path becomes read-only until an explicit recovery step; every
//! overwrite through `aru_store` keeps rotating backups `.bak.1`..`.bak.5`; the dev-binary guard
//! refuses to start on a home whose `brain.lock` pins another build.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Number of rotating backups kept per file.
pub const BACKUPS: usize = 5;
/// Error text for refused writes (tests match on it).
pub const READ_ONLY_MSG: &str = "read-only (recovery mode)";

static READ_ONLY: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);

fn key(path: &Path) -> PathBuf { path.to_path_buf() }

/// Put `path` in read-only recovery mode.
pub fn set_read_only(path: &Path, reason: &str) {
    READ_ONLY.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).insert(key(path), reason.to_string());
}

/// Why `path` is read-only, if it is.
pub fn read_only_reason(path: &Path) -> Option<String> {
    READ_ONLY.lock().unwrap_or_else(|p| p.into_inner()).as_ref().and_then(|m| m.get(&key(path)).cloned())
}

pub fn is_read_only(path: &Path) -> bool { read_only_reason(path).is_some() }

/// Lift read-only mode for `path` (the explicit recovery step). Returns true if it was read-only.
pub fn release(path: &Path) -> bool {
    READ_ONLY.lock().unwrap_or_else(|p| p.into_inner()).as_mut().map_or(false, |m| m.remove(&key(path)).is_some())
}

/// Lift read-only mode for every path under `dir`; returns the released paths.
pub fn release_under(dir: &Path) -> Vec<PathBuf> {
    let mut g = READ_ONLY.lock().unwrap_or_else(|p| p.into_inner());
    let Some(m) = g.as_mut() else { return vec![] };
    let hit: Vec<PathBuf> = m.keys().filter(|p| p.starts_with(dir)).cloned().collect();
    for p in &hit { m.remove(p); }
    hit
}

/// Err if `path` is read-only.
pub fn check_writable(path: &Path) -> io::Result<()> {
    match read_only_reason(path) {
        Some(r) => Err(io::Error::new(io::ErrorKind::PermissionDenied,
            format!("{} is {READ_ONLY_MSG}: {r}", path.display()))),
        None => Ok(()),
    }
}

/// `YYYYMMDDTHHMMSSZ` (file-name safe).
fn stamp() -> String {
    crate::now().replace(['-', ':'], "")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    path.with_file_name(format!("{name}{suffix}"))
}

pub fn backup_path(path: &Path, i: usize) -> PathBuf { with_suffix(path, &format!(".bak.{i}")) }

fn fsync(path: &Path) -> io::Result<()> {
    std::fs::OpenOptions::new().read(true).write(true).open(path)?.sync_all()
}

/// Shift `.bak.1..BACKUPS` up by one and copy the current file to `.bak.1` (temp + fsync + rename).
pub fn rotate_backups(path: &Path) -> io::Result<()> {
    if !path.exists() { return Ok(()); }
    let oldest = backup_path(path, BACKUPS);
    if oldest.exists() { std::fs::remove_file(&oldest)?; }
    for i in (1..BACKUPS).rev() {
        let from = backup_path(path, i);
        if from.exists() { std::fs::rename(&from, backup_path(path, i + 1))?; }
    }
    let tmp = with_suffix(path, ".bak.tmp");
    std::fs::copy(path, &tmp)?;
    fsync(&tmp)?;
    crate::safety::set_private(&tmp);
    std::fs::rename(&tmp, backup_path(path, 1))
}

/// Finish an atomic overwrite: fsync the temp file, rotate backups, rename the temp file into place.
pub fn commit_tmp(tmp: &Path, path: &Path) -> io::Result<()> {
    if let Err(e) = check_writable(path) { let _ = std::fs::remove_file(tmp); return Err(e); }
    fsync(tmp)?;
    rotate_backups(path)?;
    std::fs::rename(tmp, path)
}

/// Rename a file that failed to load to `<name>.corrupt-<UTC>` (never delete), log loudly, and put
/// its path in read-only mode. Returns the new path (None if the rename failed; the path is
/// read-only anyway).
pub fn quarantine(path: &Path, reason: &str) -> Option<PathBuf> {
    let mut dest = with_suffix(path, &format!(".corrupt-{}", stamp()));
    let mut n = 1;
    while dest.exists() { dest = with_suffix(path, &format!(".corrupt-{}-{n}", stamp())); n += 1; }
    let moved = std::fs::rename(path, &dest).ok().map(|_| dest.clone());
    set_read_only(path, &format!("load failed ({reason}); file kept as {}", dest.display()));
    log_event(path, "quarantine", reason, moved.as_deref());
    moved
}

/// Loud error line + a row in `<dir>/memory_safety_events.kore`.
pub fn log_event(path: &Path, event: &str, reason: &str, moved: Option<&Path>) {
    eprintln!("[kore-self] MEMORY SAFETY: {event} {} ({reason}){} — writes to this file are refused until recovery (docs/MEMORY_SAFETY.md)",
        path.display(), moved.map(|m| format!(", kept as {}", m.display())).unwrap_or_default());
    if let Some(dir) = path.parent() {
        let pairs = vec![
            format!("event={event}"),
            format!("file={}", path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
            format!("reason={}", reason.replace('\n', " ")),
            format!("kept_as={}", moved.and_then(|m| m.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
        ];
        let _ = crate::kore_rows::note(&dir.join("memory_safety_events.kore"), &pairs);
    }
}

/// Guarded load: `Ok(None)` if the file is absent, `Ok(Some)` if it parsed; if it exists and does
/// not parse it is quarantined and `Err` is returned.
pub fn guarded_load<T>(path: &Path, parse: impl FnOnce(&Path) -> Result<Option<T>, String>) -> Result<Option<T>, String> {
    if !path.exists() { return Ok(None); }
    match parse(path) {
        Ok(v) => Ok(v),
        // an encrypted file that cannot be opened (no key, wrong key, altered) is NOT corrupt: leave it exactly as it is
        Err(reason) if crate::crypt::is_enc_error(&reason) => {
            eprintln!("[kore-self] ENCRYPTION: {} could not be opened ({reason}); the file was not touched and writes to it are refused", path.display());
            Err(format!("{} not loaded: {reason}", path.display()))
        }
        Err(reason) => {
            let moved = quarantine(path, &reason);
            Err(format!("{} could not be loaded ({reason}); {}", path.display(),
                moved.map(|m| format!("kept as {}", m.display())).unwrap_or_else(|| "rename failed, kept in place".into())))
        }
    }
}

// ─── Dev-binary guard ────────────────────────────────────────────────────────

pub const DEV_GUARD_ENV: &str = "KORE_SELF_DEV_GUARD";
pub const WATCHBEE_MANAGED_ENV: &str = "KORE_SELF_WATCHBEE_MANAGED";
pub const ALLOW_FLAG: &str = "--allow-home-write";

/// The `sha256 =` value of `<owner_dir>/brain.lock`, if present.
pub fn lock_sha(owner_dir: &Path) -> Option<String> {
    let t = std::fs::read_to_string(owner_dir.join("brain.lock")).ok()?;
    t.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == "sha256").then(|| v.trim().to_ascii_lowercase())
    })
}

/// SHA-256 of the running binary (its build id).
pub fn exe_sha() -> Option<String> {
    use sha2::Digest;
    let bytes = std::fs::read(std::env::current_exe().ok()?).ok()?;
    Some(format!("{:x}", sha2::Sha256::digest(&bytes)))
}

/// Err(message) if this process must not write to `owner_dir`.
pub fn dev_guard(owner_dir: &Path, allow_flag: bool) -> Result<(), String> {
    if std::env::var(DEV_GUARD_ENV).map(|v| v.trim() == "0").unwrap_or(false) { return Ok(()); }
    if allow_flag || std::env::var(WATCHBEE_MANAGED_ENV).map(|v| v == "1").unwrap_or(false) { return Ok(()); }
    let Some(pinned) = lock_sha(owner_dir) else { return Ok(()) };
    let mine = exe_sha().unwrap_or_default();
    if mine == pinned { return Ok(()); }
    Err(format!("dev guard: {} pins build {} but this binary is {}; not started by watchbee. \
        Refusing to write to this home. Use {ALLOW_FLAG} to override or {DEV_GUARD_ENV}=0 to turn the guard off.",
        owner_dir.join("brain.lock").display(), crate::safety::trunc(&pinned, 12), crate::safety::trunc(&mine, 12)))
}

#[cfg(test)]
#[path = "memory_safety_exit_tests.rs"]
mod exit_tests;
