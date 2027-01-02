//! `kore_parquet::meta` / `read_batches` (the brain's capped, timestamp-keeping reader; docs/BRAIN_NEEDS.md).
//!
//! Checked against the source values, against `ParquetReader::read` on the same file, and (ignored test, needs the
//! files of `tests/oracle_duckdb/make_files.py`) against DuckDB 1.4.3's own values for files DuckDB wrote.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow_array::{
    ArrayRef, BooleanArray, Date32Array, Float32Array, Float64Array, Int32Array, Int64Array, LargeStringArray,
    RecordBatch, StringArray, TimestampMicrosecondArray, TimestampMillisecondArray, TimestampNanosecondArray,
    TimestampSecondArray,
};
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use kore_core::{ColumnData, DataBlock};
use kore_parquet::{meta, read_batches, ParquetReader};
use parquet::arrow::ArrowWriter;
use parquet::file::properties::WriterProperties;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("kore_pq_read_batches");
    std::fs::create_dir_all(&d).unwrap();
    d.join(format!("{name}_{}.parquet", std::process::id()))
}

fn write(path: &Path, schema: Arc<Schema>, batches: &[RecordBatch], rg: usize) {
    let props = WriterProperties::builder().set_max_row_group_size(rg).build();
    let mut w = ArrowWriter::try_new(std::fs::File::create(path).unwrap(), schema, Some(props)).unwrap();
    for b in batches {
        w.write(b).unwrap();
    }
    w.close().unwrap();
}

fn row_groups(path: &Path) -> usize {
    use parquet::file::reader::{FileReader, SerializedFileReader};
    SerializedFileReader::new(std::fs::File::open(path).unwrap()).unwrap().metadata().num_row_groups()
}

/// Every batch `read_batches` hands out, and its return value.
fn batches(path: &Path, max_rows: usize, batch: usize) -> (Vec<DataBlock>, usize) {
    let mut out = Vec::new();
    let n = read_batches(path, max_rows, batch, |b| {
        out.push(b);
        Ok(())
    })
    .unwrap();
    (out, n)
}

/// The cells of column `ci` over all batches, as text that tells every value apart (float bits, NULL, text).
fn cells(bs: &[DataBlock], ci: usize) -> Vec<String> {
    let mut v = Vec::new();
    for b in bs {
        let c = &b.columns[ci].data;
        for r in 0..b.num_rows {
            v.push(cell(c, r));
        }
    }
    v
}

fn cell(c: &ColumnData, r: usize) -> String {
    match c {
        ColumnData::Int64(v) => v[r].map_or("NULL".into(), |x| format!("i{x}")),
        ColumnData::Float64(v) => {
            v[r].map_or("NULL".into(), |x| if x.is_nan() { "fNaN".into() } else { format!("f{:016x}", x.to_bits()) })
        }
        ColumnData::Bool(v) => v[r].map_or("NULL".into(), |x| format!("b{x}")),
        ColumnData::Str(v) => v[r].as_ref().map_or("NULL".into(), |x| format!("s{x}")),
        ColumnData::StrDict { codes, dict } => {
            if codes[r] == kore_core::DICT_NULL {
                "NULL".into()
            } else {
                format!("s{}", dict[codes[r] as usize])
            }
        }
    }
}

/// Seconds-resolution epoch value of `read`'s ISO text ("YYYY-MM-DD HH:MM:SS[.f]"), in units of `per_sec`.
fn iso_to_units(s: &str, per_sec: i64) -> i64 {
    let (date, time) = s.split_once(' ').unwrap();
    let mut d = date.split('-').map(|x| x.parse::<i64>().unwrap());
    let (y, m, dd) = (d.next().unwrap(), d.next().unwrap(), d.next().unwrap());
    // H. Hinnant's days_from_civil
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut t = hms.split(':').map(|x| x.parse::<i64>().unwrap());
    let secs = days * 86_400 + t.next().unwrap() * 3600 + t.next().unwrap() * 60 + t.next().unwrap();
    let frac_units =
        if frac.is_empty() { 0 } else { frac.parse::<i64>().unwrap() * per_sec / 10i64.pow(frac.len() as u32) };
    secs * per_sec + frac_units
}

