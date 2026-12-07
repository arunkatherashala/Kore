//! Flat result rows (one JSON object per row, as a harness prints them) stored as a KORE file.
//!
//! Owner rule: every runtime-persisted file is KORE, never `.json` / `.jsonl`. Harnesses that used to append a
//! line to a `.jsonl` file append a row here instead (`append`), and read the rows back with `read`.
//!
//! Layout: one KORE file (`KoreWriter`), one column per top-level key, in first-seen key order. A column is
//! `Int64` when every non-null value is an integer that fits i64, `Float64` when every non-null value is a number,
//! `Bool` when every non-null value is a boolean, and `Str` otherwise: a column whose values are all strings keeps
//! its name; any other mix (objects, arrays, mixed types) is a `Str` column named `<key>:json` holding the JSON
//! text of each value. A missing key or `null` is a null cell; `read` leaves null cells out of the row object. Only
//! top-level objects are rows. The file is rewritten whole through a `.kore.tmp` file and a rename (harness-sized
//! files: a few hundred rows).

#![allow(dead_code)]

use kore_core::{Column, ColumnData, DataBlock};
use kore_store::{KoreReader, KoreWriter};
use serde_json::{Map, Value};
use std::path::Path;

const JSON_SUFFIX: &str = ":json";

/// All rows of the file (empty when it does not exist).
pub fn read(path: &Path) -> Result<Vec<Value>, String> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let b = KoreReader::read_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut rows: Vec<Map<String, Value>> = (0..b.num_rows).map(|_| Map::new()).collect();
    for c in &b.columns {
        let (name, json) = match c.name.strip_suffix(JSON_SUFFIX) {
            Some(n) => (n.to_string(), true),
            None => (c.name.clone(), false),
        };
        for (i, row) in rows.iter_mut().enumerate() {
            let v = match &c.data {
                ColumnData::Int64(v) => v[i].map(Value::from),
                ColumnData::Float64(v) => v[i].map(Value::from),
                ColumnData::Bool(v) => v[i].map(Value::from),
                _ => match c.data.get_str(i) {
                    Some(s) if json => Some(serde_json::from_str(s).map_err(|e| format!("{}: column {}: {e}", path.display(), c.name))?),
                    Some(s) => Some(Value::from(s)),
                    None => None,
                },
            };
            if let Some(v) = v {
                row.insert(name.clone(), v);
            }
        }
    }
    Ok(rows.into_iter().map(Value::Object).collect())
}

