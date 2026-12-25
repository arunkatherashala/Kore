//! Optional encryption at rest for the `.kore` payload files written through `aru_store`
//! (memories.kore, becoming.kore, aru artifacts). docs/HARDENING.md, section (b).
//!
//! OFF by default. On with the controller key `encrypt_at_rest = on`. AEAD: ChaCha20-Poly1305,
//! random 96-bit nonce per write. The stored payload string is `KENC1:` + hex(nonce || ciphertext || tag),
//! still inside a native `.kore` file. The associated data is the file name up to `.kore`, so a backup
//! (`memories.kore.bak.1`) can be restored by renaming it.
//!
//! Key: env `KORE_SELF_ENC_KEY` (64 hex chars), else the file `enc.key` in the owner directory
//! (64 hex chars; on unix it must not be readable by group or others).
//!
//! Safety rules (the 2026-12-16 wipe):
//! * An encrypted file that cannot be decrypted (missing or wrong key, tampered) is never renamed,
//!   quarantined, created over or overwritten: reads return an `ENCRYPTION:` error, and a write to a path
//!   that holds an encrypted payload we cannot open is refused.
//! * Once a file is encrypted, writes stay encrypted (sticky) even if the controller key is turned off;
//!   going back to plaintext is the explicit `migrate_file(path, false)`.
//! * Not covered: the versioned event log segments (see docs/HARDENING.md).

use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MAGIC: &str = "KENC1:";
/// Every error from this module starts with this, so callers can tell it from "the file is corrupt".
pub const ERR_PREFIX: &str = "ENCRYPTION:";
pub const KEY_ENV: &str = "KORE_SELF_ENC_KEY";
pub const KEY_FILE: &str = "enc.key";
pub const CTL_KEY: &str = "encrypt_at_rest";

/// path -> "its stored payload is encrypted", for files this process has read or written successfully.
static KNOWN: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);

fn known_get(p: &Path) -> Option<bool> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(p).copied())
}

fn known_set(p: &Path, enc: bool) {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(p.to_path_buf(), enc);
}

fn err(msg: impl AsRef<str>) -> String {
    format!("{ERR_PREFIX} {}", msg.as_ref())
}

pub fn is_enc_error(s: &str) -> bool {
    s.contains(ERR_PREFIX)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

fn parse_key(text: &str) -> Result<[u8; 32], String> {
    let b = unhex(text.trim()).ok_or_else(|| err("the key must be 64 hex characters"))?;
    <[u8; 32]>::try_from(b.as_slice()).map_err(|_| err("the key must be 64 hex characters (32 bytes)"))
}

/// Pure key lookup (testable): an env value wins; else the key file in `dir`.
pub fn key_from(env_val: Option<String>, dir: &Path) -> Result<[u8; 32], String> {
    if let Some(v) = env_val.filter(|v| !v.trim().is_empty()) {
        return parse_key(&v);
    }
    let p = dir.join(KEY_FILE);
    if !p.exists() {
        return Err(err(format!("no key: set {KEY_ENV} or create {} (64 hex chars, mode 0600)", p.display())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&p).map_err(|e| err(e.to_string()))?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(err(format!("{} is readable by group or others (mode {:o}); run chmod 600 on it", p.display(), mode & 0o777)));
        }
    }
    let t = std::fs::read_to_string(&p).map_err(|e| err(format!("cannot read key file: {e}")))?;
    parse_key(&t)
}

fn key_for(path: &Path) -> Result<[u8; 32], String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    key_from(std::env::var(KEY_ENV).ok(), dir)
}

fn aad(path: &Path) -> Vec<u8> {
    let n = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    match n.find(".kore") {
        Some(i) => n[..i + 5].as_bytes().to_vec(),
        None => n.into_bytes(),
    }
}

/// Encrypt a payload for `path` with `key`.
pub fn seal(path: &Path, key: &[u8; 32], plain: &str) -> Result<String, String> {
    let c = ChaCha20Poly1305::new(Key::from_slice(key));
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ct = c.encrypt(&nonce, Payload { msg: plain.as_bytes(), aad: &aad(path) }).map_err(|_| err("encryption failed"))?;
    let mut raw = nonce.to_vec();
    raw.extend_from_slice(&ct);
    Ok(format!("{MAGIC}{}", hex(&raw)))
}