const N: usize = 3_500;

fn all_types_file(path: &Path) -> Vec<ArrayRef> {
    let nul = |i: usize, m: usize, k: usize| i % m == k;
    let i64s: Vec<Option<i64>> =
        (0..N).map(|i| if nul(i, 11, 3) { None } else { Some((i as i64 * 7919) % 100_003 - 50_000) }).collect();
    let i32s: Vec<Option<i32>> =
        (0..N).map(|i| if nul(i, 13, 5) { None } else { Some(i as i32 * 31 - 50_000) }).collect();
    let specials = [f64::NAN, -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e-300];
    let f64s: Vec<Option<f64>> = (0..N)
        .map(|i| {
            if nul(i, 17, 1) {
                None
            } else if i % 17 < 9 {
                Some(specials[i % 7])
            } else {
                Some(i as f64 * 0.37 - 1000.125)
            }
        })
        .collect();
    let f32s: Vec<Option<f32>> =
        (0..N).map(|i| if nul(i, 19, 7) { None } else { Some(i as f32 * 0.5 - 3.25) }).collect();
    let texts = ["", "Y", "N", "café", "日本", "tab\there", "line\nbreak"];
    let strs: Vec<Option<String>> =
        (0..N).map(|i| if nul(i, 9, 0) { None } else { Some(format!("{}{}", texts[i % 7], i % 50)) }).collect();
    let ts = |m: usize, k: usize, base: i64, step: i64| -> Vec<Option<i64>> {
        (0..N).map(|i| if nul(i, m, k) { None } else { Some(base + i as i64 * step) }).collect()
    };
    let cols: Vec<ArrayRef> = vec![
        Arc::new(Int64Array::from(i64s)),
        Arc::new(Int32Array::from(i32s)),
        Arc::new(Float64Array::from(f64s)),
        Arc::new(Float32Array::from(f32s)),
        Arc::new(StringArray::from(strs.clone())),
        Arc::new(LargeStringArray::from(strs)),
        Arc::new(TimestampSecondArray::from(ts(12, 6, 951_782_400, 61))),
        Arc::new(TimestampMillisecondArray::from(ts(8, 1, -3_600_000, 999)).with_timezone("UTC")),
        Arc::new(TimestampMicrosecondArray::from(ts(7, 2, 1_704_067_200_000_000, 1_234_567))),
        Arc::new(TimestampNanosecondArray::from(ts(10, 4, -1_000_000_001, 1_000_003)).with_timezone("+02:00")),
    ];
    let fields: Vec<Field> = ["i64", "i32", "f64", "f32", "s", "ls", "ts_s", "ts_ms", "ts_us", "ts_ns"]
        .iter()
        .zip(&cols)
        .map(|(n, c)| Field::new(*n, c.data_type().clone(), true))
        .collect();
    let schema = Arc::new(Schema::new(fields));
    let b = RecordBatch::try_new(schema.clone(), cols.clone()).unwrap();
    write(path, schema, &[b], 1000);
    cols
}

#[test]
fn meta_gives_rows_and_arrow_types_from_the_footer() {
    let p = tmp("meta");
    all_types_file(&p);
    let (rows, fields) = meta(&p).unwrap();
    assert_eq!(rows, N as i64);
    let got: Vec<(&str, &str)> = fields.iter().map(|(n, t)| (n.as_str(), t.as_str())).collect();
    // the brain reads these strings: `Utf8` / `LargeUtf8`, `Int64`, `Float64`, and a timestamp unit from
    // `Timestamp(<Unit>, ..)` (kore-self ts_div / type_ok)
    assert_eq!(
        got,
        [
            ("i64", "Int64"),
            ("i32", "Int32"),
            ("f64", "Float64"),
            ("f32", "Float32"),
            ("s", "Utf8"),
            ("ls", "LargeUtf8"),
            ("ts_s", "Timestamp(Second, None)"),
            ("ts_ms", "Timestamp(Millisecond, Some(\"UTC\"))"),
            ("ts_us", "Timestamp(Microsecond, None)"),
            ("ts_ns", "Timestamp(Nanosecond, Some(\"+02:00\"))"),
        ]
    );
    assert!(meta(tmp("does_not_exist")).is_err());
    std::fs::remove_file(&p).ok();
}

