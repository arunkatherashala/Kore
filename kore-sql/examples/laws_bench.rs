//! Proven data laws on the NYC taxi month and a synthetic table (docs/LAWS.md).
//!
//! 1. Loads the taxi Parquet file, registers the brain's rule codes as laws (every row verified), prints which
//!    hold exactly and the violating-row count of each that does not.
//! 2. Writes a synthetic table with planted laws to Parquet (for DuckDB) and loads it back.
//! 3. Runs scripts/laws/queries.tsv with laws on and laws off (a context without laws): checks on = off, the
//!    expected law use, and times RUNS alternating runs of each (min / median ms); `analyse_us` is one
//!    `explain_laws` call (parse + law analysis, an upper bound of the hook's cost). Results go to OUT/<id>.tsv for
//!    scripts/laws/duck_compare.py.
//!
//! usage: cargo run --release -p kore-sql --example laws_bench -- TAXI.parquet CODES.tsv QUERIES.tsv OUT_DIR [RUNS]
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;
use std::time::Instant;

const SYN_ROWS: usize = 2_000_000;
const SYN_CODES: [&str; 9] = [
    "notnull|k",
    "dom|k|1;2;3",
    "dom|flag|A;B",
    "thr|amt|10000",
    "neg|cnt",
    "thr|cnt|6",
    "imp|k|2|fee|0",
    "idea|eq:k:1|thr~amt~5000",
    "idea|out:flag:B|thr~fee~150",
];

/// Same generator as kore-sql/tests/laws.rs, more rows.
fn synthetic(n: usize) -> DataBlock {
    let (mut k, mut flag, mut amt, mut fee, mut cnt) = (vec![], vec![], vec![], vec![], vec![]);
    for i in 0..n {
        let kk = (i % 3) as i64 + 1;
        k.push(Some(kk));
        flag.push(match i % 5 {
            0 => None,
            1 | 2 => Some("A".to_string()),
            _ => Some("B".to_string()),
        });
        let a = ((i * 37) % 10_001) as f64 / 100.0;
        amt.push(if i % 97 == 0 { None } else { Some(if kk == 1 { (a / 2.0 * 100.0).floor() / 100.0 } else { a }) });
        let f = if kk == 2 {
            0.0
        } else if i % 5 >= 3 {
            2.5
        } else {
            1.5
        };
        fee.push(if i % 89 == 0 { None } else { Some(f) });
        cnt.push(if i % 13 == 0 { None } else { Some((i % 7) as i64) });
    }
    DataBlock::new(vec![
        Column::int64("k", k),
        Column::str_col("flag", flag),
        Column::float64("amt", amt),
        Column::float64("fee", fee),
        Column::int64("cnt", cnt),
    ])
    .unwrap()
}

fn cell(c: &ColumnData, i: usize) -> String {
    match c {
        ColumnData::Int64(v) => v[i].map(|x| x.to_string()),
        ColumnData::Float64(v) => v[i].map(|x| format!("{x:e}")),
        ColumnData::Bool(v) => v[i].map(|x| x.to_string()),
        ColumnData::Str(v) => v[i].clone(),
        ColumnData::StrDict { codes, dict } => {
            (codes[i] != kore_core::DICT_NULL).then(|| dict[codes[i] as usize].clone())
        }
    }
    .unwrap_or_else(|| "NULL".into())
}

fn rows_text(b: &DataBlock) -> String {
    let mut s = String::new();
    for r in 0..b.num_rows {
        let line: Vec<String> = b.columns.iter().map(|c| cell(&c.data, r)).collect();
        s.push_str(&line.join("\t"));
        s.push('\n');
    }
    s
}

