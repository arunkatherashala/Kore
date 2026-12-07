//! C1 (docs/live_design.md): the brain capsule. The owner directory (versioned log, controller, policy, live KORE
//! tables) packed into one signed `.kore` file, and unpacked into a new owner directory.
//!
//! Layout (one KORE table through `kore_rows`): a header row (`kind = capsule`), one row per file (`kind = file`:
//! relative path with `/`, SHA-256, length, bytes as hex) and a last row (`kind = sig`) holding HMAC-SHA256 over the
//! canonical text: the header line, then one `path \t length \t sha256` line per file in order. Every file's bytes
//! are checked against its SHA-256, so the signature binds the bytes too.
//!
//! The key is a file of the owner (at least 32 bytes); it is never written into the capsule or the log. No
//! encryption: whoever has the capsule can read it.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

pub const FORMAT: u64 = 1;
pub const MIN_KEY: usize = 32;
/// Refuse capsules bigger than this many bytes of files (hex doubles it on disk).
pub const MAX_TOTAL: u64 = 512 << 20;

fn sha256(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

pub(crate) fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let v = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    b.chunks(2).map(|p| Some(v(p[0])? << 4 | v(p[1])?)).collect()
}

/// HMAC-SHA256 (RFC 2104), block size 64.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.iter().map(|b| b ^ 0x36).collect::<Vec<u8>>());
    inner.update(data);
    let ih: [u8; 32] = inner.finalize().into();
    let mut outer = Sha256::new();
    outer.update(k.iter().map(|b| b ^ 0x5c).collect::<Vec<u8>>());
    outer.update(ih);
    outer.finalize().into()
}

pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// HMAC-SHA256 of `data` as hex (C3 signed files).
pub(crate) fn canonical_bytes_hmac(key: &[u8], data: &[u8]) -> String {
    hex(&hmac_sha256(key, data))
}

pub fn read_key(path: &Path) -> Result<Vec<u8>, String> {
    let k = std::fs::read(path).map_err(|e| format!("the key file cannot be read: {e}"))?;
    if k.len() < MIN_KEY {
        return Err(format!("the key file has {} bytes; at least {MIN_KEY} are needed", k.len()));
    }
    Ok(k)
}

/// A relative path of normal parts only, written with `/`.
fn safe_rel(s: &str) -> Option<PathBuf> {
    if s.is_empty() || s.contains('\\') || s.contains(':') || s.starts_with('/') {
        return None;
    }
    let p = PathBuf::from(s);
    if p.components().all(|c| matches!(c, Component::Normal(_))) {
        Some(p)
    } else {
        None
    }
}

fn skip(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == crate::live::run::LOCK || name.ends_with(".tmp")
}

fn walk(root: &Path, d: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let mut items: Vec<_> = std::fs::read_dir(d).map_err(|e| e.to_string())?.flatten().collect();
    items.sort_by_key(|e| e.file_name());
    for e in items {
        let p = e.path();
        let ft = e.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            return Err(format!("{} is a link: refused", p.display()));
        }
        if ft.is_dir() {
            walk(root, &p, out)?;
        } else {
            let rel: Vec<String> = p.strip_prefix(root).map_err(|e| e.to_string())?.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
            let rel = rel.join("/");
            if !skip(&rel) {
                out.push((rel, p));
            }
        }
    }
    Ok(())
}

fn header_line(owner: &str, files: usize) -> String {
    format!("kore-capsule {FORMAT} owner={owner} files={files}\n")
}

pub(crate) fn canonical(owner: &str, list: &[(String, u64, String)]) -> String {
    let mut s = header_line(owner, list.len());
    for (p, n, h) in list {
        s.push_str(&format!("{p}\t{n}\t{h}\n"));
    }
    s
}

