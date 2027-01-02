//! C4 (docs/CSV_P0.md): the new columnar CSV reader gives exactly the old
//! reader's result on inputs the old reader handled (no quoting, no
//! malformed rows). Same column names, same types (StrDict counts as text and
//! is compared by value), bit-equal floats, same NULLs.
//! Extra files: set KORE_CSV_P0_FILES to a ';'-separated list of paths.

#[path = "legacy_csv/mod.rs"]
mod legacy;

use kore_core::{ColumnData, DataBlock};
use kore_io::CsvReader;

#[derive(Debug, PartialEq)]
enum Plain {
    I(Vec<Option<i64>>),
    F(Vec<Option<u64>>),
    B(Vec<Option<bool>>),
    S(Vec<Option<String>>),
}

fn plain(d: &ColumnData) -> Plain {
    match d {
        ColumnData::Int64(v) => Plain::I(v.clone()),
        ColumnData::Float64(v) => Plain::F(v.iter().map(|x| x.map(f64::to_bits)).collect()),
        ColumnData::Bool(v) => Plain::B(v.clone()),
        ColumnData::Str(_) | ColumnData::StrDict { .. } => Plain::S(d.dict_to_str_vec()),
    }
}

fn same(tag: &str, old: &DataBlock, new: &DataBlock) {
    assert_eq!(old.num_rows, new.num_rows, "{tag}: rows");
    assert_eq!(old.columns.len(), new.columns.len(), "{tag}: columns");
    for (a, b) in old.columns.iter().zip(&new.columns) {
        assert_eq!(a.name, b.name, "{tag}: name");
        let (pa, pb) = (plain(&a.data), plain(&b.data));
        if pa != pb {
            let kind = |p: &Plain| match p {
                Plain::I(_) => "Int64",
                Plain::F(_) => "Float64",
                Plain::B(_) => "Bool",
                Plain::S(_) => "Str",
            };
            panic!("{tag}: column {} differs (old {}, new {})", a.name, kind(&pa), kind(&pb));
        }
    }
}

fn check(tag: &str, csv: &[u8], delim: u8, header: bool) {
    let old = legacy::read_from(csv, delim, header).unwrap();
    let mut r = CsvReader::new("unused").delimiter(delim);
    if !header {
        r = r.no_header();
    }
    let new = r.read_bytes(csv).unwrap();
    same(tag, &old, &new);
}

/// Deterministic generator (xorshift) for the larger cases.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn generated(rows: usize, seed: u64) -> String {
    let mut g = Rng(seed);
    let cats = ["red", "green", "blue", "cyan", "plum"];
    let mut s = String::from("id,code,late,amount,qty,flag,cat,city,txt,empty,bits\n");
    for i in 0..rows {
        let e = |g: &mut Rng| g.below(50) == 0;
        let mut f: Vec<String> = Vec::new();
        f.push(i.to_string());
        f.push(if e(&mut g) { String::new() } else { format!("{:05}", g.below(100000)) });
        f.push(if i == rows - 3 {
            "XO".into()
        } else if e(&mut g) {
            String::new()
        } else {
            g.below(1000).to_string()
        });
        f.push(if e(&mut g) { String::new() } else { format!("{}.{:02}", g.below(10000) as i64 - 5000, g.below(100)) });
        f.push(if e(&mut g) { String::new() } else { (g.below(200) as i64 - 20).to_string() });
        f.push(if e(&mut g) { String::new() } else { ["true", "false", "T", "no"][g.below(4) as usize].into() });
        f.push(if e(&mut g) { String::new() } else { cats[g.below(5) as usize].into() });
        f.push(if e(&mut g) { String::new() } else { format!("c{}", g.below(400)) });
        f.push(if e(&mut g) { String::new() } else { format!(" w{} x ", g.below(1 << 20)) });
        f.push(String::new());
        f.push(if e(&mut g) {
            String::new()
        } else {
            ["0", "1", "1e3", "-0", "inf", "NaN", "2.5E-3"][g.below(7) as usize].into()
        });
        s.push_str(&f.join(","));
        s.push_str(if i % 7 == 0 { "\r\n" } else { "\n" });
    }
    s
}

