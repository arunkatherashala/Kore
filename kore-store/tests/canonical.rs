//! Exit tests E2-E5 of docs/reviews/PR_CANONICAL_KORE3.md.

#[path = "common/canonical_helpers.rs"]
mod common;
use common::*;
use kore_store::canonical::{self as kc, digest, CanonicalOptions};
use kore_core::{ColumnData, DataBlock};
use kore_store::{codec::{ColumnCodec, Stage, Transform}, v3, WriteOptions};

fn opts() -> CanonicalOptions { CanonicalOptions::default() }

fn same(a: &DataBlock, b: &DataBlock) {
    assert_eq!(digest::text(a), digest::text(b));
    assert_eq!(dtypes(a), dtypes(b));
}

fn err(r: Result<DataBlock, kore_core::KoreError>) -> String {
    match r { Ok(_) => panic!("expected a refusal, got data"), Err(e) => e.to_string() }
}

// ── E2 ───────────────────────────────────────────────────────────────────────

#[test]
fn e2_envelope_bytes() {
    let f = kc::write(&edge_block(), &opts()).unwrap();
    assert_eq!(&f[..13], b"KORE2 offset=");
    assert_eq!(f[23], b'\n');
    let off: usize = std::str::from_utf8(&f[13..23]).unwrap().parse().unwrap();
    assert_eq!(&f[off - 9..off], kc::MARKER);
    let text = std::str::from_utf8(&f[24..off - 9]).unwrap();
    assert_eq!(text.matches("# Layout: kore-3\n").count(), 1);
    assert_eq!(text.matches("# Layout:").count(), 1);
    assert!(text.contains("\n# HeaderEscape: 1\n"));
    assert!(!text.contains("Preview") && !text.contains("Created"));
    assert!(text.starts_with("# KORE Format v3.0\n# Layout: kore-3\n# Rows: 8  Columns: 8\n# Schema:\n#   i I64\n"));
    assert!(v3::is_v3(&f[off..]));
    // the payload ends the file: it is exactly the raw canonical payload
    assert_eq!(&f[off..], &kc::write_raw(&edge_block(), &WriteOptions::auto()).unwrap()[..]);
    assert_eq!(kc::detect(&f).unwrap().name(), "kore-3");
}

#[test]
fn e2_preview_is_opt_in_and_capped() {
    let t = conformance_table();
    let f = kc::write(&t, &opts().with_preview(3).with_created("2026-12-24T00:00:00Z")).unwrap();
    let env = kc::parse_envelope(&f).unwrap().unwrap();
    assert!(env.header.contains("# Created: 2026-12-24T00:00:00Z\n# Rows: 3000  Columns: 5\n"));
    assert_eq!(env.header.matches("\n#   [").count(), 3);
    let f = kc::write(&t, &opts().with_preview(1_000_000)).unwrap();
    assert_eq!(kc::parse_envelope(&f).unwrap().unwrap().header.matches("\n#   [").count(), kc::MAX_PREVIEW_ROWS);
    assert!(kc::write(&t, &opts().with_created("yesterday")).is_err());
    same(&kc::read(&f).unwrap(), &t);
}

// ── E3 ───────────────────────────────────────────────────────────────────────

#[test]
fn e3_roundtrip_all_dtypes() {
    for b in [edge_block(), transforms_block(), empty_block(), conformance_table()] {
        let f = kc::write(&b, &opts()).unwrap();
        same(&kc::read(&f).unwrap(), &b);
        let raw = kc::write_raw(&b, &WriteOptions::auto()).unwrap();
        same(&kc::read(&raw).unwrap(), &b);
    }
    // exact values, not only digests
    let got = kc::read(&kc::write(&edge_block(), &opts()).unwrap()).unwrap();
    match &got.columns[0].data { ColumnData::Int64(v) => assert_eq!(v[3], Some((1 << 53) + 1)), _ => panic!() }
    match &got.columns[1].data {
        ColumnData::Float64(v) => { assert!(v[1].unwrap().is_nan()); assert!(v[2].unwrap().is_sign_negative()); assert_eq!(v[5], None) }
        _ => panic!(),
    }
}

