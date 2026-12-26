//! kore-3 columns decoded straight into Arrow layout: fixed-width values, or offsets + ONE data buffer for a string
//! column (no `String` per row), plus a validity bitmap. Used by the `kore_arrow_*` exports.
//!
//! This is a second decoder of bytes kore-store defines, so it stays strictly behind it:
//! - the envelope, header and directory are authenticated by `kore_store::canonical::read_table` (with an empty
//!   projection, which decodes no column); stages are undone by `kore_store::codec::decode_stage`;
//! - every check of `codec::decode_transform` is repeated here, and the tests compare both decoders on valid and on
//!   mutated payloads;
//! - whatever is not handled (other layouts, legacy dictionary columns, more than 2 GiB of text) is an error, and
//!   callers then use `kore_read_table`.

use kore_store::codec::{decode_stage, Stage, Transform};
use kore_store::{canonical, compress, DType};
use rayon::prelude::*;
use std::borrow::Cow;
use std::ffi::CString;
use std::mem::MaybeUninit;

type Res<T> = Result<T, String>;

/// Rows per parallel task; a multiple of 8, so tasks never share a bitmap byte.
const ROWS: usize = 1 << 16;
/// Block length of the packed transforms (docs/spec/KORE-FORMAT.md, section 6.3).
const BLOCK: usize = 4096;
/// Entries up to this length are copied with one fixed-size move.
const WIDE: usize = 32;

pub enum Values {
    I64(Vec<i64>),
    F64(Vec<f64>),
    /// native-endian f64 values in the buffer the decompressor filled (8-byte aligned)
    F64Bytes(Vec<u8>),
    /// bit-packed, least significant bit first
    Bool(Vec<u8>),
    /// row i = data[start + offsets[i] .. start + offsets[i + 1]]
    Str { offsets: Vec<i32>, data: Vec<u8>, start: usize },
    /// code 0 = null, c = entry c - 1 of the dictionary (offsets + data)
    Codes { codes: Vec<u32>, offsets: Vec<i32>, data: Vec<u8> },
}

pub struct ArrowColumn {
    pub name: CString,
    pub values: Values,
    /// bit set = valid; None when the column has no nulls (`Codes` columns never carry one)
    pub validity: Option<Vec<u8>>,
    pub nulls: u64,
}

pub struct ArrowTable {
    pub rows: usize,
    pub columns: Vec<ArrowColumn>,
}

fn e<T>(m: &str) -> Res<T> { Err(m.to_string()) }

/// A vector of `n` items built by `f(start, chunk)` on chunks of `chunk` items in parallel, without zeroing first.
///
/// # Safety
/// `f` must initialise every item of each chunk it is given.
unsafe fn par_build<T: Copy + Send>(n: usize, chunk: usize, f: impl Fn(usize, &mut [MaybeUninit<T>]) + Sync) -> Vec<T> {
    let mut v: Vec<T> = Vec::with_capacity(n);
    v.spare_capacity_mut()[..n].par_chunks_mut(chunk).enumerate().for_each(|(i, c)| f(i * chunk, c));
    v.set_len(n);
    v
}

#[inline]
fn varint(d: &[u8], pos: &mut usize) -> Res<u64> {
    let (mut v, mut shift) = (0u64, 0u32);
    loop {
        let Some(&b) = d.get(*pos) else { return e("truncated varint") };
        *pos += 1;
        if shift == 63 && b > 1 { return e("varint overflow"); }
        v |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 { return Ok(v); }
        shift += 7;
        if shift > 63 { return e("varint overflow"); }
    }
}

fn unzz(v: u64) -> i64 { ((v >> 1) as i64) ^ -((v & 1) as i64) }

/// The null section: (validity bitmap or None, number of non-null rows).
fn validity(d: &[u8], pos: &mut usize, n: usize) -> Res<(Option<Vec<u8>>, usize)> {
    let flag = *d.get(*pos).ok_or("truncated null flag")?;
    *pos += 1;
    if flag == 0 { return Ok((None, n)); }
    if flag != 1 { return e("bad null flag"); }
    let bm = d.get(*pos..*pos + n.div_ceil(8)).ok_or("truncated null bitmap")?;
    *pos += bm.len();
    if n % 8 != 0 && bm[bm.len() - 1] >> (n % 8) != 0 { return e("stray bits in null bitmap"); }
    let nulls: usize = bm.iter().map(|b| b.count_ones() as usize).sum();
    if nulls == 0 { return Ok((None, n)); }
    let mut valid: Vec<u8> = bm.iter().map(|b| !b).collect();
    mask_tail(&mut valid, n);
    Ok((Some(valid), n - nulls))
}

