//! Bit-packed transforms 7-9 and the fast writers (docs/reviews/PR_KORE3_SPEED.md, X6-X8).
//! Fixtures: tests/fixtures/canonical/packed/. Regenerate only when the format changes on purpose:
//! KORE_REGEN_CANONICAL=1 cargo test -p kore-store --features zstd --test packed

#[path = "common/canonical_helpers.rs"]
#[allow(dead_code)]
mod common;
use common::*;
use kore_core::{ColumnData, DataBlock};
use kore_store::canonical::{self as kc, digest, CanonicalOptions};
use kore_store::codec::{decode_transform, encode_transform, ColumnCodec, Stage, Transform};
use kore_store::{CompactOptions, DType, KoreWriter, WriteOptions};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { let mut x = self.0; x ^= x << 13; x ^= x >> 7; x ^= x << 17; self.0 = x; x.wrapping_mul(0x2545_F491_4F6C_DD1D) }
    fn below(&mut self, n: u64) -> u64 { (self.next() >> 8) % n }
}

fn ints(r: &mut Rng, n: usize, nulls: u64) -> Vec<Option<i64>> {
    let kind = r.below(6);
    let shift = r.below(64);
    let mut run = r.next() as i64;
    (0..n).map(|_| {
        let x = match kind {
            0 => r.next() as i64,
            1 => (r.next() >> shift) as i64,
            2 => { run = run.wrapping_add(r.below(9) as i64); run }
            3 => [i64::MIN, i64::MAX, 0, -1, (1 << 53) + 1][r.below(5) as usize],
            4 => run,
            _ => { run = run.wrapping_sub(r.next() as i64 >> 40); run }
        };
        if nulls > 0 && r.below(nulls) == 0 { None } else { Some(x) }
    }).collect()
}

fn strs(r: &mut Rng, n: usize, nulls: u64) -> Vec<Option<String>> {
    let distinct = [1, 3, 255, 256, 70_000][r.below(5) as usize];
    let tail = ["", "é", "日本語", "😀", "\n,\0"][r.below(5) as usize];
    (0..n).map(|_| {
        let k = r.below(distinct);
        if nulls > 0 && r.below(nulls) == 0 { None } else if k == 0 { Some(String::new()) } else { Some(format!("{k}{tail}")) }
    }).collect()
}

fn check(b: &DataBlock) {
    let want = digest::text(b);
    for (name, f) in [("packed", kc::write_table(b).unwrap()), ("compat", kc::write_table_compat(b).unwrap())] {
        let got = kc::read_table(&f, None).unwrap();
        assert_eq!(digest::text(&got), want, "{name}");
        for (g, w) in got.columns.iter().zip(&b.columns) { assert_eq!(format!("{:?}", g.data), format!("{:?}", w.data), "{name} {}", w.name); }
    }
}

#[test]
fn edge_tables_round_trip() {
    for b in [edge_block(), transforms_block(), empty_block(), conformance_table(), DataBlock { columns: vec![], num_rows: 0 }] { check(&b); }
    let all_null = block(vec![col("i", ColumnData::Int64(vec![None; 5000])), col("s", ColumnData::Str(vec![None; 5000]))]);
    check(&all_null);
}

#[test]
fn random_tables_new_transforms_match_the_old_ones() {
    let mut r = Rng(20261224);
    for round in 0..60 {
        let n = [0, 1, 2, 4095, 4096, 4097, 9000, 70_001][r.below(8) as usize];
        let nulls = [0, 2, 50][r.below(3) as usize];
        let (i, s) = (ColumnData::Int64(ints(&mut r, n, nulls)), ColumnData::Str(strs(&mut r, n, nulls)));
        for (data, dt, old, new) in [
            (&i, DType::I64, Transform::Varint, Transform::Packed), (&i, DType::I64, Transform::Delta, Transform::PackedDelta),
            (&s, DType::Str, Transform::Dict, Transform::PackedDict)] {
            let dec = |t| format!("{:?}", decode_transform(&encode_transform(data, t).unwrap(), dt, t, n).unwrap());
            let want = format!("{data:?}");
            assert!(dec(old) == want && dec(new) == want, "round {round} {new:?} n={n}");
        }
        check(&block(vec![col("i", i), col("s", s)]));
    }
}

