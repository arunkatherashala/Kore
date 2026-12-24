//! Readers refuse what they do not know, loudly (no zstd needed: runs in every build).
//! Mirrors the Python and Java refusal tests, which use the same fixtures under
//! `tests/fixtures/canonical/refusals/`.
use kore_core::{Column, ColumnData, DataBlock};
use kore_store::canonical::{self as kc, CanonicalOptions};
use kore_store::codec::{ColumnCodec, Stage, Transform};
use kore_store::{KoreReader, WriteOptions};

fn small() -> DataBlock {
    DataBlock { num_rows: 3, columns: vec![
        Column { name: "id".into(), data: ColumnData::Int64(vec![Some(1), None, Some(3)]) },
        Column { name: "s".into(), data: ColumnData::Str(vec![Some("a".into()), Some("b".into()), None]) },
    ] }
}
fn plain() -> WriteOptions { WriteOptions { default: ColumnCodec { transform: Transform::Plain, stage: Stage::None }, columns: vec![] } }
fn file() -> Vec<u8> { kc::write(&small(), &CanonicalOptions::default().with_codecs(plain())).unwrap() }
fn err(d: &[u8]) -> String { kc::read(d).unwrap_err().to_string() }
fn edit(from: &str, to: &str) -> Vec<u8> {
    let f = file();
    let off: usize = std::str::from_utf8(&f[13..23]).unwrap().parse().unwrap();
    let h = std::str::from_utf8(&f[24..off - 9]).unwrap().replace(from, to);
    kc::envelope(&h, &f[off..]).unwrap()
}

#[test]
fn unknown_header_escape_version_is_refused() {
    let e = err(&edit("# HeaderEscape: 1", "# HeaderEscape: 2"));
    assert!(e.contains("header escape"), "{e}");
}

#[test]
fn unknown_layout_is_refused() {
    let e = err(&edit("kore-3", "kore-9"));
    assert!(e.contains("unsupported") && e.contains("kore-9"), "{e}");
}

#[test]
fn header_payload_disagreement_is_refused() {
    assert!(err(&edit("# Rows: 3", "# Rows: 4")).contains("disagrees"));
    assert!(err(&edit("#   id I64", "#   id STR")).contains("disagrees"));
}

#[test]
fn kore3_file_in_the_old_reader_path_is_refused_by_name() {
    let e = KoreReader::from_bytes(&file()).unwrap_err().to_string();
    assert!(e.contains("canonical") && e.contains("kore-3"), "{e}");
}

#[test]
fn refusal_fixtures_are_refused() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/canonical/refusals");
    let mut n = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().map_or(true, |x| x != "kore") { continue; }
        let msg = kc::read(&std::fs::read(&p).unwrap()).err()
            .unwrap_or_else(|| panic!("{} was read, must be refused", p.display())).to_string();
        assert!(!msg.is_empty());
        n += 1;
    }
    assert!(n >= 5, "refusal fixtures missing ({n})");
}