fn mask_tail(bits: &mut [u8], n: usize) {
    if n % 8 != 0 { if let Some(l) = bits.last_mut() { *l &= (1u8 << (n % 8)) - 1; } }
}

#[inline]
fn bit(bm: &[u8], i: usize) -> bool { bm[i >> 3] >> (i & 7) & 1 == 1 }

/// Put the dense non-null values into their rows; null rows get `fill`.
fn spread<T: Copy>(dense: Vec<T>, valid: &Option<Vec<u8>>, n: usize, fill: T) -> Vec<T> {
    let Some(bm) = valid else { return dense };
    let mut it = dense.into_iter();
    (0..n).map(|i| if bit(bm, i) { it.next().unwrap_or(fill) } else { fill }).collect()
}

/// Unpack exactly `count` values that fill all of `d`.
fn unpack<T: Copy + Send + Sync>(d: &[u8], count: usize, f: impl Fn(i64) -> T + Sync) -> Res<Vec<T>> {
    let mut blocks: Vec<(i64, usize, &[u8])> = Vec::with_capacity(count.div_ceil(BLOCK).min(d.len() / 9 + 1));
    let (mut pos, mut left) = (0usize, count);
    while left > 0 {
        let len = left.min(BLOCK);
        let head = d.get(pos..pos + 9).ok_or("truncated packed block")?;
        let w = head[8] as usize;
        if w > 64 { return e("bad packed width"); }
        pos += 9;
        let body = d.get(pos..pos + (len * w).div_ceil(8)).ok_or("truncated packed block")?;
        let used = len * w % 8;
        if used != 0 && body[body.len() - 1] >> used != 0 { return e("stray bits in packed block"); }
        blocks.push((i64::from_le_bytes(head[..8].try_into().unwrap()), w, body));
        pos += body.len();
        left -= len;
    }
    if pos != d.len() { return e("trailing bytes after packed blocks"); }
    let per = 16;
    // SAFETY: unpack_block writes every item of its slice, and the blocks cover all `count` items
    Ok(unsafe {
        par_build(count, BLOCK * per, |start, out| {
            for (o, &(lo, w, b)) in out.chunks_mut(BLOCK).zip(&blocks[start / BLOCK..]) { unpack_block(b, lo, w, o, &f); }
        })
    })
}

fn unpack_block<T>(b: &[u8], lo: i64, w: usize, out: &mut [MaybeUninit<T>], f: &impl Fn(i64) -> T) {
    if w == 0 { for o in out { o.write(f(lo)); } return; }
    let mask = if w == 64 { u64::MAX } else { (1u64 << w) - 1 };
    let fast = if w <= 57 && b.len() >= 8 { (((b.len() - 8) * 8 + 7) / w + 1).min(out.len()) } else { 0 };
    let (head, tail) = out.split_at_mut(fast);
    for (i, o) in head.iter_mut().enumerate() {
        let at = i * w;
        let x = u64::from_le_bytes(b[at / 8..at / 8 + 8].try_into().unwrap()) >> (at % 8);
        o.write(f(lo.wrapping_add((x & mask) as i64)));
    }
    for (k, o) in tail.iter_mut().enumerate() {
        let at = (fast + k) * w;
        let p = at / 8;
        let end = b.len().min(p + 16);
        let mut t = [0u8; 16];
        t[..end - p].copy_from_slice(&b[p..end]);
        o.write(f(lo.wrapping_add(((u128::from_le_bytes(t) >> (at % 8)) as u64 & mask) as i64)));
    }
}

/// `nn` 8-byte little-endian values filling all of `d` (any alignment).
fn words<T: Copy + Send>(d: &[u8], nn: usize, f: impl Fn([u8; 8]) -> T + Sync) -> Res<Vec<T>> {
    if Some(d.len()) != nn.checked_mul(8) { return e("fixed-width payload length mismatch"); }
    // SAFETY: d holds exactly nn values, so the zip covers every item of each chunk
    Ok(unsafe {
        par_build(nn, ROWS, |start, out| {
            for (o, c) in out.iter_mut().zip(d[start * 8..].chunks_exact(8)) { o.write(f(c.try_into().unwrap())); }
        })
    })
}

