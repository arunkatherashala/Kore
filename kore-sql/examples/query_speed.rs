//! Query-speed harness (docs/QUERY_SPEED.md). Loads one CSV into a session once, builds
//! small dimension tables from it with SQL, then runs the queries: a warm-up, then RUNS timed
//! runs each, and prints p50/p95/max per query. With DUMP_DIR it writes every result as
//! `qN.tsv` for `scripts/query_speed/compare.py`.
//!
//! usage: cargo run --release -p kore-sql --example query_speed -- FILE.csv [RUNS] [DUMP_DIR] [ONLY]
//! ONLY: comma-separated query names (e.g. `q3`) to time just those.
//! Threads: the rayon pool size (RAYON_NUM_THREADS); printed as `threads=`. `first=` is the warm-up run.
//! The SQL text is shared with `scripts/query_speed/duck.py` (keep both in step).
use kore_core::{ColumnData, DataBlock};
use std::time::Instant;

/// Dimension tables, built from `t` by both engines with the same SQL.
pub const DIMS: [(&str, &str); 3] = [
    ("dim_cat", "SELECT category, CASE WHEN category IN ('Grocery', 'Health', 'Beauty') THEN 'staples' ELSE 'other' END AS cat_group FROM t WHERE category IS NOT NULL AND category <> 'Toys' GROUP BY category"),
    ("dim_city", "SELECT city, SUBSTR(city, 5, 2) AS city_band FROM t WHERE city IS NOT NULL AND city <> 'City0007' GROUP BY city"),
    ("dim_region", "SELECT region, CASE WHEN region = 'North' THEN 'Ann' WHEN region = 'South' THEN 'Bob' ELSE 'Cara' END AS manager FROM t WHERE region IS NOT NULL AND region <> 'West' GROUP BY region"),
];