#[test]
fn every_batch_size_gives_the_source_values_and_reads_output() {
    let p = tmp("values");
    let src = all_types_file(&p);
    assert_eq!(row_groups(&p), 4);
    let whole = ParquetReader::new(&p).read().unwrap();
    assert_eq!(whole.num_rows, N);
    let per_sec = [1i64, 1_000, 1_000_000, 1_000_000_000];
    for batch in [1usize, 7, 700, 999, 1000, 1024, 3_499, 3_500, 100_000] {
        let (bs, n) = batches(&p, N, batch);
        assert_eq!(n, N);
        assert_eq!(bs.iter().map(|b| b.num_rows).sum::<usize>(), N);
        assert!(bs.iter().all(|b| b.num_rows >= 1 && b.num_rows <= batch), "batch {batch}");
        for b in &bs {
            assert_eq!(
                b.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
                ["i64", "i32", "f64", "f32", "s", "ls", "ts_s", "ts_ms", "ts_us", "ts_ns"]
            );
            assert!(b.columns.iter().all(|c| c.data.len() == b.num_rows));
        }
        // numbers and text: the same cells as `read` (text as plain Str in both here: N < 65,536)
        for ci in 0..6 {
            assert_eq!(cells(&bs, ci), cells(std::slice::from_ref(&whole), ci), "batch {batch} column {ci}");
            assert!(bs.iter().all(|b| !matches!(b.columns[ci].data, ColumnData::StrDict { .. })));
        }
        // timestamps: Int64, exactly the stored value; `read` gives the same instant as ISO text
        for (k, ci) in (6..10).enumerate() {
            let want: Vec<Option<i64>> = match src[ci].data_type() {
                DataType::Timestamp(TimeUnit::Second, _) => {
                    src[ci].as_any().downcast_ref::<TimestampSecondArray>().unwrap().iter().collect()
                }
                DataType::Timestamp(TimeUnit::Millisecond, _) => {
                    src[ci].as_any().downcast_ref::<TimestampMillisecondArray>().unwrap().iter().collect()
                }
                DataType::Timestamp(TimeUnit::Microsecond, _) => {
                    src[ci].as_any().downcast_ref::<TimestampMicrosecondArray>().unwrap().iter().collect()
                }
                DataType::Timestamp(TimeUnit::Nanosecond, _) => {
                    src[ci].as_any().downcast_ref::<TimestampNanosecondArray>().unwrap().iter().collect()
                }
                t => panic!("{t:?}"),
            };
            let got: Vec<Option<i64>> = bs
                .iter()
                .flat_map(|b| match &b.columns[ci].data {
                    ColumnData::Int64(v) => v.clone(),
                    other => panic!("timestamp column {ci} is not Int64: {other:?}"),
                })
                .collect();
            assert_eq!(got, want, "batch {batch} column {ci}");
            let ColumnData::Str(text) = &whole.columns[ci].data else { panic!("read gives timestamps as text") };
            for (g, t) in got.iter().zip(text) {
                assert_eq!(g.is_none(), t.is_none());
                if let (Some(g), Some(t)) = (g, t) {
                    assert_eq!(*g, iso_to_units(t, per_sec[k]), "{t}");
                }
            }
        }
    }
    std::fs::remove_file(&p).ok();
}

#[test]
fn text_stays_plain_where_read_builds_a_dictionary() {
    let p = tmp("flags");
    let n = 150_000usize;
    let flag: Vec<Option<&str>> = (0..n)
        .map(|i| {
            if i % 97 == 0 {
                None
            } else if i % 5 == 0 {
                Some("Y")
            } else {
                Some("N")
            }
        })
        .collect();
    let schema =
        Arc::new(Schema::new(vec![Field::new("flag", DataType::Utf8, true), Field::new("id", DataType::Int64, false)]));
    let b = RecordBatch::try_new(
        schema.clone(),
        vec![Arc::new(StringArray::from(flag)), Arc::new(Int64Array::from((0..n as i64).collect::<Vec<_>>()))],
    )
    .unwrap();
    write(&p, schema, &[b], 70_000);
    let whole = ParquetReader::new(&p).read().unwrap();
    assert!(
        matches!(whole.columns[0].data, ColumnData::StrDict { .. }),
        "the case is real: read makes a dictionary column"
    );
    for batch in [65_536usize, 131_072] {
        let (bs, got) = batches(&p, n, batch);
        assert_eq!(got, n);
        assert!(bs.iter().all(|b| matches!(b.columns[0].data, ColumnData::Str(_))), "plain text, as the brain expects");
        assert_eq!(cells(&bs, 0), cells(std::slice::from_ref(&whole), 0));
        assert_eq!(cells(&bs, 1), cells(std::slice::from_ref(&whole), 1));
    }
    std::fs::remove_file(&p).ok();
}