/// Export the owner directory into `out` (a new `.kore` file outside it).
pub fn export(owner: &str, out: &Path, key: &[u8]) -> Result<Value, String> {
    if key.len() < MIN_KEY {
        return Err(format!("the key has {} bytes; at least {MIN_KEY} are needed", key.len()));
    }
    let dir = crate::safety::owner_dir(owner);
    if !dir.join("log").is_dir() {
        return Err(format!("owner {owner} has no log to export"));
    }
    if out.extension().and_then(|e| e.to_str()) != Some("kore") {
        return Err("the capsule file must end in .kore".into());
    }
    if out.exists() {
        return Err(format!("{} exists: not overwritten", out.display()));
    }
    let outp = out.parent().map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p }).unwrap_or(Path::new("."));
    let (Ok(a), Ok(b)) = (std::fs::canonicalize(outp), std::fs::canonicalize(&dir)) else { return Err("the capsule folder cannot be resolved".into()) };
    if a.starts_with(&b) {
        return Err("the capsule file must be outside the owner directory".into());
    }
    // no live run may write while we read: its OS lock, then the in-process log lock
    let _run = crate::live::run::take_lock(owner).map_err(|e| format!("a live run is active: {e}"))?;
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut files = vec![];
    walk(&dir, &dir, &mut files)?;
    let mut rows = vec![];
    let mut list = vec![];
    let mut total = 0u64;
    for (rel, p) in &files {
        let b = std::fs::read(p).map_err(|e| format!("{rel}: {e}"))?;
        total += b.len() as u64;
        if total > MAX_TOTAL {
            return Err(format!("the owner directory is above {MAX_TOTAL} bytes: refused"));
        }
        let h = hex(&sha256(&b));
        list.push((rel.clone(), b.len() as u64, h.clone()));
        rows.push(json!({ "kind": "file", "path": rel, "len": b.len() as u64, "sha256": h, "hex": hex(&b) }));
    }
    let canon = canonical(owner, &list);
    let sig = hex(&hmac_sha256(key, canon.as_bytes()));
    let mut all = vec![json!({ "kind": "capsule", "format": FORMAT, "owner": owner, "files": list.len() as u64, "bytes": total })];
    all.extend(rows);
    all.push(json!({ "kind": "sig", "hmac_sha256": sig }));
    crate::kore_rows::write(out, &all)?;
    std::fs::OpenOptions::new().write(true).open(out).and_then(|f| f.sync_all()).map_err(|e| e.to_string())?;
    crate::safety::set_private(out);
    let cap_sha = hex(&sha256(&std::fs::read(out).map_err(|e| e.to_string())?));
    Ok(json!({ "capsule": out.display().to_string(), "files": list.len(), "bytes": total, "capsule_sha256": cap_sha }))
}

fn s<'a>(r: &'a Value, k: &str) -> Result<&'a str, String> {
    r.get(k).and_then(|v| v.as_str()).ok_or_else(|| format!("capsule row without {k}"))
}

