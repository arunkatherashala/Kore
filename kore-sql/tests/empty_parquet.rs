//! Empty Parquet tables in SQL. The fixtures (kore-parquet/tests/empty_files, written by pyarrow) are `small` (3 rows)
//! and two 0-row files of the same schema: `empty` (one row group of 0 rows) and `empty_norg` (no row group).
//! Expected answers are DuckDB 1.4.3's on the same files. Before the fix a 0-row file loaded with no columns, so
//! `s LEFT JOIN e ON s.id = e.id` failed (e.id unknown) instead of returning the left rows with NULLs.
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

fn path(name: &str) -> String {
    format!("{}/../kore-parquet/tests/empty_files/{name}.parquet", env!("CARGO_MANIFEST_DIR")).replace('\\', "/")
}

fn cell(c: &Column, i: usize) -> String {
    match &c.data {
        ColumnData::Int64(v) => v[i].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Float64(v) => v[i].map_or("NULL".into(), |x| {
            if x.fract() == 0.0 && x.abs() < 1e15 {
                format!("{}", x as i64)
            } else {
                x.to_string()
            }
        }),
        ColumnData::Bool(v) => v[i].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Str(v) => v[i].clone().unwrap_or_else(|| "NULL".into()),
        ColumnData::StrDict { codes, dict } => {
            if codes[i] == u32::MAX {
                "NULL".into()
            } else {
                dict[codes[i] as usize].clone()
            }
        }
    }
}

fn rows(b: &DataBlock) -> String {
    (0..b.num_rows)
        .map(|i| b.columns.iter().map(|c| cell(c, i)).collect::<Vec<_>>().join(","))
        .collect::<Vec<_>>()
        .join(";")
}

fn ctx() -> KqlContext {
    let mut c = KqlContext::new();
    for (t, f) in [("s", "small"), ("e", "empty"), ("z", "empty_norg")] {
        c.execute_dml(&format!("LOAD TABLE {t} FROM '{}'", path(f))).unwrap();
    }
    c
}

/// (query, DuckDB 1.4.3's rows: columns joined by `,`, rows by `;`)
const CASES: &[(&str, &str)] = &[
    ("SELECT COUNT(*) FROM e", "0"),
    ("SELECT SUM(id), MIN(f), MAX(s) FROM e", "NULL,NULL,NULL"),
    ("SELECT s.id, e.f FROM s LEFT JOIN e ON s.id = e.id ORDER BY s.id", "1,NULL;2,NULL;3,NULL"),
    ("SELECT COUNT(*) FROM s JOIN e ON s.id = e.id", "0"),
    ("SELECT s.id, z.s FROM s LEFT JOIN z ON s.id = z.id ORDER BY s.id", "1,NULL;2,NULL;3,NULL"),
    ("SELECT COUNT(*) FROM s JOIN z ON s.id = z.id", "0"),
    ("SELECT e.id, s.id FROM e LEFT JOIN s ON e.id = s.id", ""),
    ("SELECT COUNT(*), SUM(f) FROM z", "0,NULL"),
    ("SELECT b, COUNT(*) FROM e GROUP BY b", ""),
    ("SELECT s.id, COUNT(e.id) FROM s LEFT JOIN e ON s.id = e.id GROUP BY s.id ORDER BY s.id", "1,0;2,0;3,0"),
    ("SELECT id FROM s UNION ALL SELECT id FROM e ORDER BY id", "1;2;3"),
    ("SELECT COUNT(*) FROM s WHERE id IN (SELECT id FROM e)", "0"),
    (
        "SELECT s.id, e.d, e.ts, e.b FROM s LEFT JOIN e ON s.id = e.id WHERE s.id >= 2 ORDER BY s.id",
        "2,NULL,NULL,NULL;3,NULL,NULL,NULL",
    ),
    ("SELECT MAX(d), MIN(ts) FROM e", "NULL,NULL"),
    ("SELECT COUNT(*), SUM(s.id) FROM s LEFT JOIN z ON s.id = z.id", "3,6"),
    ("SELECT e.id, z.id FROM e LEFT JOIN z ON e.id = z.id", ""),
];

#[test]
fn empty_parquet_tables_match_duckdb() {
    let c = ctx();
    let mut bad = Vec::new();
    for (q, want) in CASES {
        match c.query(q) {
            Ok(b) if rows(&b) == *want => {}
            Ok(b) => bad.push(format!("{q}: got [{}], DuckDB [{want}]", rows(&b))),
            Err(e) => bad.push(format!("{q}: error {e}")),
        }
    }
    assert!(bad.is_empty(), "{} of {} differ:\n{}", bad.len(), CASES.len(), bad.join("\n"));
}

#[test]
fn empty_parquet_file_in_from_keeps_columns() {
    let c = KqlContext::new();
    for f in ["empty", "empty_norg"] {
        let b = c.query(&format!("SELECT id, f, s, d, ts, b, dec FROM '{}'", path(f))).unwrap();
        assert_eq!(b.num_rows, 0);
        assert_eq!(b.columns.len(), 7, "{f}");
    }
}
