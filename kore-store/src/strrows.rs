//! String columns as the encoder sees them: owned rows (`[Option<String>]`) or a borrowed Arrow-like view
//! ([`StrView`]), and the dictionary builder over either. The bytes written never depend on which one it was,
//! on the hash seed or on the number of threads.

use kore_core::KoreError;
use rayon::prelude::*;
use std::borrow::Cow;

fn bad(m: &str) -> KoreError { KoreError::InvalidArgument(m.into()) }

/// Rows per parallel task.
const CHUNK: usize = 1 << 16;

/// Rows of a string column; `None` = null.
pub trait StrRows: Sync {
    fn count(&self) -> usize;
    fn row(&self, i: usize) -> Option<&[u8]>;
    /// The bytes of rows `lo..hi` when they lie next to each other in memory (no null among them), else None.
    fn run(&self, _lo: usize, _hi: usize) -> Option<&[u8]> { None }
}

impl StrRows for [Option<String>] {
    fn count(&self) -> usize { self.len() }
    #[inline]
    fn row(&self, i: usize) -> Option<&[u8]> { self[i].as_ref().map(|s| s.as_bytes()) }
}

/// Borrowed UTF-8 rows: row `i` = `data[offsets[i] .. offsets[i + 1] - gap]`.
pub struct StrView<'a> {
    offsets: Cow<'a, [u32]>,
    gap: u32,
    data: &'a [u8],
    /// Arrow validity bitmap (bit set = valid) and the bit of row 0
    valid: Option<(&'a [u8], usize)>,
}

impl<'a> StrView<'a> {
    /// Arrow layout: `offsets` has one entry more than there are rows. Everything is validated here: ascending
    /// offsets inside `data`, UTF-8 (also of the bytes under null rows), a long enough bitmap.
    pub fn arrow(offsets: &'a [u32], data: &'a [u8], valid: Option<(&'a [u8], usize)>) -> Result<Self, KoreError> {
        let n = offsets.len().checked_sub(1).ok_or_else(|| bad("string offsets missing"))?;
        let sorted = offsets.par_chunks(CHUNK).enumerate().all(|(k, c)| {
            let next = offsets.get((k + 1) * CHUNK).copied().unwrap_or(u32::MAX);
            c.windows(2).fold(true, |ok, w| ok & (w[0] <= w[1])) && c[c.len() - 1] <= next
        });
        if !sorted || offsets[n] as usize > data.len() { return Err(bad("string offsets out of range")); }
        if let Some((bits, at)) = valid {
            if bits.len() < (at + n).div_ceil(8) { return Err(bad("validity bitmap too short")); }
        }
        let used = &data[offsets[0] as usize..offsets[n] as usize];
        if !ascii(used) {
            let text = std::str::from_utf8(used).map_err(|_| bad("string column contains invalid UTF-8"))?;
            if !offsets.par_iter().with_min_len(CHUNK).all(|&o| text.is_char_boundary((o - offsets[0]) as usize)) {
                return Err(bad("string column contains invalid UTF-8"));
            }
        }
        Ok(StrView { offsets: Cow::Borrowed(offsets), gap: 0, data, valid })
    }

    /// `rows` values without nulls, separated by one NUL byte each (`a\0b\0c`). An error when the number of
    /// separators is not `rows - 1`, i.e. when a value contains a NUL itself.
    pub fn nul_separated(data: &'a [u8], rows: usize) -> Result<Self, KoreError> {
        if rows == 0 || data.len() >= u32::MAX as usize { return Err(bad("nul-separated strings: bad size")); }
        if !ascii(data) { std::str::from_utf8(data).map_err(|_| bad("string column contains invalid UTF-8"))?; }
        const PIECE: usize = 1 << 20;
        let parts: Vec<Vec<u32>> = data.par_chunks(PIECE).enumerate()
            .map(|(k, c)| {
                let mut v = Vec::with_capacity(rows / (data.len() / PIECE + 1) * 5 / 4);
                v.extend(memchr::memchr_iter(0, c).map(|p| (k * PIECE + p + 1) as u32));
                v
            }).collect();
        if parts.iter().map(Vec::len).sum::<usize>() != rows - 1 { return Err(bad("nul-separated strings: wrong count")); }
        let mut offsets = Vec::with_capacity(rows + 1);
        offsets.push(0u32);
        for p in &parts { offsets.extend_from_slice(p); }
        offsets.push(data.len() as u32 + 1);
        Ok(StrView { offsets: Cow::Owned(offsets), gap: 1, data, valid: None })
    }
}

impl StrRows for StrView<'_> {
    fn count(&self) -> usize { self.offsets.len() - 1 }
    #[inline]
    fn row(&self, i: usize) -> Option<&[u8]> {
        if let Some((bits, at)) = self.valid { if bits[(at + i) >> 3] >> ((at + i) & 7) & 1 == 0 { return None; } }
        Some(&self.data[self.offsets[i] as usize..(self.offsets[i + 1] - self.gap) as usize])
    }
    fn run(&self, lo: usize, hi: usize) -> Option<&[u8]> {
        if self.gap != 0 || self.valid.is_some() { return None; }
        Some(&self.data[self.offsets[lo] as usize..self.offsets[hi] as usize])
    }
}

