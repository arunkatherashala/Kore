//! Dictionary-rule measurement for docs/TEXT_STORAGE.md.
//!
//! usage: text_dict_rule <file.csv> <percent> <runs>
//! Loads the CSV with `CsvReader::dict_max_percent(percent)` (0 = no dictionaries), prints each run's
//! load ms, the p50, which text columns became dictionaries (and their sizes), an estimate of the text
//! column bytes, and the process peak commit (Windows). Run one process per percent so peaks are separate.

use kore_core::ColumnData;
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

/// Heap estimate of a text column: 24 bytes per `Option<String>` plus each heap block rounded up to 16
/// bytes; a dictionary column: 4 bytes per code plus its dictionary strings.
fn text_bytes(d: &ColumnData) -> usize {
    let s = |x: &str| if x.is_empty() { 0 } else { (x.len() + 15) / 16 * 16 };
    match d {
        ColumnData::Str(v) => v.iter().map(|x| 24 + x.as_deref().map_or(0, s)).sum(),
        ColumnData::StrDict { codes, dict } => codes.len() * 4 + dict.iter().map(|x| 24 + s(x)).sum::<usize>(),
        _ => 0,
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (path, pct, runs) = (a[1].as_str(), a[2].parse::<usize>().unwrap(), a[3].parse::<usize>().unwrap());
    let mut ms = Vec::new();
    let mut last = None;
    for _ in 0..runs {
        let t = Instant::now();
        let b = kore_io::CsvReader::new(path).dict_max_percent(pct).read().unwrap();
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
        last = Some(b);
    }
    let b = last.unwrap();
    let mut s = ms.clone();
    s.sort_by(|x, y| x.partial_cmp(y).unwrap());
    let dicts: Vec<String> = b
        .columns
        .iter()
        .filter_map(|c| match &c.data {
            ColumnData::StrDict { dict, .. } => Some(format!("{}({})", c.name, dict.len())),
            _ => None,
        })
        .collect();
    let text: usize = b.columns.iter().map(|c| text_bytes(&c.data)).sum();
    println!(
        "pct={pct} ms={:?} p50={:.0} text_mb={:.1} peak_commit_mb={} dicts=[{}]",
        ms.iter().map(|x| x.round() as u64).collect::<Vec<_>>(),
        s[s.len() / 2],
        text as f64 / (1 << 20) as f64,
        peak_commit_bytes().unwrap_or(0) / (1 << 20),
        dicts.join(" ")
    );
}
