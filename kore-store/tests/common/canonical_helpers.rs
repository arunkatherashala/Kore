#![allow(dead_code)]
use kore_core::{Column, ColumnData, DataBlock};
use std::path::PathBuf;

pub fn repo() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..") }

pub fn col(name: &str, data: ColumnData) -> Column { Column { name: name.into(), data } }

pub fn block(cols: Vec<Column>) -> DataBlock {
    let n = cols.first().map_or(0, |c| c.data.len());
    DataBlock { columns: cols, num_rows: n }
}

/// Every dtype with its edge values and nulls (E3 / types_edge fixture).
pub fn edge_block() -> DataBlock {
    let big = (1i64 << 53) + 1;
    block(vec![
        col("i", ColumnData::Int64(vec![Some(0), Some(i64::MIN), Some(i64::MAX), Some(big), Some(-big), None, Some(9_007_199_254_740_993), Some(-1)])),
        col("f", ColumnData::Float64(vec![Some(0.5), Some(f64::NAN), Some(-0.0), Some(f64::INFINITY), Some(f64::NEG_INFINITY), None, Some(1e-300), Some(f64::MAX)])),
        col("b", ColumnData::Bool(vec![Some(true), Some(false), None, Some(true), Some(true), None, Some(false), Some(false)])),
        col("s", ColumnData::Str(vec![Some(String::new()), Some("héllo 🌼".into()), None, Some("line\nbreak".into()),
            Some("# not a header".into()), Some("\u{2028}sep".into()), Some("a=b | c]".into()), Some("x".repeat(300))])),
        col("null_i", ColumnData::Int64(vec![None; 8])),
        col("null_f", ColumnData::Float64(vec![None; 8])),
        col("null_b", ColumnData::Bool(vec![None; 8])),
        col("null_s", ColumnData::Str(vec![None; 8])),
    ])
}

/// Columns for every transform (E3 / transforms fixture), 2000 rows.
pub fn transforms_block() -> DataBlock {
    let n = 2000usize;
    block(vec![
        col("delta", ColumnData::Int64((0..n).map(|i| if i % 97 == 5 { None } else { Some(1_700_000_000_000 + 37 * i as i64) }).collect())),
        col("varint", ColumnData::Int64((0..n).map(|i| if i % 89 == 1 { None } else { Some((i as i64 % 300) - 150) }).collect())),
        col("dict", ColumnData::Str((0..n).map(|i| if i % 50 == 7 { None } else { Some(["red", "green", "blue", "ünï"][i % 4].to_string()) }).collect())),
        col("hex", ColumnData::Str((0..n).map(|i| if i % 61 == 3 { None } else { Some(format!("{:016x}", (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))) }).collect())),
        col("plain", ColumnData::Str((0..n).map(|i| if i % 43 == 2 { None } else { Some(format!("row {i} text")) }).collect())),
    ])
}

pub fn empty_block() -> DataBlock {
    DataBlock { columns: vec![
        col("i", ColumnData::Int64(vec![])), col("f", ColumnData::Float64(vec![])),
        col("b", ColumnData::Bool(vec![])), col("s", ColumnData::Str(vec![])),
    ], num_rows: 0 }
}

/// The 3000-row conformance table.
pub fn conformance_table() -> DataBlock {
    kore_store::canonical::read_file(&repo().join("conformance").join("default.kore")).unwrap()
}

/// Dtype class per column (StrDict and Str are both "str").
pub fn dtypes(b: &DataBlock) -> Vec<&'static str> {
    kore_store::canonical::digest::columns(b).into_iter().map(|c| c.1).collect()
}
