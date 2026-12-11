//! The CSV reader as it was before CSV P0 (master-kore-engine ece92def),
//! kept only as a test/bench oracle: line split, no quoting, Vec<Vec<String>>.
#![allow(dead_code)]
use std::io::{self, BufRead};
use kore_core::{Column, ColumnData, DataBlock};

#[derive(Debug, Clone, PartialEq)]
enum InferredType { Int64, Float64, Bool, Str }

fn has_leading_zero(s: &str) -> bool {
    let t = s.strip_prefix('+').or_else(|| s.strip_prefix('-')).unwrap_or(s);
    let b = t.as_bytes();
    b.len() > 1 && b[0] == b'0' && b[1].is_ascii_digit()
}
fn infer_type(samples: &[&str]) -> InferredType {
    let non_empty: Vec<&str> = samples.iter().copied().filter(|s| !s.is_empty()).collect();
    if non_empty.is_empty() { return InferredType::Str; }
    if non_empty.iter().any(|s| has_leading_zero(s)) { return InferredType::Str; }

    if non_empty.iter().all(|s| s.parse::<i64>().is_ok()) { return InferredType::Int64; }
    if non_empty.iter().all(|s| s.parse::<f64>().is_ok()) { return InferredType::Float64; }

    let bool_vals = ["true","false","1","0","yes","no","t","f"];
    if non_empty.iter().all(|s| bool_vals.contains(&s.to_lowercase().as_str())) {
        return InferredType::Bool;
    }
    InferredType::Str
}
fn parse_bool(s: &str) -> Option<bool> {
    match s.to_lowercase().as_str() {
        "true"|"1"|"yes"|"t" => Some(true),
        "false"|"0"|"no"|"f" => Some(false),
        _ => None,
    }
}

pub fn read_from<R: BufRead>(reader: R, delimiter: u8, has_header: bool) -> io::Result<DataBlock> {
    let sample_rows = 1000usize;
    let mut lines: Vec<String> = reader.lines().collect::<io::Result<_>>()?;

    if lines.is_empty() {
        return Ok(DataBlock::empty());
    }

    let delimiter = delimiter as char;

    // Headers
    let headers: Vec<String> = if has_header {
        let h = lines.remove(0);
        h.split(delimiter).map(|s| s.trim().to_string()).collect()
    } else {
        let first_count = lines[0].split(delimiter).count();
        (0..first_count).map(|i| format!("col{i}")).collect()
    };

    let n_cols = headers.len();
    let n_rows = lines.len();

    // Parse all rows
    let raw: Vec<Vec<String>> = lines.iter()
        .map(|line| {
            let mut fields: Vec<String> = line.split(delimiter)
                .map(|s| s.trim().trim_matches('"').to_string())
                .collect();
            fields.resize(n_cols, String::new());
            fields
        })
        .collect();

    // Infer types from sample
    let sample_n = sample_rows.min(n_rows);
    let mut columns: Vec<Column> = Vec::with_capacity(n_cols);

    for (ci, name) in headers.iter().enumerate() {
        let samples: Vec<&str> = raw[..sample_n].iter()
            .map(|row| row[ci].as_str())
            .collect();
        let mut typ = infer_type(&samples);
        // The sample only covers the first rows. A non-text type must hold
        // for every row, or later values (text, leading-zero codes) would
        // be turned into NULL or lose digits; check the whole column.
        if typ != InferredType::Str && sample_n < n_rows {
            let all: Vec<&str> = raw.iter().map(|row| row[ci].as_str()).collect();
            typ = infer_type(&all);
        }

        let data = match typ {
            InferredType::Int64 => ColumnData::Int64(
                raw.iter().map(|row| row[ci].parse::<i64>().ok()).collect()
            ),
            InferredType::Float64 => ColumnData::Float64(
                raw.iter().map(|row| row[ci].parse::<f64>().ok()).collect()
            ),
            InferredType::Bool => ColumnData::Bool(
                raw.iter().map(|row| parse_bool(&row[ci])).collect()
            ),
            InferredType::Str => ColumnData::Str(
                raw.iter().map(|row| {
                    if row[ci].is_empty() { None } else { Some(row[ci].clone()) }
                }).collect()
            ),
        };
        columns.push(Column { name: name.clone(), data });
    }

    let _ = raw; // drop early
    Ok(DataBlock { columns, num_rows: n_rows })
}