// The serial string decoders before the parallel ones, kept as the reference.
fn varint(d: &[u8], pos: &mut usize) -> Option<usize> {
    let mut v = 0u64;
    for sh in (0..64).step_by(7) {
        let b = *d.get(*pos)?;
        *pos += 1;
        if sh == 63 && b > 1 { return None; }
        v |= ((b & 0x7f) as u64) << sh;
        if b & 0x80 == 0 { return usize::try_from(v).ok(); }
    }
    None
}
fn reference(d: &[u8], dict: bool, n: usize) -> Option<Vec<Option<String>>> {
    let mut pos = 0;
    let bitmap = if dict { vec![false; n] } else {
        pos = 1;
        match *d.first()? {
            0 => vec![false; n],
            1 => {
                let bm = d.get(1..1 + n.div_ceil(8))?;
                pos += bm.len();
                if n % 8 != 0 && bm.last().map_or(false, |b| b >> (n % 8) != 0) { return None; }
                (0..n).map(|i| bm[i / 8] >> (i % 8) & 1 == 1).collect()
            }
            _ => return None,
        }
    };
    let count = if dict { varint(d, &mut pos)? } else { bitmap.iter().filter(|x| !**x).count() };
    if count > d.len() { return None; }
    let lens = (0..count).map(|_| varint(d, &mut pos)).collect::<Option<Vec<_>>>()?;
    let mut vals = vec![];
    for l in lens {
        vals.push(std::str::from_utf8(d.get(pos..pos.checked_add(l)?)?).ok()?.to_string());
        pos += l;
    }
    if !dict {
        if pos != d.len() { return None; }
        let mut it = vals.into_iter();
        return Some(bitmap.iter().map(|&z| if z { None } else { it.next() }).collect());
    }
    let w = *d.get(pos)? as usize;
    pos += 1;
    if !matches!(w, 1 | 2 | 4) || d.len() - pos != n * w { return None; }
    d[pos..].chunks(w).map(|c| {
        let mut b = [0u8; 4];
        b[..w].copy_from_slice(c);
        match u32::from_le_bytes(b) as usize { 0 => Some(None), c => vals.get(c - 1).map(|s| Some(s.clone())) }
    }).collect()
}

#[test]
fn parallel_string_decoders_match_the_serial_reference_on_good_and_damaged_input() {
    let mut r = Rng(7);
    let (mut ok, mut refused) = (0, 0);
    for _ in 0..4000 {
        let n = r.below(40) as usize;
        let data = ColumnData::Str(strs(&mut r, n, 4));
        for t in [Transform::Plain, Transform::Dict] {
            let mut raw = encode_transform(&data, t).unwrap();
            for _ in 0..r.below(3) { if !raw.is_empty() { let i = r.below(raw.len() as u64) as usize; raw[i] ^= 1 << r.below(8); } }
            let want = reference(&raw, t == Transform::Dict, n);
            match decode_transform(&raw, DType::Str, t, n) {
                Ok(ColumnData::Str(v)) => { ok += 1; assert_eq!(Some(v), want); }
                Ok(_) => panic!("wrong type"),
                Err(_) => { refused += 1; assert_eq!(want, None); }
            }
        }
    }
    assert!(ok > 1000 && refused > 1000, "ok={ok} refused={refused}");
}