#[test]
fn empty_file_reads_zero_rows_and_never_calls_back() {
    let p = tmp("empty");
    let schema = Arc::new(Schema::new(vec![
        Field::new("a", DataType::Int64, true),
        Field::new("s", DataType::Utf8, true),
        Field::new("t", DataType::Timestamp(TimeUnit::Microsecond, None), true),
    ]));
    write(&p, schema, &[], 1000);
    let (rows, fields) = meta(&p).unwrap();
    assert_eq!(rows, 0);
    assert_eq!(fields.len(), 3);
    let mut calls = 0;
    assert_eq!(
        read_batches(&p, 0, 10, |_| {
            calls += 1;
            Ok(())
        }),
        Ok(0)
    );
    assert_eq!(
        read_batches(&p, 5, 10, |_| {
            calls += 1;
            Ok(())
        }),
        Ok(0)
    );
    assert_eq!(calls, 0);
    assert_eq!(ParquetReader::new(&p).read().unwrap().num_rows, 0);
    std::fs::remove_file(&p).ok();
}

#[test]
fn row_cap_is_checked_on_the_footer_before_any_batch() {
    let p = tmp("cap");
    all_types_file(&p);
    let mut calls = 0;
    let e = read_batches(&p, N - 1, 100, |_| {
        calls += 1;
        Ok(())
    })
    .unwrap_err();
    assert!(e.contains("3500 rows") && e.contains("3499"), "{e}");
    assert_eq!(calls, 0);
    assert_eq!(read_batches(&p, N, 100, |_| Ok(())), Ok(N));
    // batch 0 is read as 1
    assert_eq!(
        read_batches(&p, N, 0, |b| {
            assert_eq!(b.num_rows, 1);
            Ok(())
        }),
        Ok(N)
    );
    std::fs::remove_file(&p).ok();
}

#[test]
fn callback_error_stops_the_read() {
    let p = tmp("stop");
    all_types_file(&p);
    let mut calls = 0;
    let e = read_batches(&p, N, 500, |_| {
        calls += 1;
        if calls == 2 {
            Err("enough".into())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    assert_eq!(e, "enough");
    assert_eq!(calls, 2);
    std::fs::remove_file(&p).ok();
}

#[test]
fn unsupported_types_are_refused_with_the_column_name() {
    for (name, dt, arr) in [
        ("flag_b", DataType::Boolean, Arc::new(BooleanArray::from(vec![Some(true), None])) as ArrayRef),
        ("day", DataType::Date32, Arc::new(Date32Array::from(vec![Some(1), None])) as ArrayRef),
    ] {
        let p = tmp(name);
        let schema = Arc::new(Schema::new(vec![Field::new("a", DataType::Int64, true), Field::new(name, dt, true)]));
        let b = RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![Some(1), Some(2)])), arr])
            .unwrap();
        write(&p, schema, &[b], 10);
        let e = read_batches(&p, 10, 10, |_| Ok(())).unwrap_err();
        assert!(e.contains(name) && e.contains("unsupported"), "{e}");
        std::fs::remove_file(&p).ok();
    }
    assert!(read_batches(tmp("missing_file"), 10, 10, |_| Ok(())).unwrap_err().starts_with("open:"));
}

// ── DuckDB 1.4.3 oracle ──

fn unesc(s: &str) -> String {
    let mut out = String::new();
    let mut it = s[1..].chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            out.push(match it.next().unwrap() {
                '\\' => '\\',
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                x => panic!("escape {x}"),
            });
        } else {
            out.push(c);
        }
    }
    out
}

