//! Bit-packed integer blocks (frame of reference), shared by the kore-3 transforms Packed,
//! PackedDelta and PackedDict (docs/spec/KORE-FORMAT.md, section 6.3).
//!
//! `count` values are cut into blocks of `BLOCK` (the last may be shorter). One block:
//! `min:i64 LE | width:u8 (0..=64) | ceil(len*width/8) bytes`: `value - min` (wrapping, as u64) in
//! `width` bits each, least significant bit first; unused bits of the last byte are zero.
//! Blocks are independent, so both directions run in parallel and the bytes never depend on threads.

use kore_core::KoreError;
use rayon::prelude::*;

pub const BLOCK: usize = 4096;
const HEAD: usize = 9;

fn bad(m: &str) -> KoreError { KoreError::InvalidArgument(m.into()) }

fn put_block(o: &mut Vec<u8>, v: &[i64]) {
    let (lo, hi) = v.iter().fold((i64::MAX, i64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
    let w = 64 - (hi.wrapping_sub(lo) as u64).leading_zeros();
    o.reserve(HEAD + (v.len() * w as usize).div_ceil(8));
    o.extend_from_slice(&lo.to_le_bytes());
    o.push(w as u8);
    if w == 0 { return; }
    let (mut acc, mut nb) = (0u128, 0u32);
    for &x in v {
        acc |= (x.wrapping_sub(lo) as u64 as u128) << nb;
        nb += w;
        if nb >= 64 { o.extend_from_slice(&(acc as u64).to_le_bytes()); acc >>= 64; nb -= 64; }
    }
    o.extend_from_slice(&(acc as u64).to_le_bytes()[..nb.div_ceil(8) as usize]);
}

/// Append the blocks of `v`.
pub(crate) fn pack(out: &mut Vec<u8>, v: &[i64]) {
    pack_by(out, v.len(), |i| v[i]);
}

/// `pack` of the `n` values `f(0..n)`.
pub(crate) fn pack_by(out: &mut Vec<u8>, n: usize, f: impl Fn(usize) -> i64 + Sync) {
    let block = |k: usize, o: &mut Vec<u8>| {
        let (lo, len) = (k * BLOCK, BLOCK.min(n - k * BLOCK));
        let mut v = [0i64; BLOCK];
        for (i, x) in v[..len].iter_mut().enumerate() { *x = f(lo + i); }
        put_block(o, &v[..len]);
    };
    let count = n.div_ceil(BLOCK);
    if count <= 4 { for k in 0..count { block(k, out); } return; }
    let blocks: Vec<Vec<u8>> = (0..count).into_par_iter().map(|k| { let mut o = Vec::new(); block(k, &mut o); o }).collect();
    out.reserve(blocks.iter().map(Vec::len).sum());
    for b in blocks { out.extend_from_slice(&b); }
}

/// Unpack exactly `count` values filling all of `d`. The block layout is checked against the length of
/// `d` before the output is allocated.
pub(crate) fn unpack<T, F>(d: &[u8], count: usize, f: F) -> Result<Vec<T>, KoreError>
where T: Copy + Default + Send + Sync, F: Fn(i64) -> T + Sync {
    let mut blocks: Vec<(i64, usize, &[u8])> = Vec::new();
    let (mut pos, mut left) = (0usize, count);
    while left > 0 {
        let len = left.min(BLOCK);
        let head = d.get(pos..pos + HEAD).ok_or_else(|| bad("truncated packed block"))?;
        let w = head[8] as usize;
        if w > 64 { return Err(bad("bad packed width")); }
        pos += HEAD;
        let body = d.get(pos..pos + (len * w).div_ceil(8)).ok_or_else(|| bad("truncated packed block"))?;
        let used = len * w % 8;
        if used != 0 && body[body.len() - 1] >> used != 0 { return Err(bad("stray bits in packed block")); }
        blocks.push((i64::from_le_bytes(head[..8].try_into().unwrap()), w, body));
        pos += body.len();
        left -= len;
    }
    if pos != d.len() { return Err(bad("trailing bytes after packed blocks")); }
    let mut out = vec![T::default(); count];
    out.par_chunks_mut(BLOCK).zip(blocks).with_min_len(4).for_each(|(o, (lo, w, b))| get_block(b, lo, w, o, &f));
    Ok(out)
}

fn get_block<T>(b: &[u8], lo: i64, w: usize, out: &mut [T], f: &impl Fn(i64) -> T) {
    if w == 0 { for o in out { *o = f(lo); } return; }
    let mask = if w == 64 { u64::MAX } else { (1u64 << w) - 1 };
    // values whose bits lie in a full 8-byte load (width <= 57: shift of at most 7 still fits)
    let fast = if w <= 57 && b.len() >= 8 { (((b.len() - 8) * 8 + 7) / w + 1).min(out.len()) } else { 0 };
    let (head, tail) = out.split_at_mut(fast);
    for (i, o) in head.iter_mut().enumerate() {
        let bit = i * w;
        let x = u64::from_le_bytes(b[bit / 8..bit / 8 + 8].try_into().unwrap()) >> (bit % 8);
        *o = f(lo.wrapping_add((x & mask) as i64));
    }
    for (k, o) in tail.iter_mut().enumerate() {
        let bit = (fast + k) * w;
        let p = bit / 8;
        let e = b.len().min(p + 16);
        let mut t = [0u8; 16];
        t[..e - p].copy_from_slice(&b[p..e]);
        *o = f(lo.wrapping_add(((u128::from_le_bytes(t) >> (bit % 8)) as u64 & mask) as i64));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_width_and_length_round_trips() {
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || { s ^= s << 13; s ^= s >> 7; s ^= s << 17; s };
        for w in 0..=64u32 {
            for n in [0usize, 1, 2, 7, 8, 9, 63, 4095, 4096, 4097, 20_000] {
                let base = next() as i64;
                let v: Vec<i64> = (0..n).map(|_| base.wrapping_add(if w == 0 { 0 } else { (next() >> (64 - w)) as i64 })).collect();
                let mut p = vec![];
                pack(&mut p, &v);
                assert_eq!(unpack(&p, n, |x| x).unwrap(), v, "w={w} n={n}");
                if n > 0 {
                    assert!(unpack(&p[..p.len() - 1], n, |x| x).is_err());
                    p.push(0);
                    assert!(unpack(&p, n, |x| x).is_err());
                }
            }
        }
        let ends = [i64::MIN, i64::MAX, 0, -1];
        let mut p = vec![];
        pack(&mut p, &ends);
        assert_eq!(unpack(&p, 4, |x| x).unwrap(), ends);
    }

    #[test]
    fn bad_width_and_stray_bits_are_refused() {
        let mut p = vec![];
        pack(&mut p, &[0, 1, 1]);
        let mut q = p.clone();
        q[8] = 65;
        assert!(unpack(&q, 3, |x| x).is_err());
        let last = p.len() - 1;
        p[last] |= 0x80;
        assert!(unpack(&p, 3, |x| x).is_err());
    }
}
