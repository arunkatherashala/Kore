//! B0 (docs/live_design.md): KORE against Parquet (uncompressed, Snappy, Zstd), CSV and JSON lines on one table.
//! usage: cargo run --release --example bench_b0 -- <in.parquet> <work dir> [runs=5]
//! Prints one tab-separated line per measure; the SQLite side is `scripts/bench_b0_sqlite.py` on the CSV written here.

use kore_core::{ColumnData, DataBlock};
use parquet::basic::{Compression, ZstdLevel};
use parquet::data_type::ByteArray;
use parquet::file::properties::WriterProperties;
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::parser::parse_message_type;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn time<T>(runs: usize, mut f: impl FnMut() -> T) -> (f64, T) {
    let mut ts = vec![];
    let mut last = None;
    for _ in 0..runs {
        let t = Instant::now();
        let r = f();
        ts.push(t.elapsed().as_secs_f64() * 1000.0);
        last = Some(r);
    }
    (median(ts), last.unwrap())
}

fn write_parquet(block: &DataBlock, path: &Path, comp: Compression) {
    let fields: Vec<String> = block
        .columns
        .iter()
        .map(|c| match &c.data {
            ColumnData::Int64(_) => format!("OPTIONAL INT64 {};", c.name),
            ColumnData::Float64(_) => format!("OPTIONAL DOUBLE {};", c.name),
            ColumnData::Bool(_) => format!("OPTIONAL BOOLEAN {};", c.name),
            _ => format!("OPTIONAL BYTE_ARRAY {} (UTF8);", c.name),
        })
        .collect();
    let schema = Arc::new(parse_message_type(&format!("message schema {{\n  {}\n}}", fields.join("\n  "))).unwrap());
    let props = Arc::new(WriterProperties::builder().set_compression(comp).set_max_row_group_size(block.num_rows.max(1)).build());
    let mut fw = SerializedFileWriter::new(std::fs::File::create(path).unwrap(), schema, props).unwrap();
    let mut rg = fw.next_row_group().unwrap();
    for col in &block.columns {
        let Some(mut cw) = rg.next_column().unwrap() else { continue };
        use parquet::column::writer::ColumnWriter;
        match (cw.untyped(), &col.data) {
            (ColumnWriter::Int64ColumnWriter(w), ColumnData::Int64(v)) => {
                let vals: Vec<i64> = v.iter().filter_map(|x| *x).collect();
                let defs: Vec<i16> = v.iter().map(|x| x.is_some() as i16).collect();
                w.write_batch(&vals, Some(&defs), None).unwrap();
            }
            (ColumnWriter::DoubleColumnWriter(w), ColumnData::Float64(v)) => {
                let vals: Vec<f64> = v.iter().filter_map(|x| *x).collect();
                let defs: Vec<i16> = v.iter().map(|x| x.is_some() as i16).collect();
                w.write_batch(&vals, Some(&defs), None).unwrap();
            }
            (ColumnWriter::BoolColumnWriter(w), ColumnData::Bool(v)) => {
                let vals: Vec<bool> = v.iter().filter_map(|x| *x).collect();
                let defs: Vec<i16> = v.iter().map(|x| x.is_some() as i16).collect();
                w.write_batch(&vals, Some(&defs), None).unwrap();
            }
            (ColumnWriter::ByteArrayColumnWriter(w), d) => {
                let n = block.num_rows;
                let strs: Vec<Option<String>> = (0..n).map(|i| d.get_str(i).map(|s| s.to_string())).collect();
                let vals: Vec<ByteArray> = strs.iter().filter_map(|x| x.as_deref()).map(|s| ByteArray::from(s.as_bytes())).collect();
                let defs: Vec<i16> = strs.iter().map(|x| x.is_some() as i16).collect();
                w.write_batch(&vals, Some(&defs), None).unwrap();
            }
            _ => panic!("column {} type mismatch", col.name),
        }
        cw.close().unwrap();
    }
    rg.close().unwrap();
    fw.close().unwrap();
}