/// Extras: q2n is the SQL P0 latency shape (numbers in IN against the text column `code_x`; DuckDB runs it
/// with `TRY_CAST(code_x AS DOUBLE)`, see duck.py). q4b is LIKE on a plain (non-dictionary) text column,
/// since `name` loads as StrDict. q12 (docs/AGG_SPEED.md) is the TPC-H Q1 shape: a filter, two text keys, sums of
/// arithmetic, averages and COUNT(*).
pub const QUERIES: [(&str, &str); 14] = [
    ("q1", "SELECT COUNT(*) AS n FROM t"),
    ("q2", "SELECT category, COUNT(*) AS n, MIN(amount) AS mn, MAX(amount) AS mx, COUNT(DISTINCT city) AS nc, SUM(qty) AS sq FROM t WHERE code_x IN ('100', '150', '200', '250', '300', '350', '400', '450', '500', '999') GROUP BY category ORDER BY category NULLS FIRST"),
    ("q2n", "SELECT category, COUNT(*) AS n, MIN(amount) AS mn, MAX(amount) AS mx, COUNT(DISTINCT city) AS nc, SUM(qty) AS sq FROM t WHERE code_x IN (100, 150, 200, 250, 300, 350, 400, 450, 500, 999) GROUP BY category ORDER BY category NULLS FIRST"),
    ("q3", "SELECT SUBSTR(ts_created, 1, 4) AS yr, code_state, SUM(amount) AS s, COUNT(*) AS n FROM t GROUP BY SUBSTR(ts_created, 1, 4), code_state ORDER BY yr NULLS FIRST, code_state NULLS FIRST"),
    ("q4", "SELECT COUNT(*) AS n FROM t WHERE name LIKE '%,%'"),
    ("q4b", "SELECT COUNT(*) AS n FROM t WHERE descr LIKE '%lima%'"),
    ("q5", "SELECT x.region, CASE WHEN y.status IS NULL THEN 'missing' WHEN y.status = 'open' THEN 'open' ELSE 'other' END AS st, COUNT(*) AS n, SUM(x.qty) AS q FROM (SELECT id, region, qty FROM t WHERE qty > 2500) x LEFT JOIN (SELECT id, status FROM t WHERE units < 50) y ON x.id = y.id GROUP BY 1, 2 ORDER BY 1 NULLS FIRST, 2"),
    ("q6", "SELECT code_state, COUNT(prev_amt) AS n_prev, SUM(amount - prev_amt) AS s_diff, MAX(prev_amt) AS mx FROM (SELECT code_state, amount, LAG(amount) OVER (PARTITION BY code_state ORDER BY ts_created, id) AS prev_amt FROM t WHERE ts_created IS NOT NULL AND id IS NOT NULL) w GROUP BY code_state ORDER BY code_state NULLS FIRST"),
    ("q7", "SELECT c.cat_group, d.city_band, COUNT(*) AS n, SUM(t.qty) AS q, COUNT(c.cat_group) AS nc FROM t LEFT JOIN dim_cat c ON t.category = c.category LEFT JOIN dim_city d ON t.city = d.city GROUP BY c.cat_group, d.city_band ORDER BY 1 NULLS FIRST, 2 NULLS FIRST"),
    // join extras (docs/JOIN_SPEED.md): BIGINT self-join + text-key dimension, anti-shaped LEFT JOIN,
    // text output gather through two joins, IN-subquery semi join
    ("q8", "SELECT r.manager, COUNT(*) AS n, SUM(a.qty) AS q FROM t a JOIN t b ON a.id = b.id JOIN dim_region r ON b.region = r.region GROUP BY r.manager ORDER BY 1"),
    ("q9", "SELECT COUNT(*) AS n, SUM(t.qty) AS q FROM t LEFT JOIN dim_city d ON t.city = d.city WHERE d.city IS NULL"),
    ("q10", "SELECT t.id, t.name, t.city, d.city_band, c.cat_group FROM t JOIN dim_city d ON t.city = d.city LEFT JOIN dim_cat c ON t.category = c.category WHERE t.qty > 4950 AND t.id IS NOT NULL ORDER BY t.id"),
    ("q11", "SELECT t.region, COUNT(*) AS n, SUM(t.qty) AS q FROM t WHERE t.category IN (SELECT category FROM dim_cat WHERE cat_group = 'staples') GROUP BY t.region ORDER BY 1 NULLS FIRST"),
    ("q12", "SELECT category, status, SUM(qty) AS sq, SUM(amount) AS sa, SUM(amount * (1 - rate)) AS sd, SUM(amount * (1 - rate) * (1 + rate)) AS sc, AVG(qty) AS aq, AVG(amount) AS aa, AVG(rate) AS ar, COUNT(*) AS n FROM t WHERE ts_created <= '2022-06-30' GROUP BY category, status ORDER BY category NULLS FIRST, status NULLS FIRST"),
];

fn cell(c: &ColumnData, i: usize) -> String {
    match c {
        ColumnData::Int64(v) => v[i].map(|x| x.to_string()),
        ColumnData::Float64(v) => v[i].map(|x| format!("{x:e}")),
        ColumnData::Bool(v) => v[i].map(|x| x.to_string()),
        ColumnData::Str(v) => v[i].clone(),
        ColumnData::StrDict { codes, dict } => {
            if codes[i] == u32::MAX {
                None
            } else {
                Some(dict[codes[i] as usize].clone())
            }
        }
    }
    .unwrap_or_else(|| "\\N".to_string())
}

fn tag(c: &ColumnData) -> &'static str {
    match c {
        ColumnData::Int64(_) => "int",
        ColumnData::Float64(_) => "float",
        ColumnData::Bool(_) => "bool",
        _ => "text",
    }
}

fn dump(b: &DataBlock, path: &std::path::Path) {
    let mut s = String::new();
    s.push_str(&b.columns.iter().map(|c| format!("{}:{}", c.name, tag(&c.data))).collect::<Vec<_>>().join("\t"));
    s.push('\n');
    for i in 0..b.num_rows {
        s.push_str(&b.columns.iter().map(|c| cell(&c.data, i)).collect::<Vec<_>>().join("\t"));
        s.push('\n');
    }
    std::fs::write(path, s).unwrap();
}

