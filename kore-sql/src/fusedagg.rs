//! Fused scan -> filter -> group-by aggregation over a borrowed table.
//!
//! The classic path copies the surviving rows of every needed column into a new block and only then
//! aggregates. Here the predicate is evaluated per window of rows (cache sized), the surviving row numbers form a
//! selection vector, and the aggregates read the source columns through it, so the filtered block is never built.
//! Shared sub-expressions (`l_extendedprice * (1 - l_discount)` feeds two sums) are evaluated once per window.
//!
//! Two execution modes, both producing groups in order of first appearance:
//!  * few groups: every thread aggregates a contiguous row range into private accumulators, merged at the end;
//!  * many groups (GROUP BY orderkey): rows are hash-partitioned by key first and each partition is aggregated by
//!    one thread into its own table, so there is no single-threaded merge of millions of groups.
//!
//! Anything outside the supported shapes returns None and the caller runs the ordinary path.

use crate::ast::*;
use crate::executor::{find_col, is_null_at, FxHasher};
use crate::scalar::f64_lt;
use crate::vecexpr::{inexact, num_window, too_big, tri_window, WinCtx};
use kore_core::{Column, ColumnData, DataBlock};
use rayon::prelude::*;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;

const WIN: usize = 8192;
const PART_BITS: u32 = 6;
const NPART: usize = 1 << PART_BITS;
/// Tables smaller than this keep using the ordinary path.
pub(crate) const MIN_ROWS: usize = 4096;

type Key = (i64, i64, i64, u8);
type KeyMap = HashMap<Key, u32, BuildHasherDefault<FxHasher>>;

/// One group column read as (value, is_null) pairs. `U` holds interned ids (strings, or several columns folded into
/// one), `F` float bits with the same equality as the ordinary GROUP BY (0.0 == -0.0, one NaN).
/// `D` is dictionary codes and whether the dictionary is small enough (< 255 values) for the direct table.
enum KeyPart<'a> {
    I(&'a [Option<i64>]),
    D(&'a [u32], bool),
    O(Vec<Option<i64>>),
    U(Vec<u32>),
    F(&'a [Option<f64>]),
}

impl KeyPart<'_> {
    /// (value, is_null)
    #[inline(always)]
    fn get(&self, r: usize) -> (i64, bool) {
        match self {
            KeyPart::I(v) => match v[r] {
                Some(x) => (x, false),
                None => (0, true),
            },
            KeyPart::D(c, _) => {
                if c[r] == u32::MAX {
                    (0, true)
                } else {
                    (c[r] as i64, false)
                }
            }
            KeyPart::O(v) => match v[r] {
                Some(x) => (x, false),
                None => (0, true),
            },
            KeyPart::U(v) => {
                if v[r] == u32::MAX {
                    (0, true)
                } else {
                    (v[r] as i64, false)
                }
            }
            KeyPart::F(v) => match v[r] {
                Some(x) => (crate::executor::float_key(x) as i64, false),
                None => (0, true),
            },
        }
    }
}

/// Hasher for string interning: eight bytes per step (the integer hasher hashes strings byte by byte).
#[derive(Default, Clone, Copy)]
struct WHasher(u64);

impl std::hash::Hasher for WHasher {
    fn finish(&self) -> u64 {
        let h = self.0;
        (h ^ (h >> 32)).wrapping_mul(0xff51_afd7_ed55_8ccd).rotate_left(26)
    }
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
            self.write_u64(w);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut w = 0u64;
            for (i, &b) in rem.iter().enumerate() {
                w |= (b as u64) << (8 * i);
            }
            self.write_u64(w ^ ((rem.len() as u64) << 58));
        }
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64);
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

/// Dense ids (u32::MAX for `None`) for the values `key(0..n)`: equal keys get equal ids, distinct keys distinct ids.
/// Chunks intern into private maps in parallel, a short serial merge unifies the (few) distinct keys, and the
/// rows are re-labelled in parallel.
fn intern_par<K: Copy + Eq + std::hash::Hash + Send + Sync>(
    n: usize,
    key: impl Fn(usize) -> Option<K> + Sync,
) -> Vec<u32> {
    let nch = if n >= 100_000 { rayon::current_num_threads().max(1) * 2 } else { 1 };
    let span = n.div_ceil(nch).max(1);
    let mut chunks: Vec<(Vec<u32>, Vec<K>)> = (0..nch)
        .into_par_iter()
        .map(|c| {
            let (lo, hi) = ((c * span).min(n), ((c + 1) * span).min(n));
            let mut map: HashMap<K, u32, BuildHasherDefault<WHasher>> = HashMap::default();
            let mut keys: Vec<K> = Vec::new();
            let mut ids: Vec<u32> = Vec::with_capacity(hi - lo);
            for r in lo..hi {
                match key(r) {
                    None => ids.push(u32::MAX),
                    Some(k) => {
                        let next = keys.len() as u32;
                        let id = *map.entry(k).or_insert(next);
                        if id == next {
                            keys.push(k);
                        }
                        ids.push(id);
                    }
                }
            }
            (ids, keys)
        })
        .collect();
    if nch == 1 {
        return chunks.pop().map(|c| c.0).unwrap_or_default();
    }
    let mut global: HashMap<K, u32, BuildHasherDefault<WHasher>> = HashMap::default();
    let remaps: Vec<Vec<u32>> = chunks
        .iter()
        .map(|(_, keys)| {
            keys.iter()
                .map(|k| {
                    let next = global.len() as u32;
                    *global.entry(*k).or_insert(next)
                })
                .collect()
        })
        .collect();
    let mut out = vec![0u32; n];
    out.par_chunks_mut(span).zip(chunks.par_iter()).zip(remaps.par_iter()).for_each(|((o, (ids, _)), remap)| {
        for (d, &i) in o.iter_mut().zip(ids) {
            *d = if i == u32::MAX { u32::MAX } else { remap[i as usize] };
        }
    });
    out
}

