//! Rust-only kore-3 profile (no Python conversion), median of `reps`, plus prototypes of candidate
//! encodings built only on the public kore-store API. Usage: kore3_speed [rows=1000000] [reps=5]
use kore_core::{Column, ColumnData, DataBlock};
use kore_store::{canonical, codec::{self, ColumnCodec, Stage, Transform}, v3};
use rayon::prelude::*;
use std::{hint::black_box, time::Instant};

fn ms<T>(reps: usize, mut f: impl FnMut() -> T) -> (f64, T) {
    let (mut v, mut last) = (vec![], None);
    for _ in 0..reps { let t = Instant::now(); let r = black_box(f()); v.push(t.elapsed().as_secs_f64() * 1e3); last = Some(r); }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (v[v.len() / 2], last.unwrap())
}
struct Rng(u64);
impl Rng { fn next(&mut self) -> u64 { let mut x = self.0; x ^= x << 13; x ^= x >> 7; x ^= x << 17; self.0 = x; x.wrapping_mul(0x2545F4914F6CDD1D) >> 16 } }

fn table(n: usize) -> DataBlock {
    let mut r = Rng(20261224);
    let titles: Vec<String> = (0..5000).map(|i| format!("title-{:010x}-{i}", r.next() & 0xff_ffff_ffff)).collect();
    let col = |name: &str, data| Column { name: name.into(), data };
    DataBlock { num_rows: n, columns: vec![
        col("id", ColumnData::Int64((0..n as i64).map(Some).collect())),
        col("views", ColumnData::Int64((0..n).map(|_| Some((r.next() % 10_000_000) as i64)).collect())),
        col("likes", ColumnData::Int64((0..n).map(|_| Some((r.next() % 100_000) as i64)).collect())),
        col("title", ColumnData::Str((0..n).map(|_| Some(titles[(r.next() % 5000) as usize].clone())).collect())),
    ] }
}