fn decode_i64(d: &[u8], t: Transform, n: usize) -> Res<(Values, Option<Vec<u8>>, usize)> {
    let mut pos = 0;
    let (valid, nn) = validity(d, &mut pos, n)?;
    let dense: Vec<i64> = match t {
        Transform::Plain => words(&d[pos..], nn, i64::from_le_bytes)?,
        Transform::Packed => unpack(&d[pos..], nn, |x| x)?,
        Transform::PackedDelta if nn == 0 => unpack(&d[pos..], 0, |x| x)?,
        Transform::PackedDelta => {
            let first = d.get(pos..pos + 8).ok_or("truncated packed column")?;
            let mut acc = i64::from_le_bytes(first.try_into().unwrap());
            let steps = unpack(&d[pos + 8..], nn - 1, |x| x)?;
            let mut out = Vec::with_capacity(nn);
            out.push(acc);
            out.extend(steps.iter().map(|x| { acc = acc.wrapping_add(*x); acc }));
            out
        }
        Transform::Delta | Transform::Varint => {
            if nn > d.len() - pos { return e("truncated varint"); }
            let mut out = Vec::with_capacity(nn);
            let mut prev = 0i64;
            for _ in 0..nn {
                let x = unzz(varint(d, &mut pos)?);
                prev = if t == Transform::Delta { prev.wrapping_add(x) } else { x };
                out.push(prev);
            }
            if pos != d.len() { return e("trailing bytes"); }
            out
        }
        _ => return e("transform is not valid for i64"),
    };
    Ok((Values::I64(spread(dense, &valid, n, 0)), valid, n - nn))
}

fn decode_f64(d: &[u8], n: usize) -> Res<(Values, Option<Vec<u8>>, usize)> {
    let mut pos = 0;
    let (valid, nn) = validity(d, &mut pos, n)?;
    let dense = words(&d[pos..], nn, |b| f64::from_bits(u64::from_le_bytes(b)))?;
    Ok((Values::F64(spread(dense, &valid, n, f64::NAN)), valid, n - nn))
}

/// An f64 column without nulls in an owned, aligned buffer: drop the null flag byte in place instead of filling a
/// second buffer. Gives the buffer back when it does not qualify.
fn f64_in_place(mut raw: Vec<u8>, n: usize) -> Result<Vec<u8>, Vec<u8>> {
    let fits = n.checked_mul(8).and_then(|b| b.checked_add(1)) == Some(raw.len()) && raw[0] == 0;
    if !fits || raw.as_ptr() as usize % 8 != 0 || !cfg!(target_endian = "little") { return Err(raw); }
    raw.copy_within(1.., 0);
    raw.truncate(8 * n);
    Ok(raw)
}

fn decode_bool(d: &[u8], n: usize) -> Res<(Values, Option<Vec<u8>>, usize)> {
    let mut pos = 0;
    let (valid, nn) = validity(d, &mut pos, n)?;
    if d.len() - pos != n.div_ceil(8) { return e("bool payload length mismatch"); }
    let mut bits = d[pos..].to_vec();
    if let Some(v) = &valid { for (b, m) in bits.iter_mut().zip(v) { *b &= m; } }
    mask_tail(&mut bits, n);
    Ok((Values::Bool(bits), valid, n - nn))
}

fn fits(total: usize) -> Res<()> { if total > i32::MAX as usize { e("more than 2 GiB of text in one column") } else { Ok(()) } }

/// Plain text: the tail of the decoded stage already is the Arrow data buffer; only the offsets are built.
fn decode_str_plain(raw: Cow<'_, [u8]>, n: usize) -> Res<(Values, Option<Vec<u8>>, usize)> {
    let d: &[u8] = &raw;
    let mut pos = 0;
    let (valid, nn) = validity(d, &mut pos, n)?;
    if nn > d.len() - pos { return e("truncated varint"); }
    let mut offsets: Vec<i32> = Vec::with_capacity(n + 1);
    let mut total = 0usize;
    offsets.push(0);
    if valid.is_none() {
        // lengths below 128 are one byte each: a running sum (no overflow: checked against 2 GiB before)
        let short = &d[pos..pos + n];
        if n <= i32::MAX as usize / 128 && short.is_ascii() {
            offsets.extend(short.iter().map(|&b| { total += b as usize; total as i32 }));
            pos += n;
        }
    }
    for i in offsets.len() - 1..n {
        if valid.as_ref().map_or(true, |bm| bit(bm, i)) {
            let l = usize::try_from(varint(d, &mut pos)?).map_err(|_| "length overflow")?;
            total = total.checked_add(l).ok_or("length overflow")?;
            fits(total)?;
        }
        offsets.push(total as i32);
    }
    if d.len() - pos != total { return e("string bytes length mismatch"); }
    if !kore_store::strrows::ascii(&d[pos..]) {
        let text = std::str::from_utf8(&d[pos..]).map_err(|_| "invalid UTF-8 in string column")?;
        if offsets.par_iter().with_min_len(ROWS).any(|&o| !text.is_char_boundary(o as usize)) {
            return e("invalid UTF-8 in string column");
        }
    }
    let (data, start) = match raw { Cow::Owned(v) => (v, pos), Cow::Borrowed(b) => (b[pos..].to_vec(), 0) };
    Ok((Values::Str { offsets, data, start }, valid, n - nn))
}

