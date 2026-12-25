//! Exit tests pre-registered in docs/SYNC_CANONICAL.md (X4): the brain's read path opens a canonical kore-3
//! fixture (copied from fileformat tests/fixtures/canonical) and an old-format file, both exactly.

use crate::ask::read_kore_any;
use kore_store::canonical::digest;
use std::path::PathBuf;

fn canon(name: &str) -> Vec<u8> {
    std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures_canonical").join(name)).unwrap()
}

/// The `expected.txt` section of one fixture (text after its "== name sha256 ..." line up to the next "==").
fn expected(name: &str) -> String {
    let all = String::from_utf8(canon("expected.txt")).unwrap().replace("\r\n", "\n");
    let head = format!("== {name} sha256 ");
    let start = all.find(&head).unwrap_or_else(|| panic!("{name} not in expected.txt"));
    let body = &all[start..];
    let body = &body[body.find('\n').unwrap() + 1..];
    let end = body.find("\n== ").map(|i| i + 1).unwrap_or(body.len());
    body[..end].to_string()
}

#[test]
fn canonical_kore3_fixtures_read_exactly() {
    for name in ["table_auto.kore", "table_zstd.kore", "raw_kore3.kore"] {
        let b = read_kore_any(&canon(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(digest::text(&b), expected(name), "{name}");
    }
}

/// Packed transforms (ids 7-9) inside a canonical file.
#[test]
fn canonical_packed_ids_7_to_9_read() {
    let b = read_kore_any(&canon("packed_table.kore")).unwrap();
    assert!(b.num_rows() > 0);
    // the same logical table as the plain fixture
    let plain = read_kore_any(&canon("table_auto.kore")).unwrap();
    assert_eq!(digest::text(&b), digest::text(&plain));
}

/// Old-format memory file (written by the pre-canonical writer, in tests/fixtures_dev): the brain path reads
/// it exactly as `KoreReader` does and the digest is pinned.
#[test]
fn old_format_memory_file_reads_identically() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures_dev");
    for rel in ["store/all_types.kore", "store/json_cols.kore", "kore-self/brain/rows.kore", "kore-self/brain/payload.kore"] {
        let bytes = std::fs::read(root.join(rel)).unwrap();
        let old = kore_store::KoreReader::from_bytes(&bytes).unwrap();
        let new = read_kore_any(&bytes).unwrap();
        assert_eq!(digest::text(&old), digest::text(&new), "{rel}");
        assert_eq!(old.num_rows(), new.num_rows(), "{rel}");
    }
}

/// The old reader refuses a canonical file with a clear message (no silent misread).
#[test]
fn raw_reader_refuses_envelope_clearly() {
    let e = kore_store::KoreReader::from_bytes(&canon("table_auto.kore")).unwrap_err().to_string();
    assert!(e.contains("canonical"), "{e}");
}