/// Read and check a capsule: (owner in the header, files). Nothing is written.
pub fn open_checked(input: &Path, key: &[u8]) -> Result<(String, Vec<(PathBuf, Vec<u8>)>), String> {
    if key.len() < MIN_KEY {
        return Err(format!("the key has {} bytes; at least {MIN_KEY} are needed", key.len()));
    }
    let rows = crate::kore_rows::read(input).map_err(|e| format!("the capsule cannot be read: {e}"))?;
    let (Some(head), Some(last)) = (rows.first(), rows.last()) else { return Err("the capsule is empty".into()) };
    if rows.len() < 2 || s(head, "kind")? != "capsule" || head.get("format").and_then(|v| v.as_u64()) != Some(FORMAT) {
        return Err("not a capsule of format 1".into());
    }
    if s(last, "kind")? != "sig" {
        return Err("the capsule has no signature row: refused".into());
    }
    let owner = s(head, "owner")?.to_string();
    let n = head.get("files").and_then(|v| v.as_u64()).ok_or("capsule header without files")? as usize;
    let body = &rows[1..rows.len() - 1];
    if body.len() != n {
        return Err(format!("the header lists {n} files, the capsule holds {}", body.len()));
    }
    let mut list = vec![];
    let mut out = vec![];
    let mut seen = std::collections::BTreeSet::new();
    for r in body {
        if s(r, "kind")? != "file" {
            return Err("a capsule row in the middle is not a file".into());
        }
        let p = s(r, "path")?;
        let rel = safe_rel(p).ok_or_else(|| format!("unsafe path in the capsule: {p:?}"))?;
        if !seen.insert(p.to_string()) {
            return Err(format!("the path {p:?} is twice in the capsule"));
        }
        let b = unhex(s(r, "hex")?).ok_or_else(|| format!("{p}: the bytes are not hex"))?;
        let len = r.get("len").and_then(|v| v.as_u64()).ok_or("capsule row without len")?;
        let h = s(r, "sha256")?;
        if b.len() as u64 != len || hex(&sha256(&b)) != h {
            return Err(format!("{p}: the bytes do not match their length or SHA-256"));
        }
        list.push((p.to_string(), len, h.to_string()));
        out.push((rel, b));
    }
    let sig = unhex(s(last, "hmac_sha256")?).ok_or("the signature is not hex")?;
    if !ct_eq(&sig, &hmac_sha256(key, canonical(&owner, &list).as_bytes())) {
        return Err("the signature does not match (wrong key, or the capsule was changed): refused".into());
    }
    Ok((owner, out))
}

/// Unpack a capsule as `owner` (a new owner directory; the header's owner may differ: a copy under a new name).
pub fn import(owner: &str, input: &Path, key: &[u8]) -> Result<Value, String> {
    crate::safety::validate_owner(owner)?;
    let (from, files) = open_checked(input, key)?;
    let dir = crate::safety::owner_dir(owner);
    if dir.exists() && std::fs::read_dir(&dir).map_err(|e| e.to_string())?.next().is_some() {
        return Err(format!("owner {owner} already has files: not overwritten"));
    }
    let stage = crate::safety::data_root().join(format!("{owner}.capsule-import.tmp"));
    if stage.exists() {
        std::fs::remove_dir_all(&stage).map_err(|e| format!("the old staging directory cannot be removed: {e}"))?;
    }
    let mut total = 0u64;
    for (rel, b) in &files {
        let p = stage.join(rel);
        crate::safety::create_private_dir(p.parent().unwrap_or(&stage)).map_err(|e| e.to_string())?;
        let mut f = std::fs::File::create(&p).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut f, b).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        crate::safety::set_private(&p);
        total += b.len() as u64;
    }
    crate::safety::create_private_dir(&stage).map_err(|e| e.to_string())?;
    if dir.exists() {
        std::fs::remove_dir(&dir).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&stage, &dir).map_err(|e| format!("the staging directory cannot be renamed: {e}"))?;
    let log = crate::log_tools::open(owner).map_err(|e| format!("the imported log does not open: {e}"))?;
    log.verify().map_err(|e| format!("the imported log does not verify: {e:?}"))?;
    Ok(json!({ "owner": owner, "from_owner": from, "files": files.len(), "bytes": total, "version": log.latest_version() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc_4231_cases_1_2_6() {
        assert_eq!(hex(&hmac_sha256(&[0x0b; 20], b"Hi There")), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
        assert_eq!(hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        assert_eq!(
            hex(&hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First")),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn hex_round_trip_and_safe_paths() {
        let b: Vec<u8> = (0..=255).collect();
        assert_eq!(unhex(&hex(&b)).unwrap(), b);
        assert!(unhex("abc").is_none() && unhex("zz").is_none() && unhex("AB").is_none());
        assert!(safe_rel("log/events/0000000001.kore").is_some());
        for bad in ["", "../x", "a/../b", "/etc/x", "C:/x", "a\\b", "./a"] {
            assert!(safe_rel(bad).is_none(), "{bad}");
        }
    }
}