/// (process CPU ms, page faults, working set MB, system available physical MB) on Windows; zeros elsewhere.
/// Used to explain a slow run: wall time far above CPU time / threads means the process was waiting
/// (paging, other processes); a fault burst with low available memory means paging.
#[cfg(windows)]
fn proc_stats() -> (f64, u64, f64, f64) {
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
    #[repr(C)]
    struct Mem {
        len: u32,
        load: u32,
        total: u64,
        avail: u64,
        tpage: u64,
        apage: u64,
        tvirt: u64,
        avirt: u64,
        aext: u64,
    }
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(h: isize, p: *mut Pmc, cb: u32) -> i32;
        fn GetProcessTimes(h: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        fn GlobalMemoryStatusEx(m: *mut Mem) -> i32;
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
    let mut m = Mem {
        len: std::mem::size_of::<Mem>() as u32,
        load: 0,
        total: 0,
        avail: 0,
        tpage: 0,
        apage: 0,
        tvirt: 0,
        avirt: 0,
        aext: 0,
    };
    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
    unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut p, p.cb);
        GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        GlobalMemoryStatusEx(&mut m);
    }
    ((k + u) as f64 / 1e4, p.faults as u64, p.ws as f64 / 1048576.0, m.avail as f64 / 1048576.0)
}
#[cfg(not(windows))]
fn proc_stats() -> (f64, u64, f64, f64) {
    (0.0, 0, 0.0, 0.0)
}

