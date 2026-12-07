//! C3 (docs/live_design.md): signed hand-edited files. The policy, the controller and the thinker/advisor commands are
//! edited by hand and no tool can reach them; with `KORE_SELF_SIGN_KEY` set, a change made outside the tools (another
//! program, a shell, a sync) is caught too: every load checks `signed_files.kore` first and fails closed.
//!
//! `signed_files.kore` (KORE rows): one row per signed file (`file`, `sha256`), then a row `hmac_sha256` over the
//! canonical text `kore-signed 1 owner=<owner>\n` plus `file \t sha256 \n` per file, sorted by name. The KILL file is
//! never signed: stopping must always work.

use crate::capsule::{canonical_bytes_hmac, hex};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const SIGNED_FILE: &str = "signed_files.kore";
pub const KEY_ENV: &str = "KORE_SELF_SIGN_KEY";
/// The hand-edited files that are signed.
pub const SIGNED_NAMES: [&str; 4] = ["advisor.txt", "autonomy_policy.txt", "controller.txt", "thinker.txt"];

#[cfg(test)]
thread_local! {
    /// Tests set the key path per thread (the environment is shared by all test threads).
    pub(crate) static TEST_KEY: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

fn key_path() -> Option<PathBuf> {
    #[cfg(test)]
    {
        return TEST_KEY.with(|k| k.borrow().clone());
    }
    #[allow(unreachable_code)]
    std::env::var(KEY_ENV).ok().filter(|v| !v.trim().is_empty()).map(PathBuf::from)
}

/// Whether signing is switched on (the key variable is set).
pub fn active() -> bool {
    key_path().is_some()
}

fn load_key(p: &Path) -> Result<Vec<u8>, String> {
    let k = crate::capsule::read_key(p)?;
    let (Ok(kp), Ok(root)) = (std::fs::canonicalize(p), std::fs::canonicalize(crate::safety::data_root())) else {
        return Err("the signing key path cannot be resolved".into());
    };
    if kp.starts_with(&root) {
        return Err("the signing key is inside the data root: refused (keep it outside)".into());
    }
    Ok(k)
}

fn canonical(owner: &str, list: &[(String, String)]) -> String {
    let mut s = format!("kore-signed 1 owner={owner}\n");
    for (f, h) in list {
        s.push_str(&format!("{f}\t{h}\n"));
    }
    s
}

fn sha_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

/// Sign the hand-edited files of `owner` that exist now (the human runs this after editing them).
pub fn sign(owner: &str, key: &[u8]) -> Result<Value, String> {
    if key.len() < crate::capsule::MIN_KEY {
        return Err(format!("the key has {} bytes; at least {} are needed", key.len(), crate::capsule::MIN_KEY));
    }
    let dir = crate::safety::owner_dir(owner);
    if !dir.is_dir() {
        return Err(format!("owner {owner} has no directory"));
    }
    let mut list = vec![];
    for n in SIGNED_NAMES {
        if let Ok(b) = std::fs::read(dir.join(n)) {
            list.push((n.to_string(), sha_hex(&b)));
        }
    }
    let mac = canonical_bytes_hmac(key, canonical(owner, &list).as_bytes());
    let mut rows: Vec<Value> = list.iter().map(|(f, h)| json!({ "file": f, "sha256": h })).collect();
    rows.push(json!({ "hmac_sha256": mac }));
    let p = dir.join(SIGNED_FILE);
    crate::kore_rows::write(&p, &rows)?;
    crate::safety::set_private(&p);
    Ok(json!({ "owner": owner, "signed": list.iter().map(|x| x.0.clone()).collect::<Vec<_>>() }))
}

/// Check the bytes of the hand-edited file `name` of `owner` against the signed list. Ok when signing is off.
pub fn check(owner: &str, name: &str, bytes: &[u8]) -> Result<(), String> {
    let Some(kp) = key_path() else { return Ok(()) };
    let key = load_key(&kp)?;
    let dir = crate::safety::owner_dir(owner);
    let rows = crate::kore_rows::read(&dir.join(SIGNED_FILE)).map_err(|e| format!("signature: {SIGNED_FILE} cannot be read: {e}"))?;
    let Some((last, body)) = rows.split_last() else { return Err(format!("signature: no {SIGNED_FILE} (sign the hand-edited files first)")) };
    let mac = last.get("hmac_sha256").and_then(|v| v.as_str()).ok_or(format!("signature: {SIGNED_FILE} has no signature row"))?;
    let mut list = vec![];
    for r in body {
        let (Some(f), Some(h)) = (r.get("file").and_then(|v| v.as_str()), r.get("sha256").and_then(|v| v.as_str())) else {
            return Err(format!("signature: a row of {SIGNED_FILE} is not file + sha256"));
        };
        list.push((f.to_string(), h.to_string()));
    }
    let want = canonical_bytes_hmac(&key, canonical(owner, &list).as_bytes());
    if !crate::capsule::ct_eq(want.as_bytes(), mac.as_bytes()) {
        return Err(format!("signature: {SIGNED_FILE} does not match the key (wrong key, another owner, or changed)"));
    }
    match list.iter().find(|(f, _)| f == name) {
        None => Err(format!("signature: {name} is not in the signed list (sign it after editing)")),
        Some((_, h)) if *h != sha_hex(bytes) => Err(format!("signature: {name} changed after it was signed")),
        Some(_) => Ok(()),
    }
}