// Prototype: frame of reference + bit packing in blocks of 4096 values: min:i64 | width:u8 | packed LE bits.
const B: usize = 4096;
fn pack_block(v: &[i64]) -> Vec<u8> {
    let (lo, hi) = v.iter().fold((i64::MAX, i64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
    let w = 64 - (hi.wrapping_sub(lo) as u64).leading_zeros();
    let mut o = lo.to_le_bytes().to_vec();
    o.push(w as u8);
    let (mut acc, mut nb) = (0u128, 0u32);
    for &x in v {
        acc |= (x.wrapping_sub(lo) as u64 as u128) << nb; nb += w;
        while nb >= 64 { o.extend_from_slice(&(acc as u64).to_le_bytes()); acc >>= 64; nb -= 64; }
    }
    o.extend_from_slice(&(acc as u64).to_le_bytes()[..nb.div_ceil(8) as usize]);
    o
}
fn unpack_block(d: &[u8], n: usize, mut f: impl FnMut(i64)) {
    let lo = i64::from_le_bytes(d[..8].try_into().unwrap());
    let (w, b) = (d[8] as usize, &d[9..]);
    let mask = if w == 64 { u64::MAX } else { (1u64 << w) - 1 };
    for i in 0..n {
        let (p, s) = (i * w / 8, i * w % 8);
        let v = if p + 16 <= b.len() { (u128::from_le_bytes(b[p..p + 16].try_into().unwrap()) >> s) as u64 }
                else { let mut t = [0u8; 16]; let e = b.len().min(p + 16); if p < e { t[..e - p].copy_from_slice(&b[p..e]); } (u128::from_le_bytes(t) >> s) as u64 };
        f(lo.wrapping_add((v & mask) as i64));
    }
}
fn pack(v: &[i64]) -> Vec<Vec<u8>> { v.par_chunks(B).map(pack_block).collect() }
fn size(p: &[Vec<u8>]) -> usize { p.iter().map(|b| b.len()).sum() }

fn main() {
    let a: Vec<usize> = std::env::args().skip(1).map(|x| x.parse().unwrap()).collect();
    let (n, reps) = (*a.first().unwrap_or(&1_000_000), *a.get(1).unwrap_or(&5));
    let t = table(n);
    let kb = |b: usize| b as f64 / 1024.0;
    println!("rows={n} reps={reps} rayon_threads={}", rayon::current_num_threads());
    let (w, file) = ms(reps, || canonical::write(&t, &Default::default()).unwrap());
    let (r, back) = ms(reps, || canonical::read(&file).unwrap());
    let (r1, _) = ms(reps, || canonical::read_columns(&file, &["views"]).unwrap());
    assert_eq!(format!("{:?}", back.columns), format!("{:?}", t.columns));
    println!("TOTAL size={:.0}KB write={w:.0} read={r:.1} read_1col={r1:.1}", kb(file.len()));
    for (name, wr) in [("write_table_compat", canonical::write_table_compat as fn(&DataBlock) -> _), ("write_table", canonical::write_table)] {
        let (w, f) = ms(reps, || wr(&t).unwrap());
        let (r, back) = ms(reps, || canonical::read_table(&f, None).unwrap());
        let (r1, _) = ms(reps, || canonical::read_table(&f, Some(&["views"])).unwrap());
        assert_eq!(format!("{:?}", back.columns), format!("{:?}", t.columns));
        println!("FAST {name} size={:.0}KB write={w:.1} read={r:.1} read_1col={r1:.1}", kb(f.len()));
    }
    if std::env::var_os("KORE3_SPEED_FAST_ONLY").is_some() { return; }
    for c in &t.columns {
        let (e, (ti, si, p)) = ms(reps, || codec::encode_column(&c.data, ColumnCodec::AUTO).unwrap());
        let (d, _) = ms(reps, || codec::decode_column(&p, codec::dtype_of(&c.data), ti, si, n).unwrap());
        println!("COL {} transform={ti} stage={si} size={:.0}KB encode_auto={e:.0} decode={d:.1}", c.name, kb(p.len()));
        let ts: &[Transform] = if matches!(c.data, ColumnData::Str(_)) { &[Transform::Plain, Transform::Dict] } else { &[Transform::Plain, Transform::Delta, Transform::Varint] };
        for &tr in ts {
            let (te, raw) = ms(reps, || codec::encode_transform(&c.data, tr).unwrap());
            let (td, _) = ms(reps, || codec::decode_transform(&raw, codec::dtype_of(&c.data), tr, n).unwrap());
            print!("  {tr:?} raw={:.0}KB enc={te:.1} dec={td:.1} |", kb(raw.len()));
            for s in [Stage::Lz4, Stage::Hz, Stage::Zstd] {
                let (se, p) = ms(reps, || codec::encode_stage(&raw, s));
                let (sd, _) = ms(reps, || codec::decode_stage(&p, s).unwrap().len());
                print!(" {s:?} {:.0}KB c={se:.0} d={sd:.1}", kb(p.len()));
            }
            println!();
        }
    }
    println!("PROTOTYPES");
    for c in &t.columns[..3] {
        let ColumnData::Int64(v) = &c.data else { unreachable!() };
        let delta = c.name == "id";
        let (e, p) = ms(reps, || { let mut prev = 0; let x: Vec<i64> = v.iter().map(|o| { let o = o.unwrap(); let y = if delta { o.wrapping_sub(prev) } else { o }; prev = o; y }).collect(); pack(&x) });
        let (d, out) = ms(reps, || {
            let mut out: Vec<Option<i64>> = vec![None; n];
            out.par_chunks_mut(B).zip(&p).for_each(|(o, b)| { let mut i = 0; let l = o.len(); unpack_block(b, l, |x| { o[i] = Some(x); i += 1; }); });
            if delta { let mut s = 0i64; for o in &mut out { s = s.wrapping_add(o.unwrap()); *o = Some(s); } }
            out });
        assert_eq!(&out, v);
        let flat = p.concat();
        let (z, zs) = ms(reps, || codec::encode_stage(&flat, Stage::Zstd));
        println!("  {} FOR+bitpack{} size={:.0}KB encode={e:.1} decode={d:.1} | +zstd {:.0}KB c={z:.0}", c.name, if delta { "+delta" } else { "" }, kb(size(&p)), kb(zs.len()));
    }
    let ColumnData::Str(v) = &t.columns[3].data else { unreachable!() };
    let (e, (dict, p)) = ms(reps, || {
        let mut m = std::collections::HashMap::new(); let mut dict: Vec<&str> = vec![];
        let codes: Vec<i64> = v.iter().map(|s| { let s = s.as_deref().unwrap(); *m.entry(s).or_insert_with(|| { dict.push(s); dict.len() as i64 - 1 }) }).collect();
        (dict, pack(&codes)) });
    let dz = codec::encode_stage(dict.concat().as_bytes(), Stage::Zstd).len() + dict.len();
    let (d, out) = ms(reps, || {
        let mut out: Vec<Option<String>> = vec![None; n];
        out.par_chunks_mut(B).zip(&p).for_each(|(o, b)| { let mut i = 0; let l = o.len(); unpack_block(b, l, |x| { o[i] = Some(dict[x as usize].to_string()); i += 1; }); });
        out });
    assert_eq!(&out, v);
    let (dd, _) = ms(reps, || { let mut out = vec![0u32; n]; out.par_chunks_mut(B).zip(&p).for_each(|(o, b)| { let mut i = 0; let l = o.len(); unpack_block(b, l, |x| { o[i] = x as u32; i += 1; }); }); out });
    println!("  title dict+bitpack size={:.0}KB encode={e:.1} decode_to_strings={d:.1} decode_to_codes={dd:.1}", kb(size(&p) + dz));
}