fn decode_str_hex(d: &[u8], n: usize) -> Res<(Values, Option<Vec<u8>>, usize)> {
    let mut pos = 0;
    let (valid, nn) = validity(d, &mut pos, n)?;
    let w = u16::from_le_bytes(d.get(pos..pos + 2).ok_or("truncated")?.try_into().unwrap()) as usize;
    pos += 2;
    if w % 2 != 0 || (w == 0 && nn > 0) { return e("bad hex width"); }
    if Some(d.len() - pos) != nn.checked_mul(w / 2) { return e("hex payload length mismatch"); }
    fits(nn * w)?;
    let src = &d[pos..];
    const HEX: &[u8; 16] = b"0123456789abcdef";
    // SAFETY: the output has two characters per source byte, so the zip covers every item of each (even-sized) chunk
    let data = unsafe {
        par_build(nn * w, 2 * ROWS, |start, out: &mut [MaybeUninit<u8>]| {
            for (o, &b) in out.chunks_exact_mut(2).zip(&src[start / 2..]) {
                o[0].write(HEX[(b >> 4) as usize]);
                o[1].write(HEX[(b & 15) as usize]);
            }
        })
    };
    let mut offsets: Vec<i32> = Vec::with_capacity(n + 1);
    let mut at = 0usize;
    offsets.push(0);
    for i in 0..n {
        if valid.as_ref().map_or(true, |bm| bit(bm, i)) { at += w; }
        offsets.push(at as i32);
    }
    Ok((Values::Str { offsets, data, start: 0 }, valid, n - nn))
}

