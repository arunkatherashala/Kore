//! The default build has no zstd (cargo feature `zstd` off): it writes lz4/raw only, reads everything
//! that does not hold zstd, and refuses a zstd file loudly. Compiled only in that configuration; the
//! zstd-on behavior is covered by every other test (run with `--features zstd`).
#![cfg(not(feature = "zstd"))]

use kore_core::{Column, ColumnData, DataBlock};
use kore_store::canonical::{self as kc, CanonicalOptions};
use kore_store::codec::{ColumnCodec, Stage, Transform};
use kore_store::WriteOptions;

fn table() -> DataBlock {
    let n = 5000;
    DataBlock { num_rows: n, columns: vec![
        Column { name: "id".into(), data: ColumnData::Int64((0..n as i64).map(Some).collect()) },
        Column { name: "s".into(), data: ColumnData::Str((0..n).map(|i| Some(format!("row number {}", i % 97))).collect()) },
    ] }
}

fn repo() -> std::path::PathBuf { std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..") }

#[test]
fn canonical_default_writes_no_zstd_and_round_trips() {
    let b = table();
    let f = kc::write(&b, &CanonicalOptions::default()).unwrap();
    let back = kc::read(&f).unwrap();
    assert_eq!(kc::digest::text(&back), kc::digest::text(&b));
    // a v2 file written without zstd has no zstd codec byte, so it reads in any build
    let v2 = kore_store::KoreWriter::to_bytes(&b);
    assert_eq!(kc::digest::text(&kc::read(&v2).unwrap()), kc::digest::text(&b));
}

#[test]
fn explicit_zstd_stage_is_refused_at_write() {
    let codecs = WriteOptions { default: ColumnCodec { transform: Transform::Auto, stage: Stage::Zstd }, columns: vec![] };
    let e = kc::write(&table(), &CanonicalOptions::default().with_codecs(codecs)).unwrap_err().to_string();
    assert!(e.contains("zstd"), "{e}");
}

#[test]
fn zstd_file_is_refused_with_a_clear_error_not_misread() {
    let f = std::fs::read(repo().join("tests/fixtures/canonical/table_zstd.kore")).unwrap();
    let e = kc::read(&f).unwrap_err().to_string();
    assert!(e.contains("zstd") && e.contains("feature"), "{e}");
}
