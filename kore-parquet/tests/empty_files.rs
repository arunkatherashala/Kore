//! A 0-row Parquet file keeps its whole schema: every column, in order, with the type a non-empty file of the
//! same schema gives. Fixtures in `tests/empty_files/` were written by pyarrow (`tests/empty_files_gen/make_empty.py`):
//! `empty.parquet` has one row group of 0 rows, `empty_norg.parquet` no row group at all, `small.parquet` 3 rows.
//! Before the fix `ParquetReader::read` returned a block with no columns for both empty files.
use std::path::PathBuf;

use kore_core::{ColumnData, DataBlock};
use kore_parquet::{read_ranged, ParquetReader};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("empty_files").join(name)
}

fn kind(c: &ColumnData) -> &'static str {
    match c {
        ColumnData::Int64(_) => "int",
        ColumnData::Float64(_) => "float",
        ColumnData::Bool(_) => "bool",
        ColumnData::Str(_) | ColumnData::StrDict { .. } => "text",
    }
}

fn shape(b: &DataBlock) -> Vec<(String, &'static str, usize)> {
    b.columns.iter().map(|c| (c.name.clone(), kind(&c.data), c.data.len())).collect()
}

/// The schema of the non-empty file with 0 rows per column.
fn expected() -> Vec<(String, &'static str, usize)> {
    let small = ParquetReader::new(fixture("small.parquet")).read().unwrap();
    assert_eq!(small.num_rows, 3);
    shape(&small).into_iter().map(|(n, k, _)| (n, k, 0)).collect()
}

#[test]
fn empty_file_keeps_schema() {
    let want = expected();
    assert_eq!(want.iter().map(|w| w.0.as_str()).collect::<Vec<_>>(), ["id", "f", "s", "d", "ts", "b", "dec"]);
    assert_eq!(want.iter().map(|w| w.1).collect::<Vec<_>>(), ["int", "float", "text", "text", "text", "bool", "text"]);
    for name in ["empty.parquet", "empty_norg.parquet"] {
        let b = ParquetReader::new(fixture(name)).read().unwrap();
        assert_eq!(b.num_rows, 0, "{name}");
        assert_eq!(shape(&b), want, "{name}");
        let (b2, _) = ParquetReader::new(fixture(name)).read_with_stats().unwrap();
        assert_eq!(shape(&b2), want, "{name} read_with_stats");
        let bytes = std::fs::read(fixture(name)).unwrap();
        assert_eq!(shape(&ParquetReader::from_bytes(bytes).read().unwrap()), want, "{name} from bytes");
    }
}

#[test]
fn empty_file_ranged_read_keeps_schema() {
    let want = expected();
    for name in ["empty.parquet", "empty_norg.parquet"] {
        let bytes = std::fs::read(fixture(name)).unwrap();
        let len = bytes.len() as u64;
        let (b, _) = read_ranged(len, |s, l| Ok(bytes[s as usize..s as usize + l].to_vec()), None, None).unwrap();
        assert_eq!(b.num_rows, 0, "{name}");
        assert_eq!(shape(&b), want, "{name}");
        let (p, _) =
            read_ranged(len, |s, l| Ok(bytes[s as usize..s as usize + l].to_vec()), Some(&["ts", "id"]), None).unwrap();
        assert_eq!(shape(&p), vec![("id".to_string(), "int", 0), ("ts".to_string(), "text", 0)], "{name} projected");
    }
}