#[test]
fn e3_every_codec() {
    let all = [Transform::Plain, Transform::Delta, Transform::Varint, Transform::Dict, Transform::HexFixed];
    let stages = [Stage::None, Stage::Lz4, Stage::Hz, Stage::Zstd];
    let mut combos = 0;
    for b in [edge_block(), transforms_block()] {
        for c in &b.columns {
            for t in all {
                for s in stages {
                    let one = DataBlock { columns: vec![c.clone()], num_rows: b.num_rows };
                    let w = WriteOptions::auto().with_column(&c.name, ColumnCodec::new(t, s));
                    let Ok(f) = kc::write(&one, &opts().with_codecs(w)) else { continue };
                    same(&kc::read(&f).unwrap(), &one);
                    combos += 1;
                }
            }
        }
    }
    assert!(combos >= 4 * (8 + 5 + 3 + 3 + 2 + 2), "{combos}");
}

#[test]
fn e3_strdict_written_as_str() {
    let b = block(vec![col("s", ColumnData::StrDict { codes: vec![0, 1, kore_core::DICT_NULL, 0], dict: vec!["a".into(), "b".into()] })]);
    let f = kc::write(&b, &opts()).unwrap();
    let env = kc::parse_envelope(&f).unwrap().unwrap();
    assert!(env.header.contains("#   s STR\n"));
    assert_eq!(env.payload[18 + 2 + 1], 4, "dtype code 4 (Str) in the directory");
    same(&kc::read(&f).unwrap(), &b);
}

#[test]
fn e3_projection() {
    let t = conformance_table();
    let f = kc::write(&t, &opts()).unwrap();
    let p = kc::read_columns(&f, &["s", "i"]).unwrap();
    assert_eq!(p.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["s", "i"]);
    assert!(kc::read_columns(&f, &["nope"]).is_err());
}

// ── E4 ───────────────────────────────────────────────────────────────────────

#[test]
fn e4_reads_every_old_file_identically() {
    let pinned = std::fs::read_to_string(repo().join("kore-store/tests/fixtures/old_files.digest")).unwrap();
    let mut checked = 0;
    let mut cur: Option<(String, String, Vec<String>)> = None;
    let mut entries = vec![];
    for line in pinned.lines() {
        if line.starts_with('#') { continue; }
        if let Some(rest) = line.strip_prefix("== ") {
            if let Some(e) = cur.take() { entries.push(e); }
            let (path, flags) = rest.split_once(' ').map_or((rest, ""), |(a, b)| (a, b));
            cur = Some((path.to_string(), flags.to_string(), vec![]));
        } else if line.starts_with("-- ") {
            if let Some(e) = cur.as_mut() { e.1.push_str(" versions"); }
        } else if let Some(e) = cur.as_mut() {
            if !e.1.contains("versions") { e.2.push(line.to_string()); }
        }
    }
    entries.extend(cur);
    for (path, flags, want) in entries {
        if flags.contains("needs-dicts") { continue; }
        let data = std::fs::read(repo().join(&path)).unwrap();
        let b = if flags.contains("encrypted") {
            assert!(kc::read(&data).is_err(), "{path}: encrypted file must need the password");
            kc::read_encrypted(&data, b"kore-conformance").unwrap()
        } else {
            kc::read(&data).unwrap_or_else(|e| panic!("{path}: {e}"))
        };
        let mut got = vec![format!("rows {}", b.num_rows)];
        for (n, t, nulls, h) in digest::columns(&b) { got.push(format!("{n} {t} {nulls} {h:016x}")); }
        let want: Vec<String> = want.into_iter().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(got, want, "{path}");
        checked += 1;
    }
    assert!(checked >= 20, "{checked}");
}

// ── E5 ───────────────────────────────────────────────────────────────────────

fn small() -> DataBlock {
    block(vec![col("id", ColumnData::Int64(vec![Some(1), None, Some(3)])), col("s", ColumnData::Str(vec![Some("a".into()), Some("b".into()), None]))])
}