/// Warm-up, then `runs` rounds alternating laws on / laws off (so drift hits both): (min, median) ms each.
fn time_pair(
    on: &KqlContext,
    off: &KqlContext,
    sql: &str,
    runs: usize,
) -> ((f64, f64), (f64, f64), DataBlock, DataBlock) {
    let ra = on.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rb = off.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let (mut ta, mut tb) = (Vec::new(), Vec::new());
    for i in 0..runs {
        for (j, c) in [on, off].into_iter().enumerate() {
            let c = if i % 2 == 0 {
                c
            } else if j == 0 {
                off
            } else {
                on
            };
            let t0 = Instant::now();
            c.query(sql).unwrap();
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            if std::ptr::eq(c, on) {
                ta.push(ms)
            } else {
                tb.push(ms)
            }
        }
    }
    let mm = |mut t: Vec<f64>| {
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        (t[0], t[t.len() / 2])
    };
    (mm(ta), mm(tb), ra, rb)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (taxi, codes, queries, out) = (&a[1], &a[2], &a[3], std::path::PathBuf::from(&a[4]));
    let runs: usize = a.get(5).and_then(|s| s.parse().ok()).unwrap_or(5);
    std::fs::create_dir_all(&out).unwrap();
    println!("threads={}", rayon::current_num_threads());

    let t0 = Instant::now();
    let block = kore_parquet::ParquetReader::new(taxi).read().expect("taxi parquet");
    println!("taxi load: {} rows in {:.0} ms", block.num_rows, t0.elapsed().as_secs_f64() * 1000.0);
    let syn_path = out.join("syn.parquet");
    kore_parquet::ParquetWriter::write_file(&synthetic(SYN_ROWS), &syn_path).unwrap();
    let syn = kore_parquet::ParquetReader::new(&syn_path).read().unwrap();

    let mut off = KqlContext::new();
    off.register("taxi", block);
    off.register("syn", syn);
    let mut on = off.clone();

    let text = std::fs::read_to_string(codes).unwrap();
    let code_list: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let reg = on.register_law_codes("taxi", &code_list).unwrap();
    println!("taxi laws: {} codes, {} hold exactly (accepted), {} do not (rejected), {} unsupported; verify {:.0} ms (content {:016x})",
        code_list.len(), reg.accepted.len(), reg.rejected.len(), reg.unsupported.len(), reg.verify_ms, reg.content_hash);
    for c in &reg.accepted {
        println!("  accepted\t0\t{c}");
    }
    for (c, n, first) in &reg.rejected {
        println!("  rejected\t{n}\t{c}\tfirst row {}", first.unwrap_or(0));
    }
    for (c, why) in &reg.unsupported {
        println!("  unsupported\t-\t{c}\t{why}");
    }
    let sreg = on.register_law_codes("syn", &SYN_CODES).unwrap();
    println!(
        "syn laws: {} rows, {} accepted, {} rejected; verify {:.0} ms",
        sreg.rows,
        sreg.accepted.len(),
        sreg.rejected.len(),
        sreg.verify_ms
    );
    assert_eq!(sreg.accepted.len(), SYN_CODES.len());

    let q = std::fs::read_to_string(queries).unwrap();
    println!("id\texpect\tgot\ton_min\ton_med\toff_min\toff_med\trows\tequal\tanalyse_us");
    let mut bad = 0;
    for line in q.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let f: Vec<&str> = line.splitn(4, '\t').collect();
        let (id, expect, sql) = (f[0], f[2], f[3]);
        let ((on_min, on_med), (off_min, off_med), ra, rb) = time_pair(&on, &off, sql, runs);
        let t0 = Instant::now();
        let used = on.explain_laws(sql).unwrap();
        let plan_us = t0.elapsed().as_secs_f64() * 1e6;
        let got = if used.is_empty() {
            "-"
        } else if used.iter().any(|l| l.contains("contradicts")) {
            "c"
        } else {
            "d"
        };
        let (ta, tb) = (rows_text(&ra), rows_text(&rb));
        let equal = ta == tb;
        if !equal || got != expect {
            bad += 1;
        }
        std::fs::write(out.join(format!("{id}.tsv")), &ta).unwrap();
        println!(
            "{id}\t{expect}\t{got}\t{on_min:.2}\t{on_med:.2}\t{off_min:.2}\t{off_med:.2}\t{}\t{equal}\t{plan_us:.0}",
            ra.num_rows
        );
        for u in used {
            println!("    {u}");
        }
    }
    println!("mismatches (on != off or unexpected law use): {bad}");
    if bad > 0 {
        std::process::exit(1);
    }
}