#[test]
fn damaged_packed_payloads_are_refused_or_decode_without_panic() {
    let i = ColumnData::Int64((0..5000).map(|k| if k % 9 == 0 { None } else { Some(k * k) }).collect());
    let s = ColumnData::Str((0..5000).map(|k| if k % 9 == 0 { None } else { Some(format!("v{}", k % 77)) }).collect());
    let mut r = Rng(3);
    for (d, dt, t) in [(&i, DType::I64, Transform::Packed), (&i, DType::I64, Transform::PackedDelta), (&s, DType::Str, Transform::PackedDict)] {
        let raw = encode_transform(d, t).unwrap();
        for cut in 0..raw.len().min(3000) { assert!(decode_transform(&raw[..cut], dt, t, 5000).is_err(), "{t:?} cut {cut}"); }
        assert!(decode_transform(&raw[..raw.len() - 1], dt, t, 5000).is_err());
        let mut long = raw.clone();
        long.push(0);
        assert!(decode_transform(&long, dt, t, 5000).is_err());
        for _ in 0..3000 { let mut x = raw.clone(); let k = r.below(x.len() as u64) as usize; x[k] ^= 1 << r.below(8); let _ = decode_transform(&x, dt, t, 5000); }
    }
    // a code past the dictionary, and a negative one, are errors
    for min in [2i64, -1, i64::MIN] {
        let mut p = vec![1u8, 1, b'a'];
        p.extend_from_slice(&min.to_le_bytes());
        p.push(0);
        assert!(decode_transform(&p, DType::Str, Transform::PackedDict, 3).unwrap_err().to_string().contains("out of range"));
    }
}

#[test]
fn unknown_ids_are_refused_and_packed_stays_out_of_version_4() {
    for id in [5u8, 6, 10, 255] { assert!(Transform::from_id(id).unwrap_err().to_string().contains("unknown transform"), "{id}"); }
    for id in [7u8, 8, 9, 10] { assert!(Transform::from_id_v4(id).unwrap_err().to_string().contains("unknown transform"), "{id}"); }
    for id in [4u8, 5, 255] { assert!(Stage::from_id(id).unwrap_err().to_string().contains("unknown stage"), "{id}"); }
    for t in [Transform::Packed, Transform::AutoPacked, Transform::AutoFast] {
        let o = CompactOptions { codecs: WriteOptions::auto().with_column("q", ColumnCodec::new(t, Stage::Auto)), ..Default::default() };
        assert!(KoreWriter::to_bytes_compact(&conformance_table(), &o).unwrap_err().to_string().contains("version-3"), "{t:?}");
    }
}

#[test]
fn compat_writer_uses_only_the_first_transforms_and_never_hz() {
    for b in [conformance_table(), transforms_block(), edge_block()] {
        let f = kc::write_table_compat(&b).unwrap();
        let p = kc::parse_envelope(&f).unwrap().unwrap().payload;
        let mut pos = 18;
        for _ in &b.columns {
            pos += 2 + u16::from_le_bytes([p[pos], p[pos + 1]]) as usize;
            assert!(p[pos + 1] <= 4 && p[pos + 2] != 2);
            pos += 15;
        }
    }
}

#[test]
fn packed_fixtures_match_committed_bytes_and_the_table() {
    let t = conformance_table();
    let with = |c: &str, tr, st| kc::write(&t, &CanonicalOptions::default()
        .with_codecs(WriteOptions::plain().with_column(c, ColumnCodec::new(tr, st)))).unwrap();
    let raw = |f: Vec<u8>| kc::parse_envelope(&f).unwrap().unwrap().payload.to_vec();
    let dir = repo().join("tests/fixtures/canonical/packed");
    for (name, bytes) in [
        ("packed_i64.kore", with("i", Transform::Packed, Stage::None)),
        ("packed_delta_i64.kore", with("q", Transform::PackedDelta, Stage::Lz4)),
        ("packed_dict_str.kore", with("s", Transform::PackedDict, Stage::None)),
        ("raw_packed_i64.kore", raw(with("i", Transform::Packed, Stage::None))),
        ("raw_packed_delta_i64.kore", raw(with("q", Transform::PackedDelta, Stage::Lz4))),
        ("raw_packed_dict_str.kore", raw(with("s", Transform::PackedDict, Stage::None))),
        ("packed_table.kore", kc::write_table(&t).unwrap())] {
        if std::env::var("KORE_REGEN_CANONICAL").as_deref() == Ok("1") {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(name), &bytes).unwrap();
        }
        let disk = std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(disk == bytes, "{name}: committed bytes differ from the writer output");
        assert_eq!(digest::text(&kc::read(&disk).unwrap()), digest::text(&t), "{name}");
    }
}