/// The rows as one KORE block (see the module comment for the column types).
pub fn block(rows: &[Value]) -> Result<DataBlock, String> {
    let mut keys: Vec<String> = vec![];
    for r in rows {
        let o = r.as_object().ok_or("a row must be a JSON object")?;
        for k in o.keys() {
            if k.ends_with(JSON_SUFFIX) {
                return Err(format!("key {k}: the suffix {JSON_SUFFIX} is reserved"));
            }
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
    }
    let mut cols = vec![];
    for k in &keys {
        let vals: Vec<Option<&Value>> = rows.iter().map(|r| r.get(k).filter(|v| !v.is_null())).collect();
        let all = |f: &dyn Fn(&Value) -> bool| vals.iter().flatten().all(|v| f(v));
        let col = if all(&|v| v.is_i64() || (v.is_u64() && v.as_u64().unwrap() <= i64::MAX as u64)) {
            Column::int64(k, vals.iter().map(|v| v.and_then(|v| v.as_i64())).collect())
        } else if all(&|v| v.is_number()) {
            Column::float64(k, vals.iter().map(|v| v.and_then(|v| v.as_f64())).collect())
        } else if all(&|v| v.is_boolean()) {
            Column::bool_col(k, vals.iter().map(|v| v.and_then(|v| v.as_bool())).collect())
        } else if all(&|v| v.is_string()) {
            Column::str_col(k, vals.iter().map(|v| v.and_then(|v| v.as_str()).map(str::to_string)).collect())
        } else {
            Column::str_col(&format!("{k}{JSON_SUFFIX}"), vals.iter().map(|v| v.map(|v| v.to_string())).collect())
        };
        cols.push(col);
    }
    if cols.is_empty() {
        // a KORE block needs a column: rows without any key
        cols.push(Column::bool_col("_row", vec![None; rows.len()]));
    }
    DataBlock::new(cols).map_err(|e| e.to_string())
}

/// Write `rows` as the whole file (through `<file>.kore.tmp` and a rename).
pub fn write(path: &Path, rows: &[Value]) -> Result<(), String> {
    let b = block(rows)?;
    let tmp = path.with_extension("kore.tmp");
    KoreWriter::write_file(&tmp, &b).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Append one row (the file is read, extended and rewritten).
pub fn append(path: &Path, row: Value) -> Result<(), String> {
    let mut rows = read(path)?;
    rows.push(row);
    write(path, &rows)
}

/// K1: any KORE file as text (tab-separated, a header line of `name:type`), so a human can read it without other
/// tools. Tabs, newlines and backslashes in values are written as `\t`, `\n`, `\\`; a null cell is empty.
pub fn dump(path: &Path, max_rows: Option<usize>) -> Result<String, String> {
    let b = KoreReader::read_file(path).map_err(|e| format!("{}: not readable as a plain KORE table: {e} (a log segment with a dictionary is read through the log, e.g. self_sql)", path.display()))?;
    let esc = |s: &str| s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n").replace('\r', "\\r");
    let mut out = b.columns.iter().map(|c| format!("{}:{}", esc(&c.name), c.data.dtype())).collect::<Vec<_>>().join("\t");
    out.push('\n');
    let n = max_rows.map_or(b.num_rows, |m| m.min(b.num_rows));
    for i in 0..n {
        let cells: Vec<String> = b
            .columns
            .iter()
            .map(|c| match &c.data {
                ColumnData::Int64(v) => v[i].map(|x| x.to_string()).unwrap_or_default(),
                ColumnData::Float64(v) => v[i].map(|x| x.to_string()).unwrap_or_default(),
                ColumnData::Bool(v) => v[i].map(|x| x.to_string()).unwrap_or_default(),
                d => match d.get_str(i) {
                    Some(s) => esc(s),
                    None => match d.get_value(i) {
                        kore_core::Value::Null => String::new(),
                        v => esc(&format!("{v:?}")),
                    },
                },
            })
            .collect();
        out.push_str(&cells.join("\t"));
        out.push('\n');
    }
    if n < b.num_rows {
        out.push_str(&format!("# {} of {} rows shown\n", n, b.num_rows));
    }
    Ok(out)
}

/// K1a: one log row from `key=value` pairs (all values text, plus `ts`) appended to a KORE table.
pub fn note(path: &Path, pairs: &[String]) -> Result<Value, String> {
    if path.extension().and_then(|e| e.to_str()) != Some("kore") {
        return Err("the note file must end in .kore".into());
    }
    if pairs.is_empty() {
        return Err("no key=value pairs".into());
    }
    let mut row = Map::new();
    row.insert("ts".into(), Value::String(crate::versioned::now_iso()));
    for p in pairs {
        let Some((k, v)) = p.split_once('=') else { return Err(format!("'{p}' is not key=value")) };
        if k.is_empty() || k.len() > 40 || k == "ts" || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("bad key '{k}' (1-40 of [A-Za-z0-9_], not ts)"));
        }
        if v.len() > 4000 {
            return Err(format!("the value of {k} is longer than 4000 bytes"));
        }
        if row.insert(k.to_string(), Value::String(v.to_string())).is_some() {
            return Err(format!("key '{k}' is given twice"));
        }
    }
    let row = Value::Object(row);
    append(path, row.clone())?;
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dump_shows_a_kore_table_as_text() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.kore");
        append(&p, json!({ "a": 1, "b": "x\ty", "c": true })).unwrap();
        append(&p, json!({ "a": 2, "c": false })).unwrap();
        let t = dump(&p, None).unwrap();
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 3, "{t}");
        assert!(lines[0].starts_with("a:") && lines[0].contains("\tb:") && lines[0].contains("\tc:"), "{t}");
        assert_eq!(lines[1], "1\tx\\ty\ttrue");
        assert!(lines[2].starts_with("2\t") && lines[2].ends_with("\tfalse"), "{t}");
        assert!(dump(&p, Some(1)).unwrap().contains("# 1 of 2 rows shown"));
        std::fs::write(d.path().join("bad.kore"), "no").unwrap();
        assert!(dump(&d.path().join("bad.kore"), None).is_err());
    }

    #[test]
    fn note_appends_text_rows_and_refuses_bad_input() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("runlog.kore");
        note(&p, &["event=start".into(), "file=taxi_08.parquet".into()]).unwrap();
        note(&p, &["event=exit".into(), "code=0".into()]).unwrap();
        let rows = read(&p).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["event"], "start");
        assert_eq!(rows[1]["code"], "0");
        assert!(rows[1]["ts"].as_str().unwrap().len() >= 19);
        assert!(note(&d.path().join("x.txt"), &["a=b".into()]).is_err());
        assert!(note(&p, &[]).is_err());
        assert!(note(&p, &["nokey".into()]).is_err());
        assert!(note(&p, &["bad key=1".into()]).is_err());
        assert!(note(&p, &["ts=1".into()]).is_err());
        assert!(note(&p, &["a=1".into(), "a=2".into()]).is_err());
        let txt = d.path().join("plain.kore");
        std::fs::write(&txt, "not kore").unwrap();
        assert!(note(&txt, &["a=b".into()]).is_err());
        assert_eq!(read(&p).unwrap().len(), 2);
        assert!(std::fs::read_dir(d.path()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".json")));
    }

    #[test]
    fn rows_round_trip_as_a_kore_file_and_no_json_file_is_written() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("restart.kore");
        assert!(read(&p).unwrap().is_empty());
        let rows = vec![
            json!({ "type": "restart", "chunk": 5000, "is_error": false, "call_secs": 1.25, "kill_ms": null, "index_runs": { "runs": 2, "maintain": { "ms": 3.5 } }, "text": "" }),
            json!({ "type": "restart", "chunk": 5000, "is_error": true, "call_secs": 2.0, "kill_ms": 100, "kill_lag_ms": 12.5, "index_runs": null, "text": "x\ty\n\"q\"" }),
            json!({ "type": "restart", "chunk": 1, "is_error": false, "call_secs": 3, "stopped": ["a", 1] }),
        ];
        for r in &rows {
            append(&p, r.clone()).unwrap();
        }
        let back = read(&p).unwrap();
        assert_eq!(back.len(), 3);
        // nulls are left out; an integer in a float column reads back as that float
        let mut want = rows.clone();
        for w in want.iter_mut() {
            w.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        }
        want[2]["call_secs"] = json!(3.0);
        assert_eq!(back, want);
        // the file is a KORE file with typed columns
        let b = KoreReader::read_file(&p).unwrap();
        let ty = |n: &str| b.columns.iter().find(|c| c.name == n).map(|c| std::mem::discriminant(&c.data));
        assert_eq!(ty("chunk"), Some(std::mem::discriminant(&ColumnData::Int64(vec![]))));
        assert_eq!(ty("call_secs"), Some(std::mem::discriminant(&ColumnData::Float64(vec![]))));
        assert_eq!(ty("is_error"), Some(std::mem::discriminant(&ColumnData::Bool(vec![]))));
        assert!(ty("index_runs:json").is_some() && ty("stopped:json").is_some());
        // owner rule: storage is KORE only; the only file left is the .kore file (no .json / .jsonl, no tmp)
        let names: Vec<String> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["restart.kore".to_string()]);
        // not an object / a reserved name: refused, the file unchanged
        assert!(append(&p, json!([1, 2])).is_err());
        assert!(append(&p, json!({ "a:json": 1 })).is_err());
        assert_eq!(read(&p).unwrap().len(), 3);
    }
}