/// `data.is_ascii()`, on several threads when it is long.
pub fn ascii(data: &[u8]) -> bool {
    if data.len() < 1 << 20 { data.is_ascii() } else { data.par_chunks(1 << 18).all(|c| c.is_ascii()) }
}

/// Total bytes of the non-null rows.
pub(crate) fn text_len<R: StrRows + ?Sized>(v: &R) -> usize {
    let n = v.count();
    if let Some(r) = v.run(0, n) { return r.len(); }
    (0..n).into_par_iter().with_min_len(CHUNK).map(|i| v.row(i).map_or(0, |s| s.len())).sum()
}

/// Append the bytes of all non-null rows.
pub(crate) fn append_text<R: StrRows + ?Sized>(v: &R, out: &mut Vec<u8>) {
    let n = v.count();
    let sizes: Vec<usize> = (0..n.div_ceil(CHUNK)).into_par_iter().map(|k| {
        let (lo, hi) = (k * CHUNK, n.min((k + 1) * CHUNK));
        v.run(lo, hi).map_or_else(|| (lo..hi).map(|i| v.row(i).map_or(0, |s| s.len())).sum(), |r| r.len())
    }).collect();
    let total: usize = sizes.iter().sum();
    out.reserve(total);
    let mut rest = &mut out.spare_capacity_mut()[..total];
    let mut tasks = Vec::with_capacity(sizes.len());
    for (k, &s) in sizes.iter().enumerate() {
        let (head, tail) = rest.split_at_mut(s);
        tasks.push((k, head));
        rest = tail;
    }
    tasks.into_par_iter().for_each(|(k, dst)| {
        let (lo, hi) = (k * CHUNK, n.min((k + 1) * CHUNK));
        let mut at = 0;
        let mut put = |s: &[u8]| {
            let d = &mut dst[at..at + s.len()];
            // SAFETY: d has exactly s.len() bytes and is exclusively borrowed
            unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), d.as_mut_ptr() as *mut u8, s.len()); }
            at += s.len();
        };
        match v.run(lo, hi) {
            Some(r) => put(r),
            None => for i in lo..hi { if let Some(s) = v.row(i) { put(s); } },
        }
        assert_eq!(at, dst.len());
    });
    // SAFETY: the tasks cover the `total` bytes and each filled its slice (asserted)
    unsafe { out.set_len(out.len() + total); }
}

// -- dictionary ---------------------------------------------------------------

/// Keyed hash (random per process, so that input cannot be crafted to collide). Never stored anywhere.
#[derive(Clone, Copy)]
struct Key(u64, u64);

impl Key {
    fn get() -> Key {
        use std::hash::{BuildHasher, Hasher};
        static KEY: std::sync::OnceLock<Key> = std::sync::OnceLock::new();
        *KEY.get_or_init(|| {
            let s = std::collections::hash_map::RandomState::new();
            let one = |x: u64| { let mut h = s.build_hasher(); h.write_u64(x); h.finish() };
            Key(one(1) | 1, one(2) | 1)
        })
    }