fn decode_str_dict(d: &[u8], packed: bool, n: usize, keep_codes: bool) -> Res<(Values, Option<Vec<u8>>, usize)> {
    let mut pos = 0;
    let count = usize::try_from(varint(d, &mut pos)?).map_err(|_| "overflow")?;
    if count > d.len() { return e("implausible dictionary size"); }
    // entry c (1..=count) is words[doff[c] .. doff[c] + dlen[c]]; entry 0 is the null, zero bytes long
    let (mut doff, mut dlen) = (Vec::with_capacity(count + 1), Vec::with_capacity(count + 1));
    doff.push(0u32);
    dlen.push(0u32);
    let mut total = 0usize;
    for _ in 0..count {
        let l = usize::try_from(varint(d, &mut pos)?).map_err(|_| "overflow")?;
        doff.push(total as u32);
        total = total.checked_add(l).ok_or("overflow")?;
        fits(total)?;
        dlen.push(l as u32);
    }
    let bytes = pos.checked_add(total).and_then(|end| d.get(pos..end)).ok_or("truncated dictionary")?;
    pos += total;
    let text = std::str::from_utf8(bytes).map_err(|_| "invalid UTF-8 in dictionary")?;
    if !text.is_ascii() && doff.iter().any(|&o| !text.is_char_boundary(o as usize)) { return e("invalid UTF-8 in dictionary"); }

    let codes: Vec<u32> = if packed {
        unpack(&d[pos..], n, |x| u32::try_from(x).unwrap_or(u32::MAX))?
    } else {
        let width = *d.get(pos).ok_or("truncated dictionary")? as usize;
        let c = &d[pos + 1..];
        if !matches!(width, 1 | 2 | 4) { return e("bad code width"); }
        if Some(c.len()) != n.checked_mul(width) { return e("dictionary codes length mismatch"); }
        match width {
            1 => c.iter().map(|&b| b as u32).collect(),
            2 => c.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]) as u32).collect(),
            _ => c.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect(),
        }
    };
    // per task: bytes and nulls; None = a code outside the dictionary
    let sums: Option<Vec<(usize, usize)>> = codes.par_chunks(ROWS).map(|cs| {
        let (mut b, mut z) = (0usize, 0usize);
        for &c in cs {
            b += *dlen.get(c as usize)? as usize;
            z += (c == 0) as usize;
        }
        Some((b, z))
    }).collect();
    let sums = sums.ok_or("dictionary code out of range")?;
    let nulls: usize = sums.iter().map(|s| s.1).sum();
    if keep_codes {
        let mut offsets: Vec<i32> = doff[1..].iter().map(|&o| o as i32).collect();
        offsets.push(total as i32);
        return Ok((Values::Codes { codes, offsets, data: bytes.to_vec() }, None, nulls));
    }

    let out_len = sums.iter().try_fold(0usize, |a, s| a.checked_add(s.0)).ok_or("overflow")?;
    fits(out_len)?;
    let mut words = Vec::with_capacity(total + WIDE);
    words.extend_from_slice(bytes);
    words.resize(total + WIDE, 0); // so that WIDE bytes can be read from the start of any entry
    let mut data: Vec<u8> = Vec::with_capacity(out_len);
    let mut offsets: Vec<i32> = Vec::with_capacity(n + 1);
    offsets.push(0);
    {
        let (mut dr, mut or) = (&mut data.spare_capacity_mut()[..out_len], &mut offsets.spare_capacity_mut()[..n]);
        let mut tasks = Vec::with_capacity(sums.len());
        let mut base = 0usize;
        for (cs, &(len, _)) in codes.chunks(ROWS).zip(&sums) {
            let (dh, dt) = dr.split_at_mut(len);
            let (oh, ot) = or.split_at_mut(cs.len());
            tasks.push((cs, dh, oh, base));
            (dr, or) = (dt, ot);
            base += len;
        }
        tasks.into_par_iter().for_each(|(cs, dst, offs, base)| {
            let mut at = 0usize;
            for (&c, o) in cs.iter().zip(offs) {
                let (s, l) = (doff[c as usize] as usize, dlen[c as usize] as usize);
                let src = &words[s..s + l.max(WIDE)];
                let room = dst.len() - at;
                assert!(l <= room);
                let k = if l <= WIDE && room >= WIDE { WIDE } else { l };
                // SAFETY: k <= src.len(), k <= room; source and destination are different allocations
                unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst.as_mut_ptr().add(at) as *mut u8, k); }
                at += l;
                o.write((base + at) as i32);
            }
            assert_eq!(at, dst.len());
        });
    }
    // SAFETY: every task filled its data slice (asserted) and its offsets slice; the slices cover both vectors
    unsafe { data.set_len(out_len); offsets.set_len(n + 1); }
    let valid = (nulls > 0).then(|| {
        let mut bm = vec![0u8; n.div_ceil(8)];
        bm.par_chunks_mut(ROWS / 8).zip(codes.par_chunks(ROWS)).for_each(|(b, cs)| {
            for (i, &c) in cs.iter().enumerate() { b[i >> 3] |= ((c != 0) as u8) << (i & 7); }
        });
        bm
    });
    Ok((Values::Str { offsets, data, start: 0 }, valid, nulls))
}

/// Decode one column payload (stage and transform ids as stored in the directory).
pub fn decode(payload: &[u8], dtype: DType, transform: u8, stage: u8, n: usize, keep_codes: bool)
    -> Res<(Values, Option<Vec<u8>>, u64)> {
    let t = Transform::from_id(transform).map_err(|x| x.to_string())?;
    let s = Stage::from_id(stage).map_err(|x| x.to_string())?;
    let raw = decode_stage(payload, s).map_err(|x| x.to_string())?;
    let (v, valid, nulls) = match (dtype, t) {
        (DType::I64, _) => decode_i64(&raw, t, n)?,
        (DType::F64, Transform::Plain) => match raw {
            Cow::Owned(v) => match f64_in_place(v, n) {
                Ok(v) => (Values::F64Bytes(v), None, 0),
                Err(v) => decode_f64(&v, n)?,
            },
            Cow::Borrowed(b) => decode_f64(b, n)?,
        },
        (DType::Bool, Transform::Plain) => decode_bool(&raw, n)?,
        (DType::Str, Transform::Plain) => decode_str_plain(raw, n)?,
        (DType::Str, Transform::HexFixed) => decode_str_hex(&raw, n)?,
        (DType::Str, Transform::Dict | Transform::PackedDict) => decode_str_dict(&raw, t == Transform::PackedDict, n, keep_codes)?,
        _ => return e("column kind not handled by the Arrow reader"),
    };
    Ok((v, valid, nulls as u64))
}

