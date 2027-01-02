//! Bytes of the writers that `v4_writer.rs`, `v4_rows.rs` and the fixtures do not pin: version 2 on
//! more data, version 3 (every transform and stage), rule mode, row groups, version logs, key index
//! and the block encoders in `compress`. Digests in `writer_pins.txt`, taken from the code of fd70a3c5.
//!
//! Re-pin only on a deliberate format change: KORE_REGEN_PINS=1 cargo test -p kore-store --test writer_pins

#[path = "common/compat_data.rs"]
mod compat_data;
#[path = "common/v4_cases.rs"]
mod v4_cases;

use kore_core::{Column, ColumnData, DataBlock, DICT_NULL};
use kore_store::codec::{ColumnCodec, Stage, Transform, WriteOptions};
use kore_store::{compress, rowgroups, rules, versioned, KeyIndexBuilder, KoreWriter, RuleOptions};
use sha2::{Digest, Sha256};

fn line(out: &mut String, name: &str, b: &[u8]) {
    let sha: String = Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect();
    out.push_str(&format!("{name} {} {sha}\n", b.len()));
}

/// Columns with relations between and inside them, so that rule mode has rules to choose.
fn related(n: usize) -> DataBlock {
    let col = |name: &str, data| Column { name: name.into(), data };
    let ints = |f: &dyn Fn(i64) -> i64| ColumnData::Int64((0..n as i64).map(|k| Some(f(k))).collect());
    let noise = |k: i64| (k.wrapping_mul(0x9E37_79B9) >> 7).rem_euclid(100_000);
    let strs = |f: &dyn Fn(usize) -> String| ColumnData::Str((0..n).map(|k| Some(f(k))).collect());
    let sparse = (0..n as i64).map(|k| if k % 9 == 0 { None } else { Some(noise(k) * 2) }).collect();
    DataBlock {
        num_rows: n,
        columns: vec![
            col("seq", ints(&|k| 1000 + 7 * k)),
            col("runs", ints(&|k| k / 500)),
            col("cycle", ints(&|k| [3, 1, 4, 1, 5, 9, 2, 6][k as usize % 8])),
            col("a", ints(&noise)),
            col("lin", ints(&|k| noise(k) * 3 + 5)),
            col("b", ints(&|k| noise(k + 77))),
            col("sum", ints(&|k| noise(k) + noise(k + 77))),
            col("sparse", ColumnData::Int64(sparse)),
            col("city", strs(&|k| format!("city-{}", noise(k as i64) % 40))),
            col("zip", strs(&|k| format!("z{:05}", (noise(k as i64) % 40) * 311))),
            col("id", strs(&|k| format!("ORD-{:08}", k))),
            col("f", ColumnData::Float64((0..n).map(|k| Some(noise(k as i64) as f64 / 100.0)).collect())),
            col(
                "sd",
                ColumnData::StrDict {
                    codes: (0..n).map(|k| if k % 5 == 0 { DICT_NULL } else { (k % 3) as u32 }).collect(),
                    dict: vec!["a".into(), "bb".into(), "ccc".into()],
                },
            ),
        ],
    }
}

fn actual() -> String {
    let mut out = String::new();
    let blocks: Vec<(&str, DataBlock)> = vec![
        ("mixed", compat_data::mixed()),
        ("sorted", compat_data::sorted_ints()),
        ("lowcard", compat_data::lowcard_strs()),
        ("text", compat_data::text()),
        ("events", v4_cases::events(1000, 12, 12)),
        ("lists", v4_cases::lists(2000, 14)),
        ("related", related(4000)),
        ("empty", v4_cases::events(0, 15, 4)),
    ];
    for (name, b) in &blocks {
        line(&mut out, &format!("v2/{name}"), &KoreWriter::to_bytes(b));
        let mut ver = KoreWriter::to_bytes_versioned(b, 3);
        let ts = ver.len() - 24;
        ver[ts..ts + 8].fill(0); // the snapshot holds the clock
        line(&mut out, &format!("v2ver/{name}"), &ver);
        line(&mut out, &format!("v3auto/{name}"), &KoreWriter::to_bytes_with(b, &WriteOptions::auto()).unwrap());
        line(&mut out, &format!("v3plain/{name}"), &KoreWriter::to_bytes_with(b, &WriteOptions::plain()).unwrap());
        line(&mut out, &format!("rules/{name}"), &rules::write(b, &RuleOptions::default()).unwrap());
        line(&mut out, &format!("groups/{name}"), &rowgroups::write(b, 128).unwrap());
    }
    assert!(rules::is_v6(&rules::write(&related(4000), &RuleOptions::default()).unwrap()), "no rule fired");
    // every explicit transform and stage on every column that accepts the transform
    let transforms = [Transform::Plain, Transform::Delta, Transform::Varint, Transform::Dict, Transform::HexFixed];
    let stages = [Stage::None, Stage::Lz4, Stage::Hz, Stage::Zstd];
    for (name, b) in &blocks {
        for c in &b.columns {
            for t in transforms {
                for s in stages {
                    if let Ok((a, z, p)) = kore_store::codec::encode_column(&c.data, ColumnCodec::new(t, s)) {
                        let mut bytes = vec![a, z];
                        bytes.extend(p);
                        line(&mut out, &format!("col/{name}/{}/{t:?}/{s:?}", c.name), &bytes);
                    }
                }
            }
        }
    }
    let v1 = versioned::append_version(None, &compat_data::mixed(), 10).unwrap();
    line(&mut out, "log", &versioned::append_version(Some(&v1), &compat_data::sorted_ints(), 20).unwrap());
    let mut idx = KeyIndexBuilder::new("city");
    let keys: Vec<String> = (0..5000).map(|k| format!("key-{}", k % 700)).collect();
    idx.add_file_keys("a.kore", b"aaaa", keys.iter().map(|k| Some(k.as_str()))).unwrap();
    idx.add_file_keys("b.kore", b"bb", keys.iter().take(900).map(|k| Some(k.as_str()))).unwrap();
    line(&mut out, "keyindex", idx.build().unwrap().to_bytes());
    let mut bloom = compress::BloomFilter::new(1000, 0.01);
    keys.iter().for_each(|k| bloom.insert(k.as_bytes()));
    line(&mut out, "bloom", &bloom.to_bytes());
    let strs: Vec<Option<String>> = (0..900).map(|k| (k % 7 != 0).then(|| "ab".repeat(k % 11))).collect();
    line(&mut out, "strs", &compress::encode_strs(&strs));
    line(&mut out, "strs_len", &compress::encode_strs_len(&strs));
    let arrays: Vec<Vec<i64>> = (0..300).map(|k| (0..k % 6).map(|j| j * k - 9).collect()).collect();
    line(&mut out, "array_i64", &compress::encode_array_i64(&arrays));
    out
}

#[test]
fn writer_bytes_are_unchanged() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("writer_pins.txt");
    let got = actual();
    if std::env::var_os("KORE_REGEN_PINS").is_some() {
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap().replace('\r', "");
    for (g, w) in got.lines().zip(want.lines()) {
        assert_eq!(g, w, "written bytes changed");
    }
    assert_eq!(got.lines().count(), want.lines().count());
}
