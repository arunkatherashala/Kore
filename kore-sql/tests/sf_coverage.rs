//! SF_COVERAGE (docs/SF_COVERAGE.md): warehouse-dialect probes on synthetic data, compared with answers produced by
//! DuckDB 1.4.3 (scripts/sf_coverage/oracle.py). Every probe runs twice: in KORE's default (Spark) dialect and with
//! `KqlContext::set_sf_dialect(true)`. Prints the pass counts per group; fails if fewer than `MIN_PASS` probes pass
//! in the Snowflake dialect or `MIN_PASS_DEFAULT` in the default one (regression floors). `SF_COV_VERBOSE=1` prints
//! every probe that fails in the Snowflake dialect.

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;

struct Probe {
    id: &'static str,
    group: &'static str,
    setup: &'static [&'static str],
    sql: &'static str,
    ordered: bool,
    expected: &'static str,
}

include!("sf_cov/data.rs");

/// Regression floors: number of probes that must pass (Snowflake dialect / default dialect).
const MIN_PASS: usize = 181;
const MIN_PASS_DEFAULT: usize = 142;

fn ctx(sf: bool) -> KqlContext {
    let mut c = KqlContext::new();
    c.set_sf_dialect(sf);
    for (n, b) in sf_tables() {
        c.register(n, b);
    }
    c
}

fn cell(c: &Column, r: usize) -> String {
    match &c.data {
        ColumnData::Int64(v) => v[r].map(|x| x.to_string()).unwrap_or("NULL".into()),
        ColumnData::Float64(v) => v[r].map(|x| x.to_string()).unwrap_or("NULL".into()),
        ColumnData::Bool(v) => v[r].map(|x| x.to_string()).unwrap_or("NULL".into()),
        ColumnData::Str(v) => v[r].clone().unwrap_or("NULL".into()),
        ColumnData::StrDict { codes, dict } => {
            if codes[r] == u32::MAX {
                "NULL".into()
            } else {
                dict[codes[r] as usize].clone()
            }
        }
    }
}

fn rows_of(b: &DataBlock) -> Vec<Vec<String>> {
    let n = b.columns.first().map(|c| c.data.len()).unwrap_or(0);
    (0..n).map(|r| b.columns.iter().map(|c| cell(c, r)).collect()).collect()
}

fn cell_ok(exp: &str, act: &str) -> bool {
    match exp.strip_prefix('#') {
        Some(e) => {
            let (Ok(a), Ok(e)) = (act.trim().parse::<f64>(), e.parse::<f64>()) else { return false };
            let d = (a - e).abs();
            d <= 1e-12 || d <= 1e-9 * a.abs().max(e.abs())
        }
        None => exp == act,
    }
}

fn row_ok(exp: &[&str], act: &[String]) -> bool {
    exp.len() == act.len() && exp.iter().zip(act).all(|(e, a)| cell_ok(e, a))
}

/// Ok(()) on pass, Err(reason) on failure.
fn run(p: &Probe, sf: bool) -> Result<(), String> {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut c = ctx(sf);
        for s in p.setup {
            c.execute_dml(s)?;
        }
        c.query(p.sql)
    }));
    let block = match res {
        Err(_) => return Err("PANIC".into()),
        Ok(Err(e)) => return if p.expected == "ERR" { Ok(()) } else { Err(format!("ERR({e})")) },
        Ok(Ok(b)) => b,
    };
    if p.expected == "ERR" {
        return Err("expected an error, got a result".into());
    }
    let act = rows_of(&block);
    let exp: Vec<Vec<&str>> = if p.expected == "<EMPTY>" {
        vec![]
    } else {
        p.expected.split('\n').map(|r| r.split('\t').collect()).collect()
    };
    let show = |rows: &[Vec<String>]| rows.iter().take(6).map(|r| r.join(",")).collect::<Vec<_>>().join(" | ");
    if act.len() != exp.len() {
        return Err(format!("{} rows, expected {}: {}", act.len(), exp.len(), show(&act)));
    }
    if p.ordered {
        for (i, (e, a)) in exp.iter().zip(&act).enumerate() {
            if !row_ok(e, a) {
                return Err(format!("row {i}: got {} expected {}", a.join(","), e.join(",")));
            }
        }
    } else {
        let mut used = vec![false; act.len()];
        for e in &exp {
            match (0..act.len()).find(|&j| !used[j] && row_ok(e, &act[j])) {
                Some(j) => used[j] = true,
                None => return Err(format!("missing row {} ; got {}", e.join(","), show(&act))),
            }
        }
    }
    Ok(())
}

#[test]
fn sf_coverage() {
    let verbose = std::env::var_os("SF_COV_VERBOSE").is_some();
    // (group, passed default, passed snowflake, probes)
    let mut groups: Vec<(&str, usize, usize, usize)> = vec![];
    let mut fails = vec![];
    for p in PROBES {
        let g = match groups.iter().position(|g| g.0 == p.group) {
            Some(i) => i,
            None => {
                groups.push((p.group, 0, 0, 0));
                groups.len() - 1
            }
        };
        groups[g].3 += 1;
        if run(p, false).is_ok() {
            groups[g].1 += 1;
        }
        match run(p, true) {
            Ok(()) => groups[g].2 += 1,
            Err(e) => fails.push(format!("{} [{}] {}\n    {}", p.id, p.group, p.sql, e)),
        }
    }
    let (td, ts): (usize, usize) = (groups.iter().map(|g| g.1).sum(), groups.iter().map(|g| g.2).sum());
    println!("SF_COV group    default  snowflake  probes");
    for g in &groups {
        println!("SF_COV {:<8} {:>7}  {:>9}  {:>6}", g.0, g.1, g.2, g.3);
    }
    println!("SF_COV total    {:>7}  {:>9}  {:>6}", td, ts, PROBES.len());
    if verbose {
        for f in &fails {
            println!("FAIL {f}");
        }
    }
    assert!(td >= MIN_PASS_DEFAULT, "{} probes pass in the default dialect, floor is {}", td, MIN_PASS_DEFAULT);
    assert!(
        ts >= MIN_PASS,
        "{} probes pass in the Snowflake dialect, floor is {}:\n{}",
        ts,
        MIN_PASS,
        fails.join("\n")
    );
}