struct Entry<'a> { name: String, dtype: DType, transform: u8, stage: u8, crc: u32, payload: &'a [u8] }

/// Entries of a version-3 container whose header and directory `read_table` has already authenticated.
fn directory(p: &[u8]) -> Res<Vec<Entry<'_>>> {
    let get = |a: usize, n: usize| a.checked_add(n).and_then(|b| p.get(a..b)).ok_or("truncated directory");
    let cols = u32::from_le_bytes(get(6, 4)?.try_into().unwrap()) as usize;
    let mut pos = 18;
    let mut dir = Vec::new();
    for _ in 0..cols {
        let nl = u16::from_le_bytes(get(pos, 2)?.try_into().unwrap()) as usize;
        let name = String::from_utf8(get(pos + 2, nl)?.to_vec()).map_err(|_| "bad column name")?;
        let h = get(pos + 2 + nl, 15)?;
        let len = usize::try_from(u64::from_le_bytes(h[3..11].try_into().unwrap())).map_err(|_| "overflow")?;
        let crc = u32::from_le_bytes(h[11..15].try_into().unwrap());
        dir.push((name, DType::try_from(h[0]).map_err(|x| x.to_string())?, h[1], h[2], len, crc));
        pos += 2 + nl + 15;
    }
    pos += 4;
    let mut out = Vec::with_capacity(dir.len());
    for (name, dtype, transform, stage, len, crc) in dir {
        out.push(Entry { name, dtype, transform, stage, crc, payload: get(pos, len)? });
        pos += len;
    }
    Ok(out)
}