    #[inline]
    fn hash(self, s: &[u8]) -> u64 {
        #[inline(always)]
        fn mix(a: u64, b: u64) -> u64 { let m = a as u128 * b as u128; m as u64 ^ (m >> 64) as u64 }
        #[inline(always)]
        fn w8(b: &[u8]) -> u64 { u64::from_le_bytes(b[..8].try_into().unwrap()) }
        #[inline(always)]
        fn w4(b: &[u8]) -> u64 { u32::from_le_bytes(b[..4].try_into().unwrap()) as u64 }
        let n = s.len();
        let mut h = self.0 ^ (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let (a, b) = if n > 16 {
            let mut p = s;
            while p.len() > 16 {
                h = mix(w8(p) ^ self.1, w8(&p[8..]) ^ h);
                p = &p[16..];
            }
            (w8(&s[n - 16..]), w8(&s[n - 8..]))
        } else if n >= 8 { (w8(s), w8(&s[n - 8..])) }
        else if n >= 4 { (w4(s), w4(&s[n - 4..])) }
        else if n > 0 { ((s[0] as u64) << 16 | (s[n / 2] as u64) << 8 | s[n - 1] as u64, 0) }
        else { (0, 0) };
        mix(mix(a ^ self.1, b ^ h), self.0 ^ 0xA076_1D64_78BD_642F)
    }
}

/// Distinct strings in order of first appearance; the code of an entry is its position + 1.
struct Dict<'a> {
    /// open addressing: upper 32 bits of the hash | code, 0 = free
    slots: Vec<u64>,
    hashes: Vec<u64>,
    words: Vec<&'a [u8]>,
}

impl<'a> Dict<'a> {
    fn new() -> Self { Dict { slots: vec![0; 256], hashes: vec![], words: vec![] } }

    #[inline]
    fn code(&mut self, h: u64, s: &'a [u8]) -> u32 {
        let mask = self.slots.len() - 1;
        let mut i = h as usize & mask;
        loop {
            let slot = self.slots[i];
            if slot == 0 { break; }
            if (slot ^ h) >> 32 == 0 && self.words[slot as u32 as usize - 1] == s { return slot as u32; }
            i = (i + 1) & mask;
        }
        self.words.push(s);
        self.hashes.push(h);
        let code = self.words.len() as u32;
        self.slots[i] = h >> 32 << 32 | code as u64;
        if self.words.len() * 2 > self.slots.len() { self.grow(); }
        code
    }

    fn grow(&mut self) {
        let mask = self.slots.len() * 4 - 1;
        self.slots = vec![0; mask + 1];
        for (k, &h) in self.hashes.iter().enumerate() {
            let mut i = h as usize & mask;
            while self.slots[i] != 0 { i = (i + 1) & mask; }
            self.slots[i] = h >> 32 << 32 | (k as u64 + 1);
        }
    }
}

/// True when the parts hold more than `max` distinct strings for certain (equal strings have equal hashes, so the
/// number of distinct hashes is a lower bound). False = not known.
fn surely_more(parts: &[(Dict, Vec<u32>)], max: usize) -> bool {
    if parts.iter().map(|p| p.0.words.len()).sum::<usize>() <= max { return false; }
    const BUCKETS: u64 = 32;
    let distinct: usize = (0..BUCKETS).into_par_iter().map(|b| {
        let mut v: Vec<u64> = parts.iter().flat_map(|p| p.0.hashes.iter().copied().filter(|h| h >> 59 == b)).collect();
        v.sort_unstable();
        v.dedup();
        v.len()
    }).sum();
    distinct > max
}