fn header_of(b: &DataBlock) -> String { kore_store::canonical::header::build(b, 0, None).unwrap() }

#[test]
fn e5_layout_refusals() {
    let b = small();
    let f = kc::write(&b, &opts()).unwrap();
    let s = |from: &str, to: &str| {
        let t = header_of(&b).replace(from, to);
        kc::envelope(&t, &kc::write_raw(&b, &WriteOptions::auto()).unwrap()).unwrap()
    };
    assert!(err(kc::read(&s("kore-3", "kore-9"))).contains("kore-9"));
    assert!(err(kc::read(&s("# Layout: kore-3\n", ""))).contains("legacy"));
    assert!(err(kc::read(&s("kore-3", "python-1"))).contains("python-1"));
    assert!(err(kc::read(&s("# Layout: kore-3\n", "# Layout: kore-3\n# Layout: kore-3\n"))).contains("more than one"));
    assert!(err(kc::read(&s("# Layout: kore-3\n", "# Layout: kore-3\n# Layout: native-1\n"))).contains("more than one"));
    // kore-3 label over a version-2 payload
    let v2 = kc::envelope(&header_of(&b), &kc::legacy::write_v2(&b)).unwrap();
    assert!(err(kc::read(&v2)).contains("version 2"));
    // header that lies about the payload
    assert!(err(kc::read(&s("# Rows: 3", "# Rows: 4"))).contains("disagrees"));
    assert!(err(kc::read(&s("#   id I64", "#   id F64"))).contains("disagrees"));
    assert!(err(kc::read(&s("#   s STR", "#   t STR"))).contains("disagrees"));
    assert!(kc::read(&s("# HeaderEscape: 1\n", "")).is_err());
    // Python-only dialects written by the Python package
    let py1 = std::fs::read(repo().join("kore-store/tests/data/python1_sample.kore")).unwrap();
    assert!(err(kc::read(&py1)).contains("python-1"));
    let legacy = std::fs::read(repo().join("kore-python/fixtures/legacy_v3.kore")).unwrap();
    assert!(err(kc::read(&legacy)).contains("legacy"));
    assert!(kc::read(&f).is_ok());
}

#[test]
fn e5_envelope_damage_refused() {
    let b = small();
    let f = kc::write(&b, &opts()).unwrap();
    let off: usize = std::str::from_utf8(&f[13..23]).unwrap().parse().unwrap();
    let mut g = f.clone(); g[15] = b'x';
    assert!(err(kc::read(&g)).contains("malformed"));
    let mut g = f.clone(); g[13..23].copy_from_slice(b"9999999999");
    assert!(err(kc::read(&g)).contains("outside"));
    let mut g = f.clone(); g[off - 5] ^= 0xFF;
    assert!(err(kc::read(&g)).contains("marker"));
    let mut g = f.clone(); g.push(0);
    assert!(err(kc::read(&g)).contains("trailing"));
    for cut in 0..f.len() { assert!(kc::read(&f[..cut]).is_err(), "cut {cut}"); }
    for i in off..f.len() {
        let mut g = f.clone(); g[i] ^= 0x01;
        assert!(kc::read(&g).is_err(), "flipped payload byte {i}");
    }
}

#[test]
fn e5_foreign_files_refused() {
    let mut sb = kore_fileformat::DataBlock::new();
    sb.add_column("x", kore_fileformat::DataType::I64, vec![1, 2, 3]);
    sb.add_column("y", kore_fileformat::DataType::F64, vec![1.5f64.to_bits(), 2.5f64.to_bits(), 0]);
    let standalone = kore_fileformat::to_bytes(&sb);
    let e = err(kc::read(&standalone));
    assert!(e.contains("standalone"), "{e}");
    let wk = std::fs::read(repo().join("kore-store/tests/data/write_kore_sample.kore")).unwrap();
    let e = err(kc::read(&wk));
    assert!(!e.is_empty());
    assert!(kc::read(b"PAR1....").is_err());
    assert!(kc::read(b"").is_err());
}