/// Files written by `tests/oracle_duckdb/make_files.py`: every cell of `read_batches` equals DuckDB's value,
/// numbers and text also equal `read`'s, and timestamps are the stored integer in the column's unit.
#[test]
#[ignore = "needs KORE_PARQUET_DUCKDB_DIR (files of tests/oracle_duckdb/make_files.py)"]
fn duckdb_files_match_duckdb_values() {
    let dir = PathBuf::from(std::env::var("KORE_PARQUET_DUCKDB_DIR").expect("KORE_PARQUET_DUCKDB_DIR"));
    let mut checked = 0usize;
    for name in ["types", "empty", "one_group", "flags"] {
        let p = dir.join(format!("{name}.parquet"));
        let tsv = std::fs::read_to_string(dir.join(format!("{name}.tsv"))).unwrap();
        let mut lines = tsv.lines();
        let header: Vec<(String, String)> = lines
            .next()
            .unwrap()
            .split('\t')
            .map(|h| {
                let (a, b) = h.split_once(':').unwrap();
                (a.to_string(), b.to_string())
            })
            .collect();
        let want: Vec<Vec<&str>> = lines.map(|l| l.split('\t').collect()).collect();
        let groups: usize = std::fs::read_to_string(dir.join(format!("{name}.rg"))).unwrap().trim().parse().unwrap();
        assert_eq!(row_groups(&p), groups, "{name}");
        let (rows, fields) = meta(&p).unwrap();
        assert_eq!(rows as usize, want.len(), "{name}");
        assert_eq!(
            fields.iter().map(|f| f.0.clone()).collect::<Vec<_>>(),
            header.iter().map(|h| h.0.clone()).collect::<Vec<_>>()
        );
        let whole = ParquetReader::new(&p).read().unwrap();
        for batch in [1000usize, 65_536, 131_072] {
            let (bs, n) = batches(&p, want.len(), batch);
            assert_eq!(n, want.len());
            for (ci, (cname, kind)) in header.iter().enumerate() {
                let got = cells(&bs, ci);
                assert_eq!(got.len(), want.len());
                let unit_ns: i128 = match fields[ci].1.as_str() {
                    t if t.contains("Nanosecond") => 1,
                    t if t.contains("Microsecond") => 1_000,
                    t if t.contains("Millisecond") => 1_000_000,
                    t if t.contains("Second") => 1_000_000_000,
                    _ => 0,
                };
                assert_eq!(kind == "t", unit_ns != 0, "{name}.{cname}: {}", fields[ci].1);
                for (r, row) in want.iter().enumerate() {
                    let w = row[ci];
                    let g = &got[r];
                    let ok = if w == "\\N" {
                        g == "NULL"
                    } else {
                        match kind.as_str() {
                            "i" => *g == format!("i{w}"),
                            "s" => *g == format!("s{}", unesc(w)),
                            "f" => {
                                let x: f64 = match w {
                                    "nan" => f64::NAN,
                                    "inf" => f64::INFINITY,
                                    "-inf" => f64::NEG_INFINITY,
                                    v => v.parse().unwrap(),
                                };
                                if x.is_nan() {
                                    g == "fNaN"
                                } else {
                                    *g == format!("f{:016x}", x.to_bits())
                                }
                            }
                            "t" => {
                                let v: i128 = g.strip_prefix('i').expect("timestamp as Int64").parse().unwrap();
                                v * unit_ns == w.parse::<i128>().unwrap()
                            }
                            k => panic!("kind {k}"),
                        }
                    };
                    assert!(ok, "{name}.{cname} row {r} batch {batch}: kore {g}, duckdb {w}");
                    checked += 1;
                }
                if kind != "t" && !want.is_empty() {
                    assert_eq!(got, cells(std::slice::from_ref(&whole), ci), "{name}.{cname} vs read");
                }
                if kind == "s" {
                    assert!(bs.iter().all(|b| matches!(b.columns[ci].data, ColumnData::Str(_))));
                }
            }
        }
    }
    println!("duckdb oracle: {checked} cells equal");
}