/// Dictionary (order of first appearance) and codes (0 = null, else position + 1); None when there are more than
/// `max` distinct values.
pub(crate) fn dictionary<R: StrRows + ?Sized>(v: &R, max: usize) -> Option<(Vec<&[u8]>, Vec<u32>)> {
    let (n, key) = (v.count(), Key::get());
    let mut parts: Vec<(Dict, Vec<u32>)> = (0..n.div_ceil(CHUNK)).into_par_iter().map(|k| {
        let mut d = Dict::new();
        let codes = (k * CHUNK..n.min((k + 1) * CHUNK)).map(|i| v.row(i).map_or(0, |s| d.code(key.hash(s), s))).collect();
        (d, codes)
    }).collect();
    if parts.len() < 2 {
        let (d, codes) = parts.pop().unwrap_or_else(|| (Dict::new(), vec![]));
        return (d.words.len() <= max).then_some((d.words, codes));
    }
    if surely_more(&parts, max) { return None; }
    let mut all = Dict::new();
    let mut maps: Vec<Vec<u32>> = Vec::with_capacity(parts.len());
    for (d, _) in &parts {
        let mut m = Vec::with_capacity(d.words.len() + 1);
        m.push(0);
        m.extend(d.words.iter().zip(&d.hashes).map(|(&s, &h)| all.code(h, s)));
        if all.words.len() > max { return None; }
        maps.push(m);
    }
    let mut codes = vec![0u32; n];
    codes.par_chunks_mut(CHUNK).zip(parts.par_iter().zip(&maps))
        .for_each(|(o, ((_, c), m))| for (o, &c) in o.iter_mut().zip(c) { *o = m[c as usize]; });
    Some((all.words, codes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition: a std HashMap, one row after the other.
    fn plain(v: &[Option<String>], max: usize) -> Option<(Vec<&[u8]>, Vec<u32>)> {
        let mut map = std::collections::HashMap::new();
        let mut words: Vec<&[u8]> = vec![];
        let codes = v.iter().map(|o| o.as_ref().map_or(0, |s| *map.entry(s.as_bytes()).or_insert_with(|| {
            words.push(s.as_bytes());
            words.len() as u32
        }))).collect();
        (words.len() <= max).then_some((words, codes))
    }

    #[test]
    fn dictionary_matches_the_definition() {
        let mut x = 88172645463325252u64;
        let mut r = move || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x };
        for n in [0usize, 1, 2, 300, CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK + 1, 200_001] {
            for kinds in [1u64, 7, 300, 70_000, u64::MAX] {
                let v: Vec<Option<String>> = (0..n).map(|_| {
                    let k = r() % kinds;
                    if k % 11 == 5 { None } else { Some("é-long tail ".repeat((k % 4) as usize) + &k.to_string()[..]) }
                }).collect();
                let exact = plain(&v, usize::MAX).unwrap().0.len();
                for max in [0, exact.saturating_sub(1), exact, exact + 1, n / 2, usize::MAX] {
                    assert!(dictionary(&v[..], max) == plain(&v, max), "n={n} kinds={kinds} max={max}");
                }
            }
        }
    }

    #[test]
    fn views_give_the_same_rows_and_refuse_bad_input() {
        let v: Vec<Option<String>> = ["", "a", "naïve", "日本", "", "zz"].iter().map(|s| Some(s.to_string())).collect();
        let joined = v.iter().flatten().cloned().collect::<Vec<_>>().join("\0");
        let nul = StrView::nul_separated(joined.as_bytes(), v.len()).unwrap();
        let data: String = v.iter().flatten().cloned().collect();
        let mut offs = vec![0u32];
        for s in v.iter().flatten() { offs.push(offs.last().unwrap() + s.len() as u32); }
        let arrow = StrView::arrow(&offs, data.as_bytes(), None).unwrap();
        for (i, s) in v.iter().enumerate() {
            assert_eq!(nul.row(i), s.as_ref().map(|s| s.as_bytes()));
            assert_eq!(arrow.row(i), nul.row(i));
        }
        for r in [&nul as &dyn StrRows, &arrow] {
            let mut out = b"x".to_vec();
            append_text(r, &mut out);
            assert_eq!(&out[1..], data.as_bytes());
            assert_eq!(text_len(r), data.len());
        }
        let some = StrView::arrow(&offs, data.as_bytes(), Some((&[0b1010_1000], 1))).unwrap();
        assert_eq!((0..6).map(|i| some.row(i).is_some()).collect::<Vec<_>>(), [false, false, true, false, true, false]);

        assert!(StrView::nul_separated(b"a\0b", 1).is_err() && StrView::nul_separated(b"a\0b", 3).is_err());
        assert!(StrView::nul_separated(b"", 0).is_err() && StrView::nul_separated(b"\xff", 1).is_err());
        assert!(StrView::arrow(&[], b"", None).is_err() && StrView::arrow(&[0, 2, 1], b"abc", None).is_err());
        assert!(StrView::arrow(&[0, 4], b"abc", None).is_err() && StrView::arrow(&[0, 1, 2], "é".as_bytes(), None).is_err());
        assert!(StrView::arrow(&[0, 1], b"\xff", None).is_err());
        assert!(StrView::arrow(&[0; 10], b"", Some((&[0], 0))).is_err());
        let mut far = vec![0u32; CHUNK + 1];
        far[CHUNK - 1] = 1; // descends across a task boundary
        assert!(StrView::arrow(&far, b"ab", None).is_err());
    }
}