/// Read a kore-3 file (or bare version-3 container) into Arrow layout; `wanted` as in `canonical::read_table`.
/// `keep_codes` returns dictionary-coded string columns as `Values::Codes`.
pub fn read(data: &[u8], wanted: Option<&[&str]>, keep_codes: bool) -> Res<ArrowTable> {
    let payload = match canonical::parse_envelope(data).map_err(|x| x.to_string())? {
        Some(env) if env.layout == Some("kore-3") => env.payload,
        Some(_) => return e("not a kore-3 file"),
        None => data,
    };
    if !kore_store::v3::is_v3(payload) { return e("not a kore-3 file"); }
    let rows = canonical::read_table(data, Some(&[])).map_err(|x| x.to_string())?.num_rows;
    let entries = directory(payload)?;
    let mut seen = std::collections::HashSet::new();
    if !entries.iter().all(|x| seen.insert(x.name.as_str())) { return e("duplicate column names"); }
    let picked: Vec<&Entry> = match wanted {
        None => entries.iter().collect(),
        Some(w) => {
            let mut v: Vec<&Entry> = Vec::with_capacity(w.len());
            for name in w {
                let x = entries.iter().find(|x| x.name == *name).ok_or_else(|| format!("column not found: {name}"))?;
                if !v.iter().any(|y| y.name == *name) { v.push(x); }
            }
            v
        }
    };
    if picked.iter().any(|x| x.dtype == DType::StrDict) { return e("legacy dictionary column"); }
    let columns: Res<Vec<ArrowColumn>> = picked.into_par_iter().map(|x| {
        // the checksum runs next to the decoder; nothing decoded is looked at unless it matches
        let (decoded, good) = rayon::join(|| decode(x.payload, x.dtype, x.transform, x.stage, rows, keep_codes),
                                          || compress::crc32(x.payload) == x.crc);
        if !good { return Err(format!("checksum mismatch in column '{}'", x.name)); }
        let (values, validity, nulls) = decoded.map_err(|m| format!("column '{}': {m}", x.name))?;
        Ok(ArrowColumn { name: CString::new(x.name.as_str()).map_err(|_| "NUL in column name")?, values, validity, nulls })
    }).collect();
    Ok(ArrowTable { rows, columns: columns? })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_core::ColumnData;
    use kore_store::codec::{decode_column, dtype_of, encode_stage, encode_transform};

    fn text(offsets: &[i32], data: &[u8], i: usize) -> String {
        std::str::from_utf8(&data[offsets[i] as usize..offsets[i + 1] as usize]).unwrap().to_string()
    }

    /// Rows as comparable values (floats by bits).
    fn arrow_rows(v: &Values, valid: &Option<Vec<u8>>, n: usize) -> Vec<Option<String>> {
        (0..n).map(|i| {
            if valid.as_ref().map_or(false, |b| !bit(b, i)) { return None; }
            match v {
                Values::I64(x) => Some(x[i].to_string()),
                Values::F64(x) => Some(x[i].to_bits().to_string()),
                Values::F64Bytes(x) => Some(u64::from_ne_bytes(x[8 * i..8 * i + 8].try_into().unwrap()).to_string()),
                Values::Bool(x) => Some(bit(x, i).to_string()),
                Values::Str { offsets, data, start } => Some(text(offsets, &data[*start..], i)),
                Values::Codes { codes, offsets, data } => (codes[i] > 0).then(|| text(offsets, data, codes[i] as usize - 1)),
            }
        }).collect()
    }

    fn store_rows(d: &ColumnData) -> Vec<Option<String>> {
        match d {
            ColumnData::Int64(v) => v.iter().map(|x| x.map(|x| x.to_string())).collect(),
            ColumnData::Float64(v) => v.iter().map(|x| x.map(|x| x.to_bits().to_string())).collect(),
            ColumnData::Bool(v) => v.iter().map(|x| x.map(|x| x.to_string())).collect(),
            ColumnData::Str(v) => v.clone(),
            _ => unreachable!(),
        }
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 }
        fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize }
    }

    fn columns(n: usize, r: &mut Rng) -> Vec<ColumnData> {
        let words = ["", "a", "naïve", "日本語テキスト", "title-0123456789-4999", "🙂", "exactly-thirty-two-bytes-long-ab!",
                     "a value that is longer than the thirty-two byte wide copy of the decoder"];
        let mut v = vec![];
        for nulls in [0usize, 3, 1] { // none, about a third, all
            let gone = |r: &mut Rng| nulls > 0 && r.below(nulls) == 0;
            v.push(ColumnData::Int64((0..n).map(|i| if gone(r) { None } else { Some(i as i64 * 7 - 50) }).collect()));
            v.push(ColumnData::Int64((0..n).map(|_| if gone(r) { None } else { Some(r.next() as i64) }).collect()));
            v.push(ColumnData::Int64((0..n).map(|i| if gone(r) { None } else { Some([i64::MIN, i64::MAX, 0, (1 << 53) + 1][i % 4]) }).collect()));
            v.push(ColumnData::Float64((0..n).map(|_| if gone(r) { None } else { Some(f64::from_bits(r.next())) }).collect()));
            v.push(ColumnData::Bool((0..n).map(|_| if gone(r) { None } else { Some(r.below(2) == 0) }).collect()));
            v.push(ColumnData::Str((0..n).map(|_| if gone(r) { None } else { Some(words[r.below(words.len())].to_string()) }).collect()));
            v.push(ColumnData::Str((0..n).map(|_| if gone(r) { None } else { Some(String::new()) }).collect()));
            v.push(ColumnData::Str((0..n).map(|_| if gone(r) { None } else { Some(format!("{:016x}", r.next())) }).collect()));
        }
        v
    }

    const ALL: [Transform; 8] = [Transform::Plain, Transform::Delta, Transform::Varint, Transform::Dict, Transform::HexFixed,
                                 Transform::Packed, Transform::PackedDelta, Transform::PackedDict];

    fn encodings(d: &ColumnData) -> Vec<(Transform, Vec<u8>)> {
        ALL.iter().filter_map(|&t| encode_transform(d, t).ok().map(|raw| (t, raw))).collect()
    }

    #[test]
    fn agrees_with_kore_store_on_every_transform_and_stage() {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        let mut seen = std::collections::HashSet::new();
        for n in [0usize, 1, 7, 8, 9, 4096, 4097, 70_003, 140_000] {
            for d in columns(n, &mut r) {
                for (t, raw) in encodings(&d) {
                    seen.insert(t.id());
                    let stages: &[Stage] = if n == 4097 { &[Stage::None, Stage::Lz4, Stage::Hz, Stage::Zstd] } else { &[Stage::None, Stage::Zstd] };
                    for &s in stages {
                        let p = encode_stage(&raw, s);
                        let (ti, si) = (t.id().unwrap(), s.id().unwrap());
                        let want = store_rows(&decode_column(&p, dtype_of(&d), ti, si, n).unwrap());
                        for codes in [false, true] {
                            let (v, valid, nulls) = decode(&p, dtype_of(&d), ti, si, n, codes).unwrap();
                            assert!(arrow_rows(&v, &valid, n) == want, "{t:?} {s:?} n={n} codes={codes}");
                            assert_eq!(nulls as usize, want.iter().filter(|x| x.is_none()).count());
                            if let Some(b) = &valid { assert_eq!(b.iter().map(|x| x.count_ones() as usize).sum::<usize>(), n - nulls as usize); }
                        }
                    }
                }
            }
        }
        assert_eq!(seen.len(), ALL.len());
    }

    /// Damaged payloads (their checksum would be wrong in a file; here the decoders see them directly): both decoders
    /// refuse the same ones, and give the same rows for the others.
    #[test]
    fn agrees_with_kore_store_on_mutated_payloads() {
        std::panic::set_hook(Box::new(|_| {}));
        let mut r = Rng(0xD1B5_4A32_D192_ED03);
        let (mut ok, mut refused) = (0usize, 0usize);
        for n in [1usize, 9, 40, 300] {
            for d in columns(n, &mut r) {
                for (t, raw) in encodings(&d) {
                    for k in 0..120 {
                        let mut m = raw.clone();
                        let mut rows = n;
                        match k % 6 {
                            0 => { m.truncate(r.below(m.len() + 1)); }
                            1 => { m.push(r.next() as u8); }
                            2 => { rows = r.below(2 * n + 2); }
                            _ => for _ in 0..1 + r.below(3) { if !m.is_empty() { let i = r.below(m.len().min(if k % 2 == 0 { 12 } else { usize::MAX })); m[i] = r.next() as u8; } },
                        }
                        let (ti, ty) = (t.id().unwrap(), dtype_of(&d));
                        let a = std::panic::catch_unwind(|| decode_column(&m, ty, ti, 0, rows)).ok().and_then(|x| x.ok()).map(|x| store_rows(&x));
                        let b = decode(&m, ty, ti, 0, rows, false).ok().map(|(v, valid, _)| arrow_rows(&v, &valid, rows));
                        assert!(a == b, "{t:?} n={n} rows={rows} k={k}: store ok={} arrow ok={}", a.is_some(), b.is_some());
                        let c = decode(&m, ty, ti, 0, rows, true).ok().map(|(v, valid, _)| arrow_rows(&v, &valid, rows));
                        assert!(a == c, "{t:?} n={n} rows={rows} k={k} (codes)");
                        if a.is_some() { ok += 1 } else { refused += 1 }
                    }
                }
            }
        }
        let _ = std::panic::take_hook();
        assert!(ok > 1000 && refused > 1000, "{ok} accepted, {refused} refused");
    }

    #[test]
    fn whole_files_projection_and_refusals() {
        use kore_core::{Column, DataBlock};
        let mut r = Rng(42);
        let n = 5000;
        let columns: Vec<Column> = columns(n, &mut r).into_iter().enumerate().map(|(i, data)| Column { name: format!("c{i}"), data }).collect();
        let block = DataBlock { columns, num_rows: n };
        for file in [canonical::write_table(&block).unwrap(), canonical::write_table_compat(&block).unwrap(),
                     canonical::write(&block, &canonical::CanonicalOptions::default().with_preview(3)).unwrap()] {
            let want = canonical::read_table(&file, None).unwrap();
            let got = read(&file, None, false).unwrap();
            assert_eq!((got.rows, got.columns.len()), (n, want.columns.len()));
            for (g, w) in got.columns.iter().zip(&want.columns) {
                assert_eq!(g.name.to_str().unwrap(), w.name);
                assert!(arrow_rows(&g.values, &g.validity, n) == store_rows(&w.data), "{}", w.name);
            }
            let some = read(&file, Some(&["c5", "c0", "c5"]), true).unwrap();
            assert_eq!(some.columns.iter().map(|c| c.name.to_str().unwrap()).collect::<Vec<_>>(), ["c5", "c0"]);
            assert!(read(&file, Some(&["nope"]), false).is_err());
            for at in (0..file.len()).step_by(997).chain([file.len() - 1]) {
                let mut bad = file.clone();
                bad[at] ^= 1;
                // free text of the header is not covered by a checksum: the rule is "same as kore-store"
                assert_eq!(read(&bad, None, false).is_err(), canonical::read_table(&bad, None).is_err(), "flipped byte {at}");
            }
            let mut bad = file.clone();
            *bad.last_mut().unwrap() ^= 1;
            assert!(read(&bad, None, false).is_err());
            assert!(read(&file[..file.len() - 1], None, false).is_err());
        }
        assert!(read(b"", None, false).is_err());
        assert!(read(&canonical::legacy::write_v2(&block), None, false).is_err());
        let empty = canonical::write_table(&DataBlock { columns: vec![], num_rows: 0 }).unwrap();
        assert_eq!(read(&empty, None, false).unwrap().columns.len(), 0);
    }
}
