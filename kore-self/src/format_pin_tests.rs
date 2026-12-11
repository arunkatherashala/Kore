//! Format pin (docs/format_sync.md, "Project rule"): the brain uses kore-store exactly as on `fileformat`; it never
//! edits it. This test fails when `kore-store/src` or `kore-store/Cargo.toml` differ from the pinned fileformat commit.
//! Offline: the expected hash is written here. Tests and fixtures of kore-store are not part of the hash (the brain's own
//! compatibility fixtures moved to kore-self/tests on 2026-12-10). Line endings are normalised (`\r` removed) so the checkout setting does
//! not matter.

use sha2::{Digest, Sha256};
use std::path::Path;

/// The format-home commit the brain's kore-store comes from (owner 2026-12-10: `format-u32-codes` abb2697d =
/// fileformat 5c17c157 + u32 dictionary codes; docs/engine_sync_2026-12-10.md), and the hash of its `src/` and `Cargo.toml`.
pub const PIN_COMMIT: &str = "abb2697d";
pub const PIN_TREE_SHA256: &str = "0e0be43cd51383fe48a7b96f40acbafb2146aee98249c9a6d71ac2e5d86084f1";

fn tree_hash(root: &Path) -> (usize, String) {
    fn walk(base: &Path, d: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut files = vec!["Cargo.toml".to_string()];
    walk(root, &root.join("src"), &mut files);
    files.sort();
    let mut h = Sha256::new();
    for f in &files {
        let b: Vec<u8> = std::fs::read(root.join(f)).unwrap().into_iter().filter(|&c| c != b'\r').collect();
        h.update(f.as_bytes());
        h.update([0]);
        h.update(b.len().to_string().as_bytes());
        h.update([0]);
        h.update(&b);
    }
    (files.len(), h.finalize().iter().map(|x| format!("{x:02x}")).collect())
}

#[test]
fn kore_store_is_the_pinned_fileformat_copy() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("kore-store");
    let (n, got) = tree_hash(&root);
    assert_eq!(
        got, PIN_TREE_SHA256,
        "kore-store/src or kore-store/Cargo.toml ({n} files) is not fileformat {PIN_COMMIT}: the brain's copy was edited (a fork). \
         Make the change at the format home, copy it with `git checkout <format commit> -- kore-store`, then update the pin here."
    );
}