/// Intern a text column whose distinct count is small (a category column): per-chunk linear
/// search over at most 64 distinct values beats hashing every row. None when a chunk sees more
/// distinct values than that (the caller falls back to `intern_par`).
fn intern_small_str(v: &[Option<String>], n: usize) -> Option<Vec<u32>> {
    const MAXD: usize = 64;
    let nch = if n >= 100_000 { rayon::current_num_threads().max(1) * 2 } else { 1 };
    let span = n.div_ceil(nch).max(1);
    // packed prefix key: length (capped at 255) in the top byte, first bytes below; equal
    // packed keys with length <= 7 are equal strings, longer ones confirm with a full compare
    fn pack(s: &str) -> u64 {
        let b = s.as_bytes();
        let mut w = (b.len().min(255) as u64) << 56;
        for (i, &x) in b.iter().take(7).enumerate() {
            w |= (x as u64) << (8 * i);
        }
        w
    }
    let chunks: Vec<Option<(Vec<u32>, Vec<&str>)>> = (0..nch)
        .into_par_iter()
        .map(|c| {
            let (lo, hi) = ((c * span).min(n), ((c + 1) * span).min(n));
            let mut keys: Vec<&str> = Vec::new();
            let mut packs: Vec<u64> = Vec::new();
            let mut ids: Vec<u32> = Vec::with_capacity(hi - lo);
            for r in lo..hi {
                match v[r].as_deref() {
                    None => ids.push(u32::MAX),
                    Some(s) => {
                        let p = pack(s);
                        match packs.iter().position(|&k| k == p) {
                            Some(i) if s.len() <= 7 || keys[i] == s => ids.push(i as u32),
                            _ => {
                                // packed-prefix collision on a long string: full linear search
                                match keys.iter().position(|&k| k == s) {
                                    Some(i) => ids.push(i as u32),
                                    None => {
                                        if keys.len() >= MAXD {
                                            return None;
                                        }
                                        ids.push(keys.len() as u32);
                                        keys.push(s);
                                        packs.push(p);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Some((ids, keys))
        })
        .collect();
    let mut chunks: Vec<(Vec<u32>, Vec<&str>)> = chunks.into_iter().collect::<Option<Vec<_>>>()?;
    crate::testing::DENSE_AGG_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if nch == 1 {
        return chunks.pop().map(|c| c.0);
    }
    let mut global: Vec<&str> = Vec::new();
    let remaps: Vec<Vec<u32>> = chunks
        .iter()
        .map(|(_, keys)| {
            keys.iter()
                .map(|k| match global.iter().position(|g| g == k) {
                    Some(i) => i as u32,
                    None => {
                        global.push(k);
                        (global.len() - 1) as u32
                    }
                })
                .collect()
        })
        .collect();
    let mut out = vec![0u32; n];
    out.par_chunks_mut(span).zip(chunks.par_iter()).zip(remaps.par_iter()).for_each(|((o, (ids, _)), remap)| {
        for (d, &i) in o.iter_mut().zip(ids) {
            *d = if i == u32::MAX { u32::MAX } else { remap[i as usize] };
        }
    });
    Some(out)
}

/// Whole column non-decreasing with no NULL (so equal keys are adjacent and every group is one run).
fn sorted_non_null(v: &[Option<i64>]) -> bool {
    const CH: usize = 1 << 16;
    fn ok(s: &[Option<i64>]) -> bool {
        let mut prev = match s.first() {
            Some(Some(x)) => *x,
            Some(None) => return false,
            None => return true,
        };
        for x in &s[1..] {
            match x {
                Some(x) if *x >= prev => prev = *x,
                _ => return false,
            }
        }
        true
    }
    if !ok(&v[..v.len().min(CH)]) {
        return false;
    }
    // each chunk plus the first element of the next one (the boundary)
    (0..v.len().div_ceil(CH)).into_par_iter().all(|c| ok(&v[c * CH..(c * CH + CH + 1).min(v.len())]))
}

/// Several NULL-free integer key columns whose rows are in lexicographic order (equal keys adjacent, every group one
/// run); each column is checked NULL-free first.
fn sorted_multi(parts: &[KeyPart]) -> bool {
    const CH: usize = 1 << 16;
    let cols: Vec<&[Option<i64>]> = match parts
        .iter()
        .map(|p| match p {
            KeyPart::I(v) => Some(*v),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
    {
        Some(c) if c.len() >= 2 && c.len() <= 3 => c,
        _ => return false,
    };
    let n = cols[0].len();
    let ok = |lo: usize, hi: usize| -> bool {
        let mut prev: Option<[i64; 3]> = None;
        for r in lo..hi {
            let mut k = [0i64; 3];
            for (i, c) in cols.iter().enumerate() {
                match c[r] {
                    Some(x) => k[i] = x,
                    None => return false,
                }
            }
            if let Some(p) = prev {
                if k < p {
                    return false;
                }
            }
            prev = Some(k);
        }
        true
    };
    if !ok(0, n.min(CH)) {
        return false;
    }
    (0..n.div_ceil(CH)).into_par_iter().all(|c| ok(c * CH, (c * CH + CH + 1).min(n)))
}

#[inline(always)]
fn key_of(parts: &[KeyPart], r: usize) -> Key {
    let mut key: Key = (0, 0, 0, 0);
    for (i, p) in parts.iter().enumerate() {
        let (v, null) = p.get(r);
        match i {
            0 => key.0 = v,
            1 => key.1 = v,
            _ => key.2 = v,
        }
        if null {
            key.3 |= 1 << i;
        }
    }
    key
}

#[inline(always)]
fn key_hash(k: &Key) -> u64 {
    let mut h = (k.0 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= (k.1 as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F).rotate_left(21);
    h ^= (k.2 as u64).wrapping_mul(0x1656_67B1_9E37_79F9).rotate_left(42);
    h ^= (k.3 as u64) << 56;
    h ^= h >> 31;
    h.wrapping_mul(0xD6E8_FEB8_6659_FD93)
}

// ─── expression plan with shared sub-expressions ───────────────────────────────────────────────

enum PN<'a> {
    ColF(&'a [Option<f64>]),
    ColI(&'a [Option<i64>]),
    Const(f64),
    /// the flag: BIGINT arithmetic (see `vecexpr::int_like`)
    Bin(BinOpKind, usize, usize, bool),
    Opaque(&'a Expr),
    /// LN (true) / EXP (false) of a node, as `vecexpr::num_win` computes them (LN of x <= 0 is NULL)
    Un(bool, usize),
    /// `CASE WHEN c1 THEN n1 .. [ELSE ne] END`: the first TRUE condition's node, else `ne` (or NULL)
    Case(Vec<(&'a Expr, usize)>, Option<usize>),
    /// COALESCE / NVL / IFNULL of nodes: the first non-NULL one
    Coalesce(Vec<usize>),
}

/// A node's values for one window.
enum R<'a> {
    B(&'a [Option<f64>]),
    O(Vec<Option<f64>>),
    C(f64),
}

impl R<'_> {
    #[inline(always)]
    fn at(&self, i: usize) -> Option<f64> {
        match self {
            R::B(v) => v[i],
            R::O(v) => v[i],
            R::C(c) => Some(*c),
        }
    }
}

struct Plan<'a> {
    nodes: Vec<PN<'a>>,
    memo: HashMap<String, usize>,
}

impl<'a> Plan<'a> {
    fn intern(&mut self, e: &'a Expr, block: &'a DataBlock) -> Option<usize> {
        let (key, node) = match e {
            Expr::Int(i) => (format!("k:{}", *i as f64), PN::Const(*i as f64)),
            Expr::Float(f) => (format!("k:{f}"), PN::Const(*f)),
            Expr::Col(_) | Expr::QualCol(..) => {
                let name = match e {
                    Expr::Col(c) => c.clone(),
                    Expr::QualCol(t, c) => format!("{t}.{c}"),
                    _ => unreachable!(),
                };
                let col = find_col(block, &name)?;
                let node = match &col.data {
                    ColumnData::Float64(v) => PN::ColF(v),
                    ColumnData::Int64(v) => PN::ColI(v),
                    _ => return None,
                };
                (format!("c:{}", col.name), node)
            }
            Expr::BinOp {
                op: op @ (BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul | BinOpKind::Div | BinOpKind::Mod),
                left,
                right,
            } => {
                let (a, b) = (self.intern(left, block)?, self.intern(right, block)?);
                let int = !matches!(op, BinOpKind::Div) && crate::vecexpr::int_like(e, block);
                (format!("b:{op:?}:{a}:{b}:{int}"), PN::Bin(op.clone(), a, b, int))
            }
            Expr::FuncCall { name, args }
                if args.len() == 1
                    && !crate::testing::no_vec_math()
                    && !crate::testing::no_fused_case()
                    && (name.eq_ignore_ascii_case("LN") || name.eq_ignore_ascii_case("EXP")) =>
            {
                let ln = name.eq_ignore_ascii_case("LN");
                let a = self.intern(&args[0], block)?;
                (format!("u:{ln}:{a}"), PN::Un(ln, a))
            }
            Expr::FuncCall { name, args }
                if !args.is_empty()
                    && !crate::testing::no_vec_coalesce()
                    && (name.eq_ignore_ascii_case("COALESCE")
                        || name.eq_ignore_ascii_case("NVL")
                        || name.eq_ignore_ascii_case("IFNULL")) =>
            {
                let ks: Vec<usize> = args.iter().map(|a| self.intern(a, block)).collect::<Option<_>>()?;
                (format!("co:{ks:?}"), PN::Coalesce(ks))
            }
            Expr::Case { operand: None, branches, else_val }
                if !crate::testing::no_fused_case() && !branches.is_empty() =>
            {
                let wc = WinCtx::new();
                let mut bs: Vec<(&'a Expr, usize)> = Vec::with_capacity(branches.len());
                for (c, v) in branches {
                    tri_window(c, block, 0, 1.min(block.num_rows), &wc)?;
                    bs.push((c, self.intern(v, block)?));
                }
                let el = match else_val {
                    Some(e) => Some(self.intern(e, block)?),
                    None => None,
                };
                let key = format!(
                    "case:{:?}:{:?}:{:?}",
                    branches.iter().map(|b| &b.0).collect::<Vec<_>>(),
                    bs.iter().map(|b| b.1).collect::<Vec<_>>(),
                    el
                );
                (key, PN::Case(bs, el))
            }
            other => {
                num_window(other, block, 0, 1.min(block.num_rows), &WinCtx::new())?;
                (format!("o:{other:?}"), PN::Opaque(other))
            }
        };
        if let Some(&id) = self.memo.get(&key) {
            return Some(id);
        }
        self.nodes.push(node);
        self.memo.insert(key, self.nodes.len() - 1);
        Some(self.nodes.len() - 1)
    }
}

#[inline(always)]
fn apply(op: &BinOpKind, a: f64, b: f64) -> Option<f64> {
    match op {
        // x / 0 and x % 0 are NULL (Spark semantics), not inf / NaN
        BinOpKind::Div => {
            if b == 0.0 {
                None
            } else {
                Some(a / b)
            }
        }
        BinOpKind::Mod => {
            if b == 0.0 {
                None
            } else {
                Some(a % b)
            }
        }
        BinOpKind::Add => Some(a + b),
        BinOpKind::Sub => Some(a - b),
        _ => Some(a * b),
    }
}

fn bin_loop(
    a: &R,
    b: &R,
    n: usize,
    mut out: Vec<Option<f64>>,
    f: impl Fn(f64, f64) -> Option<f64>,
) -> Vec<Option<f64>> {
    fn sl<'x>(r: &'x R) -> Option<&'x [Option<f64>]> {
        match r {
            R::B(v) => Some(v),
            R::O(v) => Some(v),
            R::C(_) => None,
        }
    }
    match (sl(a), sl(b)) {
        (Some(x), Some(y)) => out.extend(x.iter().zip(y).map(|(p, q)| match (p, q) {
            (Some(p), Some(q)) => f(*p, *q),
            _ => None,
        })),
        (Some(x), None) => {
            let c = if let R::C(c) = b { *c } else { 0.0 };
            out.extend(x.iter().map(|p| p.and_then(|p| f(p, c))))
        }
        (None, Some(y)) => {
            let c = if let R::C(c) = a { *c } else { 0.0 };
            out.extend(y.iter().map(|q| q.and_then(|q| f(c, q))))
        }
        (None, None) => {
            let (R::C(p), R::C(q)) = (a, b) else { unreachable!() };
            out.resize(n, f(*p, *q));
        }
    }
    out
}

/// An empty value buffer for a computed node: from this thread's pool (`KORE_NO_POOLED_NODES` off), else new.
#[inline]
fn node_buf() -> Vec<Option<f64>> {
    if crate::testing::no_pooled_nodes() {
        Vec::new()
    } else {
        pooled()
    }
}

fn bin(op: &BinOpKind, a: &R, b: &R, n: usize) -> Vec<Option<f64>> {
    let out = node_buf();
    match op {
        BinOpKind::Add => bin_loop(a, b, n, out, |x, y| Some(x + y)),
        BinOpKind::Sub => bin_loop(a, b, n, out, |x, y| Some(x - y)),
        BinOpKind::Mul => bin_loop(a, b, n, out, |x, y| Some(x * y)),
        _ => bin_loop(a, b, n, out, |x, y| apply(op, x, y)),
    }
}

/// Value of plan node `k` at row `r` (no Opaque nodes): the same arithmetic as `eval_nodes`, one row at a time.
fn node_at(nodes: &[PN<'_>], k: usize, r: usize, bad: &std::cell::Cell<bool>) -> Option<f64> {
    match &nodes[k] {
        PN::ColF(v) => v[r],
        PN::ColI(v) => v[r].map(|i| i as f64),
        PN::Const(c) => Some(*c),
        PN::Bin(op, a, b, int) => match (node_at(nodes, *a, r, bad), node_at(nodes, *b, r, bad)) {
            (Some(x), Some(y)) => {
                let out = apply(op, x, y);
                if *int {
                    bad.set(bad.get() | too_big(Some(x)) | too_big(Some(y)) | too_big(out));
                }
                out
            }
            _ => None,
        },
        PN::Un(ln, a) => node_at(nodes, *a, r, bad).and_then(|x| {
            if *ln {
                if x <= 0.0 {
                    None
                } else {
                    Some(ln_of(x))
                }
            } else {
                Some(x.exp())
            }
        }),
        PN::Coalesce(ks) => ks.iter().find_map(|&k| node_at(nodes, k, r, bad)),
        PN::Opaque(_) | PN::Case(..) => None,
    }
}

#[inline(always)]
fn ln_of(x: f64) -> f64 {
    if crate::testing::no_fast_ln() {
        x.ln()
    } else {
        fast_ln(x)
    }
}

/// Natural logarithm by the fdlibm / musl algorithm (`e_log.c`) in plain arithmetic: within 1 ulp of the exact value
/// (the platform `ln` is too, so the two may differ in the last bit). Zero, negative, subnormal, infinite and NaN
/// inputs take the platform `ln`.
#[inline]
pub(crate) fn fast_ln(x: f64) -> f64 {
    const LN2_HI: f64 = 6.931_471_803_691_238_164_90e-01;
    const LN2_LO: f64 = 1.908_214_929_270_587_700_02e-10;
    const LG1: f64 = 6.666_666_666_666_735_130e-01;
    const LG2: f64 = 3.999_999_999_940_941_908e-01;
    const LG3: f64 = 2.857_142_874_366_239_149e-01;
    const LG4: f64 = 2.222_219_843_214_978_396e-01;
    const LG5: f64 = 1.818_357_216_161_805_012e-01;
    const LG6: f64 = 1.531_383_769_920_937_332e-01;
    const LG7: f64 = 1.479_819_860_511_658_591e-01;
    let ui = x.to_bits();
    let mut hx = (ui >> 32) as u32;
    if !(0x0010_0000..0x7ff0_0000).contains(&hx) {
        return x.ln();
    }
    if ui == 0x3ff0_0000_0000_0000 {
        return 0.0;
    }
    // x = 2^k * (1 + f) with sqrt(2)/2 < 1 + f < sqrt(2)
    hx += 0x3ff0_0000 - 0x3fe6_a09e;
    let k = (hx >> 20) as i32 - 0x3ff;
    hx = (hx & 0x000f_ffff) + 0x3fe6_a09e;
    let m = f64::from_bits(((hx as u64) << 32) | (ui & 0xffff_ffff));
    let f = m - 1.0;
    let hfsq = 0.5 * f * f;
    let s = f / (2.0 + f);
    let z = s * s;
    let w = z * z;
    let t1 = w * (LG2 + w * (LG4 + w * LG6));
    let t2 = z * (LG1 + w * (LG3 + w * (LG5 + w * LG7)));
    let r = t2 + t1;
    let dk = k as f64;
    s * (hfsq + r) + dk * LN2_LO - hfsq + f + dk * LN2_HI
}

thread_local! {
    /// value buffers of finished windows, reused by the next window on this thread (fewer large allocations)
    static POOL: std::cell::RefCell<Vec<Vec<Option<f64>>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// An empty buffer from this thread's pool (or a new one).
fn pooled() -> Vec<Option<f64>> {
    POOL.with(|p| p.borrow_mut().pop())
        .map(|mut v| {
            v.clear();
            v
        })
        .unwrap_or_default()
}

/// Return the owned value buffers of a window to this thread's pool.
fn give_back(res: Vec<R<'_>>) {
    POOL.with(|p| {
        let mut p = p.borrow_mut();
        for r in res {
            if let R::O(v) = r {
                if p.len() < 64 {
                    p.push(v);
                }
            }
        }
    });
}

fn eval_nodes<'a>(nodes: &[PN<'a>], block: &DataBlock, lo: usize, hi: usize, wc: &WinCtx) -> Option<Vec<R<'a>>> {
    eval_nodes_c(nodes, &[], block, lo, hi, wc).map(|x| x.0)
}

/// Conditions of one window: (WHEN expression, 1 = TRUE per row).
type Conds<'a> = Vec<(&'a Expr, Vec<u8>)>;

/// `eval_nodes`, except that a node with `skip[k]` (a one-branch CASE without ELSE, see `direct_cases`) is not built:
/// only its condition is evaluated into the returned conditions and its slot holds a placeholder.
fn eval_nodes_c<'a>(
    nodes: &[PN<'a>],
    skip: &[bool],
    block: &DataBlock,
    lo: usize,
    hi: usize,
    wc: &WinCtx,
) -> Option<(Vec<R<'a>>, Conds<'a>)> {
    let n = hi - lo;
    let mut res: Vec<R<'a>> = Vec::with_capacity(nodes.len());
    let fast = !crate::testing::no_fused_case_fast();
    // conditions already evaluated for this window (the same WHEN in several CASEs is evaluated once)
    let mut conds: Conds<'a> = Vec::new();
    for (ni, node) in nodes.iter().enumerate() {
        if skip.get(ni).copied().unwrap_or(false) {
            if let PN::Case(bs, None) = node {
                let c = bs[0].0;
                if !conds.iter().any(|(e, _)| std::ptr::eq(*e, c) || *e == c) {
                    conds.push((c, tri_window(c, block, lo, hi, wc)?));
                }
                res.push(R::C(0.0));
                continue;
            }
        }
        if fast {
            if let PN::Case(bs, el) = node {
                let mut out = pooled();
                out.resize(n, None);
                let mut decided: Vec<bool> = if bs.len() > 1 || el.is_some() { vec![false; n] } else { Vec::new() };
                for (bi, (c, k)) in bs.iter().enumerate() {
                    let ci = match conds.iter().position(|(e, _)| std::ptr::eq(*e, *c) || *e == *c) {
                        Some(i) => i,
                        None => {
                            conds.push((c, tri_window(c, block, lo, hi, wc)?));
                            conds.len() - 1
                        }
                    };
                    let cv = &conds[ci].1;
                    let v = &res[*k];
                    if decided.is_empty() {
                        for i in 0..n {
                            if cv[i] == 1 {
                                out[i] = v.at(i);
                            }
                        }
                    } else {
                        for i in 0..n {
                            if !decided[i] && cv[i] == 1 {
                                decided[i] = true;
                                out[i] = v.at(i);
                            }
                        }
                    }
                    let _ = bi;
                }
                if let Some(k) = el {
                    let v = &res[*k];
                    for i in 0..n {
                        if !decided[i] {
                            out[i] = v.at(i);
                        }
                    }
                }
                res.push(R::O(out));
                continue;
            }
        }
        let r = match node {
            PN::ColF(v) => R::B(&v[lo..hi]),
            PN::ColI(v) => {
                let mut o = node_buf();
                o.extend(v[lo..hi].iter().map(|x| x.map(|i| i as f64)));
                R::O(o)
            }
            PN::Const(c) => R::C(*c),
            PN::Bin(op, a, b, int) => {
                let out = bin(op, &res[*a], &res[*b], n);
                if *int && inexact(n, |i| res[*a].at(i), |i| res[*b].at(i), &out) {
                    return None;
                }
                R::O(out)
            }
            PN::Opaque(e) => R::O(num_window(e, block, lo, hi, wc)?),
            PN::Un(ln, a) => {
                let x = &res[*a];
                let mut o = node_buf();
                if *ln && !crate::testing::no_fast_ln() {
                    o.extend((0..n).map(|i| x.at(i).and_then(|x| if x <= 0.0 { None } else { Some(fast_ln(x)) })))
                } else if *ln {
                    o.extend((0..n).map(|i| x.at(i).and_then(|x| if x <= 0.0 { None } else { Some(x.ln()) })))
                } else {
                    o.extend((0..n).map(|i| x.at(i).map(f64::exp)))
                }
                R::O(o)
            }
            PN::Coalesce(ks) => {
                let mut o = node_buf();
                o.extend((0..n).map(|i| ks.iter().find_map(|&k| res[k].at(i))));
                R::O(o)
            }
            PN::Case(bs, el) => {
                let mut out: Vec<Option<f64>> = vec![None; n];
                let mut decided = vec![false; n];
                for (c, k) in bs {
                    let cv = tri_window(c, block, lo, hi, wc)?;
                    let v = &res[*k];
                    for i in 0..n {
                        if !decided[i] && cv[i] == 1 {
                            decided[i] = true;
                            out[i] = v.at(i);
                        }
                    }
                }
                if let Some(k) = el {
                    let v = &res[*k];
                    for i in 0..n {
                        if !decided[i] {
                            out[i] = v.at(i);
                        }
                    }
                }
                R::O(out)
            }
        };
        res.push(r);
    }
    Some((res, conds))
}

/// Nodes that are a one-branch `CASE WHEN c THEN v END` read by aggregates only (no other node uses them): the
/// aggregate reads `v` where `c` is TRUE directly instead of a materialised CASE column (same values).
fn direct_cases(nodes: &[PN<'_>]) -> Vec<bool> {
    if crate::testing::no_cond_accum() || crate::testing::no_fused_case_fast() {
        return Vec::new();
    }
    let mut used = vec![false; nodes.len()];
    for nd in nodes {
        match nd {
            PN::Bin(_, a, b, _) => {
                used[*a] = true;
                used[*b] = true;
            }
            PN::Un(_, a) => used[*a] = true,
            PN::Case(bs, el) => {
                for (_, k) in bs {
                    used[*k] = true;
                }
                if let Some(k) = el {
                    used[*k] = true;
                }
            }
            PN::Coalesce(ks) => {
                for k in ks {
                    used[*k] = true;
                }
            }
            _ => {}
        }
    }
    nodes.iter().enumerate().map(|(k, nd)| !used[k] && matches!(nd, PN::Case(bs, None) if bs.len() == 1)).collect()
}

// ─── aggregate specification ───────────────────────────────────────────────────────────────────

enum Src<'a> {
    /// COUNT(*)
    Star,
    /// COUNT(col)
    NonNull(&'a Column),
    ColF(&'a [Option<f64>]),
    ColI(&'a [Option<i64>]),
    /// index into the plan nodes
    Node(usize),
}

struct Spec<'a> {
    func: &'a AggFunc,
    src: Src<'a>,
}

enum Out<'a> {
    Key(&'a Column, Option<&'a String>),
    Agg { func: &'a AggFunc, name: String, integral: bool },
}

#[inline]
fn init(f: &AggFunc) -> f64 {
    match f {
        AggFunc::Min => f64::NAN,
        AggFunc::Max => f64::NEG_INFINITY,
        _ => 0.0,
    }
}

#[inline(always)]
fn accum(
    func: &AggFunc,
    sel: &[u32],
    gid: &[u32],
    get: impl Fn(usize) -> Option<f64>,
    acc: &mut [f64],
    cnt: &mut [u64],
    long_runs: bool,
) {
    if long_runs && !sel.is_empty() {
        // consecutive rows of one group (clustered keys) add into registers and store once per run: no dependency
        // through memory from one row's update to the next; same additions in the same order
        #[inline(always)]
        fn runs(
            sel: &[u32],
            gid: &[u32],
            get: impl Fn(usize) -> Option<f64>,
            acc: &mut [f64],
            cnt: &mut [u64],
            f: impl Fn(f64, f64) -> f64,
        ) {
            let mut g = gid[0] as usize;
            let (mut a, mut c) = (acc[g], cnt[g]);
            for (j, &i) in sel.iter().enumerate() {
                let gj = gid[j] as usize;
                if gj != g {
                    acc[g] = a;
                    cnt[g] = c;
                    g = gj;
                    a = acc[g];
                    c = cnt[g];
                }
                if let Some(x) = get(i as usize) {
                    c += 1;
                    a = f(a, x);
                }
            }
            acc[g] = a;
            cnt[g] = c;
        }
        match func {
            AggFunc::Min => runs(sel, gid, get, acc, cnt, |a, x| if f64_lt(x, a) { x } else { a }),
            AggFunc::Max => runs(sel, gid, get, acc, cnt, |a, x| if f64_lt(a, x) { x } else { a }),
            _ => runs(sel, gid, get, acc, cnt, |a, x| a + x),
        }
        return;
    }
    match func {
        AggFunc::Min => {
            for (j, &i) in sel.iter().enumerate() {
                if let Some(x) = get(i as usize) {
                    let g = gid[j] as usize;
                    cnt[g] += 1;
                    if f64_lt(x, acc[g]) {
                        acc[g] = x
                    }
                }
            }
        }
        AggFunc::Max => {
            for (j, &i) in sel.iter().enumerate() {
                if let Some(x) = get(i as usize) {
                    let g = gid[j] as usize;
                    cnt[g] += 1;
                    if f64_lt(acc[g], x) {
                        acc[g] = x
                    }
                }
            }
        }
        _ => {
            for (j, &i) in sel.iter().enumerate() {
                if let Some(x) = get(i as usize) {
                    let g = gid[j] as usize;
                    cnt[g] += 1;
                    acc[g] += x;
                }
            }
        }
    }
}

/// Global aggregate (one group): accumulate into registers over the selection, no gid vector.
/// Same additions in the same order as `accum` with every gid 0.
#[inline(always)]
fn accum_global(func: &AggFunc, sel: &[u32], get: impl Fn(usize) -> Option<f64>, acc: &mut [f64], cnt: &mut [u64]) {
    let (mut a, mut c) = (acc[0], cnt[0]);
    match func {
        AggFunc::Min => {
            for &i in sel {
                if let Some(x) = get(i as usize) {
                    c += 1;
                    if f64_lt(x, a) {
                        a = x;
                    }
                }
            }
        }
        AggFunc::Max => {
            for &i in sel {
                if let Some(x) = get(i as usize) {
                    c += 1;
                    if f64_lt(a, x) {
                        a = x;
                    }
                }
            }
        }
        _ => {
            for &i in sel {
                if let Some(x) = get(i as usize) {
                    c += 1;
                    a += x;
                }
            }
        }
    }
    acc[0] = a;
    cnt[0] = c;
}

/// Fast whole-slice column statistics for the global-aggregate path.
///
/// `Option<i64>`/`Option<f64>` columns are 16 bytes per row (tag + value), twice
/// the bytes of the validity-bitmap layout other engines scan, so a global
/// aggregate over several columns is memory-bandwidth bound: the old per-window
/// loop through the selection vector took ~4.4ms for COUNT(*)/SUM(v)/AVG(x)/
/// MIN(v)/MAX(v)/COUNT(vn) over 1M rows where Polars takes ~1.2ms. Scanning the
/// slice directly with several independent accumulators (and, on AVX-512, a
/// deinterleave of tag/value pairs) gets close to the bandwidth floor.
///
/// Exactness: integer sums accumulate exactly (i128 scalar / i64 lanes with a
/// magnitude guard and scalar redo), min/max/count are exact. Float sums use
/// several accumulators, which changes rounding order; that is only enabled for
/// large tables, where aggregation is already split across threads and the
/// addition order is partition-dependent anyway. Float MIN/MAX keep the old
/// loop (NaN / signed-zero semantics), as do small tables.
struct ColStats {
    sum: f64,
    mn: f64,
    mx: f64,
    c: u64,
}

/// True when `Option<i64>`/`Option<f64>` really are laid out as (tag u64, value)
/// with tag 0 = None, 1 = Some, verified on probe values at runtime. The raw
/// AVX-512 scan relies on it; anything else takes the safe scalar path.
fn option_layout_ok() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let probe_i: [Option<i64>; 2] = [Some(0x0102_0304_0506_0708), None];
        let probe_f: [Option<f64>; 2] = [Some(1.5), None];
        let bytes_i = unsafe { std::slice::from_raw_parts(probe_i.as_ptr() as *const u8, 32) };
        let bytes_f = unsafe { std::slice::from_raw_parts(probe_f.as_ptr() as *const u8, 32) };
        std::mem::size_of::<Option<i64>>() == 16
            && std::mem::size_of::<Option<f64>>() == 16
            && bytes_i[0..8] == 1u64.to_ne_bytes()
            && bytes_i[8..16] == 0x0102_0304_0506_0708i64.to_ne_bytes()
            && bytes_i[16..24] == 0u64.to_ne_bytes()
            && bytes_f[0..8] == 1u64.to_ne_bytes()
            && bytes_f[8..16] == 1.5f64.to_bits().to_ne_bytes()
            && bytes_f[16..24] == 0u64.to_ne_bytes()
    })
}

#[cfg(target_arch = "x86_64")]
fn avx512_ok() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        option_layout_ok()
            && std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512dq")
            && std::is_x86_feature_detected!("avx512vl")
    })
}

/// (sum, min, max, count) of an integer column slice, exact. `seed` is added to
/// the sum the same way the old loop seeded its accumulator.
fn fast_int_stats(v: &[Option<i64>], seed: f64) -> ColStats {
    #[cfg(target_arch = "x86_64")]
    if avx512_ok() && v.len() >= 64 {
        // SAFETY: feature-detected above; layout probe-verified; reads stay
        // inside the slice (full 4-row blocks, scalar tail).
        let (sum, mn, mx, c) = unsafe { int_stats_avx512(v) };
        // i64 lane sums can only overflow when values are huge; redo exactly then
        if mn > -(1i64 << 49) && mx < (1i64 << 49) {
            return ColStats { sum: seed + sum as f64, mn: mn as f64, mx: mx as f64, c };
        }
    }
    let (mut s0, mut s1, mut s2, mut s3) = (0i128, 0i128, 0i128, 0i128);
    let (mut mn, mut mx, mut c) = (i64::MAX, i64::MIN, 0u64);
    let mut chunks = v.chunks_exact(4);
    for ch in &mut chunks {
        s0 += ch[0].unwrap_or(0) as i128;
        s1 += ch[1].unwrap_or(0) as i128;
        s2 += ch[2].unwrap_or(0) as i128;
        s3 += ch[3].unwrap_or(0) as i128;
        for o in ch {
            if let Some(x) = o {
                c += 1;
                mn = mn.min(*x);
                mx = mx.max(*x);
            }
        }
    }
    for o in chunks.remainder() {
        if let Some(x) = o {
            c += 1;
            s0 += *x as i128;
            mn = mn.min(*x);
            mx = mx.max(*x);
        }
    }
    if c == 0 {
        return ColStats { sum: seed, mn: f64::NAN, mx: f64::NEG_INFINITY, c };
    }
    // Beyond 2^40 the exact sum converted once can differ from the old sequential
    // f64 accumulation (and the integral-output check bails to the general path
    // for SUM anyway); keep the old semantics there by recomputing its way.
    if mn <= -(1i64 << 40) || mx >= (1i64 << 40) {
        let (mut sum, mut mnf, mut mxf) = (seed, f64::INFINITY, f64::NEG_INFINITY);
        for o in v {
            if let Some(x) = o {
                let x = *x as f64;
                sum += x;
                if x < mnf {
                    mnf = x;
                }
                if x > mxf {
                    mxf = x;
                }
            }
        }
        return ColStats { sum, mn: mnf, mx: mxf, c };
    }
    ColStats { sum: seed + (s0 + s1 + s2 + s3) as f64, mn: mn as f64, mx: mx as f64, c }
}

/// (sum, count) of a float column slice with several accumulators. Only called
/// for large tables (see ColStats note); MIN/MAX are not computed here.
fn fast_float_sum(v: &[Option<f64>], seed: f64) -> (f64, u64) {
    #[cfg(target_arch = "x86_64")]
    if avx512_ok() && v.len() >= 64 {
        // SAFETY: as int_stats_avx512.
        let (sum, c) = unsafe { float_sum_avx512(v) };
        return (seed + sum, c);
    }
    let (mut a0, mut a1, mut a2, mut a3) = (0f64, 0f64, 0f64, 0f64);
    let mut c = 0u64;
    let mut chunks = v.chunks_exact(4);
    for ch in &mut chunks {
        a0 += ch[0].unwrap_or(0.0);
        a1 += ch[1].unwrap_or(0.0);
        a2 += ch[2].unwrap_or(0.0);
        a3 += ch[3].unwrap_or(0.0);
        c += ch.iter().filter(|o| o.is_some()).count() as u64;
    }
    for o in chunks.remainder() {
        if let Some(x) = o {
            c += 1;
            a0 += *x;
        }
    }
    (seed + ((a0 + a1) + (a2 + a3)), c)
}

/// Non-NULL count of an integer/float column slice (tag scan).
fn fast_count<T>(v: &[Option<T>]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if avx512_ok() && v.len() >= 64 && std::mem::size_of::<Option<T>>() == 16 {
        // SAFETY: layout probe covers Option<i64>/Option<f64>; callers only pass
        // those. Reads stay inside the slice.
        return unsafe { count_avx512(v.as_ptr() as *const i64, v.len()) };
    }
    v.iter().filter(|o| o.is_some()).count() as u64
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512dq,avx512vl")]
unsafe fn int_stats_avx512(v: &[Option<i64>]) -> (i64, i64, i64, u64) {
    use std::arch::x86_64::*;
    unsafe {
        let idxv = _mm512_set_epi64(0, 0, 0, 0, 7, 5, 3, 1);
        let idxt = _mm512_set_epi64(0, 0, 0, 0, 6, 4, 2, 0);
        let mut vsum = _mm256_setzero_si256();
        let mut vmin = _mm256_set1_epi64x(i64::MAX);
        let mut vmax = _mm256_set1_epi64x(i64::MIN);
        let mut vcnt = _mm256_setzero_si256();
        let p = v.as_ptr() as *const i64;
        let n = v.len();
        let mut i = 0usize;
        while i + 4 <= n {
            let z = _mm512_loadu_si512(p.add(2 * i) as *const _);
            let vals = _mm512_castsi512_si256(_mm512_permutexvar_epi64(idxv, z));
            let tags = _mm512_castsi512_si256(_mm512_permutexvar_epi64(idxt, z));
            let m = _mm256_sub_epi64(_mm256_setzero_si256(), tags); // 0 or all-ones
            vsum = _mm256_add_epi64(vsum, _mm256_and_si256(vals, m));
            vmin = _mm256_min_epi64(vmin, _mm256_blendv_epi8(_mm256_set1_epi64x(i64::MAX), vals, m));
            vmax = _mm256_max_epi64(vmax, _mm256_blendv_epi8(_mm256_set1_epi64x(i64::MIN), vals, m));
            vcnt = _mm256_add_epi64(vcnt, tags);
            i += 4;
        }
        let mut buf = [0i64; 4];
        _mm256_storeu_si256(buf.as_mut_ptr() as *mut _, vsum);
        let mut sum: i64 = buf.iter().sum();
        _mm256_storeu_si256(buf.as_mut_ptr() as *mut _, vmin);
        let mut mn = *buf.iter().min().unwrap();
        _mm256_storeu_si256(buf.as_mut_ptr() as *mut _, vmax);
        let mut mx = *buf.iter().max().unwrap();
        _mm256_storeu_si256(buf.as_mut_ptr() as *mut _, vcnt);
        let mut c: u64 = buf.iter().sum::<i64>() as u64;
        for o in &v[i..] {
            if let Some(x) = o {
                c += 1;
                sum += *x;
                mn = mn.min(*x);
                mx = mx.max(*x);
            }
        }
        (sum, mn, mx, c)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512dq,avx512vl")]
unsafe fn float_sum_avx512(v: &[Option<f64>]) -> (f64, u64) {
    use std::arch::x86_64::*;
    unsafe {
        let idxv = _mm512_set_epi64(0, 0, 0, 0, 7, 5, 3, 1);
        let idxt = _mm512_set_epi64(0, 0, 0, 0, 6, 4, 2, 0);
        let mut xsum = _mm256_setzero_pd();
        let mut vcnt = _mm256_setzero_si256();
        let p = v.as_ptr() as *const i64;
        let n = v.len();
        let mut i = 0usize;
        while i + 4 <= n {
            let z = _mm512_loadu_si512(p.add(2 * i) as *const _);
            let vals = _mm512_castsi512_si256(_mm512_permutexvar_epi64(idxv, z));
            let tags = _mm512_castsi512_si256(_mm512_permutexvar_epi64(idxt, z));
            let m = _mm256_sub_epi64(_mm256_setzero_si256(), tags);
            xsum = _mm256_add_pd(xsum, _mm256_castsi256_pd(_mm256_and_si256(vals, m)));
            vcnt = _mm256_add_epi64(vcnt, tags);
            i += 4;
        }
        let mut fb = [0f64; 4];
        _mm256_storeu_pd(fb.as_mut_ptr(), xsum);
        let mut sum = (fb[0] + fb[1]) + (fb[2] + fb[3]);
        let mut buf = [0i64; 4];
        _mm256_storeu_si256(buf.as_mut_ptr() as *mut _, vcnt);
        let mut c: u64 = buf.iter().sum::<i64>() as u64;
        for o in &v[i..] {
            if let Some(x) = o {
                c += 1;
                sum += *x;
            }
        }
        (sum, c)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512dq,avx512vl")]
unsafe fn count_avx512(p: *const i64, n: usize) -> u64 {
    use std::arch::x86_64::*;
    unsafe {
        let idxt = _mm512_set_epi64(0, 0, 0, 0, 6, 4, 2, 0);
        let mut vcnt = _mm256_setzero_si256();
        let mut i = 0usize;
        while i + 4 <= n {
            let z = _mm512_loadu_si512(p.add(2 * i) as *const _);
            let tags = _mm512_castsi512_si256(_mm512_permutexvar_epi64(idxt, z));
            vcnt = _mm256_add_epi64(vcnt, tags);
            i += 4;
        }
        let mut buf = [0i64; 4];
        _mm256_storeu_si256(buf.as_mut_ptr() as *mut _, vcnt);
        let mut c: u64 = buf.iter().sum::<i64>() as u64;
        for j in i..n {
            c += *p.add(2 * j) as u64;
        }
        c
    }
}

/// Per-thread partial aggregates.
struct Local {
    keys: Vec<Key>,
    first: Vec<usize>,
    acc: Vec<Vec<f64>>,
    cnt: Vec<Vec<u64>>,
    index: KeyMap,
    /// dictionary-coded keys (at most two): direct table instead of hashing
    direct: Option<Vec<u32>>,
    /// sorted-run mode: key of the first and of the most recent group (`keys` stays empty)
    first_key: i64,
    last_key: i64,
}

impl Local {
    fn new(nspecs: usize, direct: bool) -> Local {
        Local {
            keys: Vec::new(),
            first: Vec::new(),
            acc: vec![Vec::new(); nspecs],
            cnt: vec![Vec::new(); nspecs],
            index: HashMap::default(),
            direct: if direct { Some(vec![u32::MAX; 1 << 16]) } else { None },
            first_key: 0,
            last_key: 0,
        }
    }
    /// A new group in sorted-run mode: no key is stored, the run is identified by its key value.
    #[inline(always)]
    fn new_run(&mut self, key: i64, row: usize, specs: &[Spec]) -> u32 {
        let id = self.first.len() as u32;
        if id == 0 {
            self.first_key = key;
        }
        self.last_key = key;
        self.first.push(row);
        for (si, s) in specs.iter().enumerate() {
            self.acc[si].push(init(s.func));
            self.cnt[si].push(0);
        }
        id
    }
    #[inline(always)]
    fn new_group(&mut self, key: Key, row: usize, specs: &[Spec]) -> u32 {
        let id = self.keys.len() as u32;
        self.keys.push(key);
        self.first.push(row);
        for (si, s) in specs.iter().enumerate() {
            self.acc[si].push(init(s.func));
            self.cnt[si].push(0);
        }
        id
    }
}

/// Everything needed to aggregate: borrowed columns, the compiled plan, the output layout.
struct Job<'a> {
    block: &'a DataBlock,
    pred: Option<&'a Expr>,
    parts: Vec<KeyPart<'a>>,
    specs: Vec<Spec<'a>>,
    nodes: Vec<PN<'a>>,
    /// all key parts are dictionary codes and there are at most two: index = code0 | code1 << 8
    dict_keys: bool,
    /// one integer key whose values span a narrow range: (lo, range), direct-table slot = key - lo
    /// (slot `range` is the NULL group), instead of a hash probe per row
    dense_int: Option<(i64, usize)>,
    /// one integer key column, non-decreasing and NULL-free: groups are runs of equal keys
    sorted: bool,
    /// per plan node: a one-branch CASE the window path aggregates without building it (`direct_cases`)
    direct: Vec<bool>,
}

impl<'a> Job<'a> {
    /// Rows `a` and `b` carry the same group key.
    #[inline(always)]
    fn same_key(&self, a: usize, b: usize) -> bool {
        self.parts.iter().all(|p| p.get(a) == p.get(b))
    }
    /// Selected rows of window lo..hi (offsets relative to lo); None when the predicate is not covered.
    fn select(&self, lo: usize, hi: usize, wc: &WinCtx, sel: &mut Vec<u32>) -> Option<()> {
        sel.clear();
        match self.pred {
            None => sel.extend(0..(hi - lo) as u32),
            Some(p) => {
                let m = tri_window(p, self.block, lo, hi, wc)?;
                sel.extend(m.iter().enumerate().filter_map(|(i, &x)| if x == 1 { Some(i as u32) } else { None }));
            }
        }
        Some(())
    }

    /// Fold window lo..hi into `l`.
    fn window(
        &self,
        lo: usize,
        hi: usize,
        wc: &WinCtx,
        l: &mut Local,
        sel: &mut Vec<u32>,
        gid: &mut Vec<u32>,
    ) -> Option<()> {
        self.select(lo, hi, wc, sel)?;
        if sel.is_empty() {
            return Some(());
        }
        let bad = std::cell::Cell::new(false);
        gid.clear();
        let global = self.parts.is_empty() && !crate::testing::no_dense_agg();
        if self.parts.is_empty() {
            if l.keys.is_empty() {
                l.new_group((0, 0, 0, 0), lo + sel[0] as usize, &self.specs);
            }
            if !global {
                gid.resize(sel.len(), 0);
            }
        } else if self.sorted && self.parts.len() > 1 {
            // several key columns: a run is identified by its first row (first_key / last_key hold row numbers)
            for &i in sel.iter() {
                let r = lo + i as usize;
                if l.first.is_empty() || !self.same_key(l.last_key as usize, r) {
                    l.new_run(r as i64, r, &self.specs);
                }
                gid.push((l.first.len() - 1) as u32);
            }
        } else if self.sorted {
            let KeyPart::I(kv) = &self.parts[0] else { return None };
            for &i in sel.iter() {
                let r = lo + i as usize;
                let k = kv[r]?;
                if l.first.is_empty() || k != l.last_key {
                    l.new_run(k, r, &self.specs);
                }
                gid.push((l.first.len() - 1) as u32);
            }
        } else if let Some((dlo, range)) = self.dense_int {
            let KeyPart::I(kv) = &self.parts[0] else { return None };
            for &i in sel.iter() {
                let r = lo + i as usize;
                let slot = match kv[r] {
                    Some(k) => (k - dlo) as usize,
                    None => range,
                };
                let mut g = l.direct.as_ref().unwrap()[slot];
                if g == u32::MAX {
                    g = l.new_group(key_of(&self.parts, r), r, &self.specs);
                    l.direct.as_mut().unwrap()[slot] = g;
                }
                gid.push(g);
            }
        } else if self.dict_keys {
            // Hoist the match on the number of key columns out of the row loop.
            for &i in sel.iter() {
                let r = lo + i as usize;
                let (c0, n0) = self.parts[0].get(r);
                let (c1, n1) = if self.parts.len() > 1 { self.parts[1].get(r) } else { (0, false) };
                let slot = (if n0 { 255 } else { c0 as usize }) | ((if n1 { 255 } else { c1 as usize }) << 8);
                let mut g = l.direct.as_ref().unwrap()[slot];
                if g == u32::MAX {
                    let key = key_of(&self.parts, r);
                    g = l.new_group(key, r, &self.specs);
                    l.direct.as_mut().unwrap()[slot] = g;
                }
                gid.push(g);
            }
        } else if !crate::testing::no_fused_run_cache() {
            // rows clustered by key (runs of one key): the previous row's group is reused without a hash probe
            let mut last: Option<(Key, u32)> = None;
            for &i in sel.iter() {
                let r = lo + i as usize;
                let key = key_of(&self.parts, r);
                if let Some((k, g)) = last {
                    if k == key {
                        gid.push(g);
                        continue;
                    }
                }
                let next = l.keys.len() as u32;
                let g = match l.index.get(&key) {
                    Some(&g) => g,
                    None => {
                        l.new_group(key, r, &self.specs);
                        l.index.insert(key, next);
                        next
                    }
                };
                last = Some((key, g));
                gid.push(g);
            }
        } else {
            for &i in sel.iter() {
                let r = lo + i as usize;
                let key = key_of(&self.parts, r);
                let next = l.keys.len() as u32;
                let g = match l.index.get(&key) {
                    Some(&g) => g,
                    None => {
                        l.new_group(key, r, &self.specs);
                        l.index.insert(key, next);
                        next
                    }
                };
                gid.push(g);
            }
        }
        // few rows pass the filter: evaluate the input expressions for those rows only, not for the whole window
        let sparse = !crate::testing::no_fused_sparse()
            && sel.len() * 4 < hi - lo
            && !self.nodes.iter().any(|nd| matches!(nd, PN::Opaque(_) | PN::Case(..)));
        let (res, conds) = if self.nodes.is_empty() || sparse {
            (Vec::new(), Vec::new())
        } else {
            eval_nodes_c(&self.nodes, &self.direct, self.block, lo, hi, wc)?
        };
        let res = ResGuard(Some(res));
        let res: &Vec<R<'_>> = res.0.as_ref().unwrap();
        // run-wise accumulation only pays when groups come in runs (clustered keys): with a change of group on most
        // rows its run checks cost more than they save
        let long_runs = !crate::testing::no_run_accum()
            && gid.len() >= 64
            && gid.windows(2).filter(|w| w[0] != w[1]).count() * 8 < gid.len();
        // global aggregate over plain columns: one pass per distinct column computes
        // sum/min/max/count together (SUM(v), MIN(v), MAX(v) share a single scan).
        // Per-spec addition order is unchanged.
        if global
            && self.specs.len() <= 8
            && self.specs.iter().all(|s| matches!(s.src, Src::Star | Src::NonNull(_) | Src::ColF(_) | Src::ColI(_)))
        {
            enum G<'x> {
                F(&'x [Option<f64>]),
                I(&'x [Option<i64>]),
                N(&'x Column),
            }
            let mut cols: Vec<G> = Vec::new();
            let mut spec_col: Vec<Option<usize>> = Vec::with_capacity(self.specs.len());
            for s in &self.specs {
                let found = match &s.src {
                    Src::Star => None,
                    Src::ColF(v) => {
                        Some(match cols.iter().position(|g| matches!(g, G::F(w) if std::ptr::eq(*w, &v[lo..hi]))) {
                            Some(i) => i,
                            None => {
                                cols.push(G::F(&v[lo..hi]));
                                cols.len() - 1
                            }
                        })
                    }
                    Src::ColI(v) => {
                        Some(match cols.iter().position(|g| matches!(g, G::I(w) if std::ptr::eq(*w, &v[lo..hi]))) {
                            Some(i) => i,
                            None => {
                                cols.push(G::I(&v[lo..hi]));
                                cols.len() - 1
                            }
                        })
                    }
                    Src::NonNull(c) => {
                        Some(match cols.iter().position(|g| matches!(g, G::N(w) if std::ptr::eq(*w, *c))) {
                            Some(i) => i,
                            None => {
                                cols.push(G::N(c));
                                cols.len() - 1
                            }
                        })
                    }
                    Src::Node(_) => unreachable!(),
                };
                spec_col.push(found);
            }
            // per column: (sum, min, max, non-NULL count) over this window's selection; the sum
            // is seeded with the running accumulator so additions happen in the same order
            let mut stats: Vec<(f64, f64, f64, u64)> = Vec::with_capacity(cols.len());
            // whole window selected: scan slices directly (fast_*_stats) instead of
            // chasing the selection vector row by row
            let full = sel.len() == hi - lo;
            for (ci, g) in cols.iter().enumerate() {
                let seed = self
                    .specs
                    .iter()
                    .enumerate()
                    .find(|(si, s)| spec_col[*si] == Some(ci) && matches!(s.func, AggFunc::Sum | AggFunc::Avg))
                    .map(|(si, _)| l.acc[si][0])
                    .unwrap_or(0.0);
                let (mut sum, mut mn, mut mx, mut c) = (seed, f64::NAN, f64::NEG_INFINITY, 0u64);
                match g {
                    G::F(v)
                        if full
                            && self.block.num_rows >= 100_000
                            && !self.specs.iter().enumerate().any(|(si, s)| {
                                spec_col[si] == Some(ci) && matches!(s.func, AggFunc::Min | AggFunc::Max)
                            }) =>
                    {
                        let (s2, c2) = fast_float_sum(v, seed);
                        sum = s2;
                        c = c2;
                    }
                    G::F(v) => {
                        for &i in sel.iter() {
                            if let Some(x) = v[i as usize] {
                                c += 1;
                                sum += x;
                                if f64_lt(x, mn) {
                                    mn = x;
                                }
                                if f64_lt(mx, x) {
                                    mx = x;
                                }
                            }
                        }
                    }
                    G::I(v) if full => {
                        let st = fast_int_stats(v, seed);
                        sum = st.sum;
                        mn = st.mn;
                        mx = st.mx;
                        c = st.c;
                    }
                    G::I(v) => {
                        for &i in sel.iter() {
                            if let Some(x) = v[i as usize] {
                                let x = x as f64;
                                c += 1;
                                sum += x;
                                if f64_lt(x, mn) {
                                    mn = x;
                                }
                                if f64_lt(mx, x) {
                                    mx = x;
                                }
                            }
                        }
                    }
                    G::N(col) if full => {
                        c = match &col.data {
                            ColumnData::Int64(v) => fast_count(&v[lo..hi]),
                            ColumnData::Float64(v) => fast_count(&v[lo..hi]),
                            _ => sel.iter().filter(|&&i| !is_null_at(col, lo + i as usize)).count() as u64,
                        };
                    }
                    G::N(col) => c = sel.iter().filter(|&&i| !is_null_at(col, lo + i as usize)).count() as u64,
                }
                stats.push((sum, mn, mx, c));
            }
            for (si, s) in self.specs.iter().enumerate() {
                match spec_col[si] {
                    None => l.cnt[si][0] += sel.len() as u64,
                    Some(ci) => {
                        let (sum, mn, mx, c) = stats[ci];
                        l.cnt[si][0] += c;
                        match s.func {
                            AggFunc::Min => {
                                if f64_lt(mn, l.acc[si][0]) {
                                    l.acc[si][0] = mn;
                                }
                            }
                            AggFunc::Max => {
                                if f64_lt(l.acc[si][0], mx) {
                                    l.acc[si][0] = mx;
                                }
                            }
                            AggFunc::Count => {}
                            _ => l.acc[si][0] = sum,
                        }
                    }
                }
            }
            return Some(());
        }
        for (si, s) in self.specs.iter().enumerate() {
            let (acc, cnt) = (&mut l.acc[si], &mut l.cnt[si]);
            if global {
                match &s.src {
                    Src::Star => cnt[0] += sel.len() as u64,
                    Src::NonNull(c) => {
                        cnt[0] += sel.iter().filter(|&&i| !is_null_at(c, lo + i as usize)).count() as u64
                    }
                    Src::ColF(v) => {
                        let v = &v[lo..hi];
                        accum_global(s.func, sel, |i| v[i], acc, cnt)
                    }
                    Src::ColI(v) => {
                        let v = &v[lo..hi];
                        accum_global(s.func, sel, |i| v[i].map(|x| x as f64), acc, cnt)
                    }
                    Src::Node(k) if sparse => {
                        let k = *k;
                        accum_global(s.func, sel, |i| node_at(&self.nodes, k, lo + i, &bad), acc, cnt)
                    }
                    Src::Node(k) if self.direct.get(*k).copied().unwrap_or(false) => {
                        let PN::Case(bs, _) = &self.nodes[*k] else { return None };
                        let (c, vk) = bs[0];
                        let cv = &conds.iter().find(|(e, _)| std::ptr::eq(*e, c) || *e == c)?.1;
                        match &res[vk] {
                            R::B(v) => accum_global(s.func, sel, |i| if cv[i] == 1 { v[i] } else { None }, acc, cnt),
                            R::O(v) => accum_global(s.func, sel, |i| if cv[i] == 1 { v[i] } else { None }, acc, cnt),
                            R::C(x) => {
                                let x = *x;
                                accum_global(s.func, sel, |i| if cv[i] == 1 { Some(x) } else { None }, acc, cnt)
                            }
                        }
                    }
                    Src::Node(k) => match &res[*k] {
                        R::B(v) => accum_global(s.func, sel, |i| v[i], acc, cnt),
                        R::O(v) => accum_global(s.func, sel, |i| v[i], acc, cnt),
                        R::C(c) => {
                            let c = *c;
                            accum_global(s.func, sel, |_| Some(c), acc, cnt)
                        }
                    },
                }
                continue;
            }
            match &s.src {
                Src::Star if long_runs && !gid.is_empty() => {
                    let mut g = gid[0] as usize;
                    let mut c = cnt[g];
                    for &gj in gid.iter() {
                        let gj = gj as usize;
                        if gj != g {
                            cnt[g] = c;
                            g = gj;
                            c = cnt[g];
                        }
                        c += 1;
                    }
                    cnt[g] = c;
                }
                Src::Star => {
                    for &g in gid.iter() {
                        cnt[g as usize] += 1;
                    }
                }
                Src::NonNull(c) => {
                    for (j, &i) in sel.iter().enumerate() {
                        if !is_null_at(c, lo + i as usize) {
                            cnt[gid[j] as usize] += 1;
                        }
                    }
                }
                Src::ColF(v) => {
                    let v = &v[lo..hi];
                    accum(s.func, sel, gid, |i| v[i], acc, cnt, long_runs)
                }
                Src::ColI(v) => {
                    let v = &v[lo..hi];
                    accum(s.func, sel, gid, |i| v[i].map(|x| x as f64), acc, cnt, long_runs)
                }
                Src::Node(k) if sparse => {
                    let k = *k;
                    accum(s.func, sel, gid, |i| node_at(&self.nodes, k, lo + i, &bad), acc, cnt, long_runs)
                }
                Src::Node(k) if self.direct.get(*k).copied().unwrap_or(false) => {
                    let PN::Case(bs, _) = &self.nodes[*k] else { return None };
                    let (c, vk) = bs[0];
                    let cv = &conds.iter().find(|(e, _)| std::ptr::eq(*e, c) || *e == c)?.1;
                    match &res[vk] {
                        R::B(v) => {
                            accum(s.func, sel, gid, |i| if cv[i] == 1 { v[i] } else { None }, acc, cnt, long_runs)
                        }
                        R::O(v) => {
                            accum(s.func, sel, gid, |i| if cv[i] == 1 { v[i] } else { None }, acc, cnt, long_runs)
                        }
                        R::C(x) => {
                            let x = *x;
                            accum(s.func, sel, gid, |i| if cv[i] == 1 { Some(x) } else { None }, acc, cnt, long_runs)
                        }
                    }
                }
                Src::Node(k) => match &res[*k] {
                    R::B(v) => accum(s.func, sel, gid, |i| v[i], acc, cnt, long_runs),
                    R::O(v) => accum(s.func, sel, gid, |i| v[i], acc, cnt, long_runs),
                    R::C(c) => {
                        let c = *c;
                        accum(s.func, sel, gid, |_| Some(c), acc, cnt, long_runs)
                    }
                },
            }
        }
        if bad.get() {
            return None;
        }
        Some(())
    }
}

/// Gives a window's value buffers back to the pool when the window is done.
struct ResGuard<'a>(Option<Vec<R<'a>>>);
impl Drop for ResGuard<'_> {
    fn drop(&mut self) {
        if let Some(r) = self.0.take() {
            if !crate::testing::no_fused_case_fast() {
                give_back(r);
            }
        }
    }
}

/// Final per-group state, groups ordered by first appearance.
struct Groups {
    first: Vec<usize>,
    acc: Vec<Vec<f64>>,
    cnt: Vec<Vec<u64>>,
    split: Option<Split>,
}

/// Partitioned result left in place (`KORE_NO_LAZY_GROUPS` off): per partition, per aggregate, the accumulators of the
/// partition's groups, and per output group (first-appearance order) its first row and `partition << 32 | index`.
/// The output columns are built straight from it instead of first copying every accumulator into group order.
struct Split {
    parts: Vec<SplitPart>,
    nspecs: usize,
    at: Vec<(u32, u64)>,
}

/// One partition's accumulators: row mode `st` (pairs side by side per group), else `acc` / `cnt` per aggregate.
struct SplitPart {
    acc: Vec<Vec<f64>>,
    cnt: Vec<Vec<u64>>,
    st: Vec<(f64, u64)>,
}

impl SplitPart {
    #[inline(always)]
    fn get(&self, si: usize, i: usize, nspecs: usize) -> (f64, u64) {
        if self.st.is_empty() {
            (self.acc[si][i], self.cnt[si][i])
        } else {
            self.st[i * nspecs + si]
        }
    }
}

impl Groups {
    fn plain(first: Vec<usize>, acc: Vec<Vec<f64>>, cnt: Vec<Vec<u64>>) -> Groups {
        Groups { first, acc, cnt, split: None }
    }
    /// (accumulator, count) of aggregate `si` for output group `g`
    #[inline(always)]
    fn val(&self, si: usize, g: usize) -> (f64, u64) {
        match &self.split {
            None => (self.acc[si][g], self.cnt[si][g]),
            Some(sp) => {
                let v = sp.at[g].1;
                sp.parts[(v >> 32) as usize].get(si, (v & 0xFFFF_FFFF) as usize, sp.nspecs)
            }
        }
    }
    /// Copy a split result into the flat per-aggregate arrays (for code that edits them).
    fn materialize(&mut self) {
        let Some(sp) = self.split.take() else { return };
        let nspecs = sp.nspecs;
        let at = |v: u64, si: usize| sp.parts[(v >> 32) as usize].get(si, (v & 0xFFFF_FFFF) as usize, nspecs);
        self.acc = (0..nspecs).map(|si| sp.at.par_iter().map(|&(_, v)| at(v, si).0).collect()).collect();
        self.cnt = (0..nspecs).map(|si| sp.at.par_iter().map(|&(_, v)| at(v, si).1).collect()).collect();
        drop_later(sp);
    }
}

/// Fold group `lg` of `l` into group `gi` of `g`.
fn fold_group(job: &Job, g: &mut Groups, gi: usize, l: &Local, lg: usize) {
    for (si, s) in job.specs.iter().enumerate() {
        let (a, c) = (l.acc[si][lg], l.cnt[si][lg]);
        g.cnt[si][gi] += c;
        match s.func {
            AggFunc::Min => {
                if f64_lt(a, g.acc[si][gi]) {
                    g.acc[si][gi] = a
                }
            }
            AggFunc::Max => {
                if f64_lt(g.acc[si][gi], a) {
                    g.acc[si][gi] = a
                }
            }
            AggFunc::Count => {}
            _ => g.acc[si][gi] += a,
        }
    }
}

/// Sorted-run mode: the chunks are consecutive row ranges, so the result is their concatenation, except that a
/// run can continue across a chunk boundary.
fn merge_sorted(job: &Job, locals: Vec<Local>) -> Groups {
    let nspecs = job.specs.len();
    let total: usize = locals.iter().map(|l| l.first.len()).sum();
    let mut g = Groups::plain(
        Vec::with_capacity(total),
        vec![Vec::with_capacity(total); nspecs],
        vec![Vec::with_capacity(total); nspecs],
    );
    let mut prev_last: Option<i64> = None;
    for l in &locals {
        if l.first.is_empty() {
            continue;
        }
        let mut start = 0;
        let cont = match prev_last {
            Some(p) if job.parts.len() > 1 => job.same_key(p as usize, l.first_key as usize),
            Some(p) => p == l.first_key,
            None => false,
        };
        if cont {
            let gi = g.first.len() - 1;
            fold_group(job, &mut g, gi, l, 0);
            start = 1;
        }
        g.first.extend_from_slice(&l.first[start..]);
        for si in 0..nspecs {
            g.acc[si].extend_from_slice(&l.acc[si][start..]);
            g.cnt[si].extend_from_slice(&l.cnt[si][start..]);
        }
        prev_last = Some(l.last_key);
    }
    g
}

fn merge_locals(job: &Job, locals: Vec<Local>) -> Groups {
    let nspecs = job.specs.len();
    let mut global: KeyMap = HashMap::default();
    let mut g = Groups::plain(Vec::new(), vec![Vec::new(); nspecs], vec![Vec::new(); nspecs]);
    for l in &locals {
        for (lg, key) in l.keys.iter().enumerate() {
            let next = g.first.len() as u32;
            let gi = *global.entry(*key).or_insert_with(|| {
                g.first.push(l.first[lg]);
                for (si, s) in job.specs.iter().enumerate() {
                    g.acc[si].push(init(s.func));
                    g.cnt[si].push(0);
                }
                next
            }) as usize;
            fold_group(job, &mut g, gi, l, lg);
        }
    }
    g
}

/// Few groups: contiguous row ranges per thread, private accumulators, one small merge.
fn run_local(job: &Job) -> Option<Groups> {
    let n = job.block.num_rows;
    let nparts = if n >= 100_000 { rayon::current_num_threads().max(1) * 2 } else { 1 };
    let span = n.div_ceil(nparts).max(1);
    let locals: Vec<Option<Local>> = (0..nparts)
        .into_par_iter()
        .map(|pi| {
            let (lo, hi) = ((pi * span).min(n), ((pi + 1) * span).min(n));
            let mut l = Local::new(job.specs.len(), job.dict_keys || job.dense_int.is_some());
            let wc = WinCtx::new();
            let (mut sel, mut gid) = (Vec::with_capacity(WIN), Vec::with_capacity(WIN));
            let mut w = lo;
            while w < hi {
                let we = (w + WIN).min(hi);
                job.window(w, we, &wc, &mut l, &mut sel, &mut gid)?;
                w = we;
            }
            Some(l)
        })
        .collect();
    let locals: Vec<Local> = locals.into_iter().collect::<Option<Vec<_>>>()?;
    Some(if job.sorted { merge_sorted(job, locals) } else { merge_locals(job, locals) })
}

/// Selected rows of one window grouped by key partition, plus the values of the computed aggregate inputs.
/// `key1` / `keym`: the group key of every row in `rows` order (single integer key / several parts), so the partition
/// pass reads keys sequentially instead of at random rows of the key columns (empty with `KORE_NO_PART_KEYS`).
struct WinOut {
    lo: usize,
    rows: Vec<u32>,
    off: [u32; NPART + 1],
    vals: Vec<Vec<Option<f64>>>,
    key1: Vec<Option<i64>>,
    keym: Vec<Key>,
}

impl WinOut {
    #[inline]
    fn list(&self, p: usize) -> &[u32] {
        &self.rows[self.off[p] as usize..self.off[p + 1] as usize]
    }
}

/// Many groups: partition rows by key hash, then one thread per partition builds that partition's groups.
fn run_partitioned(job: &Job) -> Option<Groups> {
    let __t = std::time::Instant::now();
    let n = job.block.num_rows;
    let nspecs = job.specs.len();
    let nwin = n.div_ceil(WIN);
    // which node feeds each Node spec, and where its window values go in WinOut::vals
    // a single integer key with a moderate value range and no NULLs: groups are addressed directly by key value
    let single_int: Option<&[Option<i64>]> = match job.parts.as_slice() {
        [KeyPart::I(v)] => Some(v),
        [KeyPart::O(v)] => Some(v.as_slice()),
        _ => None,
    };
    let dense: Option<(i64, usize)> = single_int.and_then(|kv| {
        let (mn, mx, nulls) = kv
            .par_chunks(1 << 16)
            .map(|c| {
                let (mut mn, mut mx, mut nl) = (i64::MAX, i64::MIN, 0usize);
                for x in c {
                    match x {
                        Some(k) => {
                            mn = mn.min(*k);
                            mx = mx.max(*k);
                        }
                        None => nl += 1,
                    }
                }
                (mn, mx, nl)
            })
            .reduce(|| (i64::MAX, i64::MIN, 0), |a, b| (a.0.min(b.0), a.1.max(b.1), a.2 + b.2));
        if nulls > 0 || mn > mx {
            return None;
        }
        let range = (mx as i128 - mn as i128 + 1) as u128;
        if range <= (1u128 << 25) && range <= 8 * n as u128 {
            Some((mn, range as usize))
        } else {
            None
        }
    });
    let node_specs: Vec<usize> = job
        .specs
        .iter()
        .enumerate()
        .filter_map(|(i, s)| if matches!(s.src, Src::Node(_)) { Some(i) } else { None })
        .collect();
    let part_keys = !crate::testing::no_part_keys();
    let outs: Vec<Option<WinOut>> = (0..nwin)
        .into_par_iter()
        .map_init(
            || (WinCtx::new(), Vec::with_capacity(WIN)),
            |(wc, sel), wi| {
                let (lo, hi) = (wi * WIN, ((wi + 1) * WIN).min(n));
                job.select(lo, hi, wc, sel)?;
                // counting sort of the selected rows by key partition: one allocation per window
                let mut pid: Vec<u8> = Vec::with_capacity(sel.len());
                let mut off = [0u32; NPART + 1];
                for &i in sel.iter() {
                    let r = lo + i as usize;
                    let p = match (dense, single_int) {
                        (Some((base, range)), Some(kv)) => {
                            ((kv[r].unwrap_or(base).wrapping_sub(base) as u64 * NPART as u64) / range as u64) as usize
                        }
                        _ => (key_hash(&key_of(&job.parts, r)) >> (64 - PART_BITS)) as usize,
                    };
                    pid.push(p as u8);
                    off[p + 1] += 1;
                }
                for p in 0..NPART {
                    off[p + 1] += off[p];
                }
                let mut pos = off;
                let mut rows: Vec<u32> = vec![0; sel.len()];
                for (j, &i) in sel.iter().enumerate() {
                    let p = pid[j] as usize;
                    rows[pos[p] as usize] = (lo + i as usize) as u32;
                    pos[p] += 1;
                }
                // values of the computed aggregate inputs, one per selected row in `rows` order (not per window row)
                let bad = std::cell::Cell::new(false);
                let sparse = !crate::testing::no_fused_sparse()
                    && sel.len() * 4 < hi - lo
                    && !job.nodes.iter().any(|nd| matches!(nd, PN::Opaque(_) | PN::Case(..)));
                let vals = if node_specs.is_empty() || sel.is_empty() {
                    vec![Vec::new(); node_specs.len()]
                } else if sparse {
                    // few rows pass the filter: evaluate the expression for those rows only
                    node_specs
                        .iter()
                        .map(|&si| {
                            let Src::Node(k) = job.specs[si].src else { unreachable!() };
                            rows.iter().map(|&r| node_at(&job.nodes, k, r as usize, &bad)).collect()
                        })
                        .collect()
                } else {
                    let res = eval_nodes(&job.nodes, job.block, lo, hi, wc)?;
                    let vals = node_specs
                        .iter()
                        .map(|&si| {
                            let Src::Node(k) = job.specs[si].src else { unreachable!() };
                            rows.iter().map(|&r| res[k].at(r as usize - lo)).collect()
                        })
                        .collect();
                    if !crate::testing::no_pooled_nodes() && !crate::testing::no_fused_case_fast() {
                        give_back(res);
                    }
                    vals
                };
                if bad.get() {
                    return None;
                }
                let (mut key1, mut keym) = (Vec::new(), Vec::new());
                if part_keys {
                    match single_int {
                        Some(kv) => key1.extend(rows.iter().map(|&r| kv[r as usize])),
                        None => keym.extend(rows.iter().map(|&r| key_of(&job.parts, r as usize))),
                    }
                }
                Some(WinOut { lo, rows, off, vals, key1, keym })
            },
        )
        .collect();
    let outs: Vec<WinOut> = outs.into_iter().collect::<Option<Vec<_>>>()?;
    pr(&__t, "partitioned: windows split");

    struct PartAgg {
        first: Vec<usize>,
        acc: Vec<Vec<f64>>,
        cnt: Vec<Vec<u64>>,
        st: Vec<(f64, u64)>,
    }
    // row mode (`KORE_NO_ROW_ACC` off): one (accumulator, count) pair per aggregate, a group's pairs side by side in
    // `st` (one or two cache lines per group instead of two per aggregate); otherwise one array per aggregate
    let row = !crate::testing::no_row_acc();
    let tmpl: Vec<(f64, u64)> = job.specs.iter().map(|s| (init(s.func), 0)).collect();
    // fold row `r` (window output `wo`) into group `g`
    let update = |pa: &mut PartAgg, g: usize, r: usize, pos: usize, wo: &WinOut| {
        let mut nk = 0usize;
        if row {
            let st = &mut pa.st[g * nspecs..(g + 1) * nspecs];
            for (si, s) in job.specs.iter().enumerate() {
                let x: Option<f64> = match &s.src {
                    Src::Star => {
                        st[si].1 += 1;
                        continue;
                    }
                    Src::NonNull(c) => {
                        if !is_null_at(c, r) {
                            st[si].1 += 1;
                        }
                        continue;
                    }
                    Src::ColF(v) => v[r],
                    Src::ColI(v) => v[r].map(|x| x as f64),
                    Src::Node(_) => {
                        let x = wo.vals[nk][pos];
                        nk += 1;
                        x
                    }
                };
                if let Some(x) = x {
                    let e = &mut st[si];
                    e.1 += 1;
                    match s.func {
                        AggFunc::Min => {
                            if f64_lt(x, e.0) {
                                e.0 = x
                            }
                        }
                        AggFunc::Max => {
                            if f64_lt(e.0, x) {
                                e.0 = x
                            }
                        }
                        _ => e.0 += x,
                    }
                }
            }
            return;
        }
        for (si, s) in job.specs.iter().enumerate() {
            let x: Option<f64> = match &s.src {
                Src::Star => {
                    pa.cnt[si][g] += 1;
                    continue;
                }
                Src::NonNull(c) => {
                    if !is_null_at(c, r) {
                        pa.cnt[si][g] += 1;
                    }
                    continue;
                }
                Src::ColF(v) => v[r],
                Src::ColI(v) => v[r].map(|x| x as f64),
                Src::Node(_) => {
                    let x = wo.vals[nk][pos];
                    nk += 1;
                    x
                }
            };
            if let Some(x) = x {
                pa.cnt[si][g] += 1;
                let a = &mut pa.acc[si][g];
                match s.func {
                    AggFunc::Min => {
                        if f64_lt(x, *a) {
                            *a = x
                        }
                    }
                    AggFunc::Max => {
                        if f64_lt(*a, x) {
                            *a = x
                        }
                    }
                    _ => *a += x,
                }
            }
        }
    };
    let parts: Vec<PartAgg> = (0..NPART)
        .into_par_iter()
        .map(|p| {
            let rows: usize = outs.iter().map(|wo| wo.list(p).len()).sum();
            if let (Some((base, range)), Some(kv)) = (dense, single_int) {
                // direct addressing: slot = key - base - first key of this partition
                let i0 = (p * range).div_ceil(NPART);
                let size = ((p + 1) * range).div_ceil(NPART) - i0;
                let off = base.wrapping_add(i0 as i64);
                let mut pa = if row {
                    PartAgg { first: vec![usize::MAX; size], acc: Vec::new(), cnt: Vec::new(), st: tmpl.repeat(size) }
                } else {
                    PartAgg {
                        first: vec![usize::MAX; size],
                        acc: job.specs.iter().map(|s| vec![init(s.func); size]).collect(),
                        cnt: vec![vec![0u64; size]; nspecs],
                        st: Vec::new(),
                    }
                };
                for wo in &outs {
                    let base = wo.off[p] as usize;
                    for (jj, &r32) in wo.list(p).iter().enumerate() {
                        let r = r32 as usize;
                        let k = if part_keys { wo.key1[base + jj] } else { kv[r] };
                        let g = k.unwrap().wrapping_sub(off) as usize;
                        if pa.first[g] == usize::MAX {
                            pa.first[g] = r;
                        }
                        update(&mut pa, g, r, base + jj, wo);
                    }
                }
                // compact to the groups that occurred
                let live: Vec<usize> = (0..size).filter(|&g| pa.first[g] != usize::MAX).collect();
                if row {
                    let mut st = Vec::with_capacity(live.len() * nspecs);
                    for &g in &live {
                        st.extend_from_slice(&pa.st[g * nspecs..(g + 1) * nspecs]);
                    }
                    return PartAgg {
                        first: live.iter().map(|&g| pa.first[g]).collect(),
                        acc: Vec::new(),
                        cnt: Vec::new(),
                        st,
                    };
                }
                return PartAgg {
                    first: live.iter().map(|&g| pa.first[g]).collect(),
                    acc: pa.acc.iter().map(|a| live.iter().map(|&g| a[g]).collect()).collect(),
                    cnt: pa.cnt.iter().map(|c| live.iter().map(|&g| c[g]).collect()).collect(),
                    st: Vec::new(),
                };
            }
            let cap = rows / 4 + 16;
            let mut pa = if row {
                PartAgg {
                    first: Vec::with_capacity(cap),
                    acc: Vec::new(),
                    cnt: Vec::new(),
                    st: Vec::with_capacity(cap * nspecs),
                }
            } else {
                PartAgg {
                    first: Vec::with_capacity(cap),
                    acc: vec![Vec::with_capacity(cap); nspecs],
                    cnt: vec![Vec::with_capacity(cap); nspecs],
                    st: Vec::new(),
                }
            };
            let mut index: KeyMap = HashMap::default();
            let mut index1: HashMap<i64, u32, BuildHasherDefault<FxHasher>> = HashMap::default();
            if single_int.is_some() {
                index1.reserve(cap);
            } else {
                index.reserve(cap);
            }
            let mut null_gid = u32::MAX;
            for wo in &outs {
                let base = wo.off[p] as usize;
                for (jj, &r32) in wo.list(p).iter().enumerate() {
                    let r = r32 as usize;
                    let next = pa.first.len() as u32;
                    let g = match single_int {
                        Some(kv) => match if part_keys { wo.key1[base + jj] } else { kv[r] } {
                            Some(k) => *index1.entry(k).or_insert(next),
                            None => {
                                if null_gid == u32::MAX {
                                    null_gid = next;
                                }
                                null_gid
                            }
                        },
                        None => *index
                            .entry(if part_keys { wo.keym[base + jj] } else { key_of(&job.parts, r) })
                            .or_insert(next),
                    };
                    if g == next {
                        pa.first.push(r);
                        if row {
                            pa.st.extend_from_slice(&tmpl);
                        } else {
                            for (si, s) in job.specs.iter().enumerate() {
                                pa.acc[si].push(init(s.func));
                                pa.cnt[si].push(0);
                            }
                        }
                    }
                    update(&mut pa, g as usize, r, base + jj, wo);
                }
            }
            pa
        })
        .collect();

    pr(&__t, "partitioned: partitions aggregated");
    // restore first-appearance order: scatter every group to the row where it first appeared, then sweep the rows
    let ng: usize = parts.iter().map(|pa| pa.first.len()).sum();
    let entries: Vec<(u32, u64)> = if !crate::testing::no_part_sort_order() && ng * 4 < n {
        // far fewer groups than rows: sort the groups by first row (first rows are distinct) instead of sweeping
        // a slot per input row
        let mut e: Vec<(u32, u64)> = parts
            .par_iter()
            .enumerate()
            .flat_map_iter(|(pi, pa)| {
                pa.first.iter().enumerate().map(move |(gi, &f)| (f as u32, ((pi as u64) << 32) | gi as u64))
            })
            .collect();
        e.par_sort_unstable_by_key(|x| x.0);
        e
    } else if !crate::testing::no_par_group_order()
        && parts.par_iter().all(|pa| pa.first.windows(2).all(|w| w[0] < w[1]))
    {
        // every partition lists its groups in first-row order: merge the partitions per row range, ranges in parallel
        const NCH: usize = 512;
        let span = n.div_ceil(NCH).max(1);
        let chunks: Vec<Vec<(u32, u64)>> = (0..n.div_ceil(span))
            .into_par_iter()
            .map(|c| {
                let (lo, hi) = (c * span, ((c + 1) * span).min(n));
                let mut e: Vec<(u32, u64)> = Vec::new();
                for (pi, pa) in parts.iter().enumerate() {
                    let a = pa.first.partition_point(|&f| f < lo);
                    let b = pa.first.partition_point(|&f| f < hi);
                    e.extend((a..b).map(|gi| (pa.first[gi] as u32, ((pi as u64) << 32) | gi as u64)));
                }
                e.sort_unstable_by_key(|x| x.0);
                e
            })
            .collect();
        let mut e: Vec<(u32, u64)> = Vec::with_capacity(ng);
        for c in chunks {
            e.extend_from_slice(&c);
        }
        e
    } else {
        let mut slot: Vec<u64> = vec![u64::MAX; n];
        for (pi, pa) in parts.iter().enumerate() {
            for (gi, &f) in pa.first.iter().enumerate() {
                slot[f] = ((pi as u64) << 32) | gi as u64;
            }
        }
        let chunks: Vec<Vec<(u32, u64)>> = slot
            .par_chunks(1 << 16)
            .enumerate()
            .map(|(ci, c)| {
                c.iter()
                    .enumerate()
                    .filter(|(_, &v)| v != u64::MAX)
                    .map(|(i, &v)| (((ci << 16) + i) as u32, v))
                    .collect()
            })
            .collect();
        drop(slot);
        chunks.concat()
    };
    let first: Vec<usize> = entries.par_iter().map(|e| e.0 as usize).collect();
    if !crate::testing::no_lazy_groups() {
        let mut sparts = Vec::with_capacity(parts.len());
        for pa in parts {
            drop_later(pa.first);
            sparts.push(SplitPart { acc: pa.acc, cnt: pa.cnt, st: pa.st });
        }
        drop_later(outs);
        return Some(Groups {
            first,
            acc: Vec::new(),
            cnt: Vec::new(),
            split: Some(Split { parts: sparts, nspecs, at: entries }),
        });
    }
    let pv = |v: u64, si: usize| -> (f64, u64) {
        let (pa, i) = (&parts[(v >> 32) as usize], (v & 0xFFFF_FFFF) as usize);
        if row {
            pa.st[i * nspecs + si]
        } else {
            (pa.acc[si][i], pa.cnt[si][i])
        }
    };
    let acc: Vec<Vec<f64>> = (0..nspecs).map(|si| entries.par_iter().map(|&(_, v)| pv(v, si).0).collect()).collect();
    let cnt: Vec<Vec<u64>> = (0..nspecs).map(|si| entries.par_iter().map(|&(_, v)| pv(v, si).1).collect()).collect();
    drop_later((parts, outs, entries));
    Some(Groups::plain(first, acc, cnt))
}

/// Drops `x` on a background thread (`KORE_NO_BG_DROP` off): freeing hundreds of MB of intermediate buffers returns
/// their pages to the OS, which costs tens of ms that the query result does not need to wait for. Values are dropped in
/// the order they were handed over; with the switch on (or if the thread cannot start) they are dropped here.
pub(crate) fn drop_later<T: Send + 'static>(x: T) {
    use std::sync::{mpsc, Mutex, OnceLock};
    type Job = Box<dyn FnOnce() + Send>;
    static TX: OnceLock<Option<Mutex<mpsc::Sender<Job>>>> = OnceLock::new();
    if crate::testing::no_bg_drop() {
        drop(x);
        return;
    }
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("kore-bg-drop".into())
            .spawn(move || {
                while let Ok(f) = rx.recv() {
                    f();
                }
            })
            .ok()
            .map(|_| Mutex::new(tx))
    });
    let job: Job = Box::new(move || drop(x));
    match tx {
        Some(m) => match m.lock() {
            Ok(g) => {
                if let Err(e) = g.send(job) {
                    (e.0)();
                }
            }
            Err(_) => job(),
        },
        None => job(),
    }
}

/// `data.take_rows(idx)`, spread over the threads for many rows.
fn gather(data: &ColumnData, idx: &[usize]) -> ColumnData {
    if idx.len() < 100_000 || crate::testing::no_wide_agg() {
        return data.take_rows(idx);
    }
    match data {
        ColumnData::Int64(v) => ColumnData::Int64(idx.par_iter().map(|&i| v[i]).collect()),
        ColumnData::Float64(v) => ColumnData::Float64(idx.par_iter().map(|&i| v[i]).collect()),
        ColumnData::Str(v) => ColumnData::Str(idx.par_iter().map(|&i| v[i].clone()).collect()),
        ColumnData::StrDict { codes, dict } => {
            ColumnData::StrDict { codes: idx.par_iter().map(|&i| codes[i]).collect(), dict: dict.clone() }
        }
        _ => data.take_rows(idx),
    }
}

/// One run of the aggregation over `job` (groups in order of first appearance).
fn aggregate(job: &Job) -> Option<Groups> {
    let hc = !job.sorted && job.dense_int.is_none() && !job.dict_keys && looks_high_cardinality(job);
    if hc {
        run_partitioned(job)
    } else {
        run_local(job)
    }
}

/// Key parts of the group columns. With `skip_str` the text columns are left out and returned separately (they are
/// verified instead of hashed). More than three parts are folded, three at a time, into one interned id.
fn make_parts<'a>(
    cols: &[&'a Column],
    n: usize,
    wide: bool,
    skip_str: bool,
) -> Option<(Vec<KeyPart<'a>>, Vec<&'a [Option<String>]>)> {
    let mut parts: Vec<KeyPart<'a>> = Vec::new();
    let mut strs: Vec<&'a [Option<String>]> = Vec::new();
    for col in cols {
        parts.push(match &col.data {
            ColumnData::Int64(v) => KeyPart::I(v),
            ColumnData::StrDict { codes, dict } => KeyPart::D(codes, dict.len() < 255),
            ColumnData::Float64(v) if wide => KeyPart::F(v),
            ColumnData::Str(v) if skip_str => {
                strs.push(v);
                continue;
            }
            ColumnData::Str(v) if wide => KeyPart::U(
                if crate::testing::no_dense_agg() { None } else { intern_small_str(v, n) }
                    .unwrap_or_else(|| intern_par(n, |r| v[r].as_deref())),
            ),
            ColumnData::Str(v) => {
                let mut ids: HashMap<&str, i64, BuildHasherDefault<FxHasher>> = HashMap::default();
                KeyPart::O(
                    v.iter()
                        .map(|s| {
                            s.as_deref().map(|t| {
                                let next = ids.len() as i64;
                                *ids.entry(t).or_insert(next)
                            })
                        })
                        .collect(),
                )
            }
            _ => return None,
        });
    }
    while parts.len() > 3 {
        let head: Vec<KeyPart> = parts.drain(..3).collect();
        let ids = intern_par(n, |r| Some(key_of(&head, r)));
        parts.push(KeyPart::U(ids));
    }
    Some((parts, strs))
}

/// Two or three key parts (integers, dictionary codes or interned ids) packed into one integer per row, injectively:
/// part i contributes `value - min_i + 1` (0 for NULL) in its own bit field, the first part in the highest bits.
/// None when a part is of another kind or the fields need more than 62 bits.
fn pack_parts(parts: &[KeyPart], n: usize) -> Option<Vec<Option<i64>>> {
    if !(2..=3).contains(&parts.len())
        || !parts.iter().all(|p| matches!(p, KeyPart::I(_) | KeyPart::D(..) | KeyPart::U(_)))
    {
        return None;
    }
    let mut fields: Vec<(i64, u32)> = Vec::with_capacity(parts.len()); // (min, shift)
    let mut bits_total = 0u32;
    let mut mins = Vec::new();
    let mut widths = Vec::new();
    for p in parts {
        let (mn, mx) = (0..n)
            .into_par_iter()
            .with_min_len(1 << 15)
            .fold(
                || (i64::MAX, i64::MIN),
                |(mn, mx), r| {
                    let (v, null) = p.get(r);
                    if null {
                        (mn, mx)
                    } else {
                        (mn.min(v), mx.max(v))
                    }
                },
            )
            .reduce(|| (i64::MAX, i64::MIN), |a, b| (a.0.min(b.0), a.1.max(b.1)));
        let mn = if mn > mx { 0 } else { mn };
        let range = if mx < mn { 0u128 } else { (mx as i128 - mn as i128) as u128 } + 2; // + NULL slot
        let w = 128 - (range - 1).leading_zeros();
        bits_total += w;
        if bits_total > 62 {
            return None;
        }
        mins.push(mn);
        widths.push(w);
    }
    let mut shift = bits_total;
    for (i, &w) in widths.iter().enumerate() {
        shift -= w;
        fields.push((mins[i], shift));
    }
    let mut out: Vec<Option<i64>> = Vec::with_capacity(n);
    out.par_extend((0..n).into_par_iter().with_min_len(1 << 14).map(|r| {
        let mut k = 0u64;
        for (p, &(mn, sh)) in parts.iter().zip(&fields) {
            let (v, null) = p.get(r);
            let f = if null { 0 } else { (v.wrapping_sub(mn) as u64).wrapping_add(1) };
            k |= f << sh;
        }
        Some(k as i64)
    }));
    Some(out)
}

/// Every row carries the same text values as the first row of its group (groups identified by the numeric key).
fn verify_fd(parts: &[KeyPart], first: &[usize], strs: &[&[Option<String>]], n: usize) -> bool {
    const CH: usize = 1 << 14;
    let mut index: KeyMap = HashMap::with_capacity_and_hasher(first.len(), Default::default());
    for (g, &f) in first.iter().enumerate() {
        index.insert(key_of(parts, f), g as u32);
    }
    (0..n.div_ceil(CH)).into_par_iter().all(|c| {
        for r in c * CH..((c + 1) * CH).min(n) {
            let Some(&g) = index.get(&key_of(parts, r)) else { return false };
            let rep = first[g as usize];
            if rep != r && strs.iter().any(|s| s[r] != s[rep]) {
                return false;
            }
        }
        true
    })
}

/// True when a sample of the input has so many distinct keys that per-thread tables plus a merge would be slow.
fn looks_high_cardinality(job: &Job) -> bool {
    let n = job.block.num_rows;
    if job.parts.is_empty() || job.dict_keys || n < 200_000 {
        return false;
    }
    let wc = WinCtx::new();
    let mut sel = Vec::new();
    let mut seen: std::collections::HashSet<Key, BuildHasherDefault<FxHasher>> = Default::default();
    let mut rows = 0usize;
    for lo in [0, (n / 2) / WIN * WIN] {
        let hi = (lo + WIN).min(n);
        if job.select(lo, hi, &wc, &mut sel).is_none() {
            return false;
        }
        rows += sel.len();
        for &i in &sel {
            seen.insert(key_of(&job.parts, lo + i as usize));
        }
    }
    seen.len() > 3000 && seen.len() * 6 > rows
}

pub(crate) struct Request<'a> {
    pub block: &'a DataBlock,
    /// predicate over the block's own column names
    pub pred: Option<&'a Expr>,
    pub group_cols: &'a [String],
    pub projections: &'a [Projection],
    /// prefix for key columns whose name has none (the table alias the ordinary path would have added)
    pub key_prefix: Option<&'a str>,
    /// `output alias <op> constant`: groups whose aggregate certainly fails it are dropped before the output is built
    /// (the caller still applies the same filter to the result, so this only saves work)
    pub having: Option<(String, BinOpKind, f64)>,
}

thread_local! {
    /// (inner statement, hidden aggregate alias, comparison, constant) of the outer `WHERE alias <op> constant` that
    /// is about to run over the derived table made by `inner`.
    static HAVING_HINT: std::cell::RefCell<Option<(SelectStmt, String, BinOpKind, f64)>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct HintGuard(Option<(SelectStmt, String, BinOpKind, f64)>);
impl Drop for HintGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        HAVING_HINT.with(|h| *h.borrow_mut() = prev);
    }
}

/// Announce that the statement `inner` is read only through `WHERE alias <op> k` until the guard is dropped.
pub(crate) fn set_having_hint(inner: &SelectStmt, alias: String, op: BinOpKind, k: f64) -> HintGuard {
    let prev = HAVING_HINT.with(|h| h.borrow_mut().replace((inner.clone(), alias, op, k)));
    HintGuard(prev)
}

pub(crate) fn having_hint_for(stmt: &SelectStmt) -> Option<(String, BinOpKind, f64)> {
    if crate::testing::no_having_push() {
        return None;
    }
    HAVING_HINT.with(|h| h.borrow().as_ref().filter(|(s, ..)| s == stmt).map(|(_, a, o, k)| (a.clone(), o.clone(), *k)))
}

fn pr(t: &std::time::Instant, what: &str) {
    if crate::executor::prof_on() {
        eprintln!("[prof] {:>8.1} ms    fusedagg {what}", t.elapsed().as_secs_f64() * 1000.0);
    }
}

pub(crate) fn run(req: Request) -> Option<DataBlock> {
    let __t = std::time::Instant::now();
    let block = req.block;
    let n = block.num_rows;
    let wide = !crate::testing::no_wide_agg();
    if n == 0 || n >= u32::MAX as usize || (req.group_cols.len() > 3 && !wide) {
        return None;
    }

    // key columns, read in place (strings are interned to ids once)
    let mut key_cols: Vec<&Column> = Vec::new();
    for g in req.group_cols {
        key_cols.push(find_col(block, g)?);
    }
    // Text keys next to numeric ones usually follow from them (GROUP BY c_custkey, c_name, c_address, ...): group by
    // the numeric columns alone and check afterwards that every row of a group carries the same text; only when
    // that fails are the strings interned (the expensive part) and the aggregation repeated.
    let is_str = |c: &Column| matches!(c.data, ColumnData::Str(_));
    let fd = wide
        && req.pred.is_none()
        && n >= 20_000
        && !crate::testing::no_fd_agg()
        && key_cols.iter().any(|c| is_str(c))
        && key_cols.iter().any(|c| !is_str(c));
    let (mut parts, fd_strs) = make_parts(&key_cols, n, wide, fd)?;
    pr(&__t, &format!("keys interned ({} parts, fd={fd})", parts.len()));
    // direct-table group ids: dictionary codes, or interned ids when there are few of them
    let dict_keys = !parts.is_empty()
        && parts.len() <= 2
        && parts.iter().all(|p| match p {
            KeyPart::D(_, true) => true,
            KeyPart::U(ids) if !crate::testing::no_dense_agg() => {
                ids.par_iter().copied().filter(|&i| i != u32::MAX).max().map_or(true, |m| m < 255)
            }
            _ => false,
        });
    if dict_keys && parts.iter().any(|p| matches!(p, KeyPart::U(_))) {
        crate::testing::DENSE_AGG_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    // one narrow-range integer key: direct table by key value instead of hashing
    let dense_int = if !crate::testing::no_dense_agg() && n >= MIN_ROWS {
        match parts.as_slice() {
            [KeyPart::I(v)] => {
                let (mn, mx) = v
                    .par_chunks(1 << 16)
                    .map(|c| c.iter().flatten().fold((i64::MAX, i64::MIN), |(mn, mx), &x| (mn.min(x), mx.max(x))))
                    .reduce(|| (i64::MAX, i64::MIN), |a, b| (a.0.min(b.0), a.1.max(b.1)));
                if mn <= mx && (mx as i128 - mn as i128) < 65_535 {
                    crate::testing::DENSE_AGG_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Some((mn, (mx - mn) as usize + 1))
                } else {
                    None
                }
            }
            _ => None,
        }
    } else {
        None
    };
    let sorted = wide
        && !crate::testing::no_sorted_agg()
        && n >= 50_000
        && (matches!(parts.as_slice(), [KeyPart::I(v)] if sorted_non_null(v))
            || (!crate::testing::no_sorted_multi() && req.pred.is_none() && sorted_multi(&parts)));
    // two or three key columns whose value ranges fit in 62 bits: one packed integer key (one 8-byte hash probe)
    if wide && !fd && !sorted && !dict_keys && n >= MIN_ROWS && !crate::testing::no_packed_keys() {
        if let Some(p) = pack_parts(&parts, n) {
            parts = vec![KeyPart::O(p)];
            crate::testing::PACKED_KEY_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            pr(&__t, "keys packed");
        }
    }

    let mut plan = Plan { nodes: Vec::new(), memo: HashMap::new() };
    let mut outs: Vec<Out> = Vec::new();
    let mut specs: Vec<Spec> = Vec::new();
    for p in req.projections {
        let Projection::Expr { expr, alias } = p else { return None };
        match expr {
            Expr::Col(_) | Expr::QualCol(..) => {
                let c = match expr {
                    Expr::Col(c) => c.clone(),
                    Expr::QualCol(t, c) => format!("{t}.{c}"),
                    _ => unreachable!(),
                };
                let col = find_col(block, &c)?;
                if !key_cols.iter().any(|k| std::ptr::eq(*k, col)) {
                    return None;
                }
                outs.push(Out::Key(col, alias.as_ref()));
            }
            Expr::Agg { func, expr: inner } => {
                if !matches!(func, AggFunc::Sum | AggFunc::Avg | AggFunc::Count | AggFunc::Min | AggFunc::Max) {
                    return None;
                }
                let star = matches!(inner.as_ref(), Expr::Star) || matches!(inner.as_ref(), Expr::Col(c) if c == "*");
                let col_name = match inner.as_ref() {
                    Expr::Col(c) => c.clone(),
                    Expr::QualCol(t, c) => format!("{t}.{c}"),
                    _ => String::new(),
                };
                let name = alias.clone().unwrap_or_else(|| format!("{:?}({})", func, col_name));
                let mut integral = false;
                let src = if star {
                    if !matches!(func, AggFunc::Count) {
                        return None;
                    }
                    Src::Star
                } else if matches!(func, AggFunc::Count) {
                    match inner.as_ref() {
                        Expr::Col(_) | Expr::QualCol(..) => Src::NonNull(find_col(block, &col_name)?),
                        other => Src::Node(plan.intern(other, block)?),
                    }
                } else {
                    let plain = matches!(inner.as_ref(), Expr::Col(_) | Expr::QualCol(..));
                    match (plain, plain.then(|| find_col(block, &col_name)).flatten().map(|c| &c.data)) {
                        (true, Some(ColumnData::Float64(v))) => Src::ColF(v),
                        (true, Some(ColumnData::Int64(v))) => {
                            // SUM/MIN/MAX of an integer column are integers (checked for exactness below)
                            integral = matches!(func, AggFunc::Sum | AggFunc::Min | AggFunc::Max);
                            Src::ColI(v)
                        }
                        (true, _) => return None,
                        _ => Src::Node(plan.intern(inner, block)?),
                    }
                };
                outs.push(Out::Agg { func, name, integral });
                specs.push(Spec { func, src });
            }
            _ => return None,
        }
    }
    if specs.is_empty() {
        return None;
    }
    if req.group_cols.is_empty() && outs.iter().any(|o| matches!(o, Out::Key(..))) {
        return None;
    }

    if wide && (req.group_cols.len() > 3 || key_cols.iter().any(|c| matches!(c.data, ColumnData::Float64(_)))) {
        crate::testing::WIDE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let direct = direct_cases(&plan.nodes);
    let mut job = Job { block, pred: req.pred, parts, specs, nodes: plan.nodes, dict_keys, dense_int, sorted, direct };
    let mut groups = aggregate(&job)?;
    pr(&__t, &format!("groups aggregated sorted={sorted}"));
    if fd {
        if groups.first.len() <= 1_000_000 && verify_fd(&job.parts, &groups.first, &fd_strs, n) {
            crate::testing::FD_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            pr(&__t, "text keys follow from the numeric ones");
        } else {
            pr(&__t, "text keys differ within a group: full keys");
            let (parts, _) = make_parts(&key_cols, n, wide, false)?;
            job.dict_keys =
                !parts.is_empty() && parts.len() <= 2 && parts.iter().all(|p| matches!(p, KeyPart::D(_, true)));
            job.dense_int = None;
            job.sorted = wide
                && !crate::testing::no_sorted_agg()
                && n >= 50_000
                && matches!(parts.as_slice(), [KeyPart::I(v)] if sorted_non_null(v));
            job.parts = parts;
            groups = aggregate(&job)?;
        }
    }
    if job.sorted {
        crate::testing::SORTED_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some((alias, op, k)) = &req.having {
        groups.materialize();
        let aggs: Vec<(&AggFunc, &String)> = outs
            .iter()
            .filter_map(|o| match o {
                Out::Agg { func, name, .. } => Some((*func, name)),
                _ => None,
            })
            .collect();
        if let Some(si) = aggs.iter().position(|(_, n)| *n == alias) {
            let func = aggs[si].0;
            let (acc, cnt) = (&groups.acc[si], &groups.cnt[si]);
            // drop only on a definite failure: NULL and NaN stay for the caller's own filter to decide
            let keep = |g: usize| -> bool {
                let v = match func {
                    AggFunc::Count => cnt[g] as f64,
                    _ if cnt[g] == 0 => return true,
                    AggFunc::Avg => acc[g] / cnt[g] as f64,
                    _ => acc[g],
                };
                if v.is_nan() || k.is_nan() {
                    return true;
                }
                match op {
                    BinOpKind::Gt => v > *k,
                    BinOpKind::Ge => v >= *k,
                    BinOpKind::Lt => v < *k,
                    BinOpKind::Le => v <= *k,
                    _ => true,
                }
            };
            let ng0 = groups.first.len();
            let mask: Vec<bool> = if ng0 >= 100_000 {
                (0..ng0).into_par_iter().map(keep).collect()
            } else {
                (0..ng0).map(keep).collect()
            };
            let kept = mask.iter().filter(|&&m| m).count();
            if kept < ng0 {
                let pick =
                    |v: &Vec<usize>| -> Vec<usize> { v.iter().zip(&mask).filter(|p| *p.1).map(|p| *p.0).collect() };
                groups.first = pick(&groups.first);
                for a in groups.acc.iter_mut() {
                    *a = a.iter().zip(&mask).filter(|p| *p.1).map(|p| *p.0).collect();
                }
                for c in groups.cnt.iter_mut() {
                    *c = c.iter().zip(&mask).filter(|p| *p.1).map(|p| *p.0).collect();
                }
                crate::testing::HAVING_PUSH_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                pr(&__t, &format!("having threshold kept {kept} of {ng0} groups"));
            }
        }
    }
    let ng = groups.first.len();
    if ng == 0 {
        return None;
    }

    // key columns are gathered from the first rows of the groups, one column per task (text clones are the cost)
    let mut key_data: std::collections::VecDeque<ColumnData> = outs
        .par_iter()
        .filter_map(|o| match o {
            Out::Key(col, _) => Some(gather(&col.data, &groups.first)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .into();
    pr(&__t, "key columns gathered");
    let mut columns: Vec<Column> = Vec::with_capacity(outs.len());
    let mut si = 0usize;
    for o in &outs {
        match o {
            Out::Key(col, alias) => {
                let name = match alias {
                    Some(a) => (*a).clone(),
                    None => match req.key_prefix {
                        Some(pfx) if !col.name.contains('.') => format!("{pfx}.{}", col.name),
                        _ => col.name.clone(),
                    },
                };
                columns.push(Column { name, data: key_data.pop_front()? });
            }
            Out::Agg { func, name, integral } => {
                let gr = &groups;
                let sj = si;
                si += 1;
                if matches!(func, AggFunc::Count) && gr.split.is_some() {
                    // straight to integers (no float column in between)
                    let cnt1 = |g: usize| Some(gr.val(sj, g).1 as i64);
                    let data: Vec<Option<i64>> = if ng >= 100_000 {
                        (0..ng).into_par_iter().map(cnt1).collect()
                    } else {
                        (0..ng).map(cnt1).collect()
                    };
                    columns.push(Column { name: name.clone(), data: ColumnData::Int64(data) });
                    continue;
                }
                let one = |g: usize| -> Option<f64> {
                    let (acc, cnt) = gr.val(sj, g);
                    match func {
                        AggFunc::Count => Some(cnt as f64),
                        _ if cnt == 0 => None,
                        AggFunc::Avg => Some(acc / cnt as f64),
                        _ => Some(acc),
                    }
                };
                let data: Vec<Option<f64>> =
                    if ng >= 100_000 { (0..ng).into_par_iter().map(one).collect() } else { (0..ng).map(one).collect() };
                if matches!(func, AggFunc::Count) {
                    columns.push(Column {
                        name: name.clone(),
                        data: ColumnData::Int64(data.into_iter().map(|v| v.map(|x| x as i64)).collect()),
                    });
                } else if *integral {
                    // f64 holds integers exactly up to 2^53; beyond that the exact i64 path decides
                    if data.iter().flatten().any(|x| x.abs() > 4.5e15) {
                        return None;
                    }
                    columns.push(Column {
                        name: name.clone(),
                        data: ColumnData::Int64(data.into_iter().map(|v| v.map(|x| x as i64)).collect()),
                    });
                } else {
                    columns.push(Column { name: name.clone(), data: ColumnData::Float64(data) });
                }
            }
        }
    }
    if ng >= 100_000 {
        drop_later(groups);
    }
    Some(DataBlock { columns, num_rows: ng })
}

/// `e` with every `alias.col` turned into `col`, for evaluation against the unprefixed source table.
/// None for node kinds the fused evaluator does not handle.
fn unq(e: &Expr, alias: &str) -> Option<Expr> {
    let u = |x: &Expr| unq(x, alias).map(Box::new);
    Some(match e {
        Expr::QualCol(t, c) if t == alias => Expr::Col(c.clone()),
        Expr::QualCol(..) => return None,
        Expr::Col(_) | Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::Star => {
            e.clone()
        }
        Expr::BinOp { op, left, right } => Expr::BinOp { op: op.clone(), left: u(left)?, right: u(right)? },
        Expr::Not(x) => Expr::Not(u(x)?),
        // function calls (DATE literals, LN, COALESCE, ..): the fused planner still accepts only what its vectorised
        // evaluators cover, and gives up otherwise
        Expr::FuncCall { name, args } if !crate::testing::no_fused_func() => {
            Expr::FuncCall { name: name.clone(), args: args.iter().map(|a| unq(a, alias)).collect::<Option<Vec<_>>>()? }
        }
        Expr::IsNull(x) => Expr::IsNull(u(x)?),
        Expr::IsNotNull(x) => Expr::IsNotNull(u(x)?),
        Expr::Case { operand, branches, else_val } => Expr::Case {
            operand: match operand {
                Some(o) => Some(u(o)?),
                None => None,
            },
            branches: branches.iter().map(|(c, v)| Some((u(c)?, u(v)?))).collect::<Option<Vec<_>>>()?,
            else_val: match else_val {
                Some(x) => Some(u(x)?),
                None => None,
            },
        },
        Expr::In { expr, values, negated } => Expr::In {
            expr: u(expr)?,
            values: values.iter().map(|v| unq(v, alias)).collect::<Option<Vec<_>>>()?,
            negated: *negated,
        },
        Expr::Between { expr, low, high, negated } => {
            Expr::Between { expr: u(expr)?, low: u(low)?, high: u(high)?, negated: *negated }
        }
        Expr::Like { expr, pattern, negated } => Expr::Like { expr: u(expr)?, pattern: u(pattern)?, negated: *negated },
        Expr::Agg { func, expr } => Expr::Agg { func: func.clone(), expr: u(expr)? },
        _ => return None,
    })
}

/// Single-table SELECT <keys, aggregates> FROM t [WHERE ...] [GROUP BY keys], run without materialising the
/// filtered table. `conjuncts` are the WHERE conjuncts (the caller has not consumed them yet).
/// On a sample (two windows of `WIN` rows: the first one and one in the middle) at least half of the rows pass
/// `pred` and the kept rows fall into many groups (as `looks_high_cardinality` judges it). With few groups the
/// ordinary route (filter index, then the aggregate) stays: there the copy of the kept rows is not the cost.
fn dense_filter(pred: &Expr, src: &DataBlock, group_cols: &[String]) -> bool {
    let n = src.num_rows;
    if group_cols.is_empty() {
        return false;
    }
    let mut cols: Vec<&ColumnData> = Vec::new();
    for g in group_cols {
        match find_col(src, g) {
            Some(c) => cols.push(&c.data),
            None => return false,
        }
    }
    let wc = WinCtx::new();
    let (mut rows, mut kept) = (0usize, 0usize);
    let mut seen: std::collections::HashSet<Vec<u64>, BuildHasherDefault<FxHasher>> = Default::default();
    for lo in [0, (n / 2) / WIN * WIN] {
        let hi = (lo + WIN).min(n);
        let Some(m) = tri_window(pred, src, lo, hi, &wc) else { return false };
        rows += m.len();
        for (i, &x) in m.iter().enumerate() {
            if x != 1 {
                continue;
            }
            kept += 1;
            let r = lo + i;
            let key: Option<Vec<u64>> = cols
                .iter()
                .map(|c| match c {
                    ColumnData::Int64(v) => Some(v[r].map_or(u64::MAX, |x| x as u64)),
                    ColumnData::StrDict { codes, .. } => Some(codes[r] as u64),
                    ColumnData::Float64(v) => Some(v[r].map_or(u64::MAX, f64::to_bits)),
                    ColumnData::Str(v) => Some(v[r].as_ref().map_or(u64::MAX, |s| {
                        use std::hash::{Hash, Hasher};
                        let mut h = WHasher::default();
                        s.hash(&mut h);
                        h.finish()
                    })),
                    _ => None,
                })
                .collect();
            match key {
                Some(k) => {
                    seen.insert(k);
                }
                None => return false,
            }
        }
    }
    rows > 0 && kept * 2 >= rows && seen.len() > 3000 && seen.len() * 6 > kept
}

pub(crate) fn try_fused(stmt: &SelectStmt, src: &DataBlock, alias: &str, conjuncts: &[Expr]) -> Option<DataBlock> {
    let mut out = try_fused_impl(stmt, src, alias, conjuncts)?;
    // test-only fault injection for the self-checking mode (testing::set_break_fast_path, selfcheck.rs)
    if crate::testing::break_fast_path() {
        crate::selfcheck::corrupt(&mut out);
    }
    Some(out)
}

fn try_fused_impl(stmt: &SelectStmt, src: &DataBlock, alias: &str, conjuncts: &[Expr]) -> Option<DataBlock> {
    if src.num_rows < MIN_ROWS || crate::testing::no_vecexpr() || crate::testing::no_fused() {
        return None;
    }
    if !stmt.joins.is_empty() || stmt.grouping != Grouping::Plain || stmt.distinct || !stmt.group_exprs.is_empty() {
        return None;
    }
    let mut projections: Vec<Projection> = Vec::with_capacity(stmt.projections.len());
    let mut any_agg = false;
    for p in &stmt.projections {
        let Projection::Expr { expr, alias: pa } = p else { return None };
        match expr {
            Expr::Agg { func, expr: inner } => {
                any_agg = true;
                // output name the ordinary path would give (derived from the query text, qualified or not)
                let col_name = match inner.as_ref() {
                    Expr::Col(c) => c.clone(),
                    Expr::QualCol(t, c) => format!("{t}.{c}"),
                    _ => String::new(),
                };
                let name = pa.clone().unwrap_or_else(|| format!("{:?}({})", func, col_name));
                projections.push(Projection::Expr { expr: unq(expr, alias)?, alias: Some(name) });
            }
            Expr::Col(_) | Expr::QualCol(..) => {
                projections.push(Projection::Expr { expr: unq(expr, alias)?, alias: pa.clone() })
            }
            _ => return None,
        }
    }
    if !any_agg {
        return None;
    }
    // GROUP BY names: bare or qualified with this table's alias, naming real columns
    let mut group_cols: Vec<String> = Vec::new();
    for g in &stmt.group_by {
        let bare = g.strip_prefix(&format!("{alias}.")).unwrap_or(g);
        find_col(src, bare)?;
        group_cols.push(bare.to_string());
    }
    // every conjunct must only use this table's columns and be one the vectorised evaluator covers
    let mut preds: Vec<Expr> = Vec::new();
    let mut has_func = false;
    for c in conjuncts {
        let mut cols = Vec::new();
        if !crate::rewrite::referenced_cols(c, &mut cols) || cols.is_empty() {
            return None;
        }
        let prefix = format!("{alias}.");
        if !cols.iter().all(|n| match n.strip_prefix(&prefix) {
            Some(b) => find_col(src, b).is_some(),
            None => !n.contains('.') && find_col(src, n).is_some(),
        }) {
            return None;
        }
        // WHERE conjuncts with function calls (a DATE literal) keep the old route: the ordinary table load can narrow
        // the rows first (pruning, filter index), which a full fused scan would not
        if !crate::testing::no_fused_func() && crate::ast_walk::any_node(c, &|x| matches!(x, Expr::FuncCall { .. })) {
            if crate::testing::no_fused_dense_filter() {
                return None;
            }
            has_func = true;
        }
        preds.push(unq(c, alias)?);
    }
    let pred = crate::rewrite::and_all(preds);
    if let Some(p) = &pred {
        tri_window(p, src, 0, 2.min(src.num_rows), &WinCtx::new())?;
        // ... unless a sample (the first window and one in the middle) shows that the filter keeps most rows: then
        // narrowing first saves nothing and copying the kept rows out is pure cost
        if has_func && !dense_filter(p, src, &group_cols) {
            return None;
        }
    }
    // the same "does the fast path apply" check the ordinary path makes, on a small sample of the table
    let sample = DataBlock {
        num_rows: 64.min(src.num_rows),
        columns: src
            .columns
            .iter()
            .map(|c| Column {
                name: format!("{alias}.{}", c.name),
                data: c.data.take_rows_compact(&(0..64.min(src.num_rows)).collect::<Vec<_>>()),
            })
            .collect(),
    };
    if crate::general::block_needs_general(stmt, &sample) {
        return None;
    }
    // the sample gives the column types; how large the integers are takes the whole column
    let having = match &stmt.having {
        Some(h) => Some(unq(h, alias)?),
        None => None,
    };
    if crate::general::big_int_exprs(&projections, having.as_ref(), src) {
        return None;
    }
    run(Request {
        block: src,
        pred: pred.as_ref(),
        group_cols: &group_cols,
        projections: &projections,
        key_prefix: Some(alias),
        having: having_hint_for(stmt),
    })
}

#[cfg(test)]
mod fast_ln_tests {
    #[test]
    fn fast_ln_matches_platform_ln() {
        let mut s = 0x1234_5678_9abc_def0u64;
        let mut worst = 0f64;
        for i in 0..2_000_000u64 {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let x = match i % 4 {
                0 => 1.0 + ((s >> 11) as f64 / (1u64 << 53) as f64 - 0.5) * 0.2, // near 1 (1 + daily return)
                1 => f64::from_bits((s >> 2) | 0x0010_0000_0000_0000).abs(),     // any normal positive
                2 => (s >> 11) as f64 / 1e3,
                _ => 1.0 + (i as f64) * 1e-12,
            };
            if !(x > 0.0) || !x.is_finite() {
                continue;
            }
            let (a, b) = (super::fast_ln(x), x.ln());
            let ulp = f64::from_bits(b.abs().to_bits() + 1) - b.abs();
            let d = (a - b).abs() / ulp.max(f64::MIN_POSITIVE);
            if b != 0.0 {
                worst = worst.max(d);
            }
            assert!(d <= 2.0, "x={x:e} fast={a:e} ln={b:e}");
        }
        for x in [1.0, 2.0, 0.5, f64::MIN_POSITIVE, f64::MAX, 1e-310, 0.0, -1.0, f64::INFINITY] {
            let (a, b) = (super::fast_ln(x), x.ln());
            assert!(a == b || (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-15 * b.abs(), "x={x:e}");
        }
        assert!(super::fast_ln(f64::NAN).is_nan());
        let _ = worst;
    }
}