#[test]
fn csv_p0_c4_identical_to_old_reader_small_inputs() {
    let cases: &[(&str, &str)] = &[
        ("basic", "id,score,name,flag\n1,3.5,Alice,true\n2,,Bob,false\n3,1.25,,true\n"),
        ("semi", "a;b\n1;x\n"),
        ("empty", ""),
        ("header_only", "a,b,c\n"),
        ("c3_empties", "i,f,b,code,none\n5,1.5,true,01,\n,,,,\n7,2.5,false,03,\n"),
        ("ws", "a,b\n 1 , x y \n\t2\t,\u{a0}z\u{a0}\n3,\u{2003}\n"),
        ("crlf", "a,b\r\n1,2\r\n3,4\r\n"),
        ("no_trailing_lf", "a,b\n1,2\n3,4"),
        ("blank_line_1col", "a\n1\n\n3\n"),
        ("bools", "a,b\nyes,1\nNo,0\nt,1\nF,0\n"),
        ("numbers", "a,b,c\n+5,1e5,-0\n-7,.5,0\n9223372036854775807,inf,1\n"),
        ("unicode", "名前,値\nこんにちは,1\nçà,2\n"),
        ("bom_less_types", "x\n0\n0.5\n"),
    ];
    for (tag, csv) in cases {
        check(tag, csv.as_bytes(), if *tag == "semi" { b';' } else { b',' }, true);
    }
    check("no_header", b"1,a\n2,b\n", b',', false);
    check("tab", b"a\tb\n1\t2.5\n", b'\t', true);
    // Type-fidelity probe (leading zeros, late text past the sample).
    let mut probe = String::from("id,code,kind,zero,half\n");
    for i in 0..1500 {
        let kind = if i == 1200 { "XO".to_string() } else { i.to_string() };
        probe.push_str(&format!("{i},{},{kind},0,0.5\n", if i % 2 == 0 { "01" } else { "23" }));
    }
    check("probe", probe.as_bytes(), b',', true);
    let mut late = String::from("v,z,w\n");
    for i in 0..1100 {
        late.push_str(&format!("{i},{i},\n"));
    }
    late.push_str("2.5,007,true\n");
    check("late", late.as_bytes(), b',', true);
    // Repository file.
    let bench = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../kore_bench.csv");
    if let Ok(b) = std::fs::read(&bench) {
        check("kore_bench.csv", &b, b',', true);
    }
}

#[test]
fn csv_p0_c4_identical_to_old_reader_generated() {
    // 2,000 rows: plain Str path; 120,000 rows: StrDict path for cat/city/flag-like text.
    for (rows, seed) in [(2_000usize, 7u64), (120_000, 11)] {
        let csv = generated(rows, seed);
        check(&format!("generated_{rows}"), csv.as_bytes(), b',', true);
    }
    let big = CsvReader::from_bytes(generated(120_000, 11).as_bytes()).unwrap();
    let col = |n: &str| &big.columns.iter().find(|c| c.name == n).unwrap().data;
    assert!(matches!(col("cat"), ColumnData::StrDict { dict, .. } if dict.len() == 5));
    assert!(
        matches!(col("city"), ColumnData::StrDict { dict, .. } if dict.len() == 400),
        "400 distinct values: a dictionary since docs/TEXT_STORAGE.md (above the old u8 limit)"
    );
    assert!(matches!(col("code"), ColumnData::Str(_)));
    assert!(
        matches!(col("late"), ColumnData::StrDict { dict, .. } if dict.len() > 254),
        "about 1,000 distinct values: a dictionary since docs/TEXT_STORAGE.md"
    );
    assert!(matches!(col("empty"), ColumnData::Str(v) if v.iter().all(|x| x.is_none())));
}

#[test]
fn csv_p0_c4_identical_to_old_reader_files() {
    let Ok(list) = std::env::var("KORE_CSV_P0_FILES") else { return };
    for p in list.split(';').filter(|p| !p.is_empty()) {
        let bytes = std::fs::read(p).unwrap();
        check(p, &bytes, b',', true);
        eprintln!("identical: {p}");
    }
}