/// Decrypt a stored payload (must start with the magic).
pub fn open(path: &Path, key: &[u8; 32], stored: &str) -> Result<String, String> {
    let body = stored.strip_prefix(MAGIC).ok_or_else(|| err("not an encrypted payload"))?;
    let raw = unhex(body.trim()).ok_or_else(|| err("stored ciphertext is not valid hex (damaged)"))?;
    if raw.len() < 12 + 16 {
        return Err(err("stored ciphertext is too short (damaged)"));
    }
    let (n, ct) = raw.split_at(12);
    let c = ChaCha20Poly1305::new(Key::from_slice(key));
    let pt = c
        .decrypt(Nonce::from_slice(n), Payload { msg: ct, aad: &aad(path) })
        .map_err(|_| err(format!("{} cannot be decrypted: wrong key or the file was altered; the file was left untouched", path.display())))?;
    String::from_utf8(pt).map_err(|_| err("decrypted payload is not UTF-8"))
}

pub fn is_sealed(stored: &str) -> bool {
    stored.starts_with(MAGIC)
}

/// Controller key `encrypt_at_rest = on` in the controller of the owner whose directory holds `path`.
pub fn enabled(path: &Path) -> bool {
    let Some(dir) = path.parent() else { return false };
    let Some(owner) = dir.file_name().map(|n| n.to_string_lossy().to_string()) else { return false };
    if crate::safety::owner_dir(&owner) != dir {
        return false;
    }
    let Some(t) = crate::being_v2_tools::load_controller_text(&owner) else { return false };
    if crate::being::controller::Controller::parse(&t).is_err() {
        return false;
    }
    t.lines().filter_map(|l| l.split('#').next()).filter_map(|l| l.split_once('=')).any(|(k, v)| k.trim() == CTL_KEY && v.trim() == "on")
}

/// Raw stored payload string of an existing file (no decryption). None if absent or not a payload file.
fn stored_of(path: &Path) -> Option<String> {
    crate::aru_store::read_raw_payload(path).ok().flatten()
}

/// Called by `aru_store::write_payload` before it writes: returns the string to store.
/// Refuses (Err, nothing written) when encryption is wanted but the key is missing, or when the file on
/// disk is encrypted and cannot be opened with the current key.
pub fn prepare_write(path: &Path, plain: &str) -> Result<String, String> {
    let on_disk_enc = match known_get(path) {
        Some(e) => e,
        None => {
            if path.exists() {
                match stored_of(path) {
                    Some(s) if is_sealed(&s) => {
                        let key = key_for(path)?;
                        open(path, &key, &s)?; // wrong key or tampered: refuse before anything is touched
                        true
                    }
                    _ => false,
                }
            } else {
                false
            }
        }
    };
    if on_disk_enc || enabled(path) {
        let key = key_for(path)?;
        return seal(path, &key, plain);
    }
    Ok(plain.to_string())
}

/// Record what was stored (call after the file was committed).
pub fn wrote(path: &Path, stored: &str) {
    known_set(path, is_sealed(stored));
}

/// Called by `aru_store::read_payload`: plaintext passes through; an encrypted payload is opened or fails loudly.
pub fn finish_read(path: &Path, stored: String) -> Result<String, String> {
    if !is_sealed(&stored) {
        known_set(path, false);
        return Ok(stored);
    }
    let key = key_for(path)?;
    let plain = open(path, &key, &stored)?;
    known_set(path, true);
    Ok(plain)
}

fn stamp() -> String {
    crate::now().replace(['-', ':'], "")
}