fn cell(d: &ColumnData, i: usize) -> String {
    match d {
        ColumnData::Int64(v) => v[i].map(|x| x.to_string()).unwrap_or_default(),
        ColumnData::Float64(v) => v[i].map(|x| format!("{x}")).unwrap_or_default(),
        ColumnData::Bool(v) => v[i].map(|x| x.to_string()).unwrap_or_default(),
        d => d.get_str(i).unwrap_or("").to_string(),
    }
}

fn write_csv(block: &DataBlock, path: &Path) {
    use std::io::Write;
    let mut w = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    writeln!(w, "{}", block.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join(",")).unwrap();
    for i in 0..block.num_rows {
        let row: Vec<String> = block.columns.iter().map(|c| cell(&c.data, i)).collect();
        assert!(row.iter().all(|s| !s.contains(',') && !s.contains('"') && !s.contains('\n')), "a value needs CSV quoting");
        writeln!(w, "{}", row.join(",")).unwrap();
    }
}

fn write_jsonl(block: &DataBlock, path: &Path) {
    use std::io::Write;
    let mut w = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    for i in 0..block.num_rows {
        let mut m = serde_json::Map::new();
        for c in &block.columns {
            let v = match &c.data {
                ColumnData::Int64(v) => v[i].map(serde_json::Value::from),
                ColumnData::Float64(v) => v[i].map(serde_json::Value::from),
                ColumnData::Bool(v) => v[i].map(serde_json::Value::from),
                d => d.get_str(i).map(serde_json::Value::from),
            };
            m.insert(c.name.clone(), v.unwrap_or(serde_json::Value::Null));
        }
        writeln!(w, "{}", serde_json::Value::Object(m)).unwrap();
    }
}

fn size(p: &Path) -> u64 {
    std::fs::metadata(p).unwrap().len()
}

fn show(b: &DataBlock) -> String {
    let mut rows = vec![];
    for i in 0..b.num_rows {
        rows.push(b.columns.iter().map(|c| cell(&c.data, i)).collect::<Vec<_>>().join("|"));
    }
    rows.join(" ; ")
}

pub const QUERIES: [&str; 3] = [
    "SELECT COUNT(*) AS n, SUM(l_quantity) AS q FROM lineitem",
    "SELECT l_tax, SUM(l_extendedprice) AS s, COUNT(*) AS n FROM lineitem GROUP BY l_tax ORDER BY l_tax",
    "SELECT COUNT(*) AS n FROM lineitem WHERE l_discount > 0.05 AND l_quantity < 24",
];

