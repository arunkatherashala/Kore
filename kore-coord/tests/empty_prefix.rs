//! Parquet prefix scans over 0-row files (pyarrow fixtures of kore-parquet/tests/empty_files): a prefix holding only
//! empty files gives every column with 0 rows (before the fix a file with no row group failed "has no row groups"),
//! and an empty file next to a non-empty one adds no row.
use std::sync::Arc;

use kore_coord::scan::{scan_parquet_prefix, PrefixScan};
use kore_core::{ColumnData, DataBlock};
use kore_object_store::LocalStore;

fn dir_with(tag: &str, files: &[&str]) -> std::path::PathBuf {
    let src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../kore-parquet/tests/empty_files");
    let dir = std::env::temp_dir().join(format!("kore_empty_prefix_{tag}_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    for (i, f) in files.iter().enumerate() {
        std::fs::copy(src.join(format!("{f}.parquet")), dir.join(format!("part-{i}.parquet"))).unwrap();
    }
    dir
}

fn kinds(b: &DataBlock) -> Vec<(String, &'static str)> {
    b.columns
        .iter()
        .map(|c| {
            (
                c.name.clone(),
                match c.data {
                    ColumnData::Int64(_) => "int",
                    ColumnData::Float64(_) => "float",
                    ColumnData::Bool(_) => "bool",
                    ColumnData::Str(_) | ColumnData::StrDict { .. } => "text",
                },
            )
        })
        .collect()
}

fn want() -> Vec<(String, &'static str)> {
    [("id", "int"), ("f", "float"), ("s", "text"), ("d", "text"), ("ts", "text"), ("b", "bool"), ("dec", "text")]
        .iter()
        .map(|(n, k)| (n.to_string(), *k))
        .collect()
}

#[test]
fn prefix_of_empty_files_keeps_schema() {
    for (tag, files) in
        [("one_rg", &["empty"][..]), ("no_rg", &["empty_norg"][..]), ("both", &["empty_norg", "empty"][..])]
    {
        let dir = dir_with(tag, files);
        for filter in [None, Some("id > 1".to_string())] {
            let o = PrefixScan { filter: filter.clone(), threads: 2, ..Default::default() };
            let (b, _) = scan_parquet_prefix(Arc::new(LocalStore::new(&dir)), "", &o)
                .unwrap_or_else(|e| panic!("{tag} {filter:?}: {e}"));
            assert_eq!(b.num_rows, 0, "{tag}");
            assert_eq!(kinds(&b), want(), "{tag} {filter:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn prefix_with_empty_and_full_files() {
    let dir = dir_with("mixed", &["empty_norg", "small", "empty"]);
    let (b, _) =
        scan_parquet_prefix(Arc::new(LocalStore::new(&dir)), "", &PrefixScan { threads: 2, ..Default::default() })
            .unwrap();
    assert_eq!(b.num_rows, 3);
    assert_eq!(kinds(&b), want());
    std::fs::remove_dir_all(&dir).ok();
}