/// Convert one payload file between plaintext and encrypted. A plain copy of the original is made first
/// (`<file>.pre-enc-<stamp>.bak`; it is plaintext when migrating to encryption: delete it once verified).
/// The result is read back and compared; on any failure the original is restored.
pub fn migrate_file(path: &Path, to_encrypted: bool) -> Result<String, String> {
    crate::memory_safety::check_writable(path).map_err(|e| e.to_string())?;
    let stored = crate::aru_store::read_raw_payload(path).map_err(|e| e.to_string())?.ok_or_else(|| "no payload in the file".to_string())?;
    if is_sealed(&stored) == to_encrypted {
        return Ok(format!("{}: already {}", path.display(), if to_encrypted { "encrypted" } else { "plaintext" }));
    }
    let key = key_for(path)?;
    let plain = if is_sealed(&stored) { open(path, &key, &stored)? } else { stored };
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let backup = path.with_file_name(format!("{name}.pre-enc-{}.bak", stamp()));
    std::fs::copy(path, &backup).map_err(|e| format!("backup failed, nothing changed: {e}"))?;
    crate::safety::set_private(&backup);
    let new_stored = if to_encrypted { seal(path, &key, &plain)? } else { plain.clone() };
    let verify = || -> Result<(), String> {
        crate::aru_store::write_raw_payload(path, &new_stored).map_err(|e| e.to_string())?;
        let back = crate::aru_store::read_raw_payload(path).map_err(|e| e.to_string())?.unwrap_or_default();
        let back_plain = if is_sealed(&back) { open(path, &key, &back)? } else { back };
        if back_plain == plain { Ok(()) } else { Err("read-back differs".into()) }
    };
    if let Err(e) = verify() {
        let _ = std::fs::copy(&backup, path);
        known_set(path, !to_encrypted);
        return Err(format!("migration failed ({e}); original restored from {}", backup.display()));
    }
    known_set(path, to_encrypted);
    Ok(format!("{}: {}; backup {}", path.display(), if to_encrypted { "encrypted" } else { "decrypted" }, backup.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aru_store::{read_payload, write_payload};

    fn setup(name: &str, enc_on: bool, key: Option<&str>) -> (String, PathBuf) {
        crate::safety::test_support::init();
        let owner = format!("{name}-{}", std::process::id());
        let dir = crate::safety::owner_dir(&owner);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        if enc_on {
            std::fs::write(dir.join("controller.txt"), format!("{CTL_KEY} = on\n")).unwrap();
        }
        if let Some(k) = key {
            std::fs::write(dir.join(KEY_FILE), k).unwrap();
            crate::safety::set_private(&dir.join(KEY_FILE));
        }
        (owner, dir.join("memories.kore"))
    }

    const K1: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const K2: &str = "ff02030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1fff";

    fn payload() -> String {
        r#"{"memories":[{"content":"the secret plan"}]}"#.to_string()
    }

    #[test]
    fn e1_round_trip_and_ciphertext_on_disk() {
        let (_o, p) = setup("enc-e1", true, Some(K1));
        write_payload(&p, &payload()).unwrap();
        assert_eq!(read_payload(&p).unwrap().unwrap(), payload());
        let bytes = std::fs::read(&p).unwrap();
        assert!(!bytes.windows(10).any(|w| w == b"secret pla"), "plaintext leaked to disk");
        assert!(bytes.windows(6).any(|w| w == MAGIC.as_bytes()));
        // a second write after the first still reads back
        write_payload(&p, "second").unwrap();
        assert_eq!(read_payload(&p).unwrap().unwrap(), "second");
    }

    #[test]
    fn e2_wrong_key_refuses_and_touches_nothing() {
        let (_o, p) = setup("enc-e2", true, Some(K1));
        write_payload(&p, &payload()).unwrap();
        let before = std::fs::read(&p).unwrap();
        let dir = p.parent().unwrap().to_path_buf();
        // wrong key: the pure open fails with the ENCRYPTION error
        let stored = crate::aru_store::read_raw_payload(&p).unwrap().unwrap();
        let bad = parse_key(K2).unwrap();
        let e = open(&p, &bad, &stored).unwrap_err();
        assert!(is_enc_error(&e), "{e}");
        // now install the wrong key in the key file and go through the real paths (fresh process state)
        KNOWN.lock().unwrap().as_mut().unwrap().remove(&p);
        std::fs::write(dir.join(KEY_FILE), K2).unwrap();
        crate::safety::set_private(&dir.join(KEY_FILE));
        let r = read_payload(&p).unwrap_err().to_string();
        assert!(is_enc_error(&r), "{r}");
        let w = write_payload(&p, "overwrite attempt").unwrap_err().to_string();
        assert!(is_enc_error(&w), "{w}");
        // guarded_load must not quarantine it either
        let g = crate::memory_safety::guarded_load(&p, |q| read_payload(q).map(Some).map_err(|e| e.to_string())).unwrap_err();
        assert!(is_enc_error(&g), "{g}");
        assert_eq!(std::fs::read(&p).unwrap(), before, "file bytes changed");
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert!(!names.iter().any(|n| n.contains("corrupt") || n.contains("read-only") || n.contains("readonly") || n.ends_with(".tmp")), "{names:?}");
        // the right key still opens it
        std::fs::write(dir.join(KEY_FILE), K1).unwrap();
        crate::safety::set_private(&dir.join(KEY_FILE));
        assert_eq!(read_payload(&p).unwrap().unwrap(), payload());
    }

    #[test]
    fn e3_tamper_detected() {
        let (_o, p) = setup("enc-e3", true, Some(K1));
        write_payload(&p, &payload()).unwrap();
        let stored = crate::aru_store::read_raw_payload(&p).unwrap().unwrap();
        let key = parse_key(K1).unwrap();
        let mut b = stored.clone().into_bytes();
        let i = MAGIC.len() + 40;
        b[i] = if b[i] == b'0' { b'1' } else { b'0' };
        let bad = String::from_utf8(b).unwrap();
        let e = open(&p, &key, &bad).unwrap_err();
        assert!(is_enc_error(&e), "{e}");
        // truncated and garbage forms also fail loudly
        assert!(open(&p, &key, &format!("{MAGIC}abcd")).is_err());
        assert!(open(&p, &key, &format!("{MAGIC}zz")).is_err());
        // a tampered file on disk: write it raw, then the real read fails and the file is untouched
        crate::aru_store::write_raw_payload(&p, &bad).unwrap();
        KNOWN.lock().unwrap().as_mut().unwrap().remove(&p);
        let before = std::fs::read(&p).unwrap();
        assert!(is_enc_error(&read_payload(&p).unwrap_err().to_string()));
        assert!(is_enc_error(&write_payload(&p, "x").unwrap_err().to_string()));
        assert_eq!(std::fs::read(&p).unwrap(), before);
    }

    #[test]
    fn e4_plaintext_opens_and_stays_plain_when_off() {
        let (_o, p) = setup("enc-e4", false, None); // no controller key, no encryption key at all
        write_payload(&p, &payload()).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        assert!(bytes.windows(10).any(|w| w == b"secret pla"), "off must store plaintext");
        assert_eq!(read_payload(&p).unwrap().unwrap(), payload());
        write_payload(&p, "again").unwrap();
        assert_eq!(read_payload(&p).unwrap().unwrap(), "again");
        // a plaintext file also opens when the controller later turns encryption on but no key exists yet: reads work
        std::fs::write(p.parent().unwrap().join("controller.txt"), format!("{CTL_KEY} = on\n")).unwrap();
        assert_eq!(read_payload(&p).unwrap().unwrap(), "again");
    }

    #[test]
    fn e5_migration_with_backup_round_trip() {
        let (_o, p) = setup("enc-e5", false, Some(K1));
        write_payload(&p, &payload()).unwrap();
        let original = std::fs::read(&p).unwrap();
        let m = migrate_file(&p, true).unwrap();
        assert!(m.contains("encrypted"), "{m}");
        let dir = p.parent().unwrap();
        let backup = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).find(|q| q.to_string_lossy().contains(".pre-enc-")).expect("backup made");
        assert_eq!(std::fs::read(&backup).unwrap(), original, "backup differs from the original");
        assert!(!std::fs::read(&p).unwrap().windows(10).any(|w| w == b"secret pla"));
        assert_eq!(read_payload(&p).unwrap().unwrap(), payload());
        // sticky: a write with the controller off stays encrypted
        write_payload(&p, "later").unwrap();
        assert!(is_sealed(&crate::aru_store::read_raw_payload(&p).unwrap().unwrap()));
        // idempotent
        assert!(migrate_file(&p, true).unwrap().contains("already"));
        // and back to plaintext
        assert!(migrate_file(&p, false).unwrap().contains("decrypted"));
        assert_eq!(crate::aru_store::read_raw_payload(&p).unwrap().unwrap(), "later");
    }

    #[test]
    fn e5b_failed_migration_restores_original() {
        let (_o, p) = setup("enc-e5b", false, None); // no key: migration to encrypted must fail before touching anything
        write_payload(&p, &payload()).unwrap();
        let before = std::fs::read(&p).unwrap();
        let e = migrate_file(&p, true).unwrap_err();
        assert!(is_enc_error(&e), "{e}");
        assert_eq!(std::fs::read(&p).unwrap(), before);
    }

    #[test]
    fn e6_missing_key_with_setting_on_refuses_write_and_creates_nothing() {
        let (_o, p) = setup("enc-e6", true, None);
        let e = write_payload(&p, &payload()).unwrap_err().to_string();
        assert!(is_enc_error(&e), "{e}");
        assert!(!p.exists(), "a refused write must not create the store");
        let names: Vec<_> = std::fs::read_dir(p.parent().unwrap()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert!(!names.iter().any(|n| n.contains("memories")), "{names:?}");
    }

    #[test]
    fn key_parsing_rules() {
        let d = std::env::temp_dir();
        assert!(key_from(Some(K1.into()), &d).is_ok());
        assert!(is_enc_error(&key_from(Some("abcd".into()), &d).unwrap_err()));
        assert!(is_enc_error(&key_from(Some("zz".repeat(32)), &d).unwrap_err()));
        assert!(is_enc_error(&key_from(None, &d.join("no-such-dir-enc")).unwrap_err()));
    }
}
