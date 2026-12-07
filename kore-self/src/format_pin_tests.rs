//! Format pin (docs/format_sync.md, "Project rule"): the brain uses kore-store exactly as on `fileformat`; it never
//! edits it. This test fails when `kore-store/src` or `kore-store/Cargo.toml` differ from the pinned fileformat commit.
//! Offline: the expected hash is written here. Tests and fixtures of kore-store are not part of the hash (the brain
//! keeps extra compatibility fixtures there). Line endings are normalised (`\r` removed) so the checkout setting does
//! not matter.

use sha2::{Digest, Sha256};
use std::path::Path;

/// The fileformat commit the brain's kore-store comes from, and the hash of its `src/` and `Cargo.toml`.
pub const PIN_COMMIT: &str = "5bcb2d41";
pub const PIN_TREE_SHA256: &str = "2087f1c903e760ec6570baaf200344c14611abe711cd4ee9281a5e1564aa8d69";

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
         Make the change on fileformat, copy it with `git checkout origin/fileformat -- kore-store`, then update the pin here."
    );
}