/// B0c: a folder of CSV files with one header (concatenated in name order). Types: Int64 when every non-empty value
/// is an integer, Float64 when every one is a number, Str otherwise; an empty value is null.
fn read_csv_dir(dir: &Path) -> DataBlock {
    let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().map_or(false, |x| x == "csv")).collect();
    names.sort();
    let mut header: Option<Vec<String>> = None;
    let mut cols: Vec<Vec<String>> = vec![];
    for p in &names {
        let text = std::fs::read_to_string(p).unwrap();
        let mut lines = text.lines();
        let h: Vec<String> = lines.next().unwrap().split(',').map(|x| x.trim().to_string()).collect();
        match &header {
            None => {
                cols = vec![vec![]; h.len()];
                header = Some(h);
            }
            Some(old) => assert_eq!(old, &h, "{}: another header", p.display()),
        }
        for l in lines.filter(|l| !l.is_empty()) {
            let v: Vec<&str> = l.split(',').collect();
            assert_eq!(v.len(), cols.len(), "{}: a row with {} fields (quoted commas are not handled)", p.display(), v.len());
            for (c, x) in cols.iter_mut().zip(v) {
                c.push(x.trim().to_string());
            }
        }
    }
    let header = header.expect("no csv file");
    let columns = header
        .into_iter()
        .zip(cols)
        .map(|(name, v)| {
            let data = if v.iter().all(|x| x.is_empty() || x.parse::<i64>().is_ok()) {
                ColumnData::Int64(v.iter().map(|x| x.parse().ok()).collect())
            } else if v.iter().all(|x| x.is_empty() || x.parse::<f64>().is_ok()) {
                ColumnData::Float64(v.iter().map(|x| x.parse().ok()).collect())
            } else {
                ColumnData::Str(v.into_iter().map(|x| if x.is_empty() { None } else { Some(x) }).collect())
            };
            kore_core::Column { name: name.replace(' ', "_"), data }
        })
        .collect::<Vec<_>>();
    let n = match &columns[0].data {
        ColumnData::Int64(v) => v.len(),
        ColumnData::Float64(v) => v.len(),
        ColumnData::Str(v) => v.len(),
        _ => 0,
    };
    DataBlock { columns, num_rows: n }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (inp, work) = (Path::new(&a[1]), Path::new(&a[2]));
    let runs: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(5);
    std::fs::create_dir_all(work).unwrap();
    let (ms, block) = if inp.is_dir() { time(1, || read_csv_dir(inp)) } else { time(runs, || kore_parquet::ParquetReader::new(inp).read().unwrap()) };
    println!("input\trows={}\tcols={}\tbytes={}\tread_ms={ms:.1}", block.num_rows, block.columns.len(), size(inp));
    println!("schema\t{}", block.columns.iter().map(|c| format!("{}:{}", c.name, c.data.dtype())).collect::<Vec<_>>().join(","));
    // write, size, read back
    let kore = work.join("t.kore");
    let (w, _) = time(runs, || kore_store::KoreWriter::write_file(&kore, &block).unwrap());
    let (r, back) = time(runs, || kore_store::KoreReader::read_file(&kore).unwrap());
    assert_eq!(back.num_rows, block.num_rows);
    println!("format\tkore\tbytes={}\twrite_ms={w:.1}\tread_ms={r:.1}", size(&kore));
    for (name, comp) in [("parquet_none", Compression::UNCOMPRESSED), ("parquet_snappy", Compression::SNAPPY), ("parquet_zstd", Compression::ZSTD(ZstdLevel::default())), ("parquet_zstd19", Compression::ZSTD(ZstdLevel::try_new(19).unwrap())), ("parquet_zstd22", Compression::ZSTD(ZstdLevel::try_new(22).unwrap()))] {
        let p = work.join(format!("{name}.parquet"));
        let (w, _) = time(runs, || write_parquet(&block, &p, comp));
        let (r, back) = time(runs, || kore_parquet::ParquetReader::new(&p).read().unwrap());
        assert_eq!(back.num_rows, block.num_rows);
        println!("format\t{name}\tbytes={}\twrite_ms={w:.1}\tread_ms={r:.1}", size(&p));
    }
    let csv = work.join("t.csv");
    let (w, _) = time(runs, || write_csv(&block, &csv));
    println!("format\tcsv\tbytes={}\twrite_ms={w:.1}\tread_ms=-", size(&csv));
    let js = work.join("t.jsonl");
    let (w, _) = time(1, || write_jsonl(&block, &js));
    println!("format\tjsonl\tbytes={}\twrite_ms={w:.1}\tread_ms=-", size(&js));
    if inp.is_dir() {
        return;
    }
    // SQL on the KORE engine: in memory, and file read plus query
    let mut ctx = kore_sql::KqlContext::new();
    ctx.register("lineitem", block.clone());
    for (k, q) in QUERIES.iter().enumerate() {
        let (m, out) = time(runs, || kore_sql::query(q, &ctx));
        match out {
            Ok(b) => {
                let (m2, _) = time(runs, || {
                    let mut c = kore_sql::KqlContext::new();
                    c.register("lineitem", kore_store::KoreReader::read_file(&kore).unwrap());
                    kore_sql::query(q, &c).unwrap()
                });
                println!("sql\tq{}\tkore\tmem_ms={m:.1}\tfile_ms={m2:.1}\tanswer={}", k + 1, show(&b));
            }
            Err(e) => println!("sql\tq{}\tkore\terror={e}", k + 1),
        }
    }
}
