//! Text storage benchmark for docs/TEXT_STORAGE.md (X3 and numbers).
//!
//! usage: text_storage_bench <file.csv> <runs> [out.txt]
//! Loads the CSV through `CsvReader` (same reader as COPY), registers it as `t`,
//! prints load ms, the column kinds, the process peak commit (Windows), and
//! for each of the 4 X3 queries the p50 time over `runs` runs. With an output
//! path, writes every query result (one cell per line, NULL as `\N`) for the
//! DuckDB comparison.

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

pub const QUERIES: [&str; 4] = [
    "SELECT COUNT(*) FROM t",
    "SELECT city, COUNT(*) AS c FROM t WHERE city IN ('City0001', 'City0042', 'City0667', 'City1232', 'City1499', 'NoSuchCity') GROUP BY city ORDER BY city",
    "SELECT SUBSTR(code_zip, 1, 3) AS p, COUNT(*) AS c FROM t GROUP BY SUBSTR(code_zip, 1, 3) ORDER BY p",
    "SELECT COUNT(*) FROM t WHERE descr LIKE '%hotel%'",
];

fn cell(d: &ColumnData, r: usize) -> String {
    match d {
        ColumnData::Int64(v) => v[r].map(|x| x.to_string()).unwrap_or_else(|| "\\N".into()),
        ColumnData::Float64(v) => v[r].map(|x| format!("{}", x as i64)).unwrap_or_else(|| "\\N".into()),
        ColumnData::Bool(v) => v[r].map(|x| x.to_string()).unwrap_or_else(|| "\\N".into()),
        d => d.get_str(r).map(|s| s.to_string()).unwrap_or_else(|| "\\N".into()),
    }
}

fn kind(d: &ColumnData) -> String {
    match d {
        ColumnData::StrDict { dict, .. } => format!("StrDict({})", dict.len()),
        ColumnData::Str(_) => "Str".into(),
        ColumnData::Int64(_) => "Int64".into(),
        ColumnData::Float64(_) => "Float64".into(),
        ColumnData::Bool(_) => "Bool".into(),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (path, runs) = (a[1].as_str(), a[2].parse::<usize>().unwrap());
    let t = Instant::now();
    let block: DataBlock = kore_io::CsvReader::new(path).read().unwrap();
    let load_ms = t.elapsed().as_secs_f64() * 1000.0;
    let peak_load = peak_commit_bytes().unwrap_or(0);
    let kinds: Vec<String> = block.columns.iter().map(|c| format!("{}={}", c.name, kind(&c.data))).collect();
    println!("load_ms={:.0} rows={} peak_after_load_mb={}", load_ms, block.num_rows, peak_load / (1 << 20));
    println!("kinds: {}", kinds.join(" "));
    let mut ctx = kore_sql::KqlContext::new();
    ctx.register("t", block);
    let mut out = a.get(3).map(|p| std::io::BufWriter::new(std::fs::File::create(p).unwrap()));
    for (qi, q) in QUERIES.iter().enumerate() {
        let mut ms = Vec::new();
        let mut last = None;
        for _ in 0..runs {
            let t = Instant::now();
            let r = ctx.query(q).unwrap_or_else(|e| panic!("{q}: {e}"));
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
            last = Some(r);
        }
        ms.sort_by(|x, y| x.partial_cmp(y).unwrap());
        let r = last.unwrap();
        println!("q{} p50_ms={:.1} min_ms={:.1} rows={}", qi + 1, ms[ms.len() / 2], ms[0], r.num_rows);
        if let Some(w) = out.as_mut() {
            writeln!(w, "# q{}", qi + 1).unwrap();
            for row in 0..r.num_rows {
                let cells: Vec<String> = r.columns.iter().map(|c| cell(&c.data, row)).collect();
                writeln!(w, "{}", cells.join("|")).unwrap();
            }
        }
    }
    println!("peak_commit_mb={}", peak_commit_bytes().unwrap_or(0) / (1 << 20));
}
