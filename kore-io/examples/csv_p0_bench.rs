//! CSV load benchmark for docs/CSV_P0.md.
//!
//! usage: csv_p0_bench <old|new> <file.csv> <runs> [dump.csv]
//! Prints each run's load time, p50/p95, row count, malformed-row report (new
//! reader) and the process peak commit (Windows). With a dump path, writes the
//! loaded block (line 1 names, line 2 types, then rows; every non-NULL value
//! quoted, NULL as an empty unquoted field) for the pandas/DuckDB comparison.

#[path = "../tests/legacy_csv/mod.rs"]
mod legacy;

use kore_core::{ColumnData, DataBlock};
use std::io::Write;
use std::time::Instant;

#[cfg(windows)]
fn peak_commit_bytes() -> Option<u64> {
    #[repr(C)]
    struct Pmc {
        cb: u32,
        faults: u32,
        peak_ws: usize,
        ws: usize,
        qpp: usize,
        qp: usize,
        qpnp: usize,
        qnp: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(h: isize, p: *mut Pmc, cb: u32) -> i32;
    }
    let mut p = Pmc {
        cb: std::mem::size_of::<Pmc>() as u32,
        faults: 0,
        peak_ws: 0,
        ws: 0,
        qpp: 0,
        qp: 0,
        qpnp: 0,
        qnp: 0,
        pagefile: 0,
        peak_pagefile: 0,
    };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut p, p.cb) };
    if ok != 0 {
        Some(p.peak_pagefile as u64)
    } else {
        None
    }
}
#[cfg(not(windows))]
fn peak_commit_bytes() -> Option<u64> {
    None
}

fn kind(d: &ColumnData) -> &'static str {
    match d {
        ColumnData::Int64(_) => "Int64",
        ColumnData::Float64(_) => "Float64",
        ColumnData::Bool(_) => "Bool",
        ColumnData::Str(_) => "Str",
        ColumnData::StrDict { .. } => "StrDict",
    }
}

fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn dump(b: &DataBlock, path: &str) {
    let mut w = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let names: Vec<String> = b.columns.iter().map(|c| q(&c.name)).collect();
    writeln!(w, "{}", names.join(",")).unwrap();
    let kinds: Vec<&str> = b.columns.iter().map(|c| kind(&c.data)).collect();
    writeln!(w, "{}", kinds.join(",")).unwrap();
    for r in 0..b.num_rows {
        let row: Vec<String> = b
            .columns
            .iter()
            .map(|c| match &c.data {
                ColumnData::Int64(v) => v[r].map(|x| q(&x.to_string())).unwrap_or_default(),
                ColumnData::Float64(v) => v[r].map(|x| q(&format!("{x:?}"))).unwrap_or_default(),
                ColumnData::Bool(v) => v[r].map(|x| q(&x.to_string())).unwrap_or_default(),
                d => d.get_str(r).map(q).unwrap_or_default(),
            })
            .collect();
        writeln!(w, "{}", row.join(",")).unwrap();
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (mode, path, runs) = (a[1].as_str(), a[2].as_str(), a[3].parse::<usize>().unwrap());
    let mut ms = Vec::new();
    let mut last = None;
    for _ in 0..runs {
        let t = Instant::now();
        let (b, rep) = match mode {
            "old" => {
                let f = std::fs::File::open(path).unwrap();
                (legacy::read_from(std::io::BufReader::new(f), b',', true).unwrap(), None)
            }
            _ => {
                let (b, r) = kore_io::CsvReader::new(path).read_with_report().unwrap();
                (b, Some(r))
            }
        };
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
        last = Some((b, rep)); // dropped at the next assignment, after the next load
    }
    let (b, rep) = last.unwrap();
    let mut s = ms.clone();
    s.sort_by(|x, y| x.partial_cmp(y).unwrap());
    let pct = |p: f64| s[(((s.len() - 1) as f64) * p).round() as usize];
    println!("mode={mode} runs={runs} ms={:?}", ms.iter().map(|x| x.round() as u64).collect::<Vec<_>>());
    println!("p50_ms={:.0} p95_ms={:.0}", pct(0.5), pct(0.95));
    println!("rows={} cols={}", b.num_rows, b.columns.len());
    let kinds: Vec<String> = b.columns.iter().map(|c| format!("{}:{}", c.name, kind(&c.data))).collect();
    println!("types={}", kinds.join(" "));
    if let Some(r) = rep {
        println!(
            "malformed={} short={} long={} first={:?}",
            r.malformed_rows, r.short_rows, r.long_rows, r.first_malformed
        );
    }
    if let Some(p) = peak_commit_bytes() {
        println!("peak_commit_mb={:.0}", p as f64 / 1048576.0);
    }
    if let Some(d) = a.get(4) {
        dump(&b, d);
        println!("dump={d}");
    }
}