/// Process peak commit in MB (Windows `PeakPagefileUsage`); 0 elsewhere.
#[cfg(windows)]
fn peak_commit_mb() -> f64 {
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
    unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut p, p.cb);
    }
    p.peak_pagefile as f64 / 1048576.0
}
#[cfg(not(windows))]
fn peak_commit_mb() -> f64 {
    0.0
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).expect("usage: query_speed FILE.csv [RUNS] [DUMP_DIR] [ONLY]");
    let runs: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(30);
    let dump_dir = args.get(3).filter(|s| !s.is_empty() && s.as_str() != "-").map(std::path::PathBuf::from);
    let only: Option<Vec<String>> = args.get(4).map(|s| s.split(',').map(|x| x.to_string()).collect());

    let bytes = std::fs::read(path).unwrap();
    let t0 = Instant::now();
    let block = kore_io::CsvReader::from_bytes(&bytes).unwrap();
    let load_ms = t0.elapsed().as_secs_f64() * 1e3;
    drop(bytes);
    let peak_load_mb = peak_commit_mb();
    println!(
        "file={path} rows={} load_ms={load_ms:.1} runs={runs} threads={} (set RAYON_NUM_THREADS to change)",
        block.num_rows,
        rayon::current_num_threads()
    );
    println!(
        "types: {}",
        block
            .columns
            .iter()
            .map(|c| format!(
                "{}:{}",
                c.name,
                match &c.data {
                    ColumnData::StrDict { .. } => "dict",
                    d => tag(d),
                }
            ))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut ctx = kore_sql::KqlContext::new();
    ctx.register("t", block);
    for (name, sql) in DIMS {
        let mut d = ctx.query(sql).unwrap_or_else(|e| panic!("{name}: {e}"));
        // A GROUP BY result names its columns `t.category` (qualified). Registered as a table, such names
        // do not resolve as `c.category`: a join on them silently returns 0 rows (see docs/QUERY_SPEED.md,
        // findings). The harness strips the qualifier so the dimension tables have plain names.
        for c in &mut d.columns {
            if let Some(p) = c.name.rfind('.') {
                c.name = c.name[p + 1..].to_string();
            }
        }
        println!("{name}: {} rows", d.num_rows);
        if let Some(dir) = &dump_dir {
            std::fs::create_dir_all(dir).unwrap();
            dump(&d, &dir.join(format!("{name}.tsv")));
        }
        ctx.register(name, d);
    }
    for (name, sql) in QUERIES {
        if let Some(o) = &only {
            if !o.iter().any(|x| x == name) {
                continue;
            }
        }
        // first run (warm-up) timed separately: it is the first time this query shape meets the data
        let t = Instant::now();
        let r = ctx.query(sql).unwrap_or_else(|e| panic!("{name}: {e}"));
        let first_ms = t.elapsed().as_secs_f64() * 1e3;
        if let Some(dir) = &dump_dir {
            dump(&r, &dir.join(format!("{name}.tsv")));
        }
        let mut v = Vec::with_capacity(runs);
        let mut diag: Vec<(f64, f64, u64, f64, f64)> = Vec::with_capacity(runs); // wall, cpu, faults, ws, avail
                                                                                 // QS_AB=1 (docs/JOIN_SPEED.md): every timed run is preceded by one run with the join-speed paths switched off
                                                                                 // (join chain and typed key kernels), so old and new path see the same machine load; printed as `old`.
                                                                                 // QS_AB_AGG=1 (docs/AGG_SPEED.md): the same, with the aggregation-speed paths switched off instead.
                                                                                 // QS_AB_SYNTH=1 (docs/SYNTH_SPEED.md): the same, with the synthetic-speed paths switched off.
        let ab_agg = std::env::var_os("QS_AB_AGG").is_some();
        let ab_synth = std::env::var_os("QS_AB_SYNTH").is_some();
        let ab = ab_agg || ab_synth || std::env::var_os("QS_AB").is_some();
        let switch = |off: bool| {
            if ab_synth {
                kore_sql::testing::set_no_fast_ts(off);
                kore_sql::testing::set_no_order_key_shadow(off);
            } else if ab_agg {
                kore_sql::testing::set_no_typed_agg(off);
                kore_sql::testing::set_no_case_col(off);
                kore_sql::testing::set_no_window_order(off);
                kore_sql::testing::set_no_agg_shadow(off);
            } else {
                kore_sql::testing::set_no_join_chain(off);
                kore_sql::testing::set_no_typed_keys(off);
            }
        };
        let mut old_v: Vec<f64> = Vec::new();
        for _ in 0..runs {
            if ab {
                switch(true);
                let t = Instant::now();
                std::hint::black_box(ctx.query(sql).unwrap());
                old_v.push(t.elapsed().as_secs_f64() * 1e3);
                switch(false);
            }
            let s0 = proc_stats();
            let t = Instant::now();
            let r = ctx.query(sql).unwrap();
            let ms = t.elapsed().as_secs_f64() * 1e3;
            let s1 = proc_stats();
            v.push(ms);
            diag.push((ms, s1.0 - s0.0, s1.1.saturating_sub(s0.1), s1.2, s1.3));
            std::hint::black_box(r);
        }
        let mut sorted = v.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let med = sorted[sorted.len() / 2];
        for (i, d) in diag.iter().enumerate() {
            if d.0 > 3.0 * med && d.0 > med + 50.0 {
                println!("  slow run {name}#{i}: wall={:.1}ms cpu={:.1}ms faults={} ws={:.0}MB sys_avail={:.0}MB (median {:.1}ms)", d.0, d.1, d.2, d.3, d.4, med);
            }
        }
        let mut cpu: Vec<f64> = diag.iter().map(|d| d.1).collect();
        cpu.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mut flt: Vec<u64> = diag.iter().map(|d| d.2).collect();
        flt.sort();
        println!("  {name} process cpu per run (all threads, 15.6 ms ticks): p50={:.1}ms max={:.1}ms; wall p50 {:.1}ms; page faults p50={}", cpu[cpu.len() / 2], cpu[cpu.len() - 1], med, flt[flt.len() / 2]);
        let v = sorted;
        let p = |q: f64| v[((v.len() as f64 - 1.0) * q).round() as usize];
        println!(
            "{name} first={first_ms:9.1}ms p50={:9.1}ms p95={:9.1}ms max={:9.1}ms rows={} min={:.1}ms",
            p(0.5),
            p(0.95),
            v[v.len() - 1],
            r.num_rows,
            v[0]
        );
        if ab {
            old_v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let o = |q: f64| old_v[((old_v.len() as f64 - 1.0) * q).round() as usize];
            println!(
                "{name} old (switched off, interleaved) p50={:9.1}ms p95={:9.1}ms max={:9.1}ms min={:.1}ms",
                o(0.5),
                o(0.95),
                old_v[old_v.len() - 1],
                old_v[0]
            );
        }
    }
    println!("peak_commit_mb after_load={peak_load_mb:.0} end={:.0}", peak_commit_mb());
}
