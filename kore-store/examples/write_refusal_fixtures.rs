//! Regenerate tests/fixtures/canonical/refusals/*.kore (only when the format changes on purpose):
//!   cargo run -p kore-store --example write_refusal_fixtures
use kore_core::{Column, ColumnData, DataBlock};
use kore_store::canonical::{self as kc, CanonicalOptions};
use kore_store::codec::{ColumnCodec, Stage, Transform};
use kore_store::WriteOptions;

fn main() {
    let b = DataBlock { num_rows: 3, columns: vec![
        Column { name: "id".into(), data: ColumnData::Int64(vec![Some(1), None, Some(3)]) },
        Column { name: "s".into(), data: ColumnData::Str(vec![Some("a".into()), Some("b".into()), None]) },
    ] };
    let plain = WriteOptions { default: ColumnCodec { transform: Transform::Plain, stage: Stage::None }, columns: vec![] };
    let f = kc::write(&b, &CanonicalOptions::default().with_codecs(plain)).unwrap();
    let off: usize = std::str::from_utf8(&f[13..23]).unwrap().parse().unwrap();
    let header = std::str::from_utf8(&f[24..off - 9]).unwrap().to_string();
    let payload = &f[off..];
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/canonical/refusals");
    std::fs::create_dir_all(&dir).unwrap();
    let put = |name: &str, bytes: Vec<u8>| std::fs::write(dir.join(name), bytes).unwrap();
    let env = |h: String| kc::envelope(&h, payload).unwrap();
    put("unknown_layout.kore", env(header.replace("kore-3", "kore-9")));
    put("unknown_escape.kore", env(header.replace("# HeaderEscape: 1", "# HeaderEscape: 2")));
    put("rows_mismatch.kore", env(header.replace("# Rows: 3", "# Rows: 4")));
    put("dtype_mismatch.kore", env(header.replace("#   id I64", "#   id STR")));
    let mut cut = f.clone(); cut.truncate(f.len() - 7);
    put("truncated.kore", cut);
    let mut bad = f.clone(); bad[15] = b'x';
    put("bad_offset_line.kore", bad);
}
