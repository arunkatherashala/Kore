//! Conformance v2, Rust reader (kore-store KoreReader). Reads ../../manifest.tsv.
//! Prints "RESULT<TAB>rust<TAB>fixture<TAB>outcome<TAB>verdict" per row; fails on FAIL or XPASS.
//! Outcomes: ok, wrongdata, accepted (a refusal fixture was read), refuse, crash (panic).
use kore_core::{ColumnData, DataBlock};
use kore_store::reader::KoreReader;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

const READER: &str = "rust";

fn root() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..") }

fn tsv(name: &str) -> Vec<HashMap<String, String>> {
    let text = std::fs::read_to_string(root().join(name)).unwrap().replace("\r\n", "\n");
    let mut lines = text.trim_end_matches('\n').split('\n');
    let head: Vec<&str> = lines.next().unwrap().split('\t').collect();
    lines.map(|l| head.iter().map(|h| h.to_string()).zip(l.split('\t').map(String::from)).collect()).collect()
}

fn fnv(h: &mut u64, bytes: &[u8]) { for b in bytes { *h ^= *b as u64; *h = h.wrapping_mul(0x100000001b3); } }

fn digest(b: &DataBlock) -> String {
    let mut out = format!("rows {}", b.num_rows);
    for c in &b.columns {
        let mut h = 0xcbf29ce484222325u64;
        let mut nulls = 0;
        let mut put = |h: &mut u64, v: Option<Vec<u8>>| match v {
            None => { nulls += 1; fnv(h, &[0]); }
            Some(bytes) => { fnv(h, &[1]); fnv(h, &bytes); }
        };
        let strb = |s: &str| [&(s.len() as u32).to_le_bytes()[..], s.as_bytes()].concat();
        let ty = match &c.data {
            ColumnData::Int64(v) => { for x in v { put(&mut h, x.map(|x| x.to_le_bytes().to_vec())); } "i64" }
            ColumnData::Float64(v) => {
                for x in v { put(&mut h, x.map(|x| (if x.is_nan() { 0x7FF8_0000_0000_0001u64 } else { x.to_bits() }).to_le_bytes().to_vec())); }
                "f64"
            }
            ColumnData::Bool(v) => { for x in v { put(&mut h, x.map(|x| vec![x as u8])); } "bool" }
            ColumnData::Str(v) => { for x in v { put(&mut h, x.as_ref().map(|s| strb(s))); } "str" }
            ColumnData::StrDict { codes, dict } => {
                for &code in codes {
                    let s = if code == kore_core::DICT_NULL { None } else { Some(&dict[code as usize]) };
                    put(&mut h, s.map(|s| strb(s)));
                }
                "str"
            }
        };
        out += &format!(";{} {} {} {:016x}", c.name, ty, nulls, h);
    }
    out
}

fn attempt(row: &HashMap<String, String>, digests: &HashMap<String, String>) -> String {
    let bytes = std::fs::read(root().join(&row["fixture"])).unwrap();
    let param = row["param"].clone();
    let r = catch_unwind(AssertUnwindSafe(|| {
        if param != "-" { KoreReader::from_bytes_decrypt(&bytes, param.as_bytes()) } else { KoreReader::from_bytes(&bytes) }
    }));
    match r {
        Err(_) => "crash".into(),
        Ok(Err(_)) => "refuse".into(),
        Ok(Ok(block)) => {
            if row["kind"] == "refuse" { "accepted".into() }
            else if digest(&block) == digests[&row["digest"]] { "ok".into() } else { "wrongdata".into() }
        }
    }
}

#[test]
fn every_manifest_row_meets_its_expectation() {
    std::panic::set_hook(Box::new(|_| {})); // a reader panic is reported as outcome "crash"
    let digests: HashMap<String, String> = tsv("digests.tsv").into_iter().map(|r| (r["id"].clone(), r["digest"].clone())).collect();
    let mut bad = vec![];
    for row in tsv("manifest.tsv") {
        let ideal = row[READER].as_str();
        if ideal == "na" { continue; }
        let known = row["known_fail"].split(',').any(|k| k == READER);
        let outcome = attempt(&row, &digests);
        let v = match (if ideal == "either" { outcome == "ok" || outcome == "refuse" } else { outcome == ideal }, known) { (true, false) => "PASS", (true, true) => "XPASS", (false, true) => "KNOWN-FAIL", (false, false) => "FAIL" };
        println!("RESULT\t{READER}\t{}\t{outcome}\t{v}", row["fixture"]);
        if v == "FAIL" || v == "XPASS" { bad.push(format!("{}: ideal {ideal}, observed {outcome}, {v}", row["fixture"])); }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
